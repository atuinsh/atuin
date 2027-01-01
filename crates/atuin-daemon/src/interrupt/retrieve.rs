//! In-process 0-token candidate retrieval gate over local Atuin Threads,
//! Atuin Hub / Octavo org threads (when configured), and shell history.
//!
//! Extracts focused keywords from a session's [`RecentContext`], queries local
//! SQLite databases (and Hub gRPC when enabled) directly inside `atuin-daemon`
//! without spawning any child `atuin mcp` process, filters out self/seen
//! threads, fetches recent tail messages for the top 2 matches, and returns an
//! empty [`CandidateBundle`] (skipping the LLM judge at 0 tokens) when nothing
//! unseen matches.

use std::collections::{HashMap, HashSet};
use std::future::Future;
#[cfg(feature = "octavo")]
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::LazyLock;
#[cfg(feature = "octavo")]
use std::time::Duration;

use atuin_client::ai_session::{
    AiSessionDatabase, HarnessSession, SearchTerms, SessionFilter, SessionMatch,
};
use atuin_client::database::{Context, DbSearchMode, OptFilters, Sqlite as HistoryDatabase};
use atuin_client::settings::FilterMode;
use atuin_common::harnesstools::Harness as _;
use atuin_common::harnesstools::session::{Content, Role};
use atuin_domain::record::CmdOrigin;
use futures::StreamExt;
use jiff::Timestamp;
use regex::Regex;

use super::context::RecentContext;
use super::evaluator::{CandidateBundle, CandidateHistory, CandidateThread, InspectTool};
use super::state::{HarnessName, is_own_thread_id};
use crate::daemon::DaemonHandle;

const MAX_THREADS: usize = 5;
const MAX_HISTORY: usize = 5;
const TAIL_FETCH_COUNT: usize = 2;
const MAX_SNIPPET_CHARS: usize = 450;
const MAX_TAIL_CHARS: usize = 1_600;
const MAX_MSG_CHARS: usize = 360;

#[cfg(feature = "octavo")]
const HUB_SEARCH_TIMEOUT: Duration = Duration::from_secs(4);
#[cfg(feature = "octavo")]
const HUB_TAIL_TIMEOUT: Duration = Duration::from_secs(3);

/// Stopwords filtered from search queries (matches the proven prototype list).
static STOPWORDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    [
        "about",
        "acknowledge",
        "actually",
        "add",
        "adding",
        "after",
        "again",
        "already",
        "also",
        "and",
        "another",
        "any",
        "approach",
        "are",
        "around",
        "bash",
        "because",
        "before",
        "being",
        "between",
        "both",
        "brand",
        "brand-new",
        "build",
        "building",
        "bun",
        "but",
        "can",
        concat!("ca", "nt"),
        "check",
        "checking",
        "code",
        "command",
        "could",
        "create",
        "creating",
        "current",
        "debug",
        "debugging",
        "design",
        "designing",
        "did",
        "does",
        "doing",
        "done",
        "dont",
        "edit",
        "editing",
        "error",
        "errors",
        "existing",
        "export",
        "exporting",
        "failed",
        "failing",
        "file",
        "files",
        "find",
        "first",
        "fix",
        "fixing",
        "for",
        "found",
        "from",
        "get",
        "give",
        "going",
        "have",
        "help",
        "here",
        "how",
        "implement",
        "implementing",
        "initial",
        "inspect",
        "inspecting",
        "instead",
        "into",
        "investigate",
        "just",
        "know",
        "let",
        "like",
        "look",
        "looking",
        "make",
        "making",
        "maybe",
        "method",
        "more",
        "named",
        "need",
        "new",
        "node",
        "not",
        "now",
        "npm",
        "one",
        "only",
        "our",
        "out",
        "pass",
        "passes",
        "passing",
        "plan",
        "planning",
        "please",
        "plz",
        "pnpm",
        "quick",
        "ready",
        "really",
        "recommendation",
        "reproduce",
        "reproducing",
        "rewrite",
        "rewriting",
        "run",
        "running",
        "say",
        "scratch",
        "script",
        "see",
        "sentence",
        "sentences",
        "shell",
        "short",
        "should",
        "some",
        "someone",
        "something",
        "start",
        "starting",
        "still",
        "struct",
        "summarize",
        "summarizing",
        "sure",
        "take",
        "tell",
        "test",
        "testing",
        "than",
        "that",
        "the",
        "their",
        "them",
        "then",
        "there",
        "these",
        "they",
        "thing",
        "think",
        "thinking",
        "this",
        "those",
        "through",
        "tool",
        "tools",
        "try",
        "trying",
        "until",
        "update",
        "updating",
        "use",
        "user",
        "users",
        "using",
        "verify",
        "verifying",
        "very",
        "want",
        "was",
        "what",
        "when",
        "where",
        "which",
        "while",
        "who",
        "why",
        "will",
        "with",
        "without",
        "work",
        "working",
        "would",
        "write",
        "writing",
        "yet",
        "you",
        "your",
    ]
    .into_iter()
    .collect()
});

static FILE_EXT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b([a-z0-9_-]+)\.(?:mjs|cjs|js|ts|tsx|jsx|rs|py|go|ex|exs|md|json|toml|yaml|yml)\b",
    )
    .expect("valid file extension regex")
});
static PUNCT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"[`'"()\[\]{}<>,;:!?/\\|]+"#).expect("valid punctuation regex"));
static ERROR_CODE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:E\d{4}|TS\d{4}|ERR_[A-Z0-9_]+|SQLITE_[A-Z_]+|ENOENT|EACCES|ECONNREFUSED)\b")
        .expect("valid error code regex")
});
static CAMEL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[a-z][A-Z]").expect("valid camel regex"));
static ALPHA_NUM_CODE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Z]+\d+$").expect("valid code regex"));
static PROPER_NOUN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Z][a-z]").expect("valid proper noun regex"));
static UPPER_SNAKE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Z][A-Z0-9_]{3,}$").expect("valid upper snake regex"));
static SNAKE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^[a-z0-9]+_[a-z0-9_]+$").expect("valid snake regex"));
static LONG_PROPER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Z][a-z]{6,}$").expect("valid long proper regex"));
static CAMEL_ANCHOR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[a-z]+[A-Z][a-zA-Z0-9]{2,}$").expect("valid camel anchor regex")
});

fn strip_edge_punctuation(token: &str) -> &str {
    token.trim_matches(|c: char| matches!(c, '-' | '–' | '—' | '.'))
}

