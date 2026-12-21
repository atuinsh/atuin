//! Kimi Code sessions: `<home>/sessions/<workspace>/<session>/agents/<agent>/wire.jsonl`, an
//! append-only event log per agent, with the session's `state.json` beside `agents/`.
//!
//! Three Kimi Code behaviours shape this reader:
//!
//! - **The log is never rewritten.** Compaction and undo append to it. An undo appends an
//!   `agent.switched` line naming the line the new branch goes on from (`base.line`), as Kimi
//!   Code's own `parseTree` reads it. So a row's parent is the row before it on its branch, and
//!   after a switch, the newest row at or before the base line. A fork is a new session whose
//!   log starts with a copy of its parent's active branch, and whose `state.json` names the
//!   parent (`forkedFrom`).
//! - **A conversation is spread over several kinds of line.** A prompt or injected context is a
//!   `context.append_message`. A reply is the `context.append_loop_event`s of its steps: a
//!   `content.part` for each text or thinking block, a `tool.call` and its `tool.result`, and a
//!   `step.end` with the step's usage and why it stopped. Each event and message carries an id
//!   (`uuid`, `id`) that a fork keeps, so those are the rows' ids. Builds from before
//!   2026-11 also wrote each message again whole (`agent.message.appended`), which is skipped.
//! - **Subagents are agents of the session.** `agents/main` is the session the user resumes;
//!   `agents/<agent>` is a subagent the main agent spawned, captured as a session of its own
//!   (`<session>/<agent>`) whose parent is the session.

use std::io;
use std::path::{Path, PathBuf};

use futures::{Stream, StreamExt as _};
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::watch;
use typed_builder::TypedBuilder;

use super::Kimi;
use crate::fs::tree_watcher::{FileStat, TreeWatcher};
use crate::harnesstools::resume;
use crate::harnesstools::session::model::{
    Content, MessageId, ParentKind, Role, StopReason, TitleChange, TitleSource, ToolCallId,
    ToolResult, ToolUse, Usage,
};
use crate::harnesstools::session::{
    Checkpoint, Listener, Message, MessageError, Observable, RuntimeError, Session, SessionId,
    Sessions, WatchError, checkpoint_offset, modified_after,
};
use crate::io::{FollowLines, PathLineReader, PooledReadLines};
use crate::path::{AbsPathBuf, PathBufExt as _};
use crate::sync::BlockingPool;

/// The event log of each agent of a session.
pub(crate) const TRANSCRIPT_FILE: &str = "wire.jsonl";

/// The session's metadata, beside `agents/`: its working directory, title, and the session a
/// fork was forked from.
pub(crate) const STATE_FILE: &str = "state.json";

/// The source id prefix of the row that records an undo. The rest of the id names the tip that
/// the undo withdrew.
pub const UNDO_PREFIX: &str = "atuin-undo-";

/// The directory each agent of a session keeps its log in.
const AGENTS_DIR: &str = "agents";

/// The agent the user talks to: its log is the session's own.
pub(crate) const MAIN_AGENT: &str = "main";

/// The prefixes of a session's directory: `session_` for one Kimi Code started, `ses_` for one
/// `kimi import-sessions` brought in from Claude Code or Codex.
const SESSION_PREFIXES: &[&str] = &["session_", "ses_"];

/// Whether `name` is the directory name of a session.
fn is_session_dir(name: &str) -> bool {
    resume::is_plain_name(name) && SESSION_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

#[derive(Debug, Clone, TypedBuilder)]
pub struct KimiSessions {
    #[builder(default, setter(strip_option, into))]
    root: Option<PathBuf>,
    /// Runs every file read of the sessions this finds.
    pool: BlockingPool,
}

impl KimiSessions {
    fn resolve_root(&self) -> PathBuf {
        self.root.clone().unwrap_or_else(super::session_root)
    }
}

/// The session id of the agent whose log is `<session dir>/agents/<agent>/wire.jsonl`: the
/// session's own for the main agent, `<session>/<agent>` for a subagent.
fn session_id(session: &str, agent: &str) -> SessionId {
    if agent == MAIN_AGENT {
        SessionId::from(session.to_owned())
    } else {
        SessionId::from(format!("{session}/{agent}"))
    }
}

/// The session and agent `id` names: a subagent's `<session>/<agent>`, else the main agent of
/// session `id`. `None` for an id that names no file.
pub(crate) fn split_id(id: &str) -> Option<(&str, &str)> {
    let (session, agent) = id.split_once('/').unwrap_or((id, MAIN_AGENT));
    (is_session_dir(session) && resume::is_plain_name(agent)).then_some((session, agent))
}

/// Locate the log of session `id` (see [`session_id`]) under `root`.
pub(crate) fn locate(root: &Path, id: &str) -> Option<PathBuf> {
    let (session, agent) = split_id(id)?;
    let mut dir = super::native::find_dir(root, session).ok()??;
    for name in [AGENTS_DIR, agent] {
        dir.push(name);
        if !dir.symlink_metadata().ok()?.is_dir() {
            return None;
        }
    }
    let path = dir.joined(TRANSCRIPT_FILE);
    super::native::regular(&path).ok()?;
    Some(path)
}

/// The session and agent of the log at `path` under `root`
/// (`<workspace>/<session>/agents/<agent>/wire.jsonl`), `None` for any other file.
fn watched_log(root: &Path, path: &Path) -> Option<(String, String)> {
    let relative = path.strip_prefix(root).ok()?;
    let parts: Vec<&str> =
        relative.components().map(|c| c.as_os_str().to_str()).collect::<Option<_>>()?;
    let [workspace, session, agents, agent, file] = parts.as_slice() else {
        return None;
    };
    let ok = !workspace.is_empty()
        && is_session_dir(session)
        && *agents == AGENTS_DIR
        && resume::is_plain_name(agent)
        && *file == TRANSCRIPT_FILE;
    ok.then(|| ((*session).to_owned(), (*agent).to_owned()))
}

/// Scan `<root>/<workspace>/<session>/agents/<agent>/wire.jsonl` without descending into the
/// other directories of a session (its agents' `tasks/`, its `logs/`).
fn scan(root: &Path, pool: &BlockingPool) -> Vec<Result<KimiSession, RuntimeError>> {
    let mut out = Vec::new();
    let dirs = |dir: &Path, out: &mut Vec<Result<KimiSession, RuntimeError>>| {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) => {
                out.push(Err(RuntimeError::Io(err)));
                return Vec::new();
            }
        };
        let mut found = Vec::new();
        for entry in entries {
            match entry.and_then(|e| Ok((e.file_type()?, e))) {
                Ok((ft, entry)) if ft.is_dir() => found.push(entry),
                Ok(_) => {}
                Err(err) => out.push(Err(RuntimeError::Io(err))),
            }
        }
        found
    };
    for workspace in dirs(root, &mut out) {
        for session in dirs(&workspace.path(), &mut out) {
            let Some(name) = session.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !is_session_dir(&name) {
                continue;
            }
            let agents = session.path().joined(AGENTS_DIR);
            if !agents.is_dir() {
                continue;
            }
            for agent in dirs(&agents, &mut out) {
                let Some(agent_name) = agent.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if !resume::is_plain_name(&agent_name) {
                    continue;
                }
                let path = agent.path().joined(TRANSCRIPT_FILE);
                if path.is_file() {
                    let id = session_id(&name, &agent_name);
                    out.push(Ok(KimiSession::open(id, path, pool.clone())));
                }
            }
        }
    }
    out
}

