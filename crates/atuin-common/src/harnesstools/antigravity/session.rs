//! Reading Antigravity conversations.
//!
//! The CLI uses `~/.gemini/antigravity-cli` and the desktop apps use `~/.gemini/antigravity`.
//! Both stores can index the same conversation. Atuin discovers sessions by their transcripts
//! and reads each session's metadata from the store that holds its transcript.
//!
//! - `brain/<id>/.system_generated/logs/transcript_full.jsonl`: one line per step of the
//!   conversation, appended as the agent works (a user prompt, a model response with its thinking
//!   and tool calls, each tool's output, system messages). Lines are never rewritten: a step still
//!   running when it was logged stays `RUNNING`. `transcript.jsonl` beside it is the same with
//!   long fields cut short, so it isn't read.
//! - `conversations/<id>.db`: the conversation as agy resumes it, steps as protobuf. Only its
//!   `parent_references` is read, for the conversation a `/fork` was made from.
//! - `conversation_summaries.db`: one row per conversation, with its generated title, its
//!   workspace, and for a subagent the conversation that started it. A subagent that a
//!   `run_workflow` script started names that conversation only in the row's `raw_summary`, in
//!   the tool call that started it.
//!
//! **Ids.** Steps have no id, only their index, and `/rewind` appends the steps of the new branch
//! under the indexes of the steps it dropped, so a row's id is its step index and a hash of its
//! line. Each row goes on from the newest line before it one step back, so a rewound turn is a
//! dead branch beside the one that replaced it.
//!
//! **Tool calls.** A model response names its calls without ids, and each call's output is the
//! next tool step, in the order the calls were made. A call's id is its response's row id and its
//! place in the response.
//!
//! **Forks.** A fork's transcript starts with its first step past the one it was forked at; the
//! steps before are read from its database (`conversations/<id>.db`) when there is no atuin
//! sidecar, and capture links the fork to the conversation it was made from.

use std::collections::{HashMap, VecDeque};
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures::{Stream, StreamExt};
use jiff::Timestamp;
use prost::Message as _;
use serde::Deserialize;
use serde_json::Value;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Connection, Sqlite, SqliteConnection};
use tokio::sync::watch;
use typed_builder::TypedBuilder;
use xxhash_rust::xxh3::xxh3_64;

use super::Antigravity;
use super::rehydrate::{SIDECAR, Sidecar, WrittenRow, pb};
use crate::db::query_as;
use crate::fs::tree_watcher::{FileStat, TreeWatcher};
use crate::harnesstools::resume;
use crate::harnesstools::session::model::{
    Content, MessageId, ParentKind, Role, SessionId, StopReason, TitleChange, TitleSource,
    ToolCallId, ToolResult, ToolUse, Usage,
};
use crate::harnesstools::session::synthetic::SYNTHETIC;
use crate::harnesstools::session::{
    Checkpoint, Listener, Message, MessageError, Observable, RuntimeError, Session, Sessions,
    WatchError, modified_after,
};
use crate::path::{AbsPathBuf, PathBufExt as _, PathExt as _};
use crate::sync::BlockingPool;

/// The transcript capture reads, with every field whole.
pub(crate) const TRANSCRIPT_FILE: &str = "transcript_full.jsonl";

/// The role of the reader's own title rows, which no step has.
const TITLE_ROW: &str = "atuin-title";

fn default_roots() -> [PathBuf; 2] {
    super::app_dirs().map(|app| app.joined("brain"))
}

/// The brain directory and native file of the local copy of conversation `id`.
pub(crate) async fn locate_local(id: &str) -> Option<(PathBuf, PathBuf)> {
    let (roots, id) = (default_roots(), id.to_owned());
    resume::blocking(move || {
        roots.into_iter().find_map(|root| {
            let native = locate(&root, &id)?;
            Some((root, native))
        })
    })
    .await
}

/// Conversation `id`'s transcript under the brain directory `root`.
pub(crate) fn transcript_path(root: &Path, id: &str) -> PathBuf {
    root.to_path_buf().joined(id).joined(".system_generated").joined("logs").joined(TRANSCRIPT_FILE)
}

/// Conversation `id`'s transcript under `root`, when it has one.
pub(crate) fn locate(root: &Path, id: &str) -> Option<PathBuf> {
    if !resume::is_plain_name(id) {
        return None;
    }
    let transcript = transcript_path(root, id);
    if transcript.is_file() {
        return Some(transcript);
    }
    // A conversation atuin wrote that agy hasn't gone on with yet has no transcript.
    let db = root.parent()?.to_path_buf().joined("conversations").joined(format!("{id}.db"));
    db.is_file().then_some(db)
}

/// The conversation whose transcript or atuin sidecar is `path`, under `root`.
fn session_of(root: &Path, path: &Path) -> Option<SessionId> {
    let mut parts = path.strip_prefix(root).ok()?.components();
    let id = parts.next()?.as_os_str().to_str()?;
    let rest: Vec<_> = parts.map(|part| part.as_os_str()).collect();
    let session_file = rest == [".system_generated", "logs", TRANSCRIPT_FILE] || rest == [SIDECAR];
    (resume::is_plain_name(id) && session_file).then(|| SessionId::from(id.to_owned()))
}

#[derive(Debug, Clone, TypedBuilder)]
pub struct AntigravitySessions {
    #[builder(default, setter(strip_option, into))]
    root: Option<PathBuf>,
    pool: BlockingPool,
}

impl AntigravitySessions {
    fn resolve_roots(&self) -> Result<Vec<PathBuf>, RuntimeError> {
        let mut roots = match &self.root {
            Some(root) => vec![root.clone()],
            None => default_roots().into(),
        };
        if !roots.iter().any(|root| root.is_dir()) {
            return Err(RuntimeError::NotFound(roots[0].clone()));
        }
        roots.dedup_by(|a, b| a.is_same_path(b));
        Ok(roots)
    }
}

impl Sessions for AntigravitySessions {
    type Listener = AntigravityListener;

