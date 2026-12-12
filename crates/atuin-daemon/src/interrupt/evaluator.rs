//! Fast-judge prompt construction, strict JSON decision parsing, and grounded
//! interrupt/toast formatting.
//!
//! Preserves the proven judge prompt contract and concise 2–3 line `[ATUIN INTERRUPT]`
//! pointer format from the Atuin Interrupt specification.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::context::RecentContext;

/// What triggered an interrupt evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerKind {
    TurnComplete,
    ToolError,
    Timer,
}

impl TriggerKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TurnComplete => "turn_complete",
            Self::ToolError => "tool_error",
            Self::Timer => "timer",
        }
    }
}

/// Judge verdict action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EvaluatorAction {
    Silent,
    Toast,
    Interrupt,
}

/// Which Atuin MCP inspection tool the formatted interrupt pointer should reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InspectTool {
    #[serde(rename = "atuin_threads_read")]
    AtuinThreadsRead,
    #[serde(rename = "get_thread")]
    GetThread,
}

impl InspectTool {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AtuinThreadsRead => "atuin_threads_read",
            Self::GetThread => "get_thread",
        }
    }
}

/// Parsed, validated verdict returned by the fast judge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvaluatorDecision {
    pub action: EvaluatorAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub org_slug: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inspect_tool: Option<InspectTool>,
}

impl EvaluatorDecision {
    #[must_use]
    pub const fn silent() -> Self {
        Self {
            action: EvaluatorAction::Silent,
            thread_id: None,
            author: None,
            org_slug: None,
            harness: None,
            timestamp: None,
            summary: None,
            inspect_tool: None,
        }
    }
}

/// Marker prefixed to every daemon judge prompt so Atuin's own session capture ignores
/// background evaluator transcripts from harnesses without a persistence opt-out (`agy`,
/// `opencode`) before they can enter local storage or upload to Atuin Hub.
pub const JUDGE_THREAD_MARKER: &str = "[atuin-judge-thread]";

/// Pre-fetched candidate thread passed to the fast judge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateThread {
    pub thread_id: String,
    /// Harness-native session ID when `thread_id` is a Hub UUIDv7 (or identical for local hits).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
    /// Matched child/fork session ID when local search grouped under a root session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_session_id: Option<String>,
    /// Parent session ID when known (prevents forks/copies from citing their active parent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    pub harness: String,
    pub timestamp: String,
    pub title: Option<String>,
    pub author: Option<String>,
    pub org_slug: Option<String>,
    pub cwd: Option<String>,
    pub snippet: String,
    pub tail_excerpt: Option<String>,
    pub inspect_tool: Option<InspectTool>,
}

impl CandidateThread {
    /// Every identifier known for this candidate (canonical, native, matched child, parent).
    #[must_use]
    pub fn all_ids(&self) -> Vec<String> {
        let mut ids = Vec::with_capacity(4);
        if !self.thread_id.is_empty() {
            ids.push(self.thread_id.clone());
        }
        for opt in [&self.native_session_id, &self.matched_session_id, &self.parent_session_id] {
            if let Some(id) = opt
                && !id.is_empty()
                && !ids.iter().any(|existing| existing.eq_ignore_ascii_case(id))
            {
                ids.push(id.clone());
            }
        }
        ids
    }

    /// Whether `raw_id` matches this candidate's canonical, native, or matched child ID.
    #[must_use]
    pub fn matches_id(&self, raw_id: &str) -> bool {
        let needle = raw_id.trim();
        if needle.is_empty() {
            return false;
        }
        self.thread_id.eq_ignore_ascii_case(needle)
            || self.native_session_id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(needle))
            || self.matched_session_id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(needle))
    }
}

/// Pre-fetched shell history candidate passed to the fast judge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateHistory {
    pub history_id: Option<String>,
    pub command: String,
    pub timestamp: Option<String>,
    pub cwd: Option<String>,
    pub exit_code: Option<i64>,
    pub output_snippet: Option<String>,
}

/// Candidate bundle assembled by the 0-token in-process retrieval gate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateBundle {
    pub queries: Vec<String>,
    pub threads: Vec<CandidateThread>,
    pub history: Vec<CandidateHistory>,
}

impl CandidateBundle {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.threads.is_empty() && self.history.is_empty()
    }
}

