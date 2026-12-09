//! Grok Build's agent-host sessions, which its unified builds (2.0 on) keep:
//! `$GROK_HOME/agent-host/sessions/<session>/session.sqlite` (see [`store`]).
//!
//! What shapes this reader:
//!
//! - **A message is known by its blob.** Blobs are content-addressed and never rewritten, so a
//!   message's id is its blob's (a blob the list holds twice gets `-<n>` after its first).
//! - **The list only grows**, a step at a time. A checkpoint is a message's place in the list and
//!   its blob, and a read resumes after that blob wherever it now is; only a list that no longer
//!   holds it (a rewound or summarised session) is read again from its start.
//! - **Times are in the turns.** The message JSON has none: a prompt's time is its turn's, by
//!   request id; a reply's the first of its steps (thinking, text, calls); a tool result's when
//!   its call finished.
//! - **A session the older builds wrote is copied, under the same id, when a unified build
//!   resumes it**, and its transcript is left as it was. Atuin reads such a session as one: its
//!   transcript, then what the copy holds past what it copied (matched by what both copies say).

pub mod store;
pub mod write;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use futures::{Stream, StreamExt};
use jiff::Timestamp;
use serde_json::Value;
use tokio::sync::watch;

use self::store::{BlobId, Snapshot, StoreError, Timing, TurnCache};
use super::session::{GrokMessage, GrokRecord, GrokSummary, usage_of};
use crate::db::sqlite::TransientResultCode;
use crate::fs::tree_watcher::TreeWatcher;
use crate::harnesstools::resume;
use crate::harnesstools::session::model::{
    Content, MessageId, ParentKind, Role, StopReason, TitleChange, TitleSource, ToolCallId,
    ToolResult, ToolUse, Usage,
};
use crate::harnesstools::session::{
    Checkpoint, FilePatch, Message, MessageError, Patch, SessionId,
};
use crate::path::{AbsPathBuf, PathBufExt as _};

/// The file a session's store is.
pub(crate) const STORE: &str = "session.sqlite";
/// Its write-ahead log, where Grok Build's writes land first.
const WAL: &str = "session.sqlite-wal";
/// How a compaction's summary starts, in the user message that replaces what it summarised.
const COMPACTION_SUMMARY: &str = "[Previous conversation summary]:";
/// The agent host daemon's own records, beside the sessions' directory.
const DAEMON_DATA: &str = "data.sqlite";
/// Each turn's usage, beside the store: written once the turn ends.
const USAGE: &str = "usage.json";

/// How long a live read waits, at most, for a turn's usage when its reply is the newest message:
/// Grok Build writes it once the turn ends.
const TURN_END_POLL: Duration = Duration::from_millis(50);
const TURN_END_POLLS: u32 = 20;

/// Where checkpoints of the store's messages start: past every offset of a transcript, so the
/// positions of a session read as its transcript and then its copy only grow.
pub(crate) const BASE: u64 = 1 << 48;

/// Grok Build's agent-host sessions directory: `$GROK_HOME/agent-host/sessions`.
pub(crate) fn default_root() -> PathBuf {
    super::home().joined("agent-host").joined("sessions")
}

/// The lock the process that has session `id` open holds a `flock` on.
pub(crate) fn writer_lock(id: &str) -> PathBuf {
    super::home().joined("agent-host").joined("session-writers").joined(format!("{id}.lock"))
}

/// The store of session `id` under `root`, when it is there.
pub(crate) fn locate(root: &Path, id: &str) -> Option<PathBuf> {
    resume::is_plain_name(id).then(|| root.join(id).joined(STORE)).filter(|path| path.is_file())
}

/// The session id of the store at `path`: the name of its directory.
pub(crate) fn session_id(path: &Path) -> Option<SessionId> {
    let dir = path.parent()?.file_name()?.to_str()?;
    resume::is_plain_name(dir).then(|| SessionId::from(dir.to_owned()))
}

/// Whether `path`, under `root`, is one of the files a session's changes show in.
pub(crate) fn is_store_file(root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    let mut parts = relative.components();
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some(_), Some(file), None) if file.as_os_str() == STORE || file.as_os_str() == WAL
    )
}

/// What a session's files last looked like, as its watchers report it: the latest modification
/// time of its store and log. Changes each time either changes.
pub(crate) type Changes = watch::Receiver<Option<SystemTime>>;

/// A session's store, and the changes to it a live read waits on.
#[derive(Debug, Clone)]
pub(crate) struct HostStore {
    pub path: PathBuf,
    pub changes: Option<Changes>,
}

/// How long the sessions directory is waited for, between looks, when it isn't there yet.
const ROOT_WAIT: Duration = Duration::from_secs(5);