impl Sessions for KimiSessions {
    type Listener = KimiListener;

    fn last_active(&self) -> Option<std::time::SystemTime> {
        let root = self.resolve_root();
        crate::fs::newest_modified_where(root.clone(), |entry| {
            entry.file_name() == TRANSCRIPT_FILE && watched_log(&root, &entry.path()).is_some()
        })
    }

    fn listener(&self) -> Result<KimiListener, RuntimeError> {
        let root = self.resolve_root();
        if !root.is_dir() {
            return Err(RuntimeError::NotFound(root));
        }
        Ok(KimiListener {
            root,
            pool: self.pool.clone(),
        })
    }

    fn existing(
        &self,
    ) -> Result<impl Stream<Item = Result<KimiSession, RuntimeError>> + Send + 'static, RuntimeError>
    {
        let root = self.resolve_root();
        if !root.is_dir() {
            return Err(RuntimeError::NotFound(root));
        }
        let pool = self.pool.clone();
        Ok(async_stream::stream! {
            let sessions_pool = pool.clone();
            match pool.run(move || scan(&root, &sessions_pool)).await {
                Ok(items) => {
                    for item in items {
                        yield item;
                    }
                }
                Err(cancelled) => yield Err(RuntimeError::Io(io::Error::other(cancelled))),
            }
        })
    }
}

impl Observable for Kimi {
    type Sessions = KimiSessions;

    fn sessions(&self, pool: BlockingPool) -> KimiSessions {
        KimiSessions::builder().pool(pool).build()
    }
}

#[derive(Debug, Clone)]
pub struct KimiListener {
    root: PathBuf,
    pool: BlockingPool,
}

impl Listener for KimiListener {
    type Session = KimiSession;

    fn watch(self) -> impl Stream<Item = Result<KimiSession, WatchError>> + Send + 'static {
        let (root, pool) = (self.root, self.pool);
        async_stream::stream! {
            let sessions_root =
                AbsPathBuf::canonicalize(&root).map_or_else(|_| root.clone(), PathBuf::from);
            let filter_root = sessions_root.clone();
            let files = TreeWatcher::builder()
                .filter(move |path| watched_log(&filter_root, path).is_some())
                .watch(&root);
            let files = match files {
                Ok(files) => files,
                Err(err) => {
                    yield Err(WatchError::from(err));
                    return;
                }
            };
            for await file in files {
                let (path, stat) = file.into_parts();
                let Some((session, agent)) = watched_log(&sessions_root, &path) else { continue };
                yield Ok(KimiSession {
                    id: session_id(&session, &agent),
                    path: path.to_path_buf(),
                    changes: Some(stat),
                    pool: pool.clone(),
                });
            }
        }
    }
}

/// What `state.json` says of a session, as the reader takes it.
#[derive(Debug, Clone, Default)]
pub(crate) struct KimiState {
    pub cwd: Option<PathBuf>,
    pub title: Option<TitleChange>,
    pub forked_from: Option<String>,
    pub created_at: Option<Timestamp>,
}

impl KimiState {
    /// The state of the session whose agent's log is at `transcript`
    /// (`<session>/agents/<agent>/wire.jsonl`); empty when it can't be read. A subagent's title
    /// is the agent it runs as (its profile: `explore`, `coder`), as Claude Code names its
    /// subagents.
    pub(crate) fn read_for(transcript: &Path) -> Self {
        let agent_dir = transcript.parent();
        let agent = agent_dir.and_then(Path::file_name).and_then(|name| name.to_str());
        let Some(session_dir) = agent_dir.and_then(Path::parent).and_then(Path::parent) else {
            return Self::default();
        };
        let Ok(bytes) = std::fs::read(session_dir.join(STATE_FILE)) else {
            return Self::default();
        };
        let Ok(state) = serde_json::from_slice::<Value>(&bytes) else {
            return Self::default();
        };
        let title = match agent.filter(|agent| *agent != MAIN_AGENT) {
            Some(agent) => state["agents"][agent]["labels"]["profileName"]
                .as_str()
                .map(|profile| TitleChange::new(TitleSource::Agent, profile)),
            None => state["title"].as_str().map(|text| {
                // `custom` is a title the user gave it; `replaceable` one Kimi Code made up.
                let source = if state["titleKind"] == "custom" || state["isCustomTitle"] == true {
                    TitleSource::Named
                } else {
                    TitleSource::Generated
                };
                TitleChange::new(source, text)
            }),
        };
        Self {
            cwd: state["cwd"].as_str().map(PathBuf::from),
            title: title.filter(|t| t.text.is_some()),
            forked_from: state["forkedFrom"].as_str().map(str::to_owned),
            created_at: state["createdAt"]
                .as_i64()
                .and_then(|ms| Timestamp::from_millisecond(ms).ok()),
        }
    }
}

/// The id of the row standing for the session itself (where it works, the session it was forked
/// from), which the session's first message hangs from.
fn meta_id(session: &SessionId) -> String {
    format!("atuin-meta-{session}")
}

/// The id of a row that gives the session `change`, keyed on the title so a title row read again
/// is the same row, and a new title a new one.
fn title_id(session: &SessionId, change: &TitleChange) -> String {
    let payload = serde_json::json!([session.as_ref(), change.source, change.text]);
    let digest = xxhash_rust::xxh3::xxh3_64(payload.to_string().as_bytes());
    format!("atuin-title-{digest:016x}")
}

/// One line of a log, as far as the reader looks into it.
#[derive(Debug, Clone, Deserialize)]
struct Line {
    #[serde(rename = "type")]
    kind: String,
    /// A malformed timestamp must not hide a withdrawal.
    #[serde(default)]
    time: Value,
    #[serde(default)]
    message: Option<Value>,
    #[serde(default)]
    event: Option<Value>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    branch: Option<Value>,
    #[serde(default, rename = "legacyUndoLine")]
    legacy_undo_line: Value,
    #[serde(default)]
    count: Value,
    #[serde(default)]
    base: Option<Value>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    error: Option<Value>,
    #[serde(default)]
    summary: Option<String>,
}

/// A line of a Kimi Code log that holds a row, read into what capture takes from it.
#[derive(Debug, Clone, Default)]
pub struct KimiMessage {
    id: Option<String>,
    parent: Option<String>,
    role: Option<Role>,
    /// Kimi counts a slash command for undo even though its expanded text is system context.
    user_slash: bool,
    timestamp: Option<Timestamp>,
    content: Vec<Content>,
    model: Option<String>,
    provider: Option<String>,
    usage: Option<Usage>,
    stop: Option<StopReason>,
    turn: Option<String>,
    cwd: Option<PathBuf>,
    title: Option<TitleChange>,
    parent_session: Option<(SessionId, ParentKind)>,
}

impl Message for KimiMessage {
    fn id(&self) -> Option<MessageId> {
        self.id.clone().map(MessageId::from)
    }

    fn role(&self) -> Role {
        self.role.clone().unwrap_or(Role::Other("unknown".to_owned()))
    }

    fn timestamp(&self) -> Option<Timestamp> {
        self.timestamp
    }

    fn content(&self) -> Vec<Content> {
        self.content.clone()
    }

    fn model(&self) -> Option<String> {
        self.model.clone()
    }