/// Snapshot of the active session used to render a judge prompt.
pub struct SnapshotInput<'a> {
    pub trigger: TriggerKind,
    pub session_id: Option<&'a str>,
    pub seen_thread_ids: &'a HashSet<String>,
    pub context: &'a RecentContext,
}

const MAX_SUMMARY_CHARS: usize = 220;
const MAX_TOAST_CHARS: usize = 180;

/// Static system prompt shared across all judge invocations (enables prompt-prefix caching).
pub const JUDGE_SYSTEM_PROMPT: &str = r#"You are a quiet background context judge for an active coding-agent session.
You are given the session's recent context AND pre-fetched candidate matches from the user's Atuin Threads (local and/or Atuin Hub org) and shell history.
You have NO tools to call. Decide strictly from the provided evidence whether to stay silent, show a brief FYI toast, or interrupt the session.

RULES:
1. Silence-by-default: Return {"action":"silent"} 90%+ of the time unless there is concrete, verifiable evidence in the candidates below.
2. Return "interrupt" (high signal ONLY) when a candidate thread directly:
   - Shows a teammate or prior session ALREADY designed/implemented the same feature or edited the same area (collision / duplicate-work prevention).
   - Contains a verified fix or root cause for the exact current error or avoids a confirmed dead end.
   - Establishes critical prior context that changes how the current task must be done.
3. Return "toast" (medium signal — FYI only, does not burn a main turn) when a related thread or command is helpful background context but does not warrant interrupting the agent.
4. Exclude current session & seen threads: NEVER cite excludeSessionId or anything in alreadySeenThreadIds.
5. Pointers over prose: Copy the EXACT threadId, author (if present), orgSlug (if present), harness, timestamp, inspectTool, and a tight 1-line verbatim takeaway grounded strictly in the candidate text. NEVER invent thread IDs or facts not present below.
6. Output ONLY a single strict JSON object — no markdown prose, no explanation:
   - Silent:    {"action":"silent"}
   - Toast:     {"action":"toast","threadId":"<exact-id>","author":"<optional>","orgSlug":"<optional>","harness":"<harness>","timestamp":"<timestamp>","summary":"<1-line verbatim takeaway>","inspectTool":"atuin_threads_read|get_thread"}
   - Interrupt: {"action":"interrupt","threadId":"<exact-id>","author":"<optional>","orgSlug":"<optional>","harness":"<harness>","timestamp":"<timestamp>","summary":"<1-line verbatim takeaway>","inspectTool":"atuin_threads_read|get_thread"}"#;