/// Each session's store under `root` (once it is there), once, with the changes to it and to its
/// log merged into one signal: Grok Build's writes land in the log, and in the store when the log
/// is checkpointed.
pub(crate) fn watch(
    root: PathBuf,
) -> impl Stream<Item = Result<(SessionId, HostStore), crate::harnesstools::session::WatchError>>
+ Send
+ 'static {
    async_stream::stream! {
        while !root.is_dir() {
            tokio::time::sleep(ROOT_WAIT).await;
        }
        // Events name files by their canonical paths (`/private/var/...` on macOS).
        let root = AbsPathBuf::canonicalize(&root).map_or(root, PathBuf::from);
        let filter_root = root.clone();
        let files = TreeWatcher::builder()
            .filter(move |path| is_store_file(&filter_root, path))
            .watch(&root);
        let mut files = match files {
            Ok(files) => files,
            Err(err) => {
                yield Err(err.into());
                return;
            }
        };
        let mut hubs: HashMap<PathBuf, watch::Sender<Option<SystemTime>>> = HashMap::new();
        // Each file's watcher, forwarding its changes to its session's hub; a store's returns its
        // session's directory once the store is gone.
        let mut forwarders = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                file = files.next() => {
                    let Some(file) = file else { break };
                    let (path, mut stat) = file.into_parts();
                    let Some(dir) = path.parent().map(Path::to_path_buf) else { continue };
                    let is_store = path.file_name().is_some_and(|n| n == STORE);
                    let hub = hubs
                        .entry(dir.clone())
                        .or_insert_with(|| watch::channel(None).0)
                        .clone();
                    hub.send_if_modified(|seen| newer(seen, stat.borrow_and_update().modified()));
                    if is_store && let Some(id) = session_id(&path) {
                        yield Ok((id, HostStore { path: path.to_path_buf(), changes: Some(hub.subscribe()) }));
                    }
                    forwarders.spawn(async move {
                        while stat.changed().await.is_ok() {
                            let modified = stat.borrow_and_update().modified();
                            hub.send_modify(|seen| {
                                newer(seen, modified);
                            });
                        }
                        is_store.then_some(dir)
                    });
                }
                Some(done) = forwarders.join_next(), if !forwarders.is_empty() => {
                    if let Ok(Some(dir)) = done {
                        hubs.remove(&dir);
                    }
                }
            }
        }
    }
}

/// Move `seen` on to `modified` if that is later (or the first), saying whether it moved; a
/// change with no time moves it too, so it still wakes the session.
fn newer(seen: &mut Option<SystemTime>, modified: Option<SystemTime>) -> bool {
    match (modified, *seen) {
        (Some(at), Some(was)) if at <= was => false,
        (Some(at), _) => {
            *seen = Some(at);
            true
        }
        (None, _) => true,
    }
}

/// Where a read is in a session's list: just past the `at`th message, whose blob it was, in the
/// turn `prompt` began. A turn that replaces a rewound one can end on a blob the rewound one ended
/// on too, but not on its prompt, whose request is its own.
#[derive(Debug, Clone, Copy)]
struct Position {
    at: usize,
    blob: Option<BlobId>,
    digest: Option<u64>,
    prompt: Option<BlobId>,
}

impl Position {
    fn from_checkpoint(from: Checkpoint) -> Self {
        Self {
            at: usize::try_from(from.at.saturating_sub(BASE)).unwrap_or(usize::MAX),
            blob: None,
            digest: Some(from.digest),
            prompt: None,
        }
    }

    fn names(&self, id: &BlobId) -> bool {
        match (self.blob, self.digest) {
            (Some(blob), _) => blob == *id,
            (None, Some(digest)) => xxhash_rust::xxh3::xxh3_64(store::hex(id).as_bytes()) == digest,
            (None, None) => false,
        }
    }

    /// Where to read `list` from: just past this position's blob, where it is now; `None` when
    /// the list no longer holds it.
    fn start(&self, list: &[BlobId]) -> Option<usize> {
        if self.at == 0 {
            return Some(0);
        }
        let turn = |at: usize| self.prompt.is_none_or(|prompt| list[..at].contains(&prompt));
        if self.at <= list.len() && self.names(&list[self.at - 1]) && turn(self.at) {
            return Some(self.at);
        }
        list.iter().rposition(|id| self.names(id)).map(|i| i + 1).filter(|at| turn(*at))
    }
}

/// The checkpoint just past the message at `index` of a list, whose blob is `id`.
fn checkpoint(index: usize, id: &BlobId) -> Checkpoint {
    Checkpoint::new(BASE + index as u64 + 1, store::hex(id).as_bytes())
}

/// One read of a session: its snapshot from where the read starts (and whether it lost its
/// place), and the turn cache it updated.
async fn read_store(
    path: PathBuf,
    from: Option<Position>,
    want_request: bool,
    mut cache: TurnCache,
) -> (Result<Option<(Snapshot, usize, bool)>, StoreError>, TurnCache) {
    // In a task of its own: a consumer that stops polling must not hold the database open.
    let task = tokio::spawn(async move {
        let result = async {
            use sqlx::Connection as _;
            let mut conn = store::connect_read(&path).await?;
            let mut start = (0, false);
            let snapshot = store::snapshot(
                &mut conn,
                |root| {
                    let found = from.map_or(Some(0), |p| p.start(&root.messages));
                    start = (found.unwrap_or(0), from.is_some() && found.is_none());
                    start.0
                },
                want_request,
                &mut cache,
            )
            .await;
            let _ = conn.close().await;
            Ok::<_, StoreError>(snapshot?.map(|s| (s, start.0, start.1)))
        }
        .await;
        (result, cache)
    });
    match task.await {
        Ok(done) => done,
        Err(err) => (
            Err(StoreError::Missing(format!("(the read did not finish: {err})"))),
            TurnCache::default(),
        ),
    }
}