    fn last_active(&self) -> Option<SystemTime> {
        let newest = |root| {
            crate::fs::newest_modified_where(root, |entry| {
                let name = entry.file_name();
                name == TRANSCRIPT_FILE || name == SIDECAR
            })
        };
        self.resolve_roots().ok()?.into_iter().filter_map(newest).max()
    }

    fn listener(&self) -> Result<AntigravityListener, RuntimeError> {
        Ok(AntigravityListener {
            roots: self.resolve_roots()?,
            pool: self.pool.clone(),
        })
    }

    fn existing(
        &self,
    ) -> Result<
        impl Stream<Item = Result<AntigravitySession, RuntimeError>> + Send + 'static,
        RuntimeError,
    > {
        let roots = self.resolve_roots()?;
        let pool = self.pool.clone();
        Ok(async_stream::stream! {
            for root in roots {
                let sessions_pool = pool.clone();
                let scan = pool.run(move || scan(&root, &sessions_pool)).await;
                match scan {
                    Ok(items) => {
                        for item in items {
                            yield item;
                        }
                    }
                    Err(cancelled) => yield Err(RuntimeError::Io(std::io::Error::other(cancelled))),
                }
            }
        })
    }
}

/// Every conversation under the brain directory `root` that has a transcript or an atuin sidecar.
fn scan(root: &Path, pool: &BlockingPool) -> Vec<Result<AntigravitySession, RuntimeError>> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => return vec![Err(RuntimeError::Io(err))],
    };
    entries
        .filter_map(|entry| match entry {
            Ok(entry) => {
                let id = entry.file_name().to_str()?.to_owned();
                if !resume::is_plain_name(&id) {
                    return None;
                }
                let path = transcript_path(root, &id);
                let sidecar = root.to_path_buf().joined(&id).joined(SIDECAR);
                (path.is_file() || sidecar.is_file())
                    .then(|| Ok(AntigravitySession::open(SessionId::from(id), path, pool.clone())))
            }
            Err(err) => Some(Err(RuntimeError::Io(err))),
        })
        .collect()
}

impl Observable for Antigravity {
    type Sessions = AntigravitySessions;

    fn sessions(&self, pool: BlockingPool) -> AntigravitySessions {
        AntigravitySessions::builder().pool(pool).build()
    }
}

#[derive(Debug, Clone)]
pub struct AntigravityListener {
    roots: Vec<PathBuf>,
    pool: BlockingPool,
}

impl Listener for AntigravityListener {
    type Session = AntigravitySession;

    fn watch(self) -> impl Stream<Item = Result<AntigravitySession, WatchError>> + Send + 'static {
        futures::stream::select_all(
            self.roots.into_iter().map(|root| Box::pin(Self::watch_root(root, self.pool.clone()))),
        )
    }
}

impl AntigravityListener {
    fn watch_files(root: &Path) -> Result<(PathBuf, TreeWatcher), WatchError> {
        // TreeWatcher reports canonical paths, including the /private prefix on macOS.
        let root = AbsPathBuf::canonicalize(root)?.into_path_buf();
        let filter_root = root.clone();
        let files = TreeWatcher::builder()
            .filter(move |path| session_of(&filter_root, path).is_some())
            .watch(&root)?;
        Ok((root, files))
    }

    fn watch_root(
        root: PathBuf,
        pool: BlockingPool,
    ) -> impl Stream<Item = Result<AntigravitySession, WatchError>> + Send + 'static {
        async_stream::stream! {
            // Each app can start for the first time or lose its watcher while the other runs.
            let mut retry = tokio::time::interval(Duration::from_secs(5));
            retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                retry.tick().await;
                if !root.is_dir() {
                    continue;
                }
                let (root, files) = match Self::watch_files(&root) {
                    Ok(watch) => watch,
                    Err(err) => {
                        yield Err(err);
                        continue;
                    }
                };
                for await file in files {
                    let (path, stat) = file.into_parts();
                    let Some(id) = session_of(&root, &path) else { continue };
                    let transcript = transcript_path(&root, id.as_ref());
                    let is_sidecar = path.file_name().is_some_and(|n| n == SIDECAR);
                    if is_sidecar && transcript.is_file() {
                        // Never let a sidecar event replace the live transcript watcher.
                        continue;
                    }
                    yield Ok(AntigravitySession {
                        id,
                        path: transcript,
                        changes: (!is_sidecar).then_some(stat),
                        pool: pool.clone(),
                    });
                }
            }
        }
    }
}

/// What a conversation's rows share, from agy's databases.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Meta {
    title: Option<String>,
    cwd: Option<PathBuf>,
    parent: Option<(SessionId, ParentKind)>,
}

impl Meta {
    /// What agy's databases under its app data directory `app` say of conversation `id`. Missing
    /// databases, rows and columns leave the fields unset.
    async fn read(app: &Path, id: &str) -> Self {
        let mut meta = Self::default();
        let summaries = app.to_path_buf().joined("conversation_summaries.db");
        let spawner = if let Some(summary) = Summary::read(&summaries, id).await {
            meta.title = Some(summary.title).filter(|t| !t.trim().is_empty());
            meta.cwd = serde_json::from_str::<Vec<String>>(&summary.workspaces)
                .ok()
                .and_then(|uris| uris.into_iter().next())
                .and_then(|uri| url::Url::parse(&uri).ok()?.to_file_path().ok());
            if !summary.parent.is_empty() {
                meta.parent = Some((SessionId::from(summary.parent), ParentKind::Subagent));
            }
            summary.spawner
        } else {
            None
        };
        // A fork's summary may hold the spawn of the conversation that it was forked from, so the
        // fork's own reference is checked before the spawn.
        if meta.parent.is_none() {
            let db = app.to_path_buf().joined("conversations").joined(format!("{id}.db"));
            meta.parent = forked_from(&db, id).await.map(|from| (from, ParentKind::Fork));
        }
        if meta.parent.is_none() {
            meta.parent = spawner.map(|spawner| (spawner, ParentKind::Subagent));
        }
        meta
    }
}