/// Render the full single-shot judge prompt combining [`JUDGE_SYSTEM_PROMPT`], the active session
/// snapshot, and the pre-fetched Atuin candidate threads and history.
#[must_use]
pub fn build_judge_prompt(input: &SnapshotInput<'_>, bundle: &CandidateBundle) -> String {
    let mut lines: Vec<String> = vec![
        JUDGE_THREAD_MARKER.to_owned(),
        JUDGE_SYSTEM_PROMPT.to_owned(),
        String::new(),
        "=== ACTIVE SESSION SNAPSHOT ===".to_owned(),
        format!("trigger: {}", input.trigger.as_str()),
        format!("excludeSessionId: {}", input.session_id.unwrap_or("unknown")),
        format!(
            "cwd: {}",
            if input.context.cwd.is_empty() {
                "unknown"
            } else {
                &input.context.cwd
            }
        ),
    ];

    if !input.seen_thread_ids.is_empty() {
        let mut seen: Vec<&str> = input.seen_thread_ids.iter().map(String::as_str).collect();
        seen.sort_unstable();
        let start = seen.len().saturating_sub(25);
        lines.push(format!("alreadySeenThreadIds: {}", seen[start..].join(", ")));
    }
    if let Some(prompt) = &input.context.last_prompt {
        lines.push(String::new());
        lines.push("lastUserPrompt:".to_owned());
        lines.push(prompt.clone());
    }
    if !input.context.edited_files.is_empty() {
        lines.push(String::new());
        lines.push("recentlyEditedFiles:".to_owned());
        for file in &input.context.edited_files {
            lines.push(format!("- {file}"));
        }
    }
    if let Some(err) = &input.context.last_error {
        let target = err.target.as_deref().map_or_else(String::new, |t| format!(" ({t})"));
        lines.push(String::new());
        lines.push(format!("lastFailingTool: {}{target}", err.tool));
        lines.push(err.message.clone());
    }
    if let Some(answer) = &input.context.last_answer {
        lines.push(String::new());
        lines.push("lastAssistantSummary:".to_owned());
        lines.push(answer.clone());
    }

    lines.push(String::new());
    lines.push("=== ATUIN CANDIDATE THREADS ===".to_owned());
    if bundle.threads.is_empty() {
        lines.push("(none)".to_owned());
    } else {
        for thread in &bundle.threads {
            let mut meta = vec![format!("threadId={}", thread.thread_id)];
            if let Some(author) = &thread.author {
                meta.push(format!("author={author}"));
            }
            if let Some(org_slug) = &thread.org_slug {
                meta.push(format!("orgSlug={org_slug}"));
            }
            meta.push(format!("harness={}", thread.harness));
            meta.push(format!("timestamp={}", thread.timestamp));
            if let Some(tool) = thread.inspect_tool {
                meta.push(format!("inspectTool={}", tool.as_str()));
            }
            if let Some(cwd) = &thread.cwd {
                meta.push(format!("cwd={cwd}"));
            }
            lines.push(format!("\n--- {} ---", meta.join(" | ")));
            if let Some(title) = &thread.title {
                lines.push(format!("title: {title}"));
            }
            if !thread.snippet.is_empty() {
                lines.push(format!("snippet: {}", thread.snippet));
            }
            if let Some(tail) = &thread.tail_excerpt
                && !tail.is_empty()
            {
                lines.push(format!("recent_messages:\n{tail}"));
            }
        }
    }

    if !bundle.history.is_empty() {
        lines.push(String::new());
        lines.push("=== ATUIN SHELL HISTORY CANDIDATES ===".to_owned());
        for entry in &bundle.history {
            let mut meta = Vec::new();
            if let Some(ts) = &entry.timestamp {
                meta.push(format!("at={ts}"));
            }
            if let Some(exit) = entry.exit_code {
                meta.push(format!("exit={exit}"));
            }
            if let Some(cwd) = &entry.cwd {
                meta.push(format!("cwd={cwd}"));
            }
            let suffix = if meta.is_empty() {
                String::new()
            } else {
                format!(" ({})", meta.join(" | "))
            };
            lines.push(format!("- {}{suffix}", entry.command));
            if let Some(out) = &entry.output_snippet
                && !out.is_empty()
            {
                lines.push(format!("  output: {out}"));
            }
        }
    }

    lines.push(String::new());
    lines.push("Respond with ONLY the strict JSON verdict object.".to_owned());
    lines.join("\n")
}

fn normalize_one_line(text: &str, max_chars: usize) -> String {
    let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    if max_chars == 0 {
        return String::from("…");
    }
    let keep = max_chars.saturating_sub(1);
    let prefix: String = collapsed.chars().take(keep).collect();
    format!("{}…", prefix.trim_end())
}

fn extract_fenced_block(raw: &str) -> Option<&str> {
    let start = raw.find("```")?;
    let rest = &raw[start + 3..];
    let body_start = rest.find('\n')? + 1;
    let body = &rest[body_start..];
    let end = body.find("```")?;
    let trimmed = body[..end].trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn extract_json_object(raw: &str) -> Option<serde_json::Map<String, Value>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut candidates = Vec::with_capacity(2);
    if let Some(fenced) = extract_fenced_block(trimmed) {
        candidates.push(fenced);
    }
    candidates.push(trimmed);

    for candidate in candidates {
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(candidate) {
            return Some(map);
        }
        if let (Some(first), Some(last)) = (candidate.find('{'), candidate.rfind('}'))
            && last > first
            && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&candidate[first..=last])
        {
            return Some(map);
        }
    }
    None
}