fn transient(err: &StoreError) -> bool {
    match err {
        StoreError::Sqlite(e) => TransientResultCode::from_error(e).is_some(),
        _ => false,
    }
}

/// How long a read that hit a busy database waits before trying again, when nothing changes.
const RETRY: Duration = Duration::from_secs(2);

/// Where a read of a store starts.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Start {
    /// Just past the message a checkpoint of the store names.
    Resume(Checkpoint),
    /// From the start, past what the session's transcript already holds (`keys`, see
    /// [`transcript_keys`]); its rows before the first message take `safe` as their checkpoint.
    Fresh {
        safe: Checkpoint,
    },
}

/// What a session's transcript says that the agent host's copy of it says too (see
/// [`transcript_keys`]), and the id of its last message, which what follows the copy follows.
#[derive(Debug, Clone, Default)]
pub(crate) struct Copied {
    pub keys: Vec<String>,
    pub last: Option<String>,
}

/// The messages of session `id` in its store, from `start`, each with the checkpoint just past
/// it; following the store when it has changes to wait on. A read with no transcript before it
/// (`copied` is `None`) begins with the session's metadata row. `generation` is the read of the
/// session the store's messages belong to.
pub(crate) fn read(
    id: SessionId,
    host: HostStore,
    start: Start,
    copied: Option<Copied>,
    mut generation: u32,
) -> impl Stream<Item = Result<(Checkpoint, GrokRecord), MessageError>> + Send + 'static {
    async_stream::stream! {
        let HostStore { path, mut changes } = host;
        let (mut position, mut safe, mut skip) = match start {
            Start::Resume(from) => (Some(Position::from_checkpoint(from)), from, false),
            Start::Fresh { safe } => (None, safe, true),
        };
        let mut cache = TurnCache::default();
        // The turns whose usage a reply read took.
        let mut taken = std::collections::HashSet::new();
        let mut titled: Option<String> = None;
        let mut header = copied.is_none() && matches!(start, Start::Fresh { .. });
        // The time of the last message read, which one with none of its own takes.
        let mut prev = None;
        // The messages read, and the one the next message not read before follows (see
        // [`Rejoin`]).
        let mut rejoin = Rejoin::default();
        // Whether the read is past a copy of the transcript with nothing read after it yet.
        let mut past_copy = false;
        // The request id of the turn being read: of the last prompt read.
        let mut request: Option<String> = None;
        // The prompt of the turn being read, as far as the read has seen it.
        let mut prompt: Option<BlobId> = None;
        loop {
            let (result, kept) = read_store(path.clone(), position, request.is_none(), cache).await;
            cache = kept;
            let mut retry = false;
            match result {
                Ok(Some((snapshot, mut from, over))) => {
                    if over {
                        tracing::debug!(
                            store = %path.display(),
                            "the session no longer holds the message its checkpoint names; reading it from the start"
                        );
                        generation = generation.wrapping_add(1);
                        safe = Checkpoint { generation, ..Checkpoint::new(0, b"") };
                        titled = None;
                        prev = None;
                        taken.clear();
                        request = None;
                        prompt = None;
                        past_copy = false;
                        skip = true;
                        header = copied.is_none();
                    }
                    let list = &snapshot.root.messages;
                    // Once it holds a message: a session opened and left before its first prompt
                    // is no thread.
                    if header && !list.is_empty() {
                        header = false;
                        let summary = GrokSummary {
                            present: true,
                            cwd: snapshot.root.workspace.clone(),
                            created_at: ms(snapshot.meta.created_ms.or(snapshot.root.started_ms)),
                            parent: spawned_by(&path, id.as_ref()).await.map(|p| (p, ParentKind::Subagent)),
                            ..GrokSummary::default()
                        };
                        yield Ok((safe, GrokRecord::Transcript(GrokMessage::session_meta(id.as_ref(), &summary))));
                    }
                    if std::mem::take(&mut skip) && let Some(copied) = &copied {
                        from = from.max(migrated_prefix(&snapshot, &copied.keys));
                        if from > 0 {
                            past_copy = true;
                            position = Some(Position { at: from, blob: Some(list[from - 1]), digest: None, prompt: None });
                            if rejoin.read.is_empty() {
                                rejoin.link.clone_from(&copied.last);
                            }
                        }
                    }
                    // A read resumed past a checkpoint follows on from the message before it, and
                    // one past a copy of the transcript from the transcript's last line, which
                    // capture read just before, however many reads of the store later.
                    rejoin.compacting = false;
                    // A read starting mid-turn (past a copy of the transcript, say) takes the
                    // turn's request from its prompt before `from`.
                    if request.is_none() {
                        request = list[..from]
                            .iter()
                            .rev()
                            .find_map(|id| store::prompt_request(snapshot.messages.get(id)?))
                            .or_else(|| snapshot.request.clone());
                    }
                    if rejoin.read.is_empty() && from > 0 && !past_copy {
                        let before = snapshot.messages.get(&list[from - 1]);
                        let json = before.and_then(|b| serde_json::from_slice::<Value>(b).ok());
                        rejoin.link = Some(json.as_ref().and_then(written_id).map_or_else(
                            || message_id(list, from - 1, request.as_deref()),
                            str::to_owned,
                        ));
                    }
                    let session = Session::new(&snapshot);
                    let mut turns = read_usage(&path).await;
                    for index in from..list.len() {
                        let blob_id = list[index];
                        let Some(blob) = snapshot.messages.get(&blob_id) else {
                            tracing::warn!(
                                store = %path.display(),
                                blob = %store::hex(&blob_id),
                                "a message of the session is missing from its store"
                            );
                            yield Err(MessageError::Incomplete);
                            break;
                        };
                        let at = Checkpoint { generation, ..checkpoint(index, &blob_id) };
                        if store::prompt_request(blob).is_some() {
                            prompt = Some(blob_id);
                        }
                        position = Some(Position { at: index + 1, blob: Some(blob_id), digest: None, prompt });
                        safe = at;
                        match serde_json::from_slice::<Value>(blob) {
                            Ok(json) => {
                                if let Some(prompted) = store::prompt_request(blob) {
                                    request = Some(prompted);
                                }
                                let turn = request.as_deref().unwrap_or_default();
                                let mut message = session.message(&json, index, list, turn, prev);
                                rejoin.line(&mut message);
                                prev = message.at_ms;
                                if message.ends_turn() {
                                    let mut polls = 0;
                                    message.usage = turn_usage(&message, turn, &turns, &taken);
                                    // The newest reply of a live read waits a moment for its turn's
                                    // usage.
                                    while message.usage.is_none()
                                        && changes.is_some()
                                        && index + 1 == list.len()
                                        && polls < TURN_END_POLLS
                                    {
                                        polls += 1;
                                        tokio::time::sleep(TURN_END_POLL).await;
                                        turns = read_usage(&path).await;
                                        message.usage = turn_usage(&message, turn, &turns, &taken);
                                    }
                                    taken.extend(message.usage.as_ref().map(|(_, id)| id.clone()));
                                }
                                yield Ok((at, GrokRecord::Host(message)));
                            }
                            Err(err) => yield Err(MessageError::Json(err)),
                        }
                    }
                    // Its title, after the messages so far, whenever it changes.
                    if let Some(title) = snapshot.meta.title.as_deref()
                        && titled.as_deref() != Some(title)
                    {
                        titled = Some(title.to_owned());
                        let change = TitleChange::new(TitleSource::Generated, title);
                        let at = ms(prev.or(snapshot.meta.created_ms));
                        yield Ok((safe, GrokRecord::Transcript(GrokMessage::title_info(id.as_ref(), change, at))));
                    }
                }
                // Grok Build hasn't written the session yet.
                Ok(None) => {}
                Err(err) if transient(&err) => retry = true,
                // Read again once the session changes.
                Err(err) => {
                    tracing::warn!(store = %path.display(), %err, "cannot read a Grok Build session");
                    yield Err(MessageError::Incomplete);
                }
            }
            let Some(changes) = changes.as_mut() else { break };
            if retry {
                tokio::select! {
                    changed = changes.changed() => if changed.is_err() { break },
                    () = tokio::time::sleep(RETRY) => {}
                }
            } else if changes.changed().await.is_err() {
                break;
            }
        }
    }
}