/// A conversation's row in `conversation_summaries.db`.
struct Summary {
    title: String,
    workspaces: String,
    /// The `parent_conversation_id` column, empty for a conversation without a parent and for a
    /// subagent that a `run_workflow` script started.
    parent: String,
    /// The conversation whose tool call started this one, from the row's `raw_summary`. Read only
    /// when [`Self::parent`] is empty.
    spawner: Option<SessionId>,
}

impl Summary {
    /// Conversation `id`'s row in the summaries database `db`, when there is one.
    async fn read(db: &Path, id: &str) -> Option<Self> {
        let mut conn = connect(db).await.ok()?;
        let summary = Self::query(&mut conn, id).await;
        let _ = conn.close().await;
        summary
    }

    async fn query(conn: &mut SqliteConnection, id: &str) -> Option<Self> {
        let (title, workspaces, parent) = query_as::<Sqlite, (String, String, String)>(
            "SELECT title, workspace_uris, parent_conversation_id FROM conversation_summaries \
             WHERE conversation_id = ?1",
        )
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .ok()??;
        // A statement of its own, so a database without the column still yields the rest.
        let spawner = if parent.is_empty() {
            query_as::<Sqlite, (Vec<u8>,)>(
                "SELECT raw_summary FROM conversation_summaries WHERE conversation_id = ?1",
            )
            .bind(id)
            .fetch_optional(&mut *conn)
            .await
            .ok()
            .flatten()
            .and_then(|(raw,)| spawner(&raw, id))
        } else {
            None
        };
        Some(Self {
            title,
            workspaces,
            parent,
            spawner,
        })
    }
}

/// The conversation whose tool call started conversation `id`, as the `raw_summary` of `id`
/// names it.
fn spawner(raw: &[u8], id: &str) -> Option<SessionId> {
    let conversation =
        pb::SummarySpawn::decode(raw).ok()?.trajectory?.spawn?.invocation?.conversation_id;
    (!conversation.is_empty() && conversation != id).then(|| SessionId::from(conversation))
}

async fn connect(db: &Path) -> Result<SqliteConnection, sqlx::Error> {
    let opts = SqliteConnectOptions::new().filename(db).read_only(true).create_if_missing(false);
    SqliteConnection::connect_with(&opts).await
}

/// The conversation that conversation `id`, kept in database `db`, was forked from. Its
/// `parent_references` name the conversations its steps were copied from: its own, from a rewind,
/// and the one it was forked from, newest last.
async fn forked_from(db: &Path, id: &str) -> Option<SessionId> {
    let mut conn = connect(db).await.ok()?;
    let refs = query_as::<Sqlite, (Vec<u8>,)>("SELECT data FROM parent_references ORDER BY idx")
        .fetch_all(&mut conn)
        .await;
    let _ = conn.close().await;
    refs.ok()?
        .iter()
        .filter_map(|(data,)| referenced_conversation(data))
        .rfind(|from| from != id)
        .map(SessionId::from)
}

/// The conversation a `parent_references` entry names: its field 6, a string.
fn referenced_conversation(mut data: &[u8]) -> Option<String> {
    fn varint(data: &mut &[u8]) -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = data.split_first()?;
            *data = rest;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }
    while !data.is_empty() {
        let key = varint(&mut data)?;
        let (field, wire) = (key >> 3, key & 7);
        match wire {
            0 => {
                varint(&mut data)?;
            }
            1 => data = data.get(8..)?,
            2 => {
                let len = usize::try_from(varint(&mut data)?).ok()?;
                let (bytes, rest) = (data.get(..len)?, data.get(len..)?);
                data = rest;
                if field == 6 {
                    return std::str::from_utf8(bytes).ok().map(str::to_owned);
                }
            }
            5 => data = data.get(4..)?,
            _ => return None,
        }
    }
    None
}

/// One line of `transcript_full.jsonl`.
#[derive(Debug, Deserialize)]
struct Step {
    step_index: u64,
    #[serde(default)]
    source: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    created_at: Option<Timestamp>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    cache_read_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    tool_calls: Vec<Call>,
}

#[derive(Debug, Deserialize)]
struct Call {
    name: String,
    #[serde(default)]
    args: Value,
}

/// What a prompt says: the text agy wraps in `<USER_REQUEST>`, without the metadata it adds.
fn request(content: &str) -> &str {
    content
        .split_once("<USER_REQUEST>")
        .and_then(|(_, rest)| rest.split_once("</USER_REQUEST>"))
        .map_or(content, |(request, _)| request)
        .trim()
}

/// A tool's output, without the `Created At:` and `Completed At:` lines agy puts first.
fn output(content: &str) -> &str {
    let mut rest = content;
    while let Some((line, after)) = rest.split_once('\n') {
        if !(line.starts_with("Created At: ") || line.starts_with("Completed At: ")) {
            break;
        }
        rest = after;
    }
    rest
}

/// Whether tool output begins with a non-zero exit status from `run_command`.
fn command_failed(out: &str) -> bool {
    let first_line = out.lines().next().unwrap_or_default().trim();
    let Some(code) = first_line
        .strip_prefix("Command exited with code ")
        .and_then(|rest| rest.strip_suffix('.'))
    else {
        return false;
    };
    code.parse::<i32>().is_ok_and(|n| n != 0)
}

/// The background task id in a running-tool notice (`Tool is running as a background task with
/// task id: <id>`).
fn background_task_id(content: &str) -> Option<&str> {
    content
        .lines()
        .find_map(|line| line.strip_prefix("Tool is running as a background task with task id: "))
        .map(str::trim)
        .filter(|id| !id.is_empty())
}

/// The task id and result body of a background-task completion system message.
fn task_completion(content: &str) -> Option<(&str, &str)> {
    let (_, after) = content.split_once("Task id \"")?;
    let (task_id, rest) = after.split_once("\" finished with result:\n")?;
    let body = rest.split_once("</SYSTEM_MESSAGE>").map_or(rest, |(body, _)| body).trim_end();
    (!task_id.is_empty()).then_some((task_id, body))
}