/// Extract up to `max_terms` high-signal search keywords from `text`, preserving original order.
#[must_use]
pub fn extract_search_query(text: Option<&str>, max_terms: usize) -> String {
    let Some(text) = text else {
        return String::new();
    };
    if text.trim().is_empty() || max_terms == 0 {
        return String::new();
    }

    let expanded = FILE_EXT_RE
        .replace_all(text, |caps: &regex::Captures<'_>| caps[1].replace(['-', '_'], " "));
    let cleaned = PUNCT_RE.replace_all(&expanded, " ");

    let raw_tokens: Vec<&str> =
        cleaned.split_whitespace().map(strip_edge_punctuation).filter(|t| t.len() >= 3).collect();

    let mut seen: HashSet<String> = HashSet::new();
    let mut scored: Vec<(&str, usize, f64)> = Vec::new();

    for (idx, &raw) in raw_tokens.iter().enumerate() {
        let lower = raw.to_ascii_lowercase();
        if STOPWORDS.contains(lower.as_str()) {
            continue;
        }
        if lower.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if !seen.insert(lower.clone()) {
            continue;
        }

        let mut score = f64::from(u32::try_from(raw.len().min(12)).unwrap_or(12));
        if raw.contains('_')
            || raw.contains('-')
            || CAMEL_RE.is_match(raw)
            || ALPHA_NUM_CODE_RE.is_match(raw)
        {
            score += 6.0;
        } else if idx > 0 && PROPER_NOUN_RE.is_match(raw) {
            score += 4.0;
        }
        if lower.ends_with("ing") && raw.len() > 5 {
            score -= 2.0;
        }
        #[allow(clippy::cast_precision_loss)]
        {
            score -= (idx as f64) * 0.15;
        }

        scored.push((raw, idx, score));
    }

    scored.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.1.cmp(&b.1)));
    scored.truncate(max_terms);
    scored.sort_by_key(|item| item.1);
    scored.into_iter().map(|item| item.0).collect::<Vec<_>>().join(" ")
}

/// Extract plain domain nouns (excluding camelCase/UPPER_SNAKE/dotted identifiers).
#[must_use]
pub fn extract_domain_query(text: Option<&str>, max_terms: usize) -> String {
    let Some(text) = text else {
        return String::new();
    };
    if text.trim().is_empty() || max_terms == 0 {
        return String::new();
    }

    let cleaned = PUNCT_RE.replace_all(text, " ");
    let raw_tokens: Vec<&str> =
        cleaned.split_whitespace().map(strip_edge_punctuation).filter(|t| t.len() >= 4).collect();

    let mut seen: HashSet<String> = HashSet::new();
    let mut scored: Vec<(&str, usize, f64)> = Vec::new();

    for (idx, &raw) in raw_tokens.iter().enumerate() {
        let lower = raw.to_ascii_lowercase();
        if STOPWORDS.contains(lower.as_str()) {
            continue;
        }
        if lower.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if CAMEL_RE.is_match(raw)
            || raw.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            || raw.contains('.')
        {
            continue;
        }
        if !seen.insert(lower.clone()) {
            continue;
        }

        let mut score = f64::from(u32::try_from(raw.len().min(10)).unwrap_or(10));
        if idx > 0 && PROPER_NOUN_RE.is_match(raw) {
            score += 3.0;
        }
        if lower.ends_with("ing") && raw.len() > 5 {
            score -= 2.0;
        }
        #[allow(clippy::cast_precision_loss)]
        {
            score -= (idx as f64) * 0.1;
        }

        scored.push((raw, idx, score));
    }

    scored.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.1.cmp(&b.1)));
    scored.truncate(max_terms);
    scored.sort_by_key(|item| item.1);
    scored.into_iter().map(|item| item.0).collect::<Vec<_>>().join(" ")
}

fn anchor_priority(word: &str) -> u8 {
    if ERROR_CODE_RE.is_match(word) {
        return 5;
    }
    if UPPER_SNAKE_RE.is_match(word) {
        return 4;
    }
    if SNAKE_RE.is_match(word) {
        return 3;
    }
    if LONG_PROPER_RE.is_match(word)
        && !matches!(
            word.to_ascii_lowercase().as_str(),
            "postgres" | "sqlite" | "docker" | "python" | "react"
        )
    {
        return 3;
    }
    if CAMEL_ANCHOR_RE.is_match(word) {
        return 2;
    }
    0
}

/// Build up to 3 focused fallback queries when the primary query is too narrow.
#[must_use]
pub fn build_fallback_queries(primary_query: &str, secondary_queries: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    seen.insert(primary_query.trim().to_ascii_lowercase());

    let mut push = |q: String| {
        let trimmed = q.trim();
        if trimmed.is_empty() {
            return;
        }
        if seen.insert(trimmed.to_ascii_lowercase()) {
            out.push(trimmed.to_owned());
        }
    };

    let words: Vec<&str> = primary_query.split_whitespace().collect();
    if words.len() >= 3 {
        let mut ranked: Vec<(&str, usize, usize)> = words
            .iter()
            .enumerate()
            .map(|(idx, &w)| {
                let starts_upper = w.chars().next().is_some_and(char::is_uppercase);
                let bonus = if starts_upper || w.contains('_') || w.contains('-') {
                    4
                } else {
                    0
                };
                (w, idx, w.len() + bonus)
            })
            .collect();
        ranked.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.1.cmp(&b.1)));
        ranked.truncate(2);
        ranked.sort_by_key(|x| x.1);
        let top2 = ranked.into_iter().map(|x| x.0).collect::<Vec<_>>().join(" ");
        push(top2);
    }

    let anchor = words
        .iter()
        .filter_map(|&w| {
            let prio = anchor_priority(w);
            (prio > 0).then_some((w, prio))
        })
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.len().cmp(&b.0.len())))
        .map(|(w, _)| w);
    if let Some(anchor) = anchor {
        push(anchor.to_owned());
    }

    for sec in secondary_queries {
        let shortened = sec.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
        push(shortened);
    }

    out.truncate(3);
    out
}

/// Extract stem filenames from up to the 3 most recently edited files.
#[must_use]
pub fn extract_file_terms(edited_files: &[String]) -> String {
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    for file in edited_files.iter().take(3) {
        let base = file.rsplit(['/', '\\']).next().unwrap_or("");
        let stem = match base.rfind('.') {
            Some(dot) if dot > 0 => &base[..dot],
            _ => base,
        };
        let lower = stem.to_ascii_lowercase();
        if stem.len() >= 3 && !STOPWORDS.contains(lower.as_str()) && seen.insert(lower) {
            names.push(stem);
        }
    }
    names.join(" ")
}

/// Extract an error-focused search query prioritizing structured error codes (`E0308`, `TS2345`,
/// `SQLITE_BUSY`, etc.) plus one distinctive identifier.
///
/// Honors [`RecentContext::active_error`] when `now_ms > 0` so stale errors (>5 minutes old) do
/// not override newer prompts.
#[must_use]
pub fn extract_error_query_at(context: &RecentContext, now_ms: i64) -> String {
    let Some(err) = context.active_error(now_ms) else {
        return String::new();
    };
    if let Some(m) = ERROR_CODE_RE.find(&err.message) {
        let code = m.as_str();
        let msg_terms = extract_search_query(Some(&err.message), 2);
        let rest = msg_terms.split_whitespace().find(|w| !w.eq_ignore_ascii_case(code));
        return match rest {
            Some(word) => format!("{code} {word}"),
            None => code.to_owned(),
        };
    }
    let msg_terms = extract_search_query(Some(&err.message), 3);
    if !msg_terms.is_empty() {
        return msg_terms;
    }
    extract_search_query(err.target.as_deref(), 3)
}