/// Wait until the store has changed after `since` (at once without a watch).
pub(crate) async fn changed_after(changes: Option<&mut Changes>, since: SystemTime) -> Option<()> {
    // File times come from a coarser clock than `since`.
    const SLACK: Duration = Duration::from_secs(2);
    let Some(changes) = changes else {
        return Some(());
    };
    let since = since.checked_sub(SLACK).unwrap_or(since);
    changes.wait_for(|seen| seen.is_none_or(|at| at >= since)).await.ok().map(drop)
}

/// The session that spawned subagent `id`, whose store is `store`: the agent host's daemon keeps
/// each subagent's id under its parent's (`agentHostDaemon:subagentChild:<parent>:<call>`) in
/// `agent-host/data.sqlite`.
async fn spawned_by(store: &Path, id: &str) -> Option<SessionId> {
    use sqlx::Connection as _;
    let data = store.parent()?.parent()?.parent()?.join(DAEMON_DATA);
    if !data.is_file() {
        return None;
    }
    let mut conn = store::connect_read(&data).await.ok()?;
    let key: Option<String> = crate::db::query_scalar(
        "SELECT key FROM ItemTable WHERE key LIKE 'agentHostDaemon:subagentChild:%' AND value = ?",
    )
    .bind(serde_json::to_string(id).ok()?)
    .fetch_optional(&mut conn)
    .await
    .ok()
    .flatten();
    let _ = conn.close().await;
    let parent = key?.strip_prefix("agentHostDaemon:subagentChild:")?.split(':').next()?.to_owned();
    resume::is_plain_name(&parent).then(|| SessionId::from(parent))
}