/// The sender and body of a message another conversation sent this one (`[Message] ...
/// sender=<conversation> priority=... content=<body>`): a subagent's task from the conversation
/// that started it, or a subagent's report back. A background task's sender is
/// `<conversation>/task-<n>`, and agy's own is `system`: neither is one.
fn agent_message(content: &str) -> Option<(&str, &str)> {
    let (_, after) = content.split_once("[Message] ")?;
    let (header, body) = after.split_once(" content=")?;
    let sender = header.split(' ').find_map(|field| field.strip_prefix("sender="))?;
    if uuid::Uuid::try_parse(sender).is_err() {
        return None;
    }
    let body = body.trim_end();
    let body = body.strip_suffix("</SYSTEM_MESSAGE>").unwrap_or(body).trim();
    Some((sender, body))
}

/// A message from another conversation (see [`agent_message`]) as a row. The task that opens a
/// subagent, its first step, is its prompt, as a Codex subagent's is. Agy can name the parent only
/// after the first step lands, so the first step counts whoever sent it. Anything else another
/// agent sent, such as a subagent's report, is the assistant's, as Codex hands it to the model.
fn agent_row(sender: &str, body: &str, first: bool, meta: &Meta) -> (Role, Vec<Content>) {
    let from_parent = meta.parent.as_ref().is_some_and(|(parent, _)| parent.as_ref() == sender);
    let role = if first || from_parent {
        Role::User
    } else {
        Role::Assistant
    };
    (role, vec![Content::Text(body.to_owned())])
}

/// The `step_index` of the first complete JSONL line in `bytes`, if any.
fn first_step_index(bytes: &[u8]) -> Option<u64> {
    #[derive(Deserialize)]
    struct IndexOnly {
        step_index: u64,
    }
    let line = bytes.split(|&b| b == b'\n').next()?;
    serde_json::from_slice::<IndexOnly>(line).ok().map(|s| s.step_index)
}

/// Steps copied into a native `/fork`'s `conversations/<id>.db` before its transcript begins.
struct Inherited {
    rows: Vec<AntigravityMessage>,
    steps: Vec<(u64, String)>,
}

/// Read steps `idx < before_step` from a native fork's conversation database `db`.
async fn inherited_steps(db: &Path, before_step: u64, meta: &Arc<Meta>) -> Inherited {
    let empty = Inherited {
        rows: Vec::new(),
        steps: Vec::new(),
    };
    let Ok(before) = i64::try_from(before_step) else {
        return empty;
    };
    let Ok(mut conn) = connect(db).await else {
        return empty;
    };
    let raw = query_as::<Sqlite, (i64, Vec<u8>)>(
        "SELECT idx, step_payload FROM steps WHERE idx < ?1 ORDER BY idx",
    )
    .bind(before)
    .fetch_all(&mut conn)
    .await;
    let _ = conn.close().await;
    let Ok(raw) = raw else {
        return empty;
    };
    let mut reader = Reader::default();
    let mut rows = Vec::new();
    let mut steps = Vec::new();
    for (idx, payload) in raw {
        let Ok(index) = u64::try_from(idx) else {
            continue;
        };
        let Ok(proto) = pb::Step::decode(payload.as_slice()) else {
            continue;
        };
        let id = format!("{index}-{:016x}", xxh3_64(&payload));
        if let Some(row) = reader.proto_row(&id, index, proto, meta) {
            steps.push((index, row.id.clone()));
            rows.push(row);
        } else if let Some(Some(prev)) = reader.latest.get(&index) {
            steps.push((index, prev.clone()));
        }
    }
    Inherited { rows, steps }
}

fn proto_timestamp(ts: Option<pb::Timestamp>) -> Option<Timestamp> {
    let ts = ts?;
    Timestamp::new(ts.seconds, ts.nanos).ok()
}

/// A tool call awaiting its output, with whether it is a shell `run_command` call.
#[derive(Debug, Clone)]
struct PendingCall {
    id: ToolCallId,
    is_run_command: bool,
}

/// Turns transcript lines into rows, in order: what each row goes on from, and which calls
/// await their output.
#[derive(Debug, Default)]
struct Reader {
    /// The newest row of each step index, which the next step goes on from.
    latest: HashMap<u64, Option<String>>,
    /// The calls of the last model response whose output hasn't been read yet, in call order.
    pending: VecDeque<PendingCall>,
    /// Background task ids awaiting their completion system message, mapped to their tool call.
    tasks: HashMap<String, PendingCall>,
}

impl Reader {
    /// Steps atuin wrote go on from the rows they were written from.
    fn seed(&mut self, sidecar: Option<&Sidecar>) {
        for (index, row) in sidecar.into_iter().flat_map(|s| s.steps.iter()).enumerate() {
            self.latest.insert(index as u64, Some(row.clone()));
        }
    }

    /// Seed step-index parents from inherited database rows.
    fn seed_steps(&mut self, steps: &[(u64, String)]) {
        for (index, row) in steps {
            self.latest.insert(*index, Some(row.clone()));
        }
    }