/// Extract an error-focused search query without TTL expiry (for unit tests and static callers).
#[must_use]
pub fn extract_error_query(context: &RecentContext) -> String {
    extract_error_query_at(context, 0)
}

/// Output of one candidate retrieval pass.
#[derive(Debug, Clone, Default)]
pub struct RetrievalOutcome {
    pub bundle: CandidateBundle,
    pub used_octavo_tools: bool,
    pub org_slugs: Vec<String>,
}

/// Status summary reported by a retriever for `atuin interrupt status`.
#[derive(Debug, Clone, Default)]
pub struct RetrieverStatus {
    pub mode: String,
    pub org_slugs: Vec<String>,
}

/// Pluggable retrieval interface (in-process [`DaemonRetriever`] in production, fakes in tests).
pub trait CandidateRetriever: Send + Sync {
    fn retrieve<'a>(
        &'a self,
        context: &'a RecentContext,
        session_id: Option<&'a str>,
        harness: HarnessName,
        seen_thread_ids: &'a HashSet<String>,
    ) -> Pin<Box<dyn Future<Output = RetrievalOutcome> + Send + 'a>>;

    fn status(&self) -> Pin<Box<dyn Future<Output = RetrieverStatus> + Send + '_>>;
}

/// Candidate with ranking metadata used during merge/sort before tail fetching.
#[derive(Debug, Clone)]
struct ScoredCandidate {
    thread: CandidateThread,
    rank: usize,
    message_count: u64,
    has_title_match: bool,
    local_handle: Option<HarnessSession>,
    /// A fork match also exposes its root's title and metadata.
    #[cfg(feature = "octavo")]
    root_local: Option<HarnessSession>,
    #[cfg(feature = "octavo")]
    hub_thread_uuid: Option<atuin_octavo::pb::UuidV7>,
}