/// Each turn of the session whose store is `store` that has ended, as `usage.json` beside it
/// says: when it ended (ms), its id, and what it used; first ended first.
async fn read_usage(store: &Path) -> Vec<(i64, String, Usage)> {
    let Ok(raw) = tokio::fs::read(store.with_file_name(USAGE)).await else {
        return Vec::new();
    };
    let Ok(json) = serde_json::from_slice::<Value>(&raw) else {
        return Vec::new();
    };
    let mut turns: Vec<(i64, String, Usage)> = json["turns"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|turn| {
            let ended = turn["endedAt"].as_str()?.parse::<Timestamp>().ok()?.as_millisecond();
            Some((ended, turn["turnId"].as_str()?.to_owned(), usage_of(turn)))
        })
        .collect();
    turns.sort_by_key(|(ended, _, _)| *ended);
    turns
}

/// The usage of the turn the reply `message` ends, from `turns` (see [`read_usage`]): its
/// turn's, which `usage.json` names by the turn's request (`request`). With no request, the first
/// turn to end once the reply was given that no reply read before took.
fn turn_usage(
    message: &HostMessage,
    request: &str,
    turns: &[(i64, String, Usage)],
    taken: &std::collections::HashSet<String>,
) -> Option<(Usage, String)> {
    // A turn ends a moment after its reply is stamped, but the two come from different clocks.
    const SLACK_MS: i64 = 1_000;
    let found = if request.is_empty() {
        let at = message.at_ms?;
        turns.iter().find(|(ended, id, _)| *ended + SLACK_MS >= at && !taken.contains(id))
    } else {
        turns.iter().find(|(_, id, _)| id == request && !taken.contains(id))
    };
    found.map(|(_, id, usage)| (*usage, id.clone()))
}

fn ms(at: Option<i64>) -> Option<Timestamp> {
    Timestamp::from_millisecond(at?).ok()
}

/// What the messages of a session's transcript say, in order, as a copy of them in the store
/// says it too: each call's id, each prompt, each reply's text. What Grok Build rewrites as it
/// copies (its system prompt, the context it sends as prompts) says nothing.
pub(crate) fn transcript_keys(lines: impl IntoIterator<Item = GrokMessage>) -> Vec<String> {
    let mut keys = Vec::new();
    for line in lines {
        keys.extend(line.copy_keys());
    }
    keys
}

/// What the store's message `json` says that its transcript's copy would say too (see
/// [`transcript_keys`]).
fn store_keys(json: &Value) -> Vec<String> {
    let role = json["role"].as_str().unwrap_or_default();
    let parts: Vec<Value> = match &json["content"] {
        Value::String(text) => vec![serde_json::json!({"type": "text", "text": text})],
        Value::Array(parts) => parts.clone(),
        _ => Vec::new(),
    };
    let mut keys = Vec::new();
    for part in &parts {
        match (role, part["type"].as_str()) {
            ("user", Some("text")) => {
                keys.extend(part["text"].as_str().and_then(user_query).map(prompt_key));
            }
            ("assistant", Some("text")) => {
                keys.extend(part["text"].as_str().filter(|t| !t.trim().is_empty()).map(text_key));
            }
            ("assistant", Some("tool-call")) | ("tool", Some("tool-result")) => {
                keys.extend(part["toolCallId"].as_str().map(call_key));
            }
            _ => {}
        }
    }
    keys
}

pub(crate) fn prompt_key(query: &str) -> String {
    format!("user:{}", query.trim())
}

pub(crate) fn text_key(text: &str) -> String {
    format!("text:{}", text.trim())
}

pub(crate) fn call_key(id: &str) -> String {
    format!("call:{id}")
}

/// How many of the store's first messages a unified build copied from the session's transcript,
/// whose messages say `keys` (see [`transcript_keys`]): the copy's messages up to the last one
/// whose every key the transcript holds past the message before it. The copy folds lines
/// together (a reply's reasoning, the results of calls made at once), so its count says nothing.
/// `0` for a session the store did not copy.
fn migrated_prefix(snapshot: &Snapshot, keys: &[String]) -> usize {
    if !snapshot.meta.migrated() {
        return 0;
    }
    let mut cursor = 0;
    let mut end = 0;
    for (index, id) in snapshot.root.messages.iter().enumerate() {
        let Some(json) = snapshot.messages.get(id).and_then(|b| serde_json::from_slice(b).ok())
        else {
            break;
        };
        let wanted = store_keys(&json);
        if wanted.is_empty() {
            continue;
        }
        // A copied message's parts can be in another order than its lines' were.
        let found: Option<Vec<usize>> = wanted
            .iter()
            .map(|key| keys[cursor..].iter().position(|k| k == key).map(|i| cursor + i))
            .collect();
        let Some(found) = found else {
            break;
        };
        cursor = found.into_iter().max().map_or(cursor, |last| last + 1);
        end = index + 1;
    }
    end
}