    /// Decode a protobuf `pb::Step` from a native fork's conversation database into a row.
    fn proto_row(
        &mut self,
        id: &str,
        index: u64,
        proto: pb::Step,
        meta: &Arc<Meta>,
    ) -> Option<AntigravityMessage> {
        let previous = index.checked_sub(1).and_then(|at| self.latest.get(&at)).cloned().flatten();
        let metadata = proto.metadata;
        let created_at = proto_timestamp(metadata.as_ref().and_then(|m| m.created_at.clone()));
        let failed = proto.status == pb::ERROR;
        let (role, content, stop) = match proto.r#type {
            pb::USER_INPUT => {
                self.pending.clear();
                let text = proto
                    .user_input
                    .map(|u| {
                        if u.user_response.is_empty() {
                            u.items.into_iter().map(|i| i.text).collect::<Vec<_>>().join("\n")
                        } else {
                            u.user_response
                        }
                    })
                    .unwrap_or_default();
                (Role::User, vec![Content::Text(request(&text).to_owned())], None)
            }
            pb::PLANNER_RESPONSE => {
                let mut content = Vec::new();
                self.pending.clear();
                if let Some(resp) = proto.planner_response {
                    if !resp.thinking.trim().is_empty() {
                        content.push(Content::Reasoning(resp.thinking));
                    }
                    if !resp.response.trim().is_empty() {
                        content.push(Content::Text(resp.response));
                    }
                    for (n, call) in resp.tool_calls.into_iter().enumerate() {
                        let call_id = ToolCallId::from(if call.id.is_empty() {
                            format!("{id}:{n}")
                        } else {
                            call.id
                        });
                        let is_run_command = call.name == "run_command";
                        self.pending.push_back(PendingCall {
                            id: call_id.clone(),
                            is_run_command,
                        });
                        let input = serde_json::from_str(&call.arguments_json)
                            .unwrap_or(Value::String(call.arguments_json));
                        content.push(Content::ToolUse(ToolUse {
                            id: call_id,
                            name: call.name,
                            input,
                        }));
                    }
                }
                let stop = Some(if self.pending.is_empty() {
                    StopReason::EndTurn
                } else {
                    StopReason::ToolUse
                });
                (Role::Assistant, content, stop)
            }
            pb::SYSTEM_MESSAGE => {
                let text = proto.system_message.map(|s| s.message).unwrap_or_default();
                if let Some((task_id, body)) = task_completion(&text)
                    && let Some(call) = self.tasks.remove(task_id)
                {
                    (
                        Role::Tool,
                        vec![Content::ToolResult(ToolResult {
                            call: call.id,
                            output: Value::String(body.to_owned()),
                            error: failed || (call.is_run_command && command_failed(body)),
                        })],
                        None,
                    )
                } else if let Some((sender, body)) = agent_message(&text) {
                    let (role, content) = agent_row(sender, body, index == 0, meta);
                    (role, content, None)
                } else {
                    (Role::System, vec![Content::Text(text)], None)
                }
            }
            _ => {
                let text =
                    proto.generic.and_then(|g| g.result.map(|r| r.result)).unwrap_or_default();
                let explicit_call = metadata
                    .as_ref()
                    .and_then(|m| m.tool_call.as_ref())
                    .filter(|c| !c.id.is_empty())
                    .map(|c| PendingCall {
                        id: ToolCallId::from(c.id.clone()),
                        is_run_command: c.name == "run_command",
                    });
                let matched_call = if let Some(mut cid) = explicit_call {
                    if let Some(pos) = self.pending.iter().position(|p| p.id == cid.id) {
                        let pending = self.pending.remove(pos).expect("position in bounds");
                        cid.is_run_command |= pending.is_run_command;
                    }
                    Some(cid)
                } else {
                    self.pending.pop_front()
                };
                match matched_call {
                    Some(call) => {
                        if let Some(task_id) = background_task_id(&text) {
                            self.tasks.insert(task_id.to_owned(), call);
                            (Role::System, vec![Content::Text(output(&text).to_owned())], None)
                        } else {
                            let out = output(&text);
                            (
                                Role::Tool,
                                vec![Content::ToolResult(ToolResult {
                                    call: call.id,
                                    output: Value::String(out.to_owned()),
                                    error: failed || (call.is_run_command && command_failed(out)),
                                })],
                                None,
                            )
                        }
                    }
                    None if failed => (Role::Assistant, vec![Content::Error(text)], None),
                    None => (Role::System, vec![Content::Text(text)], None),
                }
            }
        };
        let row = (!content.is_empty()
            && !content.iter().all(|c| matches!(c, Content::Text(t) if t.is_empty())))
        .then(|| AntigravityMessage {
            id: id.to_owned(),
            previous: previous.clone(),
            at: created_at,
            kind: Kind::Row {
                role,
                content,
                model: None,
                usage: None,
                stop,
                git_branch: None,
            },
            meta: Arc::clone(meta),
        });
        self.latest.insert(index, row.as_ref().map_or(previous, |row| Some(row.id.clone())));
        row
    }

    /// The row of transcript line `line`, `None` for a line with nothing to capture.
    fn row(
        &mut self,
        line: &[u8],
        meta: &Arc<Meta>,
        git_branch: Option<&str>,
    ) -> Option<AntigravityMessage> {
        let step: Step = match serde_json::from_slice(line) {
            Ok(step) => step,
            Err(err) => {
                tracing::debug!(%err, "skipping an Antigravity transcript line");
                return None;
            }
        };
        let index = step.step_index;
        let id = format!("{index}-{:016x}", xxh3_64(line));
        let previous = index.checked_sub(1).and_then(|at| self.latest.get(&at)).cloned().flatten();
        let row = self.rows_of(&id, step, meta, previous.clone(), git_branch);
        // A step with no row passes on the one before it.
        self.latest.insert(index, row.as_ref().map_or(previous, |row| Some(row.id.clone())));
        row
    }

    fn rows_of(
        &mut self,
        id: &str,
        step: Step,
        meta: &Arc<Meta>,
        previous: Option<String>,
        git_branch: Option<&str>,
    ) -> Option<AntigravityMessage> {
        let first = step.step_index == 0;
        let text = step.content.as_deref().unwrap_or_default();
        let mut usage = None;
        let mut stop = None;
        let mut model = None;
        let (role, content) = match (step.source.as_str(), step.kind.as_str()) {
            (_, "USER_INPUT") => {
                self.pending.clear();
                (Role::User, vec![Content::Text(request(text).to_owned())])
            }
            (_, "PLANNER_RESPONSE") => {
                let thinking = step.thinking.as_deref().filter(|t| !t.trim().is_empty());
                let mut content: Vec<_> =
                    thinking.map(|t| Content::Reasoning(t.to_owned())).into_iter().collect();
                if !text.trim().is_empty() {
                    content.push(Content::Text(text.to_owned()));
                }
                self.pending.clear();
                for (n, call) in step.tool_calls.into_iter().enumerate() {
                    let call_id = ToolCallId::from(format!("{id}:{n}"));
                    let is_run_command = call.name == "run_command";
                    self.pending.push_back(PendingCall {
                        id: call_id.clone(),
                        is_run_command,
                    });
                    content.push(Content::ToolUse(ToolUse {
                        id: call_id,
                        name: call.name,
                        input: call.args,
                    }));
                }
                stop = Some(if self.pending.is_empty() {
                    StopReason::EndTurn
                } else {
                    StopReason::ToolUse
                });
                model = step.model;
                if step.input_tokens.is_some()
                    || step.output_tokens.is_some()
                    || step.cache_read_tokens.is_some()
                {
                    usage = Some(Usage {
                        input: step.input_tokens,
                        output: step.output_tokens,
                        cache_read: step.cache_read_tokens,
                        cache_write: None,
                        reasoning: None,
                    });
                }
                (Role::Assistant, content)
            }
            ("SYSTEM", _) => {
                if let Some((task_id, body)) = task_completion(text)
                    && let Some(call) = self.tasks.remove(task_id)
                {
                    let failed =
                        step.status == "ERROR" || (call.is_run_command && command_failed(body));
                    (Role::Tool, vec![Content::ToolResult(ToolResult {
                        call: call.id,
                        output: Value::String(body.to_owned()),
                        error: failed,
                    })])
                } else if let Some((sender, body)) = agent_message(text) {
                    agent_row(sender, body, first, meta)
                } else {
                    (Role::System, vec![Content::Text(text.to_owned())])
                }
            }
            (_, kind) => {
                let failed = kind == "ERROR" || step.status == "ERROR";
                match self.pending.pop_front() {
                    Some(call) => {
                        if step.status == "RUNNING"
                            && let Some(task_id) = background_task_id(text)
                        {
                            // Keep the call open for its completion message so capture only
                            // sees one ToolResult per call and preserves unsafe-call checks.
                            self.tasks.insert(task_id.to_owned(), call);
                            (Role::System, vec![Content::Text(output(text).to_owned())])
                        } else {
                            let out = output(text);
                            (Role::Tool, vec![Content::ToolResult(ToolResult {
                                call: call.id,
                                output: Value::String(out.to_owned()),
                                error: failed || (call.is_run_command && command_failed(out)),
                            })])
                        }
                    }
                    None if failed => (Role::Assistant, vec![Content::Error(text.to_owned())]),
                    None => (Role::System, vec![Content::Text(text.to_owned())]),
                }
            }
        };
        if content.is_empty()
            || content.iter().all(|c| matches!(c, Content::Text(t) if t.is_empty()))
        {
            return None;
        }
        Some(AntigravityMessage {
            id: id.to_owned(),
            previous,
            at: step.created_at,
            kind: Kind::Row {
                role,
                content,
                model,
                usage,
                stop,
                git_branch: git_branch.map(str::to_owned),
            },
            meta: Arc::clone(meta),
        })
    }
}