fn score_candidate(c: &ScoredCandidate) -> i64 {
    let rank_i64 = i64::try_from(c.rank).unwrap_or(100);
    let mut score = 100 - rank_i64 * 12;
    if c.has_title_match {
        score += 25;
    }
    if c.message_count >= 4 {
        score += 20;
    } else if c.message_count <= 2 {
        score -= 25;
    }
    if c.thread.org_slug.is_some() {
        score += 5;
    }
    score
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn collapse_whitespace(text: &str, max_chars: usize) -> String {
    let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    clip_chars(&collapsed, max_chars)
}

fn format_local_tail(
    git_branch: Option<&str>,
    last_reply: Option<&str>,
    messages: &[(u64, Role, Vec<Content>)],
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(branch) = git_branch
        && !branch.is_empty()
        && branch != "HEAD"
        && branch != "main"
    {
        parts.push(format!("branch: {branch}"));
    }

    let meaningful: Vec<(&str, String)> = messages
        .iter()
        .filter_map(|(_, role, content)| {
            let mut texts = Vec::new();
            for block in content {
                match block {
                    Content::Text(t) | Content::Summary(t) | Content::Error(t) => {
                        let trimmed = t.trim();
                        if !trimmed.is_empty() {
                            texts.push(trimmed.to_owned());
                        }
                    }
                    Content::ToolResult(res) => {
                        if let Some(out) = res.output_text()
                            && !out.trim().is_empty()
                        {
                            texts.push(out.trim().to_owned());
                        }
                    }
                    Content::Patch(patch) => {
                        let summary = patch.summary();
                        if !summary.is_empty() {
                            texts.push(summary);
                        }
                    }
                    Content::ToolUse(_)
                    | Content::Reasoning(_)
                    | Content::ReasoningSummary { .. }
                    | Content::Other(_)
                    | Content::Unknown(_) => {}
                }
            }
            if texts.is_empty() {
                return None;
            }
            let role_label = match role {
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::System => "system",
                Role::Tool => "tool",
                Role::Other(label) => label.as_str(),
            };
            Some((role_label, collapse_whitespace(&texts.join(" "), MAX_MSG_CHARS)))
        })
        .collect();

    if !meaningful.is_empty() {
        let start = meaningful.len().saturating_sub(5);
        for (role, body) in &meaningful[start..] {
            parts.push(format!("[{role}] {body}"));
        }
    } else if let Some(reply) = last_reply.map(str::trim).filter(|r| !r.is_empty()) {
        parts.push(format!("[assistant] {}", collapse_whitespace(reply, 500)));
    }

    clip_chars(&parts.join("\n"), MAX_TAIL_CHARS)
}

#[cfg(feature = "octavo")]
fn snippet_text(snippet: Option<&atuin_octavo::pb::Snippet>) -> String {
    let Some(snippet) = snippet else {
        return String::new();
    };
    snippet.segments.iter().map(|s| s.text.as_str()).collect::<String>()
}

#[cfg(feature = "octavo")]
fn format_proto_timestamp(ts: Option<&prost_types::Timestamp>) -> String {
    let Some(ts) = ts else {
        return "recent".to_owned();
    };
    jiff::Timestamp::new(ts.seconds, ts.nanos)
        .map_or_else(|_| "recent".to_owned(), |t| t.to_string())
}

#[cfg(feature = "octavo")]
fn format_hub_uuid(id: Option<&atuin_octavo::pb::UuidV7>) -> Option<String> {
    let bytes = id?.value.as_slice();
    uuid::Uuid::from_slice(bytes).ok().map(|u| u.to_string())
}

#[cfg(feature = "octavo")]
fn format_hub_tail(
    thread: &atuin_octavo::pb::Thread,
    messages: &[atuin_octavo::pb::ThreadMessage],
) -> String {
    use atuin_octavo::pb::content_block::Block;
    use atuin_octavo::pb::thread_message::Role as HubRole;

    let mut parts = Vec::new();
    if let Some(branch) = thread.git_branch.as_deref()
        && !branch.is_empty()
        && branch != "HEAD"
        && branch != "main"
    {
        parts.push(format!("branch: {branch}"));
    }

    let meaningful: Vec<(&str, String)> = messages
        .iter()
        .filter_map(|m| {
            let mut texts = Vec::new();
            for block in &m.content {
                match &block.block {
                    Some(Block::Text(t) | Block::Summary(t) | Block::Failure(t)) => {
                        let trimmed = t.trim();
                        if !trimmed.is_empty() {
                            texts.push(trimmed.to_owned());
                        }
                    }
                    Some(Block::ToolResult(r)) => {
                        if let Some(out) = r.output.as_deref()
                            && !out.trim().is_empty()
                        {
                            texts.push(out.trim().to_owned());
                        }
                    }
                    _ => {}
                }
            }
            if texts.is_empty() {
                return None;
            }
            let role = match HubRole::try_from(m.role).ok() {
                Some(HubRole::User) => "user",
                Some(HubRole::Assistant) => "assistant",
                Some(HubRole::System) => "system",
                Some(HubRole::Tool) => "tool",
                Some(HubRole::Other) => m.role_label.as_deref().unwrap_or("msg"),
                _ => "msg",
            };
            Some((role, collapse_whitespace(&texts.join(" "), MAX_MSG_CHARS)))
        })
        .collect();

    if !meaningful.is_empty() {
        let start = meaningful.len().saturating_sub(5);
        for (role, body) in &meaningful[start..] {
            parts.push(format!("[{role}] {body}"));
        }
    } else if let Some(reply) =
        thread.last_reply.as_deref().map(str::trim).filter(|r| !r.is_empty())
    {
        parts.push(format!("[assistant] {}", collapse_whitespace(reply, 500)));
    }

    clip_chars(&parts.join("\n"), MAX_TAIL_CHARS)
}

/// Direct in-process retriever using `atuin-daemon`'s own `AiSessionDatabase`, `HistoryDatabase`,
/// and (when `octavo` is compiled and enabled in `atuin.lua`) Atuin Hub gRPC search.
pub struct DaemonRetriever {
    ai_db: crate::Startup<AiSessionDatabase>,
    history_db: HistoryDatabase,
    #[cfg_attr(not(feature = "octavo"), allow(dead_code))]
    handle: DaemonHandle,
    #[cfg_attr(not(feature = "octavo"), allow(dead_code))]
    hub_enabled: bool,
    #[cfg(feature = "octavo")]
    hub_client: tokio::sync::Mutex<Option<atuin_octavo::hub::HubClient>>,
}

impl DaemonRetriever {
    #[must_use]
    pub fn new(
        ai_db: Option<AiSessionDatabase>,
        history_db: HistoryDatabase,
        handle: DaemonHandle,
    ) -> Self {
        Self::starting(ai_db.into(), history_db, handle)
    }

    pub(crate) fn starting(
        ai_db: crate::Startup<AiSessionDatabase>,
        history_db: HistoryDatabase,
        handle: DaemonHandle,
    ) -> Self {
        Self {
            ai_db,
            history_db,
            handle,
            hub_enabled: true,
            #[cfg(feature = "octavo")]
            hub_client: tokio::sync::Mutex::new(None),
        }
    }

    /// Construct a retriever restricted strictly to the provided local SQLite databases (never
    /// reads `$ATUIN_HOME/atuin.lua` or connects to Atuin Hub). Used by integration tests.
    #[must_use]
    pub fn local_only(
        ai_db: Option<AiSessionDatabase>,
        history_db: HistoryDatabase,
        handle: DaemonHandle,
    ) -> Self {
        Self {
            ai_db: ai_db.into(),
            history_db,
            handle,
            hub_enabled: false,
            #[cfg(feature = "octavo")]
            hub_client: tokio::sync::Mutex::new(None),
        }
    }

    async fn search_local_threads(
        ai_db: &AiSessionDatabase,
        query: &str,
        any_term: bool,
        used_octavo_tools: bool,
    ) -> Vec<ScoredCandidate> {
        let terms_vec: Vec<String> = query.split_whitespace().map(str::to_owned).collect();
        if terms_vec.is_empty() {
            return Vec::new();
        }
        let terms = if any_term {
            SearchTerms::Any(terms_vec)
        } else {
            SearchTerms::All(terms_vec)
        };
        let filter = SessionFilter {
            roots_only: true,
            exclude_subagents: true,
            ..SessionFilter::default()
        };

        let mut stream = std::pin::pin!(ai_db.search(terms, &filter, 6));
        let mut hits: Vec<SessionMatch> = Vec::new();
        while let Some(item) = stream.next().await {
            if let Ok(m) = item {
                hits.push(m);
            }
        }

        let mut scored = Vec::with_capacity(hits.len());
        for (rank, m) in hits.into_iter().enumerate() {
            let harness =
                m.session.handle.harness.harness().map_or("agent", |h| h.name()).to_owned();
            let preview_plain = m.preview.to_plain();
            let snippet_src = if preview_plain.text.trim().is_empty() {
                m.session.preview.as_deref().or(m.session.title.as_deref()).unwrap_or("")
            } else {
                preview_plain.text.as_ref()
            };
            let snippet = clip_chars(snippet_src, MAX_SNIPPET_CHARS);
            let has_title_match = m.title.has_match();
            let root_id = m.session.handle.session.as_ref().to_owned();
            let matched_id = m.matched.as_ref().map(|c| c.handle.session.as_ref().to_owned());
            let parent_id = m.session.parent.as_ref().map(|p| p.session.as_ref().to_owned());
            let root_handle = m.session.handle;
            let root_cwd = m.session.cwd;
            let (tail_handle, root_local) = match m.matched {
                Some(matched) => (matched.handle, Some(root_handle)),
                None => (root_handle, None),
            };
            #[cfg(not(feature = "octavo"))]
            let _ = root_local;
            let thread = CandidateThread {
                thread_id: root_id.clone(),
                native_session_id: Some(root_id),
                matched_session_id: matched_id,
                parent_session_id: parent_id,
                harness,
                timestamp: m.session.updated_at.to_string(),
                title: m.session.title,
                author: None,
                org_slug: None,
                cwd: root_cwd.as_ref().map(|p| p.to_string_lossy().into_owned()),
                snippet,
                tail_excerpt: m
                    .session
                    .last_reply
                    .as_deref()
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    .map(|r| format!("[assistant] {}", collapse_whitespace(r, 500))),
                // When Octavo is active, Atuin's MCP server hides `atuin_threads_read`, and
                // Hub `get_thread` cannot resolve a raw harness-native ID — leave `None` so we
                // never suggest a broken MCP call unless merged with a Hub hit.
                inspect_tool: (!used_octavo_tools).then_some(InspectTool::AtuinThreadsRead),
            };
            scored.push(ScoredCandidate {
                thread,
                rank,
                message_count: m.session.message_count.max(1),
                has_title_match,
                local_handle: Some(tail_handle),
                #[cfg(feature = "octavo")]
                root_local,
                #[cfg(feature = "octavo")]
                hub_thread_uuid: None,
            });
        }
        scored
    }

    async fn search_history(
        &self,
        query: &str,
        session_id: Option<&str>,
        failing_target: Option<&str>,
    ) -> Vec<CandidateHistory> {
        if query.trim().is_empty() {
            return Vec::new();
        }
        let ctx = Context {
            session: String::new(),
            cwd: String::new(),
            cmd_origin: CmdOrigin::probe_current(),
            host_id: String::new(),
            vcs_root: None,
            workspace: None,
        };
        let opts = OptFilters {
            limit: Some(i64::try_from(MAX_HISTORY * 3).unwrap_or(15)),
            ..OptFilters::default()
        };
        let Ok(rows) = self
            .history_db
            .search(DbSearchMode::FullText, FilterMode::Global, &ctx, query, opts)
            .await
        else {
            return Vec::new();
        };

        let normalized_target = failing_target.map(str::trim).filter(|t| !t.is_empty());

        rows.into_iter()
            .filter(|h| {
                // Exclude the active session's own commands and the exact failing command that
                // triggered this search so they never defeat the 0-token gate.
                if is_own_thread_id(Some(&h.session), session_id) {
                    return false;
                }
                if let Some(target) = normalized_target
                    && h.command.trim() == target
                {
                    return false;
                }
                true
            })
            .take(MAX_HISTORY)
            .map(|h| CandidateHistory {
                history_id: Some(h.id.to_string()),
                command: clip_chars(&h.command, 240),
                timestamp: Some(h.timestamp.to_string()),
                cwd: (!h.cwd.is_empty()).then_some(h.cwd),
                exit_code: (h.exit != -1).then_some(h.exit),
                output_snippet: None,
            })
            .collect()
    }

    #[cfg(feature = "octavo")]
    async fn octavo_context(
        &self,
        cwd: &str,
        session_id: Option<&str>,
        harness: HarnessName,
    ) -> eyre::Result<Option<OctavoContext>> {
        use atuin_client::ai_session::NativeSessionId;
        use atuin_client::lua_config::Thread as UploadThread;

        if !self.hub_enabled {
            return Ok(None);
        }
        let configs = atuin_octavo::shares::Configs::new(Some(PathBuf::from(
            atuin_common::dirs::try_atuin_home()?,
        )));
        if !configs.threads_on().await? {
            return Ok(None);
        }
        eyre::ensure!(!cwd.is_empty(), "missing active directory");
        let dir = PathBuf::from(cwd);
        let active_org = configs.org_of_dir(dir.clone()).await?.map(|org| org.to_string());
        let probe = HarnessSession {
            harness: harness_kind_from_name(harness),
            session: NativeSessionId::from(session_id.unwrap_or("active").to_owned()),
        };
        let active_uploads = configs.uploads_thread(UploadThread::new(&probe, Some(dir))).await?;
        Ok(Some(OctavoContext {
            configs,
            active_org,
            active_uploads,
            login: self.hub_login().await,
        }))
    }

    #[cfg(feature = "octavo")]
    async fn hub_login(&self) -> Option<atuin_octavo::hub::HubLogin> {
        let settings = self.handle.settings().await.clone();
        let hub_client = {
            let mut guard = self.hub_client.lock().await;
            if let Some(existing) = guard.as_ref() {
                existing.clone()
            } else {
                let created = atuin_octavo::hub::HubClient::new(&settings).ok()?;
                *guard = Some(created.clone());
                created
            }
        };
        tokio::time::timeout(HUB_SEARCH_TIMEOUT, hub_client.login(&settings)).await.ok()?.ok()
    }

    #[cfg(feature = "octavo")]
    async fn search_hub_once(
        ctx: &OctavoContext,
        login: &atuin_octavo::hub::HubLogin,
        query: &str,
    ) -> Vec<ScoredCandidate> {
        let terms: Vec<String> = query.split_whitespace().map(str::to_owned).collect();
        if terms.is_empty() {
            return Vec::new();
        }
        let personal = async {
            if ctx.allows_personal()
                && let Ok(Ok(hits)) =
                    tokio::time::timeout(HUB_SEARCH_TIMEOUT, login.search_threads(terms.clone(), 6))
                        .await
            {
                return hub_hits_to_candidates(hits, None);
            }
            Vec::new()
        };
        let org = async {
            if let Some(slug) = &ctx.active_org
                && let Ok(Ok(hits)) = tokio::time::timeout(
                    HUB_SEARCH_TIMEOUT,
                    login.search_org_threads(slug, terms.clone(), 6),
                )
                .await
            {
                return hub_hits_to_candidates(hits, Some(slug));
            }
            Vec::new()
        };
        let (mut out, org_hits) = futures::future::join(personal, org).await;
        out.extend(org_hits);
        out
    }

    #[cfg(feature = "octavo")]
    async fn session_allowed_by_privacy(
        ctx: &OctavoContext,
        handle: &HarnessSession,
        ai_db: &AiSessionDatabase,
    ) -> bool {
        use atuin_client::lua_config::Thread as UploadThread;

        let Ok(dirs) = ai_db.directories(handle).await else {
            return false;
        };
        if dirs.is_empty() {
            return false;
        }
        for dir in &dirs {
            if !dir.is_absolute()
                || !ctx
                    .configs
                    .uploads_thread(UploadThread::new(handle, Some(dir.clone())))
                    .await
                    .unwrap_or(false)
            {
                return false;
            }
        }
        let Some(org) = &ctx.active_org else {
            return true;
        };
        matches!(ctx.configs.org_of_thread(dirs).await, Ok(Some(candidate)) if candidate.to_string() == *org)
    }

    #[cfg(feature = "octavo")]
    async fn local_candidate_allowed_by_privacy(
        ctx: &OctavoContext,
        ai_db: &AiSessionDatabase,
        cand: &ScoredCandidate,
    ) -> bool {
        if !ctx.active_uploads {
            return true;
        }
        let Some(handle) = &cand.local_handle else {
            return false;
        };
        if !Self::session_allowed_by_privacy(ctx, handle, ai_db).await {
            return false;
        }
        match &cand.root_local {
            Some(root) => Self::session_allowed_by_privacy(ctx, root, ai_db).await,
            None => true,
        }
    }
}

#[cfg(feature = "octavo")]
fn harness_kind_from_name(harness: HarnessName) -> atuin_client::ai_session::HarnessKind {
    use atuin_client::ai_session::HarnessKind;
    match harness {
        HarnessName::ClaudeCode => HarnessKind::ClaudeCode,
        HarnessName::Codex => HarnessKind::Codex,
        HarnessName::Opencode => HarnessKind::Opencode,
        HarnessName::Agy => HarnessKind::Antigravity,
        HarnessName::Unknown => HarnessKind::Unknown,
    }
}

#[cfg(feature = "octavo")]
struct OctavoContext {
    configs: atuin_octavo::shares::Configs,
    login: Option<atuin_octavo::hub::HubLogin>,
    active_uploads: bool,
    active_org: Option<String>,
}

#[cfg(feature = "octavo")]
impl OctavoContext {
    fn allows_personal(&self) -> bool {
        !self.active_uploads || self.active_org.is_none()
    }
}

#[cfg(feature = "octavo")]
fn hub_hits_to_candidates(
    hits: Vec<atuin_octavo::pb::ThreadHit>,
    org_slug: Option<&str>,
) -> Vec<ScoredCandidate> {
    hits.into_iter()
        .enumerate()
        .filter_map(|(rank, hit)| {
            let thread = hit.thread?;
            let hub_uuid = thread.id.clone();
            let native_session_id =
                thread.session.as_ref().map(|s| s.session_id.clone()).filter(|s| !s.is_empty());
            let parent_session_id =
                thread.parent.as_ref().map(|s| s.session_id.clone()).filter(|s| !s.is_empty());
            let hub_id_str = format_hub_uuid(thread.id.as_ref());
            let has_hub_uuid = hub_id_str.is_some();
            let thread_id = hub_id_str.or_else(|| native_session_id.clone())?;
            let harness =
                thread.session.as_ref().map_or_else(|| "agent".to_owned(), |s| s.harness.clone());
            let timestamp = format_proto_timestamp(
                thread.last_message_at.as_ref().or(thread.started_at.as_ref()),
            );
            let snippet_raw = snippet_text(hit.snippet.as_ref());
            let snippet = if snippet_raw.trim().is_empty() {
                thread.preview.as_deref().or(thread.title.as_deref()).unwrap_or("").to_owned()
            } else {
                snippet_raw
            };
            let has_title_match = hit.title.is_some();
            let tail_excerpt = thread
                .last_reply
                .as_deref()
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .map(|r| format!("[assistant] {}", collapse_whitespace(r, 500)));

            Some(ScoredCandidate {
                thread: CandidateThread {
                    thread_id,
                    native_session_id,
                    matched_session_id: None,
                    parent_session_id,
                    harness,
                    timestamp,
                    title: thread.title,
                    author: thread.author_username,
                    org_slug: org_slug.map(str::to_owned).or(thread.org_slug),
                    cwd: thread.cwd,
                    snippet: clip_chars(&snippet, MAX_SNIPPET_CHARS),
                    tail_excerpt,
                    inspect_tool: has_hub_uuid.then_some(InspectTool::GetThread),
                },
                rank,
                message_count: thread.message_count.max(1),
                has_title_match,
                local_handle: None,
                root_local: None,
                hub_thread_uuid: hub_uuid,
            })
        })
        .collect()
}

fn candidate_is_own(cand: &CandidateThread, session_id: Option<&str>) -> bool {
    cand.all_ids().iter().any(|id| is_own_thread_id(Some(id), session_id))
}

fn candidate_is_seen(cand: &CandidateThread, seen: &HashSet<String>) -> bool {
    cand.all_ids().iter().any(|id| seen.contains(id))
}

fn candidate_dedupe_key(cand: &CandidateThread) -> String {
    cand.native_session_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(&cand.thread_id)
        .to_ascii_lowercase()
}

impl CandidateRetriever for DaemonRetriever {
    fn retrieve<'a>(
        &'a self,
        context: &'a RecentContext,
        session_id: Option<&'a str>,
        harness: HarnessName,
        seen_thread_ids: &'a HashSet<String>,
    ) -> Pin<Box<dyn Future<Output = RetrievalOutcome> + Send + 'a>> {
        Box::pin(async move {
            #[cfg(not(feature = "octavo"))]
            let _ = harness;
            let now_ms = Timestamp::now().as_millisecond();
            let prompt_query = extract_search_query(context.last_prompt.as_deref(), 3);
            let error_query = extract_error_query_at(context, now_ms);
            let file_query = extract_file_terms(&context.edited_files);

            let primary_query = if !error_query.is_empty() {
                error_query.clone()
            } else if !prompt_query.is_empty() {
                prompt_query.clone()
            } else {
                file_query.clone()
            };

            if primary_query.is_empty() {
                return RetrievalOutcome::default();
            }

            let mut queries = vec![primary_query.clone()];
            let mut scored_threads: Vec<ScoredCandidate> = Vec::new();
            let history_query = if error_query.is_empty() {
                prompt_query.clone()
            } else {
                error_query.clone()
            };
            let failing_target = context.active_error(now_ms).and_then(|e| e.target.as_deref());

            #[cfg(feature = "octavo")]
            let Ok(octavo_ctx) = self.octavo_context(&context.cwd, session_id, harness).await
            else {
                // Without a sharing policy we cannot tell which local results are safe.
                return RetrievalOutcome::default();
            };
            #[cfg(feature = "octavo")]
            let login = octavo_ctx.as_ref().and_then(|ctx| ctx.login.as_ref());
            #[cfg(feature = "octavo")]
            let used_octavo_tools = login.is_some();
            #[cfg(feature = "octavo")]
            let org_slugs =
                octavo_ctx.as_ref().and_then(|c| c.active_org.clone()).into_iter().collect();

            #[cfg(not(feature = "octavo"))]
            let used_octavo_tools = false;
            #[cfg(not(feature = "octavo"))]
            let org_slugs: Vec<String> = Vec::new();

            // Skip global shell history when the active session is shared with an org so private
            // shell commands cannot leak into an org-shared thread.
            #[cfg(feature = "octavo")]
            let allow_history = octavo_ctx.as_ref().is_none_or(OctavoContext::allows_personal);
            #[cfg(not(feature = "octavo"))]
            let allow_history = true;

            let mut history = if allow_history {
                let mut rows =
                    self.search_history(&history_query, session_id, failing_target).await;
                if rows.is_empty() && !history_query.is_empty() {
                    for fallback in build_fallback_queries(&history_query, &[]) {
                        rows = self.search_history(&fallback, session_id, failing_target).await;
                        if !rows.is_empty() {
                            break;
                        }
                    }
                }
                rows
            } else {
                Vec::new()
            };

            let has_substantive = |items: &[ScoredCandidate]| -> bool {
                items.iter().any(|s| {
                    !candidate_is_own(&s.thread, session_id)
                        && !candidate_is_seen(&s.thread, seen_thread_ids)
                        && s.message_count >= 4
                })
            };

            #[cfg(feature = "octavo")]
            if let (Some(ctx), Some(login)) = (&octavo_ctx, login) {
                scored_threads.extend(Self::search_hub_once(ctx, login, &primary_query).await);
                if !has_substantive(&scored_threads) {
                    let domain_query = extract_domain_query(context.last_prompt.as_deref(), 2);
                    let mut secondaries = Vec::new();
                    if !domain_query.is_empty() {
                        secondaries.push(domain_query);
                    }
                    let alt = if error_query.is_empty() {
                        &file_query
                    } else {
                        &prompt_query
                    };
                    if !alt.is_empty() {
                        secondaries.push(alt.clone());
                    }
                    for fallback in build_fallback_queries(&primary_query, &secondaries) {
                        queries.push(fallback.clone());
                        scored_threads.extend(Self::search_hub_once(ctx, login, &fallback).await);
                        if has_substantive(&scored_threads) {
                            break;
                        }
                    }
                }
            }

            // Always search local Threads DB when available (either as primary source in
            // local-only mode, or to catch very fresh local sessions not yet indexed on Hub).
            let local = self.ai_db.get();
            if let Some(ai_db) = &local {
                #[cfg_attr(not(feature = "octavo"), allow(unused_mut))]
                let mut local_hits =
                    Self::search_local_threads(ai_db, &primary_query, false, used_octavo_tools)
                        .await;
                #[cfg(feature = "octavo")]
                if let Some(ref ctx) = octavo_ctx {
                    let mut filtered = Vec::with_capacity(local_hits.len());
                    for hit in local_hits {
                        if Self::local_candidate_allowed_by_privacy(ctx, ai_db, &hit).await {
                            filtered.push(hit);
                        }
                    }
                    local_hits = filtered;
                }
                scored_threads.extend(local_hits);
                if !has_substantive(&scored_threads) {
                    let domain_query = extract_domain_query(context.last_prompt.as_deref(), 2);
                    let mut secondaries = Vec::new();
                    if !domain_query.is_empty() {
                        secondaries.push(domain_query);
                    }
                    let alt = if error_query.is_empty() {
                        &file_query
                    } else {
                        &prompt_query
                    };
                    if !alt.is_empty() {
                        secondaries.push(alt.clone());
                    }
                    for fallback in build_fallback_queries(&primary_query, &secondaries) {
                        if !queries.contains(&fallback) {
                            queries.push(fallback.clone());
                        }
                        #[cfg_attr(not(feature = "octavo"), allow(unused_mut))]
                        let mut more =
                            Self::search_local_threads(ai_db, &fallback, false, used_octavo_tools)
                                .await;
                        #[cfg(feature = "octavo")]
                        if let Some(ref ctx) = octavo_ctx {
                            let mut filtered = Vec::with_capacity(more.len());
                            for hit in more {
                                if Self::local_candidate_allowed_by_privacy(ctx, ai_db, &hit).await
                                {
                                    filtered.push(hit);
                                }
                            }
                            more = filtered;
                        }
                        scored_threads.extend(more);
                        if has_substantive(&scored_threads) {
                            break;
                        }
                    }
                }
            }

            // Deduplicate across local + Hub copies by canonical native session ID, exclude
            // active session (including Hub copies and forks) and already-seen threads, and rank.
            let mut by_key: HashMap<String, ScoredCandidate> = HashMap::new();
            for item in scored_threads {
                if candidate_is_own(&item.thread, session_id)
                    || candidate_is_seen(&item.thread, seen_thread_ids)
                {
                    continue;
                }
                let key = candidate_dedupe_key(&item.thread);
                match by_key.get_mut(&key) {
                    None => {
                        by_key.insert(key, item);
                    }
                    Some(existing) => {
                        // Prefer a Hub candidate (which carries Hub UUID + working `get_thread`
                        // inspect tool + author/org metadata) over a local copy of the same
                        // session, while preserving local tail handle & matched child ID.
                        #[cfg(feature = "octavo")]
                        let item_is_richer = (existing.hub_thread_uuid.is_none()
                            && item.hub_thread_uuid.is_some())
                            || (existing.thread.org_slug.is_none()
                                && item.thread.org_slug.is_some());
                        #[cfg(not(feature = "octavo"))]
                        let item_is_richer =
                            existing.thread.org_slug.is_none() && item.thread.org_slug.is_some();

                        if item_is_richer {
                            let prev_matched = existing.thread.matched_session_id.take();
                            let prev_parent = existing.thread.parent_session_id.take();
                            let prev_local = existing.local_handle.take();
                            existing.thread = item.thread;
                            if existing.thread.matched_session_id.is_none() {
                                existing.thread.matched_session_id = prev_matched;
                            }
                            if existing.thread.parent_session_id.is_none() {
                                existing.thread.parent_session_id = prev_parent;
                            }
                            if existing.local_handle.is_none() {
                                existing.local_handle = item.local_handle.or(prev_local);
                            }
                            #[cfg(feature = "octavo")]
                            if item.hub_thread_uuid.is_some() {
                                existing.hub_thread_uuid = item.hub_thread_uuid;
                            }
                        } else {
                            if existing.thread.matched_session_id.is_none() {
                                existing.thread.matched_session_id = item.thread.matched_session_id;
                            }
                            if existing.thread.parent_session_id.is_none() {
                                existing.thread.parent_session_id = item.thread.parent_session_id;
                            }
                            if existing.local_handle.is_none() {
                                existing.local_handle = item.local_handle;
                            }
                        }
                        existing.rank = existing.rank.min(item.rank);
                        existing.message_count = existing.message_count.max(item.message_count);
                        existing.has_title_match = existing.has_title_match || item.has_title_match;
                    }
                }
            }

            let mut ranked: Vec<ScoredCandidate> = by_key.into_values().collect();
            ranked.sort_by(|a, b| {
                score_candidate(b)
                    .cmp(&score_candidate(a))
                    .then_with(|| b.thread.timestamp.cmp(&a.thread.timestamp))
            });
            ranked.truncate(MAX_THREADS);

            // Fetch bounded recent tail messages for the top 2 threads so the judge sees the
            // actual resolution/conclusion without loading whole transcripts into memory.
            for item in ranked.iter_mut().take(TAIL_FETCH_COUNT) {
                if let (Some(ai_db), Some(handle)) = (&local, &item.local_handle)
                    && let Ok(tail_msgs) = ai_db.conversation_tail(handle, 20).await
                {
                    let tail =
                        format_local_tail(None, item.thread.tail_excerpt.as_deref(), &tail_msgs);
                    if !tail.is_empty() {
                        item.thread.tail_excerpt = Some(tail);
                    }
                }
                #[cfg(feature = "octavo")]
                if let (Some(login), Some(uuid)) = (login, &item.hub_thread_uuid)
                    && let Ok(Ok((msgs, reached_end))) = tokio::time::timeout(
                        HUB_TAIL_TIMEOUT,
                        login.list_thread_messages(
                            uuid.clone(),
                            item.thread.org_slug.clone(),
                            200,
                            5,
                            20,
                        ),
                    )
                    .await
                    && reached_end
                    && !msgs.is_empty()
                {
                    let stub_thread = atuin_octavo::pb::Thread {
                        last_reply: item.thread.tail_excerpt.clone(),
                        ..Default::default()
                    };
                    let tail = format_hub_tail(&stub_thread, &msgs);
                    if !tail.is_empty() {
                        item.thread.tail_excerpt = Some(tail);
                    }
                }
            }

            // Cap history to prevent unnecessary payload bloat.
            history.truncate(MAX_HISTORY);
            let threads = ranked.into_iter().map(|c| c.thread).collect();

            RetrievalOutcome {
                bundle: CandidateBundle {
                    queries,
                    threads,
                    history,
                },
                used_octavo_tools,
                org_slugs,
            }
        })
    }

    fn status(&self) -> Pin<Box<dyn Future<Output = RetrieverStatus> + Send + '_>> {
        Box::pin(async move {
            #[cfg(feature = "octavo")]
            if self.hub_enabled {
                let configs = atuin_octavo::shares::Configs::new(
                    atuin_common::dirs::try_atuin_home().ok().map(PathBuf::from),
                );
                if configs.threads_on().await.unwrap_or(false) {
                    return RetrieverStatus {
                        mode: "octavo".to_owned(),
                        org_slugs: Vec::new(),
                    };
                }
            }
            let mode = if self.ai_db.get().is_some() {
                "local"
            } else {
                "history-only"
            };
            RetrieverStatus {
                mode: mode.to_owned(),
                org_slugs: Vec::new(),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    fn extracts_focused_keywords_and_boosts_technical_identifiers() {
        let q = extract_search_query(
            Some(
                "Please help me debug the flaky_wal_compaction bug in storage_engine.rs right now",
            ),
            3,
        );
        assert!(q.contains("flaky_wal_compaction"), "got: {q}");
        assert!(q.contains("storage") || q.contains("engine"), "got: {q}");
        assert!(!q.contains("please"), "stopword leaked: {q}");
    }

    #[rstest]
    fn prioritizes_structured_error_codes() {
        let mut ctx = RecentContext::new("/repo", 10);
        ctx.record_tool_error(
            "Bash",
            Some("cargo test"),
            "error[E0308]: mismatched types in SessionCapture::open expected String",
            10,
        );
        let q = extract_error_query(&ctx);
        assert!(q.starts_with("E0308"), "got: {q}");
        assert_eq!(q.split_whitespace().count(), 2, "got: {q}");
    }

    #[rstest]
    fn builds_broadening_fallback_queries_with_anchor() {
        let fallbacks = build_fallback_queries("SQLITE_BUSY wal_checkpoint compaction", &[
            "sqlite checkpoint".to_owned(),
        ]);
        assert!(!fallbacks.is_empty());
        assert!(fallbacks.iter().any(|q| q == "SQLITE_BUSY"), "got: {fallbacks:?}");
        assert!(fallbacks.len() <= 3);
    }

    #[rstest]
    fn extracts_unique_edited_file_stems() {
        let files = vec![
            "/repo/src/interrupt_engine.rs".to_owned(),
            "/repo/src/daemon.rs".to_owned(),
            "/repo/src/interrupt_engine.rs".to_owned(),
        ];
        assert_eq!(extract_file_terms(&files), "interrupt_engine daemon");
    }

    #[rstest]
    fn domain_query_skips_code_symbols() {
        let q = extract_domain_query(
            Some("Refactor myCamelSymbol and UPPER_CONST for billing webhooks migration"),
            2,
        );
        assert!(!q.contains("myCamelSymbol"));
        assert!(!q.contains("UPPER_CONST"));
        assert!(q.contains("billing") || q.contains("webhooks") || q.contains("migration"));
    }

    #[cfg(feature = "octavo")]
    #[rstest]
    fn maps_harness_name_to_real_harness_kind() {
        use atuin_client::ai_session::HarnessKind;
        assert_eq!(harness_kind_from_name(HarnessName::ClaudeCode), HarnessKind::ClaudeCode);
        assert_eq!(harness_kind_from_name(HarnessName::Codex), HarnessKind::Codex);
        assert_eq!(harness_kind_from_name(HarnessName::Opencode), HarnessKind::Opencode);
        assert_eq!(harness_kind_from_name(HarnessName::Agy), HarnessKind::Antigravity);
    }

    #[cfg(feature = "octavo")]
    #[rstest]
    #[tokio::test]
    async fn fork_privacy_checks_all_directories_even_without_hub_login() {
        use atuin_client::ai_session::{HarnessKind, Message, NativeSessionId, SourceId};
        use atuin_common::harnesstools::session::ParentKind;
        use atuin_common::utils::uuid_v7;

        let ai_db = AiSessionDatabase::in_memory().await.unwrap();
        let now = Timestamp::now();

        let tmp = tempfile::tempdir().unwrap();
        let public = tmp.path().join("public");
        let private = tmp.path().join("private");
        std::fs::create_dir_all(&public).unwrap();
        std::fs::create_dir_all(&private).unwrap();
        std::fs::write(
            tmp.path().join("atuin.lua"),
            "-- atuin:version=1
atuin.config = { upload = { threads = true } }",
        )
        .unwrap();
        std::fs::write(
            public.join("atuin.lua"),
            r#"-- atuin:version=1
atuin.config = { org = "shared" }"#,
        )
        .unwrap();
        std::fs::write(
            private.join("atuin.lua"),
            r#"-- atuin:version=1
atuin.config = { org = "other" }"#,
        )
        .unwrap();

        let root_handle = HarnessSession {
            harness: HarnessKind::ClaudeCode,
            session: NativeSessionId::from("root-public-1".to_owned()),
        };
        let root_msg = Message::builder()
            .id(uuid_v7().into())
            .session(root_handle.clone())
            .source_id(SourceId::from("r-0".to_owned()))
            .timestamp(now)
            .role(Role::User)
            .content(vec![Content::Text("Initial public planning session".to_owned())])
            .cwd(Some(public.clone()))
            .build();
        ai_db.append(&root_msg).await.unwrap();

        let fork_handle = HarnessSession {
            harness: HarnessKind::ClaudeCode,
            session: NativeSessionId::from("fork-private-2".to_owned()),
        };
        let fork_msg = Message::builder()
            .id(uuid_v7().into())
            .session(fork_handle.clone())
            .source_id(SourceId::from("f-0".to_owned()))
            .parent(Some(root_handle.clone()))
            .parent_kind(Some(ParentKind::Fork))
            .timestamp(now.checked_add(jiff::Span::new().seconds(5)).unwrap())
            .role(Role::Assistant)
            .content(vec![Content::Text(
                "Resolved secret_fork_canary_token in private fork".to_owned(),
            )])
            .cwd(Some(private))
            .build();
        ai_db.append(&fork_msg).await.unwrap();

        let later = Message::builder()
            .id(uuid_v7().into())
            .session(fork_handle.clone())
            .source_id(SourceId::from("f-1".to_owned()))
            .timestamp(now.checked_add(jiff::Span::new().seconds(6)).unwrap())
            .role(Role::User)
            .content(vec![Content::Text("Back to public workspace".to_owned())])
            .cwd(Some(public))
            .build();
        ai_db.append(&later).await.unwrap();

        let hits =
            DaemonRetriever::search_local_threads(&ai_db, "secret_fork_canary_token", false, false)
                .await;
        let offline = OctavoContext {
            configs: atuin_octavo::shares::Configs::new(Some(tmp.path().to_owned())),
            login: None,
            active_uploads: true,
            active_org: Some("shared".to_owned()),
        };
        assert!(!offline.allows_personal());
        assert_eq!(hits.len(), 1);
        assert!(
            !DaemonRetriever::local_candidate_allowed_by_privacy(&offline, &ai_db, &hits[0]).await
        );
        assert_eq!(hits[0].local_handle.as_ref(), Some(&fork_handle));
        assert_eq!(hits[0].root_local.as_ref(), Some(&root_handle));
        assert!(DaemonRetriever::session_allowed_by_privacy(&offline, &root_handle, &ai_db).await);
    }
}