/// What every message of one read of a session shares.
struct Session<'a> {
    snapshot: &'a Snapshot,
    cwd: Option<PathBuf>,
}

impl<'a> Session<'a> {
    fn new(snapshot: &'a Snapshot) -> Self {
        Self {
            snapshot,
            cwd: snapshot.root.workspace.clone(),
        }
    }

    /// When the session began, for messages no turn times.
    fn started(&self) -> Option<i64> {
        self.snapshot.root.started_ms.or(self.snapshot.meta.created_ms)
    }

    /// The message at `index` of `list`, whose JSON is `json`, timed as the message before it
    /// (`prev`) when nothing times it, and never before it: calls made together finish in any
    /// order, but their results are in the list in the order they were called, and atuin orders a
    /// session's rows by time.
    fn message(
        &self,
        json: &Value,
        index: usize,
        list: &[BlobId],
        request: &str,
        prev: Option<i64>,
    ) -> HostMessage {
        let mut message = HostMessage::from_json(json, &self.snapshot.timing, request);
        message.id =
            written_id(json).map_or_else(|| message_id(list, index, Some(request)), str::to_owned);
        message.at_ms = json["providerOptions"]["atuin"]["ts"]
            .as_i64()
            .or(message.at_ms)
            .map(|at| prev.map_or(at, |prev| at.max(prev)))
            .or(prev)
            .or_else(|| self.started());
        message.cwd.clone_from(&self.cwd);
        if message.role == Role::Assistant && message.model.is_none() {
            message.model.clone_from(&self.snapshot.meta.model);
        }
        message
    }
}

/// How a session read again from its start joins what was read before. Its list of messages
/// changes when it is rewound to an earlier turn, and when a compaction replaces its messages with
/// a summary and the prompts it keeps. Each message read for the first time follows the last
/// message before it that was read before, or else the message the read before ended on.
#[derive(Debug, Default)]
struct Rejoin {
    read: std::collections::HashSet<String>,
    link: Option<String>,
    /// Past a compaction's summary in the list, where the prompts before it are repeated.
    compacting: bool,
}

impl Rejoin {
    fn line(&mut self, message: &mut HostMessage) {
        if message.content.iter().any(|c| matches!(c, Content::Summary(_))) {
            self.compacting = true;
        }
        if self.read.contains(&message.id) {
            // Context is read again at the start of the list, and a compaction repeats prompts.
            let repeated =
                message.role == Role::System || (self.compacting && message.role == Role::User);
            if !repeated {
                self.link = Some(message.id.clone());
            }
            return;
        }
        message.follows = self.link.replace(message.id.clone());
        self.read.insert(message.id.clone());
    }
}

/// What sync needs of the session whose store is at `path`: its root's id, the id capture gives
/// each message of its list ([`list_ids`]), and the rows atuin wrote into the messages before them
/// (`providerOptions.atuin.merged`, row → message). `None` before Grok Build has written a root.
pub(crate) async fn list(
    path: &Path,
) -> Result<Option<(String, Vec<String>, HashMap<String, String>)>, StoreError> {
    let mut conn = store::connect_read(path).await?;
    let snapshot = store::snapshot(&mut conn, |_| 0, false, &mut TurnCache::default()).await;
    let _ = sqlx::Connection::close(conn).await;
    let Some(snapshot) = snapshot? else {
        return Ok(None);
    };
    let list = &snapshot.root.messages;
    let jsons: Vec<Value> = list
        .iter()
        .map(|id| {
            snapshot
                .messages
                .get(id)
                .and_then(|b| serde_json::from_slice(b).ok())
                .unwrap_or_default()
        })
        .collect();
    let mut merged = HashMap::new();
    for json in &jsons {
        if let Some(rows) = json["providerOptions"]["atuin"]["merged"].as_object() {
            merged.extend(
                rows.iter()
                    .filter_map(|(row, into)| Some((row.clone(), into.as_str()?.to_owned()))),
            );
        }
    }
    let root = snapshot.meta.root.map(|r| store::hex(&r)).unwrap_or_default();
    Ok(Some((root, list_ids(list, &jsons), merged)))
}

/// The row a message atuin wrote is ([`mod@write`]), by the source id it was captured under.
fn written_id(json: &Value) -> Option<&str> {
    json["providerOptions"]["atuin"]["id"].as_str().filter(|id| !id.is_empty())
}

/// The id of each message of a session's list, whose JSON is `jsons`, as capture gives it: the
/// row it was written from (see [`mod@write`]), else [`message_id`].
pub(crate) fn list_ids(list: &[BlobId], jsons: &[Value]) -> Vec<String> {
    let mut request = None;
    (0..list.len())
        .map(|at| {
            let json = jsons.get(at);
            if let Some(prompted) = json.and_then(store::json_request) {
                request = Some(prompted);
            }
            json.and_then(written_id).map_or_else(|| message_id(list, at, request), str::to_owned)
        })
        .collect()
}