enum ReadChunk {
    /// Bytes appended after `offset`, with the checkpoint line before `offset` verified unchanged.
    Appended(Vec<u8>),
    /// The full file, on initial read or when the transcript changed before `offset`.
    Full(Vec<u8>),
}

/// Read newly appended bytes from `path` after `offset` when `last` still matches the line ending
/// at `offset`, falling back to a full read otherwise.
fn read_transcript(
    path: &Path,
    offset: u64,
    last: Option<Checkpoint>,
    last_line_len: usize,
) -> std::io::Result<ReadChunk> {
    if offset > 0
        && let Some(at) = last
        && at.at == offset
        && last_line_len > 0
        && let Some(line_start) = offset.checked_sub(last_line_len as u64 + 1)
    {
        let mut file = std::fs::File::open(path)?;
        if file.metadata()?.len() >= offset {
            let check_start = line_start.saturating_sub(1);
            let check_len = usize::try_from(offset - check_start).unwrap_or(usize::MAX);
            let mut check = vec![0u8; check_len];
            file.seek(SeekFrom::Start(check_start))?;
            if file.read_exact(&mut check).is_ok() {
                let starts_on_boundary = line_start == 0 || check.first() == Some(&b'\n');
                let line_slice = if line_start == 0 {
                    &check[..]
                } else {
                    &check[1..]
                };
                if starts_on_boundary
                    && let Some(line) = line_slice.strip_suffix(b"\n")
                    && !line.contains(&b'\n')
                    && at.names(line)
                {
                    let mut tail = Vec::new();
                    file.read_to_end(&mut tail)?;
                    return Ok(ReadChunk::Appended(tail));
                }
            }
        }
    }
    std::fs::read(path).map(ReadChunk::Full)
}

/// Whether checkpoint `at` still matches `bytes`: the empty checkpoint at offset 0 matches any
/// transcript, and any other matches the line ending at its offset.
fn checkpoint_matches(bytes: &[u8], at: Checkpoint) -> bool {
    if at.at == 0 {
        at.names(b"")
    } else {
        line_ending_at(bytes, at.at).is_some_and(|line| at.names(line))
    }
}

/// The line of `bytes` ending at `at` (its newline just before `at`), without the newline.
fn line_ending_at(bytes: &[u8], at: u64) -> Option<&[u8]> {
    let at = usize::try_from(at).ok()?;
    let before = bytes.get(..at)?.strip_suffix(b"\n")?;
    let start = before.iter().rposition(|&b| b == b'\n').map_or(0, |n| n + 1);
    Some(&before[start..])
}

#[derive(Debug, Clone)]
pub struct AntigravitySession {
    id: SessionId,
    path: PathBuf,
    changes: Option<watch::Receiver<FileStat>>,
    pool: BlockingPool,
}