    fn provider(&self) -> Option<String> {
        self.provider.clone()
    }

    fn usage(&self) -> Option<Usage> {
        self.usage
    }

    fn stop_reason(&self) -> Option<StopReason> {
        self.stop.clone()
    }

    fn cwd(&self) -> Option<PathBuf> {
        self.cwd.clone()
    }

    fn parent_id(&self) -> Option<MessageId> {
        self.parent.clone().map(MessageId::from)
    }

    fn parent_session(&self) -> Option<SessionId> {
        self.parent_session.as_ref().map(|(id, _)| id.clone())
    }

    fn parent_kind(&self) -> Option<ParentKind> {
        self.parent_session.as_ref().map(|(_, kind)| *kind)
    }

    fn turn_id(&self) -> Option<String> {
        self.turn.clone()
    }

    fn title(&self) -> Option<TitleChange> {
        self.title.clone()
    }
}

/// Why a step stopped, as `step.end`'s `finishReason` says.
fn stop_reason(reason: &str) -> StopReason {
    match reason {
        "end_turn" => StopReason::EndTurn,
        "tool_use" => StopReason::ToolUse,
        "max_tokens" => StopReason::MaxTokens,
        "interrupted" => StopReason::Aborted,
        "error" => StopReason::Error,
        other => StopReason::Other(other.to_owned()),
    }
}

/// A step's usage, as Kimi Code counts it: `inputOther` is the input neither read from the cache
/// nor written to it, as [`Usage::input`] is.
fn usage_of(usage: &Value) -> Option<Usage> {
    let count = |key: &str| usage[key].as_u64();
    usage.is_object().then(|| Usage {
        input: count("inputOther"),
        output: count("output"),
        cache_read: count("inputCacheRead"),
        cache_write: count("inputCacheCreation"),
        reasoning: None,
    })
}

/// A block of a prompt or tool result: its text, or what kind of media it was (never its bytes,
/// which are inline as base64 or a reference into Kimi Code's own store).
fn block(block: &Value) -> Content {
    match block["type"].as_str() {
        Some("text") => Content::Text(block["text"].as_str().unwrap_or_default().to_owned()),
        Some(kind @ ("image_url" | "video_url" | "audio_url")) => {
            Content::Other(serde_json::json!({"type": kind}))
        }
        _ => Content::Other(block.clone()),
    }
}