fn read_optional_string(map: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    let value = map.get(key)?.as_str()?.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// Strictly parse raw judge output into a validated [`EvaluatorDecision`].
///
/// Any malformed output, unknown action, missing summary, or `interrupt` without a concrete
/// `threadId` safely degrades to `EvaluatorDecision::silent()`.
#[must_use]
pub fn parse_evaluator_decision(raw: &str) -> EvaluatorDecision {
    let Some(obj) = extract_json_object(raw) else {
        return EvaluatorDecision::silent();
    };

    let action = match obj.get("action").and_then(Value::as_str) {
        Some("silent") => return EvaluatorDecision::silent(),
        Some("toast") => EvaluatorAction::Toast,
        Some("interrupt") => EvaluatorAction::Interrupt,
        _ => return EvaluatorDecision::silent(),
    };

    let thread_id = read_optional_string(&obj, "threadId");
    let Some(raw_summary) = read_optional_string(&obj, "summary") else {
        return EvaluatorDecision::silent();
    };

    // High-signal interrupts must always be grounded in a concrete thread ID.
    if action == EvaluatorAction::Interrupt && thread_id.is_none() {
        return EvaluatorDecision::silent();
    }

    let author = read_optional_string(&obj, "author").map(|s| normalize_one_line(&s, 40));
    let org_slug = read_optional_string(&obj, "orgSlug").map(|s| normalize_one_line(&s, 64));
    let harness = read_optional_string(&obj, "harness").map(|s| normalize_one_line(&s, 40));
    let timestamp = read_optional_string(&obj, "timestamp").map(|s| normalize_one_line(&s, 40));
    let inspect_tool = match read_optional_string(&obj, "inspectTool").as_deref() {
        Some("get_thread") => Some(InspectTool::GetThread),
        Some("atuin_threads_read") => Some(InspectTool::AtuinThreadsRead),
        _ => None,
    };

    EvaluatorDecision {
        action,
        thread_id,
        author,
        org_slug,
        harness,
        timestamp,
        summary: Some(normalize_one_line(&raw_summary, MAX_SUMMARY_CHARS)),
        inspect_tool,
    }
}

/// Ground a parsed [`EvaluatorDecision`] against the actual [`CandidateBundle`] sent to the judge.
///
/// Rejects hallucinated or injected `threadId` values (downgrading to `Silent`) and overwrites
/// display metadata (`thread_id`, `author`, `org_slug`, `harness`, `timestamp`, `inspect_tool`)
/// from the trusted candidate record rather than trusting raw judge JSON. Returns the grounded
/// decision plus every known identifier of the matched candidate for self-exclusion and dedupe.
#[must_use]
pub fn ground_decision_against_bundle(
    mut decision: EvaluatorDecision,
    bundle: &CandidateBundle,
) -> (EvaluatorDecision, Vec<String>) {
    if decision.action == EvaluatorAction::Silent {
        return (decision, Vec::new());
    }

    match decision.thread_id.as_deref() {
        Some(raw_id) => {
            let Some(cand) = bundle.threads.iter().find(|t| t.matches_id(raw_id)) else {
                return (EvaluatorDecision::silent(), Vec::new());
            };
            decision.thread_id = Some(normalize_one_line(&cand.thread_id, 128));
            decision.author = cand.author.as_deref().map(|s| normalize_one_line(s, 40));
            decision.org_slug = cand.org_slug.as_deref().map(|s| normalize_one_line(s, 64));
            decision.harness = Some(normalize_one_line(&cand.harness, 40));
            decision.timestamp = Some(normalize_one_line(&cand.timestamp, 40));
            decision.inspect_tool = cand.inspect_tool;
            let ids = cand.all_ids();
            (decision, ids)
        }
        None => {
            // High-signal interrupts always require a grounded thread candidate; history-only
            // toasts are allowed only when history candidates were actually provided.
            if decision.action == EvaluatorAction::Interrupt || bundle.history.is_empty() {
                return (EvaluatorDecision::silent(), Vec::new());
            }
            decision.author = None;
            decision.org_slug = None;
            decision.harness = None;
            decision.timestamp = None;
            decision.inspect_tool = None;
            (decision, Vec::new())
        }
    }
}

/// Format a concise 3-line grounded `[ATUIN INTERRUPT]` pointer.
#[must_use]
pub fn format_interrupt_prompt(decision: &EvaluatorDecision) -> String {
    let id = normalize_one_line(decision.thread_id.as_deref().unwrap_or("unknown"), 128);
    let harness = normalize_one_line(decision.harness.as_deref().unwrap_or("agent"), 40);
    let actor = match decision.author.as_deref() {
        Some(author) => format!("{} via {harness}", normalize_one_line(author, 40)),
        None => harness,
    };
    let who = match decision.org_slug.as_deref() {
        Some(org) => format!("{actor}, org:{}", normalize_one_line(org, 64)),
        None => actor,
    };
    let timestamp = normalize_one_line(decision.timestamp.as_deref().unwrap_or("recent"), 40);
    let summary = normalize_one_line(decision.summary.as_deref().unwrap_or(""), MAX_SUMMARY_CHARS);
    let inspect_hint = match decision.inspect_tool {
        Some(InspectTool::GetThread) => {
            format!("inspect with `get_thread(thread_id=\"{id}\")` if needed; ")
        }
        Some(InspectTool::AtuinThreadsRead) => {
            format!("inspect with `atuin_threads_read(session_id=\"{id}\")` if needed; ")
        }
        None => String::new(),
    };

    format!(
        "[ATUIN INTERRUPT] Relevant prior context found — review and account for this before \
         continuing or finalizing:\n- Thread {id} ({who}, {timestamp}): {summary}\nSurface this \
         to the user and adjust your plan/code if it applies ({inspect_hint}ignore only if \
         unrelated)."
    )
}

/// Format a concise one-line FYI toast summary.
#[must_use]
pub fn format_toast_summary(decision: &EvaluatorDecision) -> String {
    let summary = decision.summary.as_deref().unwrap_or("");
    let combined = match decision.thread_id.as_deref() {
        Some(id) => format!("Thread {id}: {summary}"),
        None => summary.to_owned(),
    };
    normalize_one_line(&combined, MAX_TOAST_CHARS)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    fn parses_strict_and_fenced_verdicts() {
        let raw = r#"```json
{"action":"interrupt","threadId":"0199abcd","author":"ellie","orgSlug":"atuin","harness":"claude-code","timestamp":"2026-10-01T12:00Z","summary":"Fixed E0308\nby adding Box::pin","inspectTool":"get_thread"}
```"#;
        let parsed = parse_evaluator_decision(raw);
        assert_eq!(parsed.action, EvaluatorAction::Interrupt);
        assert_eq!(parsed.thread_id.as_deref(), Some("0199abcd"));
        assert_eq!(parsed.author.as_deref(), Some("ellie"));
        assert_eq!(parsed.org_slug.as_deref(), Some("atuin"));
        assert_eq!(parsed.summary.as_deref(), Some("Fixed E0308 by adding Box::pin"));
        assert_eq!(parsed.inspect_tool, Some(InspectTool::GetThread));

        let formatted = format_interrupt_prompt(&parsed);
        assert!(formatted.starts_with("[ATUIN INTERRUPT]"));
        assert!(
            formatted
                .contains("Thread 0199abcd (ellie via claude-code, org:atuin, 2026-10-01T12:00Z)")
        );
        assert!(formatted.contains("get_thread(thread_id=\"0199abcd\")"));
    }

    #[rstest]
    #[case::garbage("not json at all")]
    #[case::unknown_action(r#"{"action":"shout","threadId":"abc","summary":"hi"}"#)]
    #[case::missing_summary(r#"{"action":"interrupt","threadId":"abc"}"#)]
    #[case::interrupt_without_thread_id(r#"{"action":"interrupt","summary":"no id"}"#)]
    fn invalid_verdicts_degrade_to_silent(#[case] raw: &str) {
        assert_eq!(parse_evaluator_decision(raw).action, EvaluatorAction::Silent);
    }

    #[rstest]
    fn formats_local_interrupt_with_atuin_threads_read() {
        let decision = EvaluatorDecision {
            action: EvaluatorAction::Interrupt,
            thread_id: Some("sess-42".to_owned()),
            author: None,
            org_slug: None,
            harness: Some("codex".to_owned()),
            timestamp: Some("2026-10-02".to_owned()),
            summary: Some("Already patched hooks.json trust".to_owned()),
            inspect_tool: Some(InspectTool::AtuinThreadsRead),
        };
        let prompt = format_interrupt_prompt(&decision);
        assert!(
            prompt.contains("Thread sess-42 (codex, 2026-10-02): Already patched hooks.json trust")
        );
        assert!(prompt.contains("atuin_threads_read(session_id=\"sess-42\")"));
    }
}