impl AntigravitySession {
    /// The conversation whose transcript is `path`, read once as it stands.
    #[must_use]
    pub fn open(id: SessionId, path: PathBuf, pool: BlockingPool) -> Self {
        Self {
            id,
            path,
            changes: None,
            pool,
        }
    }

    /// The conversation's own directory, `brain/<id>/`.
    fn conversation_dir(&self) -> Option<PathBuf> {
        Some(self.path.ancestors().nth(3)?.to_path_buf())
    }

    /// agy's app data directory, three levels above the conversation's `brain/<id>/`.
    fn app_dir(&self) -> Option<PathBuf> {
        Some(self.path.ancestors().nth(5)?.to_path_buf())
    }

    fn messages_at(
        self,
        from: Option<Checkpoint>,
    ) -> impl Stream<Item = Result<(Checkpoint, AntigravityMessage), MessageError>> + Send + 'static
    {
        async_stream::stream! {
            let mut changes = self.changes.clone();
            let mut reader = Reader::default();
            // How many times this read started the transcript over: its checkpoints' generation.
            let mut starts = 0u32;
            let mut offset = 0u64;
            let mut last: Option<Checkpoint> = None;
            let mut last_line_len = 0usize;
            let mut resume = from;
            let mut title: Option<String> = None;
            let mut titled = 0u32;
            // Whether this read yielded the prefix rows (atuin's sidecar or a native fork's
            // inherited database steps), which go before every transcript line.
            let mut written = resume.is_some();
            let mut inherited_seeded = false;
            let dir = self.conversation_dir();
            let sidecar = match dir {
                Some(dir) => self.pool.run(move || Sidecar::read(&dir)).await.ok().flatten(),
                None => None,
            };
            let fallback_branch = sidecar.as_ref().and_then(|s| s.git_branch.as_deref());
            reader.seed(sidecar.as_ref());
            loop {
                let path = self.path.clone();
                let chunk = self
                    .pool
                    .run(move || read_transcript(&path, offset, last, last_line_len))
                    .await;
                let chunk = match chunk {
                    Ok(Ok(chunk)) => chunk,
                    // Not yet: agy writes one once it goes on with a conversation atuin wrote.
                    Ok(Err(err)) if err.kind() == std::io::ErrorKind::NotFound => {
                        ReadChunk::Full(Vec::new())
                    }
                    Ok(Err(err)) => {
                        tracing::warn!(path = %self.path.display(), %err, "can't read an Antigravity transcript");
                        yield Err(MessageError::Incomplete);
                        break;
                    }
                    Err(cancelled) => {
                        tracing::warn!(path = %self.path.display(), %cancelled, "can't read an Antigravity transcript");
                        yield Err(MessageError::Incomplete);
                        break;
                    }
                };
                let meta = match self.app_dir() {
                    Some(app) => Meta::read(&app, self.id.as_ref()).await,
                    None => Meta::default(),
                };
                let meta = Arc::new(meta);
                let tail_bytes: Vec<u8> = match chunk {
                    ReadChunk::Appended(tail) => tail,
                    ReadChunk::Full(bytes) => {
                        let mut inherited = None;
                        if sidecar.is_none()
                            && !inherited_seeded
                            && let Some(first) = first_step_index(&bytes)
                            && first > 0
                            && let Some(app) = self.app_dir()
                        {
                            let db = app
                                .joined("conversations")
                                .joined(format!("{}.db", self.id.as_ref()));
                            let loaded = inherited_steps(&db, first, &meta).await;
                            reader.seed_steps(&loaded.steps);
                            inherited_seeded = true;
                            if !loaded.rows.is_empty() {
                                inherited = Some(loaded.rows);
                            }
                        }
                        if let Some(from) = resume.take() {
                            if checkpoint_matches(&bytes, from) {
                                // Read past what was taken already, for what the rows after go on from.
                                let mut at = 0usize;
                                for line in bytes[..usize::try_from(from.at).unwrap_or_default()]
                                    .split_inclusive(|&b| b == b'\n')
                                {
                                    at += line.len();
                                    let stripped = line.strip_suffix(b"\n").unwrap_or(line);
                                    last_line_len = stripped.len();
                                    reader.row(stripped, &meta, fallback_branch);
                                }
                                offset = at as u64;
                                last = Some(from);
                            } else {
                                starts += 1;
                                written = false;
                            }
                        }
                        if let Some(at) = last
                            && !checkpoint_matches(&bytes, at)
                        {
                            tracing::debug!(path = %self.path.display(), "an Antigravity transcript changed under a read; reading it again");
                            starts += 1;
                            reader = Reader::default();
                            reader.seed(sidecar.as_ref());
                            inherited_seeded = false;
                            if sidecar.is_none()
                                && let Some(first) = first_step_index(&bytes)
                                && first > 0
                                && let Some(app) = self.app_dir()
                            {
                                let db = app
                                    .joined("conversations")
                                    .joined(format!("{}.db", self.id.as_ref()));
                                let loaded = inherited_steps(&db, first, &meta).await;
                                reader.seed_steps(&loaded.steps);
                                inherited_seeded = true;
                                if !loaded.rows.is_empty() {
                                    inherited = Some(loaded.rows);
                                }
                            }
                            offset = 0;
                            last = None;
                            last_line_len = 0;
                            title = None;
                            titled = 0;
                            written = false;
                        }
                        if !written {
                            if let Some(sidecar) = &sidecar {
                                written = true;
                                // A checkpoint before every step: a read from it reads them all.
                                let at = Checkpoint { generation: starts, ..Checkpoint::new(0, b"") };
                                last = last.or(Some(at));
                                for row in &sidecar.rows {
                                    yield Ok((
                                        at,
                                        AntigravityMessage::written(row, &meta, fallback_branch),
                                    ));
                                }
                            } else if let Some(rows) = inherited {
                                written = true;
                                let at = Checkpoint { generation: starts, ..Checkpoint::new(0, b"") };
                                last = last.or(Some(at));
                                for row in rows {
                                    yield Ok((at, row));
                                }
                            }
                        }
                        let start = usize::try_from(offset).unwrap_or(usize::MAX);
                        bytes.get(start..).unwrap_or_default().to_vec()
                    }
                };
                let mut end = offset;
                for line in tail_bytes.split_inclusive(|&b| b == b'\n') {
                    let Some(line) = line.strip_suffix(b"\n") else { break };
                    end += line.len() as u64 + 1;
                    let at = Checkpoint { generation: starts, ..Checkpoint::new(end, line) };
                    last = Some(at);
                    last_line_len = line.len();
                    if let Some(row) = reader.row(line, &meta, fallback_branch) {
                        yield Ok((at, row));
                    }
                }
                offset = end;
                let current = meta.title.clone().or_else(|| sidecar.as_ref()?.title.clone());
                if current != title
                    && let Some(at) = last
                    && let Some(text) = current
                {
                    let change = TitleChange::new(TitleSource::Generated, &text);
                    yield Ok((at, AntigravityMessage::title_row(change, titled, &meta)));
                    titled += 1;
                    title = Some(text);
                }
                let Some(wake) = changes.as_mut() else { break };
                if wake.changed().await.is_err() {
                    // The file is gone: what changed since it was last read is read once more.
                    changes = None;
                }
            }
        }
    }
}