/// The id of the message at `index` of `list`, in the turn of request `request`: its blob's,
/// numbered when the blob is in the list before it too, and named by its turn, as a turn that
/// replaces a rewound one can give a reply blob for blob as it.
fn message_id(list: &[BlobId], index: usize, request: Option<&str>) -> String {
    let blob = list[index];
    let mut id = store::hex(&blob);
    match list[..index].iter().filter(|id| **id == blob).count() {
        0 => {}
        n => id.push_str(&format!("-{n}")),
    }
    if let Some(request) = request.filter(|r| !r.is_empty()) {
        id.push('@');
        id.push_str(request);
    }
    id
}

/// One message of a session's store.
#[derive(Debug, Clone)]
pub struct HostMessage {
    id: String,
    role: Role,
    content: Vec<Content>,
    at_ms: Option<i64>,
    model: Option<String>,
    cwd: Option<PathBuf>,
    /// The message before it in the session.
    follows: Option<String>,
    /// What its turn used, and the turn's id, on the reply that ends the turn.
    usage: Option<(Usage, String)>,
}

/// The query of a prompt Grok Build wrapped in `<user_query>`, and the `<timestamp>` before it.
fn user_query(text: &str) -> Option<&str> {
    let start = text.find("<user_query>")? + "<user_query>".len();
    let end = text.rfind("</user_query>")?;
    let before = text[..start - "<user_query>".len()].trim();
    let only_time = before.is_empty()
        || (before.starts_with("<timestamp>") && before.ends_with("</timestamp>"));
    (only_time && end >= start && text[end + "</user_query>".len()..].trim().is_empty())
        .then(|| text[start..end].trim_matches('\n'))
}

/// What a call's result says it did: its `outputDigest` (Grok Build), else its `output` (the
/// Cursor agent).
fn result_output(high: &Value) -> &Value {
    match &high["outputDigest"] {
        Value::Null => &high["output"],
        digest => digest,
    }
}

/// Whether a tool result failed: some are marked `isError`, and a shell command that exited
/// non-zero says so by its result's case (`failure`, `timeout`, ...) rather than `success`, or by
/// its output's exit code.
fn failed(json: &Value, part: &Value) -> bool {
    let high = &json["providerOptions"]["cursor"]["highLevelToolCallResult"];
    if high["isError"].as_bool() == Some(true) || part["isError"].as_bool() == Some(true) {
        return true;
    }
    let output = result_output(high);
    ["failure", "error", "timeout", "rejected", "spawnError", "permissionDenied"]
        .iter()
        .any(|case| output.get(case).is_some())
        || super::session::inferred_tool_error(&part["result"])
}

/// The changes an edit made (`Write`, `StrReplace`, ...), from the unified diff kept beside the
/// result (see [`result_output`]), or for a result atuin wrote, the patch it was captured with. The diff's headers name the file `a/` and `b/` in front of its absolute path, so a
/// diff of one file is named by the path the result gives instead.
fn edit_patch(call: &ToolCallId, json: &Value) -> Option<Patch> {
    let written = &json["providerOptions"]["atuin"]["patches"][call.as_ref()];
    if !written.is_null() {
        return serde_json::from_value(written.clone()).ok();
    }
    let success =
        &result_output(&json["providerOptions"]["cursor"]["highLevelToolCallResult"])["success"];
    let mut files = FilePatch::from_diff(success["diffString"].as_str()?);
    if let (Some(path), [file]) = (success["path"].as_str(), files.as_mut_slice()) {
        path.clone_into(&mut file.path);
    }
    (!files.is_empty()).then(|| Patch {
        call: call.clone(),
        files,
    })
}