/// A tool result's output: a string as it is, a list of blocks as text and media markers.
fn tool_output(output: &Value) -> Value {
    match output {
        Value::Array(blocks) => Value::Array(
            blocks
                .iter()
                .map(|b| match block(b) {
                    Content::Text(text) => Value::String(text),
                    Content::Other(other) => other,
                    _ => Value::Null,
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// The kinds of line [`Reader::read`] takes anything from.
const READ_KINDS: &[&str] = &[
    "agent.switched",
    "context.undo",
    "context.clear",
    "llm.request",
    "usage.record",
    "turn.ended",
    "prompt.completed",
    "context.append_message",
    "context.append_loop_event",
    "context.apply_compaction",
];

/// The kind of a line as Kimi Code writes it, `{"type":"<kind>",...`; `None` for a line written
/// any other way, which is parsed to tell.
fn leading_kind(bytes: &[u8]) -> Option<&str> {
    let rest = bytes.strip_prefix(br#"{"type":""#)?;
    let end = memchr::memchr(b'"', rest)?;
    std::str::from_utf8(&rest[..end]).ok().filter(|kind| !kind.contains('\\'))
}

/// Where each line's rows go in the branch tree, and what the log said before them that they
/// take (the model of the step), as one pass over the log keeps it.
#[derive(Debug)]
pub(crate) struct Reader {
    session: SessionId,
    state: KimiState,
    /// The number of the last line read, from 1 as Kimi Code counts them.
    line: u64,
    /// The line, id and whether each surviving row counts toward a legacy undo.
    rows_at: Vec<(u64, String, bool)>,
    /// The first physical line of each branch.
    branches: Vec<(u64, String)>,
    paired_undo: Option<u64>,
    /// Kimi can change the title without advancing the timestamp in state.json.
    latest: Option<Timestamp>,
    /// The model the step being read asked, and who served it.
    model: Option<(String, Option<String>)>,
    /// Whether the current step named its model in a request.
    requested: bool,
    /// Whether the session's own rows have been read.
    meta_done: bool,
    /// The title last read, so a title row is only read again when the title changes.
    title: Option<TitleChange>,
    /// Whether the line just read ended a turn, after which Kimi Code may have retitled the
    /// session ([`Self::retitle`]).
    turn_ended: bool,
}

impl Reader {
    pub(crate) fn new(session: SessionId, state: KimiState) -> Self {
        Self {
            session,
            state,
            line: 0,
            rows_at: Vec::new(),
            latest: None,
            branches: vec![(1, "main".into())],
            paired_undo: None,
            model: None,
            requested: false,
            meta_done: false,
            title: None,
            turn_ended: false,
        }
    }

    fn link(&mut self, mut row: KimiMessage) -> KimiMessage {
        if let Some(id) = row.id.clone() {
            row.parent = self.tip();
            let counts = row.role == Some(Role::User) || row.user_slash;
            self.rows_at.push((self.line, id, counts));
        }
        row
    }

    // Keep the session row even when Kimi clears the entire conversation.
    fn surviving_rows(&mut self, line: &Line) -> Option<usize> {
        match line.kind.as_str() {
            "context.clear" => Some(1),
            "context.undo" if self.paired_undo == Some(self.line) => Some(self.rows_at.len()),
            "context.undo" => {
                let count = usize::try_from(line.count.as_u64()?).ok()?;
                self.rows_at
                    .iter()
                    .enumerate()
                    .rev()
                    .filter(|(_, (_, _, user))| *user)
                    .nth(count.checked_sub(1)?)
                    .map(|(index, _)| index)
            }
            _ => {
                let base = line.base.as_ref()?;
                let n = base["line"].as_u64()?;
                let next = line.branch.as_ref()?.as_str()?;
                let (_, owner) = self.branches.iter().rev().find(|(start, _)| *start <= n)?;
                if n >= self.line
                    || base["branch"] != *owner
                    || next.is_empty()
                    || self.branches.iter().any(|(_, name)| name == next)
                    || (!line.legacy_undo_line.is_null() && line.legacy_undo_line != self.line + 1)
                {
                    return None;
                }
                self.paired_undo = line.legacy_undo_line.as_u64();
                self.branches.push((self.line + 1, next.to_owned()));
                Some(self.rows_at.partition_point(|(l, _, _)| *l <= n))
            }
        }
    }

    /// The rows the next line, `bytes`, holds: none for bookkeeping, and the session's own rows
    /// ahead of the first line's.
    pub(crate) fn read(&mut self, bytes: &[u8]) -> serde_json::Result<Vec<KimiMessage>> {
        self.line += 1;
        self.turn_ended = false;
        // Most of a log's bytes are lines that hold no row (the tools offered, the system
        // prompt): those aren't parsed, as a read resumed past a checkpoint reads them all.
        if self.meta_done && leading_kind(bytes).is_some_and(|kind| !READ_KINDS.contains(&kind)) {
            return Ok(Vec::new());
        }
        let line: Line = crate::json::js::from_slice(bytes)?;
        let at = line.time.as_i64().and_then(|ms| Timestamp::from_millisecond(ms).ok());
        self.latest = self.latest.max(at);
        let mut out = Vec::new();
        if !self.meta_done {
            self.meta_done = true;
            let meta = self.meta(at);
            out.push(self.link(meta));
            let title = self.state.title.clone();
            out.extend(title.and_then(|title| self.title_row(title, at)));
        }
        let n = self.line;
        let row = match line.kind.as_str() {
            "agent.switched" | "context.undo" | "context.clear" => {
                let keep = self.surviving_rows(&line);
                if keep != Some(self.rows_at.len())
                    && let Some(tip) = self.tip()
                {
                    if let Some(len) = keep {
                        self.rows_at.truncate(len);
                    }
                    // A missing parent makes malformed withdrawals fail closed on restore.
                    out.push(KimiMessage {
                        id: Some(format!("{UNDO_PREFIX}{tip}")),
                        parent: keep.and_then(|_| self.tip()),
                        timestamp: at,
                        role: Some(Role::Other("kimi-undo".into())),
                        ..KimiMessage::default()
                    });
                }
                None
            }
            "llm.request" => {
                self.requested = line.model.is_some();
                self.model = line.model.map(|model| (model, line.provider));
                None
            }
            // Kimi Code 2.8 writes no `llm.request`. Its `usage.record`, written as each model
            // call returns and before the step's parts, names the model by its alias in the
            // user's config (`<provider>/<model>`). The `llm.request` of an older log, where
            // there is one, names the model and its API as the provider served them.
            "usage.record" => {
                if let Some(alias) = line.model.filter(|_| !self.requested) {
                    self.model = Some(match alias.split_once('/') {
                        Some((provider, model)) => (model.to_owned(), Some(provider.to_owned())),
                        None => (alias, None),
                    });
                }
                None
            }
            "turn.ended" | "prompt.completed" => {
                self.turn_ended = true;
                let failed = line.kind == "turn.ended" && line.reason.as_deref() == Some("failed");
                line.error.as_ref().filter(|_| failed).map(|error| {
                    let text =
                        error["message"].as_str().map_or_else(|| error.to_string(), str::to_owned);
                    KimiMessage {
                        id: Some(format!("kimi-error-{n}")),
                        role: Some(Role::Assistant),
                        timestamp: at,
                        content: vec![Content::Error(text)],
                        stop: Some(StopReason::Error),
                        ..KimiMessage::default()
                    }
                })
            }
            "context.append_message" => line.message.as_ref().and_then(|m| prompt(m, at, n)),
            "context.append_loop_event" => line.event.as_ref().and_then(|e| self.event(e, at)),
            "context.apply_compaction" => {
                line.summary.filter(|s| !s.trim().is_empty()).map(|summary| KimiMessage {
                    id: Some(format!("kimi-compaction-{n}")),
                    role: Some(Role::System),
                    timestamp: at,
                    content: vec![Content::Summary(summary)],
                    ..KimiMessage::default()
                })
            }
            _ => None,
        };
        out.extend(row.map(|row| self.link(row)));
        Ok(out)
    }

    /// The newest row read on the branch Kimi Code resumes.
    pub(crate) fn tip(&self) -> Option<String> {
        self.rows_at.last().map(|(_, id, _)| id.clone())
    }

    /// The directory the session works in, as its `state.json` records it.
    pub(crate) fn cwd(&self) -> Option<PathBuf> {
        self.state.cwd.clone()
    }

    /// Whether the line just read ended a turn, so `state.json` may hold a new title.
    pub(crate) const fn turn_ended(&self) -> bool {
        self.turn_ended
    }

    /// The title row of the title the session has now, whether or not it was read before: for a
    /// read resumed past a checkpoint, whose first line's title row is not yielded again.
    pub(crate) fn title_now(&mut self, state: &KimiState) -> Option<KimiMessage> {
        self.title = None;
        self.retitle(state)
    }

    /// The title row of the title `state` gives the session, when it is new.
    pub(crate) fn retitle(&mut self, state: &KimiState) -> Option<KimiMessage> {
        let title = state.title.clone()?;
        self.title_row(title, self.latest)
    }

    /// The row that gives the session `title`, beside its conversation: on the session's own row,
    /// and never a row the next one goes on from. `None` for the title it has.
    fn title_row(&mut self, title: TitleChange, at: Option<Timestamp>) -> Option<KimiMessage> {
        if self.title.as_ref() == Some(&title) {
            return None;
        }
        self.title = Some(title.clone());
        Some(KimiMessage {
            id: Some(title_id(&self.session, &title)),
            parent: Some(meta_id(&self.session)),
            role: Some(Role::Other("title".to_owned())),
            timestamp: at.or(self.state.created_at),
            title: Some(title),
            ..KimiMessage::default()
        })
    }

    /// The session's own row: where it works, and the session it was forked from or spawned by.
    fn meta(&self, at: Option<Timestamp>) -> KimiMessage {
        let parent_session = match (self.session.as_ref().split_once('/'), &self.state.forked_from)
        {
            (Some((parent, _)), _) => {
                Some((SessionId::from(parent.to_owned()), ParentKind::Subagent))
            }
            (None, Some(from)) => Some((SessionId::from(from.clone()), ParentKind::Fork)),
            (None, None) => None,
        };
        KimiMessage {
            id: Some(meta_id(&self.session)),
            role: Some(Role::Other("session".to_owned())),
            timestamp: self.state.created_at.or(at),
            cwd: self.state.cwd.clone(),
            parent_session,
            ..KimiMessage::default()
        }
    }

    /// The row a loop event holds: a block of a reply, a tool call or its result, or the usage
    /// and stop reason of a step.
    fn event(&mut self, event: &Value, at: Option<Timestamp>) -> Option<KimiMessage> {
        // A step is one model call. Its uuid is the `stepUuid` of its parts and calls, and a fork
        // keeps it.
        if event["type"] == "step.end" {
            self.requested = false;
            if let Some(model) = event["model"].as_str() {
                self.model =
                    Some((model.to_owned(), event["provider"].as_str().map(str::to_owned)));
            }
        }
        let step = event["stepUuid"].as_str().or_else(|| event["uuid"].as_str());
        let turn = || step.map(str::to_owned);
        let (model, provider) = self.model.clone().map_or((None, None), |(m, p)| (Some(m), p));
        let assistant = |id: String, content: Vec<Content>| KimiMessage {
            id: Some(id),
            role: Some(Role::Assistant),
            timestamp: at,
            content,
            model: model.clone(),
            provider: provider.clone(),
            turn: turn(),
            ..KimiMessage::default()
        };
        let uuid = || {
            event["uuid"]
                .as_str()
                .map_or_else(|| format!("kimi-event-{}", self.line), str::to_owned)
        };
        match event["type"].as_str()? {
            "content.part" => {
                let part = &event["part"];
                let content = match part["type"].as_str()? {
                    "text" => Content::Text(part["text"].as_str()?.to_owned()),
                    "think" => match part["think"].as_str().filter(|t| !t.is_empty()) {
                        Some(think) => Content::Reasoning(think.to_owned()),
                        None => Content::ReasoningSummary { tokens: None },
                    },
                    _ => block(part),
                };
                Some(assistant(uuid(), vec![content]))
            }
            "tool.call" => {
                let call = ToolUse {
                    id: ToolCallId::from(event["toolCallId"].as_str()?.to_owned()),
                    name: event["name"].as_str().unwrap_or_default().to_owned(),
                    input: event["args"].clone(),
                };
                Some(assistant(uuid(), vec![Content::ToolUse(call)]))
            }
            "tool.result" => {
                let call = event["toolCallId"].as_str()?;
                let result = &event["result"];
                let called = event["parentUuid"].as_str().map_or_else(uuid, str::to_owned);
                Some(KimiMessage {
                    id: Some(format!("{called}-result")),
                    role: Some(Role::Tool),
                    timestamp: at,
                    content: vec![Content::ToolResult(ToolResult {
                        call: ToolCallId::from(call.to_owned()),
                        output: tool_output(&result["output"]),
                        error: result["isError"].as_bool().unwrap_or(false),
                    })],
                    ..KimiMessage::default()
                })
            }
            "step.end" => {
                let usage = usage_of(&event["usage"]);
                let stop = event["finishReason"].as_str().map(stop_reason);
                if usage.is_none() && stop.is_none() {
                    return None;
                }
                Some(KimiMessage {
                    usage,
                    stop,
                    ..assistant(format!("{}-end", uuid()), Vec::new())
                })
            }
            _ => None,
        }
    }
}

/// Imported sessions store function arguments as JSON strings.
fn imported_call(call: &Value) -> Option<Content> {
    let function = &call["function"];
    let args = function["arguments"].as_str()?;
    Some(Content::ToolUse(ToolUse {
        id: ToolCallId::from(call["id"].as_str()?.to_owned()),
        name: function["name"].as_str()?.to_owned(),
        input: serde_json::from_str(args).unwrap_or_else(|_| Value::String(args.to_owned())),
    }))
}

/// Imported sessions also use `context.append_message` for replies and tool results.
fn prompt(message: &Value, at: Option<Timestamp>, line: u64) -> Option<KimiMessage> {
    let origin = &message["origin"];
    let source = (message["role"].as_str()?, origin["kind"].as_str());
    let user_slash = matches!(source, ("user", Some("skill_activation" | "plugin_command")))
        && origin["trigger"] == "user-slash";
    let role = match source {
        ("user", Some("user") | None) => Role::User,
        ("user", Some(_)) => Role::System,
        ("assistant", _) => Role::Assistant,
        ("system", _) => Role::System,
        ("tool", _) => Role::Tool,
        (other, _) => Role::Other(other.to_owned()),
    };
    let mut content: Vec<Content> = match (&role, message["toolCallId"].as_str()) {
        (Role::Tool, Some(id)) if !id.is_empty() => vec![Content::ToolResult(ToolResult {
            call: ToolCallId::from(id.to_owned()),
            output: tool_output(&message["content"]),
            error: message["isError"].as_bool().unwrap_or(false),
        })],
        _ => message["content"].as_array().into_iter().flatten().map(block).collect(),
    };
    if role == Role::Assistant
        && let Some(calls) = message["toolCalls"].as_array()
    {
        content.extend(calls.iter().filter_map(imported_call));
    }
    if content.is_empty() {
        return None;
    }
    // Injected context has no id of its own: keyed on its line, which the log never moves.
    let id = message["id"].as_str().map_or_else(|| format!("kimi-context-{line}"), str::to_owned);
    Some(KimiMessage {
        id: Some(id),
        role: Some(role),
        user_slash,
        timestamp: at,
        content,
        ..KimiMessage::default()
    })
}

pub struct KimiSession {
    id: SessionId,
    path: PathBuf,
    /// Wakes [`messages`](Session::messages) on each change to the file; `None` reads it once.
    changes: Option<watch::Receiver<FileStat>>,
    pool: BlockingPool,
}

impl std::fmt::Debug for KimiSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KimiSession").field("id", &self.id).field("path", &self.path).finish()
    }
}

impl KimiSession {
    /// A session over the log as it stands: [`messages`](Session::messages) ends at its end.
    #[must_use]
    pub fn open(id: SessionId, path: PathBuf, pool: BlockingPool) -> Self {
        Self {
            id,
            path,
            changes: None,
            pool,
        }
    }

    async fn state(path: &Path, pool: &BlockingPool) -> KimiState {
        let path = path.to_path_buf();
        pool.run(move || KimiState::read_for(&path)).await.unwrap_or_default()
    }
}

impl Session for KimiSession {
    type Message = KimiMessage;

    fn id(&self) -> SessionId {
        self.id.clone()
    }

    /// Reads the log from its start whatever `from` is, since a branch switch goes back to a row
    /// of an earlier line, and yields the rows of the lines past `from`.
    fn messages_from(
        self,
        from: Option<Checkpoint>,
    ) -> impl Stream<Item = Result<(Checkpoint, KimiMessage), MessageError>> + Send + 'static {
        async_stream::stream! {
            let start = match from {
                Some(from) => checkpoint_offset(&self.path, &self.pool, from).await,
                None => 0,
            };
            // A checkpoint names a line's end, never 0: read from there, it no longer held.
            let over = from.is_some() && start == 0;
            // The lines before `start` are read again, but those that hold no row are skipped
            // unparsed (see `READ_KINDS`), which keeps the reread cheap.
            let state = Self::state(&self.path, &self.pool).await;
            let mut reader = Reader::new(self.id.clone(), state);
            let mut generation = None;
            let mut resumed = false;
            let lines = FollowLines::new(PooledReadLines::new(
                PathLineReader::new(&self.path),
                self.pool.clone(),
            ));
            let lines = match self.changes {
                Some(changes) => lines.follow(changes).left_stream(),
                None => lines.read_to_end().right_stream(),
            };
            for await line in lines {
                let line = match line {
                    Ok(line) => line,
                    Err(err) => {
                        yield Err(MessageError::from(crate::json::jsonl::JsonlError::Io(err)));
                        continue;
                    }
                };
                // The log was replaced or cut short: what was read of it no longer holds.
                if generation.is_some_and(|g| g != line.generation) {
                    let state = Self::state(&self.path, &self.pool).await;
                    reader = Reader::new(self.id.clone(), state);
                }
                generation = Some(line.generation);
                if line.bytes.trim_ascii().is_empty() {
                    continue;
                }
                let checkpoint = Checkpoint::after(&line).started_over(over);
                let past = line.generation > 0 || line.end > start;
                let first_past = past && !resumed;
                resumed |= past;
                match reader.read(&line.bytes) {
                    Ok(rows) => {
                        if past {
                            for row in rows {
                                yield Ok((checkpoint, row));
                            }
                        }
                    }
                    Err(source) => {
                        if past {
                            let end = line.end;
                            yield Err(MessageError::from(crate::json::jsonl::JsonlError::Parse {
                                source,
                                end,
                            }));
                        }
                        continue;
                    }
                }
                if first_past && start > 0 {
                    let state = Self::state(&self.path, &self.pool).await;
                    if let Some(row) = reader.title_now(&state) {
                        yield Ok((checkpoint, row));
                    }
                } else if past && reader.turn_ended() {
                    let state = Self::state(&self.path, &self.pool).await;
                    if let Some(row) = reader.retitle(&state) {
                        yield Ok((checkpoint, row));
                    }
                }
            }
        }
    }

    fn read(&self) -> impl Stream<Item = Result<KimiMessage, MessageError>> + Send + 'static {
        let session = Self::open(self.id.clone(), self.path.clone(), self.pool.clone());
        session.messages_from(None).map(|item| item.map(|(_, m)| m))
    }

    async fn changed_after(mut self, since: std::time::SystemTime) -> Option<Self> {
        modified_after(self.changes.as_mut(), since).await?;
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use futures::TryStreamExt as _;
    use rstest::{fixture, rstest};

    use super::*;

    const ID: &str = "session_5c1d2e3f-4a5b-4c6d-8e7f-0a1b2c3d4e5f";

    fn pool() -> BlockingPool {
        BlockingPool::new(NonZeroUsize::MIN)
    }

    fn fixture_file(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).joined("tests/fixtures/kimi").joined(name)
    }

    /// A Kimi Code home holding the fixture session (an undo, a compaction and a failed turn) as
    /// Kimi Code lays it out, with a subagent of it: `(home, the main agent's log)`.
    #[fixture]
    fn home() -> (tempfile::TempDir, PathBuf) {
        let home = tempfile::tempdir().unwrap();
        let session = home.path().join("sessions").joined("wd_calc_0123456789ab").joined(ID);
        let main = session.clone().joined(AGENTS_DIR).joined(MAIN_AGENT);
        std::fs::create_dir_all(&main).unwrap();
        std::fs::copy(fixture_file("wire.jsonl"), main.join(TRANSCRIPT_FILE)).unwrap();
        std::fs::copy(fixture_file("state.json"), session.join(STATE_FILE)).unwrap();
        let sub = session.joined(AGENTS_DIR).joined("agent-1");
        std::fs::create_dir_all(sub.join("tasks")).unwrap();
        let line = r#"{"type":"context.append_message","message":{"role":"user","content":[{"type":"text","text":"Look"}],"id":"m1","origin":{"kind":"user"}},"time":1795600000000}"#;
        std::fs::write(sub.join(TRANSCRIPT_FILE), format!("{line}\n")).unwrap();
        let log = main.joined(TRANSCRIPT_FILE);
        (home, log)
    }

    async fn read(path: &Path, id: &str) -> Vec<KimiMessage> {
        let session = KimiSession::open(SessionId::from(id.to_owned()), path.to_path_buf(), pool());
        session.read().try_collect().await.unwrap()
    }

    fn find<'a>(rows: &'a [KimiMessage], id: &str) -> &'a KimiMessage {
        rows.iter().find(|r| r.id.as_deref() == Some(id)).unwrap_or_else(|| panic!("no {id}"))
    }

    #[rstest]
    #[tokio::test]
    async fn reads_the_conversation(home: (tempfile::TempDir, PathBuf)) {
        let (_home, log) = home;
        let rows = read(&log, ID).await;

        let meta = &rows[0];
        assert_eq!(meta.id.as_deref(), Some(meta_id(&SessionId::from(ID.to_owned())).as_str()));
        assert_eq!(meta.cwd.as_deref(), Some(Path::new("/work/calc")));
        let title = rows[1].title.as_ref().unwrap();
        assert_eq!(title.text.as_deref(), Some("Fix calc's failing add test"));
        assert_eq!(title.source, TitleSource::Generated);

        let prompt = find(&rows, "msg_p0");
        assert_eq!(prompt.role, Some(Role::User));
        assert_eq!(prompt.content, vec![Content::Text(
            "Why does `cargo test` fail in calc?".into()
        )]);
        // Injected context is the system's, keyed on its line.
        let injected =
            rows.iter().find(|r| r.id.as_deref().is_some_and(|i| i.starts_with("kimi-context-")));
        assert_eq!(injected.unwrap().role, Some(Role::System));

        let call =
            rows.iter().find(|r| matches!(r.content.first(), Some(Content::ToolUse(_)))).unwrap();
        assert_eq!(call.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(call.provider.as_deref(), Some("anthropic"));
        let Some(Content::ToolUse(call)) = call.content.first() else {
            unreachable!()
        };
        assert_eq!(
            (call.name.as_str(), &call.input["command"]),
            ("Bash", &serde_json::json!("cargo test"))
        );
        let result = rows
            .iter()
            .find_map(|r| match r.content.first() {
                Some(Content::ToolResult(result)) if result.call == call.id => Some(result),
                _ => None,
            })
            .unwrap();
        assert!(result.error);

        let end = find(&rows, "aaaaaaaa-0000-4000-8000-0000000001s1-end");
        assert_eq!(end.stop, Some(StopReason::ToolUse));
        let usage = end.usage.unwrap();
        assert_eq!(
            (usage.input, usage.output, usage.cache_read, usage.cache_write),
            (Some(10), Some(20), Some(300), Some(40))
        );
        // Every row of a step is one model call.
        assert_eq!(end.turn, call_turn(&rows, "aaaaaaaa-0000-4000-8000-0000000001p1"));

        let summary = rows.iter().find(|r| matches!(r.content.first(), Some(Content::Summary(_))));
        assert_eq!(summary.unwrap().role, Some(Role::System));
        let failed = rows.iter().find(|r| matches!(r.content.first(), Some(Content::Error(_))));
        assert_eq!(failed.unwrap().stop, Some(StopReason::Error));
    }

    fn call_turn(rows: &[KimiMessage], id: &str) -> Option<String> {
        find(rows, id).turn.clone()
    }

    /// An undo goes on from the line it names: the turn after it hangs from the row before the
    /// undone turn, which is left as a dead end.
    #[rstest]
    #[tokio::test]
    async fn an_undo_goes_on_from_the_line_it_names(home: (tempfile::TempDir, PathBuf)) {
        let (_home, log) = home;
        let rows = read(&log, ID).await;
        let undone = find(&rows, "msg_p1");
        let again = find(&rows, "msg_p2");
        assert_eq!(undone.parent, again.parent);
        assert_eq!(again.parent.as_deref(), Some("aaaaaaaa-0000-4000-8000-0000000002s2-end"));
        // The rows on each branch hang from the row before them.
        let ids: Vec<_> = rows.iter().filter_map(|r| r.id.as_deref()).collect();
        let unique: std::collections::HashSet<_> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len(), "every row has an id of its own");
        for row in rows.iter().skip(1) {
            let parent = row.parent.as_deref().unwrap();
            assert!(ids.contains(&parent), "{parent} is a row");
        }
    }

    /// A read resumed past a checkpoint yields the rows after it, linked as a whole read links
    /// them, with the session's title.
    #[rstest]
    #[tokio::test]
    async fn a_resumed_read_links_as_a_whole_read(home: (tempfile::TempDir, PathBuf)) {
        let (_home, log) = home;
        let whole: Vec<_> = KimiSession::open(SessionId::from(ID.to_owned()), log.clone(), pool())
            .messages_from(None)
            .try_collect()
            .await
            .unwrap();
        let at = whole.iter().position(|(_, m)| m.id.as_deref() == Some("msg_p2")).unwrap();
        let from = whole[at - 1].0;
        let resumed: Vec<_> = KimiSession::open(SessionId::from(ID.to_owned()), log, pool())
            .messages_from(Some(from))
            .try_collect()
            .await
            .unwrap();
        let ids = |rows: &[(Checkpoint, KimiMessage)]| -> Vec<(Option<String>, Option<String>)> {
            rows.iter()
                .filter(|(_, m)| m.title.is_none())
                .map(|(_, m)| (m.id.clone(), m.parent.clone()))
                .collect()
        };
        assert_eq!(ids(&resumed), ids(&whole[at..]));
        assert!(resumed.iter().any(|(_, m)| m.title.is_some()));
    }

    /// A subagent is a session of its own, the main agent's session's child, titled with the
    /// agent it runs as.
    #[rstest]
    #[tokio::test]
    async fn a_subagent_is_a_child_of_its_session(home: (tempfile::TempDir, PathBuf)) {
        let (home, _log) = home;
        let root = home.path().join("sessions");
        let found: Vec<_> = KimiSessions::builder()
            .root(root.clone())
            .pool(pool())
            .build()
            .existing()
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        let mut ids: Vec<_> = found.iter().map(|s| s.id().to_string()).collect();
        ids.sort();
        assert_eq!(ids, [ID.to_owned(), format!("{ID}/agent-1")]);

        let sub = format!("{ID}/agent-1");
        let path = locate(&root, &sub).unwrap();
        assert!(path.ends_with("agents/agent-1/wire.jsonl"));
        let rows = read(&path, &sub).await;
        assert_eq!(
            rows[0].parent_session,
            Some((SessionId::from(ID.to_owned()), ParentKind::Subagent))
        );
        let titles: Vec<_> = rows.iter().filter_map(|r| r.title.clone()).collect();
        assert_eq!(titles, [TitleChange::new(TitleSource::Agent, "explore")]);
        assert_eq!(rows.last().unwrap().parent, rows[0].id);
    }

    #[rstest]
    fn repeated_undo_skips_discarded_turns() {
        let mut reader = Reader::new(SessionId::from(ID.to_owned()), KimiState::default());
        for line in [
            r#"{"type":"context.append_message","message":{"id":"keep","role":"user","content":[{"type":"text","text":"one"}]}}"#,
            r#"{"type":"context.append_message","message":{"id":"discard","role":"user","content":[{"type":"text","text":"two"}]}}"#,
            r#"{"type":"agent.switched","branch":"b","base":{"branch":"main","line":1}}"#,
            r#"{"type":"turn.prompt"}"#,
            r#"{"type":"context.append_message","message":{"id":"replace","role":"user","content":[{"type":"text","text":"three"}]}}"#,
            r#"{"type":"agent.switched","branch":"c","base":{"branch":"b","line":4}}"#,
        ] {
            reader.read(line.as_bytes()).unwrap();
        }
        assert_eq!(reader.tip().as_deref(), Some("keep"));
    }

    #[rstest]
    #[case::missing(None, false)]
    #[case::failed(Some(true), true)]
    #[case::success(Some(false), false)]
    fn imported_tool_only_reply_and_result(#[case] error: Option<bool>, #[case] want: bool) {
        let mut reader =
            Reader::new(SessionId::from("ses_import".to_owned()), KimiState::default());
        let rows = reader.read(br#"{"type":"context.append_message","message":{"role":"assistant","content":[],"toolCalls":[{"id":"c","type":"function","function":{"name":"Read","arguments":"{\"path\":\"file\"}"}}]}}"#).unwrap();
        let reply = rows.last().unwrap();
        let [Content::ToolUse(call)] = reply.content.as_slice() else {
            panic!("expected an imported tool call");
        };
        assert_eq!(call.name, "Read");
        assert_eq!(call.input, serde_json::json!({"path":"file"}));
        let mut line = serde_json::json!({
            "type": "context.append_message",
            "message": {"role":"tool","content":[{"type":"text","text":"ok"}],"toolCallId":"c"}
        });
        if let Some(error) = error {
            line["message"]["isError"] = error.into();
        }
        let rows = reader.read(&serde_json::to_vec(&line).unwrap()).unwrap();
        let [Content::ToolResult(result)] = rows[0].content.as_slice() else {
            panic!("expected an imported tool result");
        };
        assert_eq!(result.call, call.id);
        assert_eq!(result.error, want);
        assert_eq!(result.output, serde_json::json!(["ok"]));
        assert_eq!(rows[0].parent, reply.id);
    }

    #[rstest]
    fn live_title_is_current_after_a_reply(home: (tempfile::TempDir, PathBuf)) {
        let state = KimiState::read_for(&home.1);
        let mut reader = Reader::new(SessionId::from(ID.to_owned()), state.clone());
        let rows = reader.read(br#"{"type":"context.append_message","time":1795600060000,"message":{"role":"assistant","content":[{"type":"text","text":"ok"}]}}"#).unwrap();
        let mut changed = state;
        changed.title = Some(TitleChange::new(TitleSource::Generated, "New title"));
        let title = reader.retitle(&changed).unwrap();
        assert!(title.timestamp.unwrap() >= rows.last().unwrap().timestamp.unwrap());
        assert!(reader.retitle(&changed).is_none());
    }

    #[rstest]
    fn step_metadata_and_missing_event_ids_survive_model_changes() {
        let mut reader = Reader::new(SessionId::from(ID.to_owned()), KimiState::default());
        let lines = [
            serde_json::json!({"type":"llm.request","model":"old"}),
            serde_json::json!({"type":"context.append_loop_event","event":{"type":"step.end","uuid":"s0","finishReason":"end_turn"}}),
            serde_json::json!({"type":"usage.record","model":"router/next"}),
            serde_json::json!({"type":"context.append_loop_event","event":{"type":"content.part","stepUuid":"s1","part":{"type":"text","text":"hello"}}}),
            serde_json::json!({"type":"context.append_loop_event","event":{"type":"step.end","uuid":"s1","model":"actual","provider":"kimi","usage":{"inputOther":7}}}),
        ];
        let rows: Vec<_> =
            lines.iter().flat_map(|l| reader.read(l.to_string().as_bytes()).unwrap()).collect();
        let reply = rows.iter().find(|r| !r.content.is_empty()).unwrap();
        assert_eq!(reply.model.as_deref(), Some("next"));
        let end = find(&rows, "s1-end");
        assert_eq!(end.model.as_deref(), Some("actual"));
        assert_eq!(end.provider.as_deref(), Some("kimi"));
        assert_eq!(end.parent, reply.id);
    }

    #[rstest]
    #[tokio::test]
    async fn partial_lines_wait_for_the_newline_in_capture_and_resume(
        home: (tempfile::TempDir, PathBuf),
    ) {
        use std::io::Write as _;

        use crate::env::MockEnv;
        use crate::harnesstools::sync::SessionSync as _;

        let (home, log) = home;
        let env = MockEnv::install();
        env.set("KIMI_CODE_HOME", home.path());
        let mut file = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        let before = read(&log, ID).await;
        let line = br#"{"type":"context.append_message","message":{"id":"next","role":"user","content":[{"type":"text","text":"hello"}]}}"#;
        file.write_all(line).unwrap();
        let session = KimiSession::open(SessionId::from(ID.to_owned()), log.clone(), pool());
        let first: Vec<_> = KimiSession::open(SessionId::from(ID.to_owned()), log, pool())
            .messages_from(None)
            .try_collect()
            .await
            .unwrap();
        assert_eq!(first.len(), before.len());
        let tip = Kimi.local_tip(ID).await.unwrap().unwrap();
        assert_eq!(tip.tip_source_id, before.last().unwrap().id);
        writeln!(file).unwrap();
        let next: Vec<_> =
            session.messages_from(Some(first.last().unwrap().0)).try_collect().await.unwrap();
        let row = next.iter().find(|(_, m)| m.id.as_deref() == Some("next")).unwrap();
        assert_eq!(row.1.parent, tip.tip_source_id);
        assert_eq!(Kimi.local_tip(ID).await.unwrap().unwrap().tip_source_id, row.1.id);
    }

    #[rstest]
    #[tokio::test]
    async fn a_native_fork_names_its_parent_and_stays_read_only(
        home: (tempfile::TempDir, PathBuf),
    ) {
        use crate::env::MockEnv;
        use crate::harnesstools::sync::{AppendOptions, SessionSync as _, SyncError};

        let (home, log) = home;
        let env = MockEnv::install();
        env.set("KIMI_CODE_HOME", home.path());
        let state = log.ancestors().nth(3).unwrap().join(STATE_FILE);
        std::fs::write(state, r#"{"forkedFrom":"session_original"}"#).unwrap();
        let before = std::fs::read(&log).unwrap();
        let rows = read(&log, ID).await;
        assert_eq!(
            rows[0].parent_session,
            Some((SessionId::from("session_original".to_owned()), ParentKind::Fork))
        );
        let tip = Kimi.local_tip(ID).await.unwrap().unwrap();
        let options = AppendOptions::default();
        assert!(matches!(
            Kimi.append(ID, &tip, &[], &options).await,
            Err(SyncError::Unsupported(_))
        ));
        assert!(matches!(
            Kimi.replace(ID, &tip, &[], &options, home.path()).await,
            Err(SyncError::Unsupported(_))
        ));
        assert_eq!(std::fs::read(log).unwrap(), before);
    }

    /// Kimi Code 2.8 writes no `llm.request`: a step's model is the alias its `usage.record`
    /// names, `<provider>/<model>` as the user's config has it.
    #[rstest]
    #[case::aliased(
        "zsxq-router-anthropic/claude-opus-5-5",
        "claude-opus-5-5",
        Some("zsxq-router-anthropic")
    )]
    #[case::bare("kimi-k3", "kimi-k3", None)]
    fn a_log_without_requests_takes_the_model_from_its_usage(
        #[case] alias: &str,
        #[case] model: &str,
        #[case] provider: Option<&str>,
    ) {
        let lines = [
            serde_json::json!({"type": "usage.record", "model": alias, "time": 1}),
            serde_json::json!({"type": "context.append_loop_event", "time": 2, "event": {
                "type": "content.part", "uuid": "p1", "turnId": "0", "step": 1, "stepUuid": "s1",
                "part": {"type": "text", "text": "hi"}}}),
        ];
        let mut reader = Reader::new(SessionId::from("s".to_owned()), KimiState::default());
        let rows: Vec<_> = lines
            .iter()
            .flat_map(|line| reader.read(line.to_string().as_bytes()).unwrap())
            .collect();
        let reply = rows.iter().find(|r| r.id.as_deref() == Some("p1")).unwrap();
        assert_eq!(reply.model.as_deref(), Some(model));
        assert_eq!(reply.provider.as_deref(), provider);
    }

    /// A pasted or tool-returned image keeps what it was, never its bytes or where Kimi Code keeps
    /// them; a log from before 2026-11's message twins (`agent.message.appended`) makes no row of
    /// them.
    #[rstest]
    fn media_is_kept_as_its_kind_and_message_twins_are_skipped() {
        let lines = [
            serde_json::json!({"type": "context.append_message", "time": 1, "message": {
            "role": "user", "id": "m1", "origin": {"kind": "user"}, "content": [
                {"type": "text", "text": "look"},
                {"type": "image_url", "imageUrl": {"url": "data:image/png;base64,iVBORw0KGgo"}},
            ]}}),
            serde_json::json!({"type": "agent.message.appended", "time": 2, "kind": "event",
                "message": {"message": {"role": "user", "content": [{"type": "text", "text": "look"}]}}}),
            serde_json::json!({"type": "context.append_loop_event", "time": 3, "event": {
                "type": "tool.result", "parentUuid": "c1", "toolCallId": "t1", "result": {"output": [
                    {"type": "image_url", "imageUrl": {"url": "blobref:image/png;abc"}}]}}}),
        ];
        let mut reader = Reader::new(SessionId::from("s".to_owned()), KimiState::default());
        let rows: Vec<_> = lines
            .iter()
            .flat_map(|line| reader.read(line.to_string().as_bytes()).unwrap())
            .filter(|r| r.role != Some(Role::Other("session".to_owned())))
            .collect();
        assert_eq!(rows.len(), 2, "{rows:?}");
        let marker = serde_json::json!({"type": "image_url"});
        assert_eq!(rows[0].content, vec![
            Content::Text("look".into()),
            Content::Other(marker.clone())
        ]);
        let Some(Content::ToolResult(result)) = rows[1].content.first() else {
            unreachable!()
        };
        assert_eq!(result.output, serde_json::json!([marker]));
    }

    #[rstest]
    #[case::main(ID, Some(("wd_calc", ID, "main")))]
    #[case::sub("session_x/agent-2", Some(("w", "session_x", "agent-2")))]
    #[case::escape("../x", None)]
    fn ids_name_their_log(#[case] id: &str, #[case] want: Option<(&str, &str, &str)>) {
        let got = split_id(id);
        assert_eq!(got, want.map(|(_, session, agent)| (session, agent)));
    }

    #[rstest]
    #[case::main("wd/session_1/agents/main/wire.jsonl", Some(("session_1", "main")))]
    #[case::sub("wd/session_1/agents/agent-3/wire.jsonl", Some(("session_1", "agent-3")))]
    #[case::task_output("wd/session_1/agents/main/tasks/x/wire.jsonl", None)]
    #[case::imported("wd/ses_8fca/agents/main/wire.jsonl", Some(("ses_8fca", "main")))]
    #[case::not_a_session("wd/other/agents/main/wire.jsonl", None)]
    #[case::other_file("wd/session_1/agents/main/state.json", None)]
    fn watches_only_agent_logs(#[case] relative: &str, #[case] want: Option<(&str, &str)>) {
        let root = Path::new("/home/.kimi-code/sessions");
        let got = watched_log(root, &root.join(relative));
        assert_eq!(got, want.map(|(s, a)| (s.to_owned(), a.to_owned())));
    }

    #[rstest]
    #[case::plain(br#"{"type":"llm.tools_snapshot","tools":[]}"#, Some("llm.tools_snapshot"))]
    #[case::spaced(br#"{ "type": "x"}"#, None)]
    #[case::escaped(br#"{"type":"a\"b"}"#, None)]
    fn reads_the_kind_off_the_front(#[case] bytes: &[u8], #[case] want: Option<&str>) {
        assert_eq!(leading_kind(bytes), want);
    }

    /// A user's own title outranks one Kimi Code made up.
    #[rstest]
    #[case::generated(r#"{"title":"t","titleKind":"replaceable"}"#, TitleSource::Generated)]
    #[case::custom(
        r#"{"title":"t","titleKind":"custom","isCustomTitle":true}"#,
        TitleSource::Named
    )]
    fn a_custom_title_is_named(#[case] state: &str, #[case] want: TitleSource) {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("agents/main/wire.jsonl");
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(dir.path().join(STATE_FILE), state).unwrap();
        assert_eq!(KimiState::read_for(&log).title.unwrap().source, want);
    }
}