impl Session for AntigravitySession {
    type Message = AntigravityMessage;

    fn id(&self) -> SessionId {
        self.id.clone()
    }

    fn messages_from(
        self,
        from: Option<Checkpoint>,
    ) -> impl Stream<Item = Result<(Checkpoint, AntigravityMessage), MessageError>> + Send + 'static
    {
        self.messages_at(from)
    }

    fn read(
        &self,
    ) -> impl Stream<Item = Result<AntigravityMessage, MessageError>> + Send + 'static {
        Self {
            changes: None,
            ..self.clone()
        }
        .messages_at(None)
        .map(|item| item.map(|(_, message)| message))
    }

    async fn changed_after(mut self, since: SystemTime) -> Option<Self> {
        modified_after(self.changes.as_mut(), since).await?;
        Some(self)
    }
}

#[derive(Debug, Clone)]
enum Kind {
    Row {
        role: Role,
        content: Vec<Content>,
        model: Option<String>,
        usage: Option<Usage>,
        stop: Option<StopReason>,
        git_branch: Option<String>,
    },
    Title(TitleChange),
}

/// One row of an Antigravity conversation: a step, or a title row the reader made.
#[derive(Debug, Clone)]
pub struct AntigravityMessage {
    id: String,
    /// The row this one goes on from.
    previous: Option<String>,
    at: Option<Timestamp>,
    kind: Kind,
    meta: Arc<Meta>,
}

impl AntigravityMessage {
    fn written(row: &WrittenRow, meta: &Arc<Meta>, fallback_branch: Option<&str>) -> Self {
        Self {
            id: row.id.clone(),
            previous: row.parent.clone(),
            at: Some(row.time),
            kind: Kind::Row {
                role: row.role.clone(),
                content: row.content.clone(),
                model: row.model.clone(),
                usage: None,
                stop: row.stop.clone(),
                git_branch: row.git_branch.clone().or_else(|| fallback_branch.map(str::to_owned)),
            },
            meta: Arc::clone(meta),
        }
    }

    fn title_row(change: TitleChange, nth: u32, meta: &Meta) -> Self {
        let mut keyed = change.text.as_deref().unwrap_or_default().as_bytes().to_vec();
        keyed.extend_from_slice(&nth.to_le_bytes());
        Self {
            id: format!("{SYNTHETIC}title-{:016x}", xxh3_64(&keyed)),
            previous: None,
            at: None,
            kind: Kind::Title(change),
            meta: Arc::new(Meta {
                parent: meta.parent.clone(),
                ..Meta::default()
            }),
        }
    }
}

impl Message for AntigravityMessage {
    fn id(&self) -> Option<MessageId> {
        Some(MessageId::from(self.id.clone()))
    }

    fn role(&self) -> Role {
        match &self.kind {
            Kind::Row { role, .. } => role.clone(),
            Kind::Title(_) => Role::Other(TITLE_ROW.to_owned()),
        }
    }

    fn timestamp(&self) -> Option<Timestamp> {
        self.at
    }

    fn content(&self) -> Vec<Content> {
        match &self.kind {
            Kind::Row { content, .. } => content.clone(),
            Kind::Title(_) => Vec::new(),
        }
    }

    fn model(&self) -> Option<String> {
        match &self.kind {
            Kind::Row { model, .. } => model.clone(),
            Kind::Title(_) => None,
        }
    }

    fn usage(&self) -> Option<Usage> {
        match &self.kind {
            Kind::Row { usage, .. } => *usage,
            Kind::Title(_) => None,
        }
    }

    fn stop_reason(&self) -> Option<StopReason> {
        match &self.kind {
            Kind::Row { stop, .. } => stop.clone(),
            Kind::Title(_) => None,
        }
    }

    fn turn_id(&self) -> Option<String> {
        self.usage().map(|_| self.id.clone())
    }

    fn cwd(&self) -> Option<PathBuf> {
        self.meta.cwd.clone()
    }

    fn git_branch(&self) -> Option<String> {
        match &self.kind {
            Kind::Row { git_branch, .. } => git_branch.clone(),
            Kind::Title(_) => None,
        }
    }

    fn parent_id(&self) -> Option<MessageId> {
        self.previous.clone().map(MessageId::from)
    }

    fn parent_session(&self) -> Option<SessionId> {
        self.meta.parent.as_ref().map(|(id, _)| id.clone())
    }

    fn parent_kind(&self) -> Option<ParentKind> {
        self.meta.parent.as_ref().map(|(_, kind)| *kind)
    }

    fn title(&self) -> Option<TitleChange> {
        match &self.kind {
            Kind::Title(change) => Some(change.clone()),
            Kind::Row { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests;