impl HostMessage {
    /// The message JSON `json` says, timed and with its thinking from `timing`, in the turn of
    /// request `request`.
    fn from_json(json: &Value, timing: &Timing, request: &str) -> Self {
        let role = json["role"].as_str().unwrap_or_default();
        let parts: Vec<Value> = match &json["content"] {
            Value::String(text) => vec![serde_json::json!({"type": "text", "text": text})],
            Value::Array(parts) => parts.clone(),
            _ => Vec::new(),
        };
        // The keys its steps go by, first first.
        let keys: Vec<String> = parts
            .iter()
            .filter_map(|p| match p["type"].as_str() {
                Some("tool-call") => Some(format!("call:{}", p["toolCallId"].as_str()?)),
                Some("text") => Some(format!("text:{}", p["text"].as_str()?)),
                _ => None,
            })
            .collect();
        let mut thinking: Vec<(String, Option<i64>)> = Vec::new();
        if role == "assistant" {
            for key in &keys {
                thinking.extend(timing.thinking(request, key).iter().cloned());
            }
        }
        let mut is_prompt = false;
        let mut content = Vec::new();
        let mut rest = Vec::new();
        let mut model = json["providerOptions"]["cursor"]["modelName"].as_str().map(str::to_owned);
        let mut times: Vec<i64> = Vec::new();
        times.extend(thinking.iter().filter_map(|(_, at)| *at));
        let mut thought = false;
        for part in &parts {
            if model.is_none() {
                model = part["providerOptions"]["cursor"]["modelName"].as_str().map(str::to_owned);
            }
            match part["type"].as_str() {
                Some("text") => {
                    let text = part["text"].as_str().unwrap_or_default();
                    if role == "user"
                        && let Some(query) = user_query(text)
                    {
                        is_prompt = true;
                        content.push(Content::Text(query.to_owned()));
                    } else if role == "user"
                        && let Some(summary) = text.strip_prefix(COMPACTION_SUMMARY)
                    {
                        rest.push(Content::Summary(summary.trim().to_owned()));
                    } else {
                        if role == "assistant"
                            && let Some(at) = timing.text(request, text)
                        {
                            times.push(at);
                        }
                        if !text.is_empty() {
                            rest.push(Content::Text(text.to_owned()));
                        }
                    }
                }
                Some("reasoning") => {
                    let text = part["text"].as_str().unwrap_or_default();
                    if !text.trim().is_empty() {
                        rest.push(Content::Reasoning(text.to_owned()));
                    } else if !thought && !thinking.is_empty() {
                        rest.extend(
                            thinking.iter().map(|(said, _)| Content::Reasoning(said.clone())),
                        );
                    } else if !thought {
                        rest.push(Content::ReasoningSummary { tokens: None });
                    }
                    thought = true;
                }
                Some("tool-call") => {
                    let id = part["toolCallId"].as_str().unwrap_or_default();
                    if let Some((Some(at), _)) = timing.calls.get(id) {
                        times.push(*at);
                    }
                    rest.push(Content::ToolUse(ToolUse {
                        id: ToolCallId::from(id.to_owned()),
                        name: part["toolName"].as_str().unwrap_or_default().to_owned(),
                        input: part["args"].clone(),
                    }));
                }
                Some("tool-result") => {
                    let id = part["toolCallId"].as_str().unwrap_or_default();
                    if let Some((started, done)) = timing.calls.get(id) {
                        times.extend(done.or(*started));
                    }
                    let call = ToolCallId::from(id.to_owned());
                    let patch = edit_patch(&call, json);
                    rest.push(Content::ToolResult(ToolResult {
                        error: failed(json, part),
                        call,
                        output: part["result"].clone(),
                    }));
                    rest.extend(patch.map(Content::Patch));
                }
                // A pasted image or file: what it was, not its bytes.
                Some(kind @ ("image" | "file")) => rest.push(Content::Other(serde_json::json!({
                    "type": kind,
                    "mediaType": part.get("mediaType").or(part.get("mimeType")),
                    "filename": part.get("filename"),
                }))),
                _ => rest.push(Content::Other(part.clone())),
            }
        }
        if !thought && !thinking.is_empty() {
            rest.splice(0..0, thinking.iter().map(|(said, _)| Content::Reasoning(said.clone())));
        }
        content.extend(rest);
        let role = match role {
            "user" if is_prompt => Role::User,
            // Context Grok Build sends as a prompt: the workspace, reminders, skills.
            "user" | "system" => Role::System,
            "assistant" => Role::Assistant,
            "tool" => Role::Tool,
            other => Role::Other(other.to_owned()),
        };
        let at_ms = if role == Role::User {
            json["providerOptions"]["cursor"]["requestId"]
                .as_str()
                .and_then(|r| timing.prompts.get(r).copied())
        } else {
            times.into_iter().min()
        };
        Self {
            id: String::new(),
            role,
            content,
            at_ms,
            model: model.filter(|_| json["role"].as_str() == Some("assistant")),
            cwd: None,
            follows: None,
            usage: None,
        }
    }

    /// Whether it is a reply that ends its turn: text, and no calls to make.
    fn ends_turn(&self) -> bool {
        self.stop_reason() == Some(StopReason::EndTurn)
    }
}

impl Message for HostMessage {
    fn id(&self) -> Option<MessageId> {
        Some(MessageId::from(self.id.clone()))
    }

    fn role(&self) -> Role {
        self.role.clone()
    }

    fn timestamp(&self) -> Option<Timestamp> {
        ms(self.at_ms)
    }

    fn content(&self) -> Vec<Content> {
        self.content.clone()
    }

    fn model(&self) -> Option<String> {
        self.model.clone()
    }

    fn cwd(&self) -> Option<PathBuf> {
        self.cwd.clone()
    }

    fn usage(&self) -> Option<Usage> {
        self.usage.as_ref().map(|(usage, _)| *usage)
    }

    fn follows(&self) -> Option<MessageId> {
        self.follows.clone().map(MessageId::from)
    }

    fn turn_id(&self) -> Option<String> {
        self.usage.as_ref().map(|(_, turn)| turn.clone())
    }

    fn stop_reason(&self) -> Option<StopReason> {
        if self.role != Role::Assistant {
            return None;
        }
        if self.content.iter().any(|c| matches!(c, Content::ToolUse(_))) {
            Some(StopReason::ToolUse)
        } else if self.content.iter().any(|c| matches!(c, Content::Text(_))) {
            Some(StopReason::EndTurn)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests;
