//! VS Code chat sessions, read from VS Code's user data directory (as of VS Code 1.10x and
//! GitHub Copilot Chat; the format is not documented).
//!
//! VS Code keeps each chat in a file named by the session's id:
//! - `workspaceStorage/<workspace>/chatSessions/<id>.json` or `.jsonl`, for a chat in a window
//!   with a folder open. `workspaceStorage/<workspace>/workspace.json` names that folder as a
//!   URI.
//! - `globalStorage/emptyWindowChatSessions/<id>.json` or `.jsonl`, for a chat in a window with
//!   no folder open.
//!
//! A `.json` file holds the whole session (format version 3), and VS Code rewrites it as the chat
//! goes on. A `.jsonl` file is a log of changes to the session. Its first line (`kind` 0) holds
//! the session as it was (`v`), and each later line changes it. A line of `kind` 1 sets the value
//! at the path `k` to `v`. A line of `kind` 2 appends the items `v` to the array at `k`, after
//! cutting that array to `i` items when `i` is given. A line of `kind` 3 deletes the value at
//! `k`. A read replays the log to the session that it describes, and skips kinds that it doesn't
//! know.
//!
//! **Rows.** A session is a list of requests. Each request is one turn: what the user asked
//! (`message.text`) and the answer. The answer is read from the model's own record of its calls
//! (`result.metadata.toolCallRounds`) when the request has one. Each round of that record is the
//! model's thinking, its text, and the tools that it called, with their arguments. Each call's
//! output is in `result.metadata.toolCallResults`, keyed by the call's id. An older request has
//! no such record, so its answer is read from what VS Code showed (`response`): the text, the
//! thinking, and each tool call without its arguments or output.
//!
//! A request is settled once it has a `result`, or was cancelled, or another request follows it.
//! A read stops at the first request that isn't settled, and goes on from there once it is. A
//! checkpoint is a request's position in the session and a digest of its id. A read whose
//! checkpoint no longer names the request it was taken after starts the session over. For
//! example, VS Code removes the requests after one that the user edits and sends again.
//!
//! **Context.** Every row carries the folder that the window had open. The answer's rows carry
//! the model that VS Code names for the request (`modelId`, such as `copilot/gpt-4o`). VS Code
//! records no token usage.
//!
//! **Titles.** VS Code titles a chat (`customTitle`) after its first request, and the user can
//! rename it. The reader yields the title as a row of its own whenever it changes, before the rows
//! of the requests that it reads with it, so that capture stamps those rows with the title.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures::stream::{BoxStream, SelectAll};
use futures::{Stream, StreamExt};
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::watch;
use typed_builder::TypedBuilder;
use xxhash_rust::xxh3::xxh3_64;

use super::{Vscode, user_dir};
use crate::fs::tree_watcher::{FileStat, TreeWatcher, TreeWatcherError, WatchedFile};
use crate::harnesstools::resume::is_plain_name;
use crate::harnesstools::session::model::{
    Content, MessageId, Role, StopReason, TitleChange, TitleSource, ToolCallId, ToolResult, ToolUse,
};
use crate::harnesstools::session::patch::{FilePatch, Patch};
use crate::harnesstools::session::synthetic::SYNTHETIC;
use crate::harnesstools::session::{
    Checkpoint, Listener, Message, MessageError, Observable, RuntimeError, Session, SessionId,
    Sessions, WatchError, modified_after,
};
use crate::path::{AbsPathBuf, PathBufExt as _};
use crate::sync::BlockingPool;

/// The directory under the user data directory that holds a directory per workspace.
const WORKSPACE_STORAGE: &str = "workspaceStorage";

/// The directory in a workspace's storage that holds its chats.
const CHAT_SESSIONS: &str = "chatSessions";

/// The file in a workspace's storage that names the folder the workspace has open.
const WORKSPACE_FILE: &str = "workspace.json";

/// The role of the reader's own title rows, which no VS Code request has.
const TITLE_ROW: &str = "atuin-title";

/// How often the listener looks for a chat store that VS Code hasn't made yet.
const STORE_POLL: Duration = Duration::from_secs(30);

/// The tool that runs a command in VS Code's terminal.
const TERMINAL_TOOL: &str = "run_in_terminal";

/// The tool that writes a new file.
const CREATE_FILE_TOOL: &str = "create_file";

/// The directory under the user data directory that holds the chats of windows with no folder.
fn empty_window_dir(user: &Path) -> PathBuf {
    user.join("globalStorage").joined("emptyWindowChatSessions")
}

/// Where VS Code keeps chat files under the user data directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Store {
    /// `workspaceStorage/<workspace>/chatSessions/`.
    Workspace,
    /// `globalStorage/emptyWindowChatSessions/`.
    EmptyWindow,
}

impl Store {
    const ALL: [Self; 2] = [Self::Workspace, Self::EmptyWindow];

    fn root(self, user: &Path) -> PathBuf {
        match self {
            Self::Workspace => user.join(WORKSPACE_STORAGE),
            Self::EmptyWindow => empty_window_dir(user),
        }
    }

    /// A watcher over the chat files of this store under the user data directory `user`.
    fn watch(self, user: &Path) -> Result<TreeWatcher, TreeWatcherError> {
        let dir = self.root(user);
        // The watcher reports paths under the canonical root.
        let canonical = AbsPathBuf::canonicalize(&dir).map_or_else(|_| dir.clone(), PathBuf::from);
        TreeWatcher::builder().filter(move |path| self.holds(&canonical, path)).watch(&dir)
    }

    /// Whether `path`, under this store's `root`, is a chat file.
    fn holds(self, root: &Path, path: &Path) -> bool {
        let Ok(relative) = path.strip_prefix(root) else {
            return false;
        };
        let parts: Vec<_> = relative.components().map(|part| part.as_os_str()).collect();
        let named = match (self, parts.as_slice()) {
            (Self::Workspace, [_, dir, _]) => *dir == CHAT_SESSIONS,
            (Self::EmptyWindow, [_]) => true,
            _ => false,
        };
        named && session_id(path).is_some()
    }
}

/// The session a chat file holds: its name without the extension, when it is `.json` or
/// `.jsonl`.
fn session_id(path: &Path) -> Option<SessionId> {
    let extension = path.extension()?;
    if extension != "json" && extension != "jsonl" {
        return None;
    }
    let stem = path.file_stem()?.to_str()?;
    is_plain_name(stem).then(|| SessionId::from(stem.to_owned()))
}

/// Whether `path` is a `.json` chat file that has a `.jsonl` log beside it.
fn superseded_by_log(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "json") && path.with_extension("jsonl").is_file()
}

/// The chat files under the user data directory `user`, without reading them. A directory that
/// can't be read is an `Err`. A store that doesn't exist holds no files. When both `.json` and
/// `.jsonl` exist for the same session, only the `.jsonl` log is kept.
fn chat_files(user: &Path) -> Vec<io::Result<PathBuf>> {
    let mut found = Vec::new();
    let list = |dir: &Path, found: &mut Vec<io::Result<PathBuf>>| match std::fs::read_dir(dir) {
        Ok(entries) => entries.map(|entry| entry.map(|entry| entry.path())).collect(),
        // A workspace that has never had a chat has no chat directory, and VS Code keeps a few
        // files beside the workspaces.
        Err(err)
            if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) =>
        {
            Vec::new()
        }
        Err(err) => {
            found.push(Err(err));
            Vec::new()
        }
    };
    for workspace in list(&Store::Workspace.root(user), &mut found) {
        match workspace {
            Ok(workspace) => {
                let files = list(&workspace.joined(CHAT_SESSIONS), &mut found);
                found.extend(files);
            }
            Err(err) => found.push(Err(err)),
        }
    }
    let files = list(&Store::EmptyWindow.root(user), &mut found);
    found.extend(files);
    found.retain(|path| path.as_ref().map_or(true, |path| session_id(path).is_some()));
    let logs: HashSet<PathBuf> = found
        .iter()
        .filter_map(|path| path.as_ref().ok())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .cloned()
        .collect();
    found.retain(|path| {
        path.as_ref().map_or(true, |path| {
            !(path.extension().is_some_and(|ext| ext == "json")
                && logs.contains(&path.with_extension("jsonl")))
        })
    });
    found
}

/// Where session `id` is under the user data directory `user`: its `.jsonl` file, else its
/// `.json` file.
pub(crate) fn locate(user: &Path, id: &str) -> Option<PathBuf> {
    if !is_plain_name(id) {
        return None;
    }
    let names = [format!("{id}.jsonl"), format!("{id}.json")];
    let workspaces = std::fs::read_dir(Store::Workspace.root(user)).into_iter().flatten();
    let dirs = workspaces
        .filter_map(|entry| Some(entry.ok()?.path().joined(CHAT_SESSIONS)))
        .chain(std::iter::once(Store::EmptyWindow.root(user)));
    for dir in dirs {
        if let Some(path) = names.iter().map(|name| dir.join(name)).find(|path| path.is_file()) {
            return Some(path);
        }
    }
    None
}

#[derive(Debug, Clone, TypedBuilder)]
pub struct VscodeSessions {
    /// The user data directory ([`user_dir`] when not given).
    #[builder(default, setter(strip_option, into))]
    root: Option<PathBuf>,
    pool: BlockingPool,
}

impl VscodeSessions {
    fn resolve_root(&self) -> PathBuf {
        self.root.clone().unwrap_or_else(user_dir)
    }
}

/// Whether VS Code has kept a chat under the user data directory `user`: either store is there.
fn has_stores(user: &Path) -> bool {
    Store::ALL.iter().any(|store| store.root(user).is_dir())
}

impl Sessions for VscodeSessions {
    type Listener = VscodeListener;

    fn last_active(&self) -> Option<SystemTime> {
        chat_files(&self.resolve_root())
            .into_iter()
            .filter_map(|path| std::fs::metadata(path.ok()?).ok()?.modified().ok())
            .max()
    }

    fn listener(&self) -> Result<VscodeListener, RuntimeError> {
        let root = self.resolve_root();
        if !has_stores(&root) {
            return Err(RuntimeError::NotFound(Store::Workspace.root(&root)));
        }
        Ok(VscodeListener {
            root,
            pool: self.pool.clone(),
            store_poll: STORE_POLL,
        })
    }

    fn existing(
        &self,
    ) -> Result<
        impl Stream<Item = Result<VscodeSession, RuntimeError>> + Send + 'static,
        RuntimeError,
    > {
        let root = self.resolve_root();
        if !has_stores(&root) {
            return Err(RuntimeError::NotFound(Store::Workspace.root(&root)));
        }
        let pool = self.pool.clone();
        Ok(async_stream::stream! {
            let sessions_pool = pool.clone();
            let found = pool
                .run(move || {
                    let open = |path: PathBuf| VscodeSession::open(path, sessions_pool.clone());
                    chat_files(&root).into_iter().map(|path| path.map(open)).collect::<Vec<_>>()
                })
                .await;
            match found {
                Ok(found) => {
                    for session in found {
                        match session {
                            Ok(Some(session)) => yield Ok(session),
                            Ok(None) => {}
                            Err(err) => yield Err(RuntimeError::Io(err)),
                        }
                    }
                }
                Err(cancelled) => yield Err(RuntimeError::Io(io::Error::other(cancelled))),
            }
        })
    }
}

impl Observable for Vscode {
    type Sessions = VscodeSessions;

    fn sessions(&self, pool: BlockingPool) -> VscodeSessions {
        VscodeSessions::builder().pool(pool).build()
    }
}

#[derive(Debug, Clone)]
pub struct VscodeListener {
    root: PathBuf,
    pool: BlockingPool,
    /// How often to look for a chat store that VS Code hasn't made yet.
    store_poll: Duration,
}

impl Listener for VscodeListener {
    type Session = VscodeSession;

    /// Every chat file as the watcher first reports it, in both stores, each followed as it
    /// changes. A store that VS Code makes later is watched within 30 seconds of it appearing.
    fn watch(self) -> impl Stream<Item = Result<VscodeSession, WatchError>> + Send + 'static {
        let Self {
            root,
            pool,
            store_poll,
        } = self;
        async_stream::stream! {
            let mut files: SelectAll<BoxStream<'static, WatchedFile>> = SelectAll::new();
            let mut missing = Store::ALL.to_vec();
            let mut look = tokio::time::interval(store_poll);
            loop {
                tokio::select! {
                    _ = look.tick(), if !missing.is_empty() => {
                        let found: Vec<Store> = missing
                            .iter()
                            .copied()
                            .filter(|store| store.root(&root).is_dir())
                            .collect();
                        for store in found {
                            match store.watch(&root) {
                                Ok(watcher) => files.push(watcher.boxed()),
                                Err(err) => {
                                    yield Err(WatchError::from(err));
                                    return;
                                }
                            }
                            missing.retain(|other| *other != store);
                        }
                    }
                    file = files.next(), if !files.is_empty() => {
                        let Some(file) = file else { break };
                        let (path, stat) = file.into_parts();
                        let (path, session_pool) = (path.to_path_buf(), pool.clone());
                        let opened = pool
                            .run(move || {
                                (!superseded_by_log(&path))
                                    .then(|| VscodeSession::open(path, session_pool))
                                    .flatten()
                            })
                            .await;
                        if let Ok(Some(mut session)) = opened {
                            session.changes = Some(stat);
                            yield Ok(session);
                        }
                    }
                }
            }
        }
    }
}

/// What every row of a session carries.
#[derive(Debug, Clone, Default)]
struct Context {
    /// The folder that the chat's window had open.
    cwd: Option<PathBuf>,
}

impl Context {
    /// The context of the chat file at `path`: the folder that its workspace's `workspace.json`
    /// names, when the chat is in a workspace's storage.
    fn of(path: &Path) -> Self {
        let chats = path.parent();
        let workspace =
            chats.filter(|dir| dir.file_name().is_some_and(|name| name == CHAT_SESSIONS));
        let cwd = workspace
            .and_then(Path::parent)
            .and_then(|dir| std::fs::read(dir.join(WORKSPACE_FILE)).ok())
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|workspace| workspace_folder(&workspace));
        Self { cwd }
    }
}

/// The local folder that a `workspace.json` names. A window with a folder open names it as
/// `folder`. A window with a multi-root workspace open names the `.code-workspace` file as
/// `workspace`, whose own directory stands in for it. A remote folder has no local path.
fn workspace_folder(workspace: &Value) -> Option<PathBuf> {
    if let Some(folder) = workspace["folder"].as_str() {
        return file_path(folder);
    }
    file_path(workspace["workspace"].as_str()?)?.parent().map(Path::to_path_buf)
}

/// The local path of a `file:` URI.
fn file_path(uri: &str) -> Option<PathBuf> {
    url::Url::parse(uri).ok()?.to_file_path().ok()
}

/// A session as one read of its file found it.
#[derive(Debug, Default)]
struct Snapshot {
    requests: Vec<Value>,
    title: Option<TitleChange>,
    /// When the session was created, for the requests that don't say when they were made.
    created: Option<Timestamp>,
    /// When the session last changed.
    updated: Option<Timestamp>,
    /// When the chat file was last written.
    written: Option<SystemTime>,
}

impl Snapshot {
    /// Read the chat file at `path`.
    fn load(path: &Path) -> io::Result<Self> {
        let mut file = std::fs::File::open(path)?;
        let written = file.metadata()?.modified().ok();
        let mut bytes = Vec::new();
        io::Read::read_to_end(&mut file, &mut bytes)?;
        let session = if path.extension().is_some_and(|ext| ext == "jsonl") {
            replay(&bytes)
        } else {
            crate::json::js::from_slice(&bytes).map_err(io::Error::from)?
        };
        Ok(Self {
            written,
            ..Self::of(session)
        })
    }

    fn of(mut session: Value) -> Self {
        let requests = match session.get_mut("requests").map(Value::take) {
            Some(Value::Array(requests)) => requests,
            _ => Vec::new(),
        };
        let title = session["customTitle"]
            .as_str()
            .map(|title| TitleChange::new(TitleSource::Generated, title))
            .filter(|change| change.text.is_some());
        Self {
            requests,
            title,
            created: time_of(&session["creationDate"]),
            updated: time_of(&session["lastMessageDate"]),
            written: None,
        }
    }

    /// Whether the request at `index` is done: it has its result, or it was cancelled, or
    /// another request follows it.
    fn settled(&self, index: usize) -> bool {
        let request = &self.requests[index];
        index + 1 < self.requests.len()
            || request.get("result").is_some_and(|result| !result.is_null())
            || request["isCanceled"].as_bool() == Some(true)
    }

    /// The rows of the request at `index`.
    fn rows(&self, index: usize, context: &Arc<Context>) -> Vec<VscodeMessage> {
        request_rows(
            &self.requests[index],
            &request_key(&self.requests[index], index + 1),
            self.created,
            context,
        )
    }

    /// Where a read from `from` goes on: just past the request that it names, `None` when that
    /// request is no longer where it was.
    fn position_of(&self, from: Checkpoint) -> Option<usize> {
        let at = usize::try_from(from.at).ok()?;
        let request = self.requests.get(at.checked_sub(1)?)?;
        from.names(request_key(request, at).as_bytes()).then_some(at)
    }

    /// The last row of the requests before `position`, which the next row goes on from.
    fn row_before(&self, position: usize, context: &Arc<Context>) -> Option<VscodeMessage> {
        (0..position).rev().find_map(|index| self.rows(index, context).pop())
    }
}

/// One line of a `.jsonl` chat file.
#[derive(Debug, Deserialize)]
struct Change {
    kind: u8,
    #[serde(default)]
    k: Vec<Value>,
    #[serde(default)]
    v: Value,
    i: Option<usize>,
}

/// The session that a `.jsonl` log describes. A line that VS Code is still writing (with no
/// newline after it yet) is left for a later read, and a line that doesn't parse is skipped.
fn replay(bytes: &[u8]) -> Value {
    let complete = bytes.iter().rposition(|b| *b == b'\n').map_or(&[][..], |end| &bytes[..end]);
    let mut session = Value::Null;
    for line in complete.split(|b| *b == b'\n') {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match crate::json::js::from_slice::<Change>(line) {
            Ok(change) => apply(&mut session, change),
            Err(err) => {
                tracing::debug!(%err, "skipping a VS Code chat log line that doesn't parse");
            }
        }
    }
    session
}

fn apply(session: &mut Value, change: Change) {
    let Change { kind, k, v, i } = change;
    if kind == 0 {
        *session = v;
        return;
    }
    let Some((last, parents)) = k.split_last() else {
        return;
    };
    let Some(parent) = parents.iter().try_fold(session, |value, key| child(value, key)) else {
        return;
    };
    match kind {
        1 => set(parent, last, v),
        2 => {
            if child(parent, last).is_none() {
                set(parent, last, json!([]));
            }
            if let Some(Value::Array(items)) = child(parent, last) {
                if let Some(keep) = i {
                    items.truncate(keep);
                }
                if let Value::Array(new) = v {
                    items.extend(new);
                }
            }
        }
        3 => match (parent, last) {
            (Value::Object(map), Value::String(key)) => {
                map.remove(key);
            }
            (Value::Array(items), Value::Number(index)) => {
                if let Some(index) = index.as_u64().and_then(|n| usize::try_from(n).ok())
                    && index < items.len()
                {
                    items.remove(index);
                }
            }
            _ => {}
        },
        _ => {}
    }
}

/// The value under `key` in `value`: an object's field, or an array's item.
fn child<'v>(value: &'v mut Value, key: &Value) -> Option<&'v mut Value> {
    match (value, key) {
        (Value::Object(map), Value::String(key)) => map.get_mut(key),
        (Value::Array(items), Value::Number(index)) => {
            items.get_mut(usize::try_from(index.as_u64()?).ok()?)
        }
        _ => None,
    }
}

/// Set the value under `key` in `parent`. An array grows by one when `key` is its length.
fn set(parent: &mut Value, key: &Value, value: Value) {
    match (parent, key) {
        (Value::Object(map), Value::String(key)) => {
            map.insert(key.clone(), value);
        }
        (Value::Array(items), Value::Number(index)) => {
            let Some(index) = index.as_u64().and_then(|n| usize::try_from(n).ok()) else {
                return;
            };
            match index.cmp(&items.len()) {
                std::cmp::Ordering::Less => items[index] = value,
                std::cmp::Ordering::Equal => items.push(value),
                std::cmp::Ordering::Greater => {}
            }
        }
        _ => {}
    }
}

/// The id that a request's rows are keyed by: its `requestId`. A session too old to give one keys
/// a request by its position (counted from 1) and by what was asked, so a request edited in place
/// gets a new key.
fn request_key(request: &Value, position: usize) -> String {
    request["requestId"].as_str().map_or_else(
        || {
            let asked = [&request["message"], &request["timestamp"]].map(Value::to_string);
            format!("request-{position}-{:016x}", xxh3_64(asked.concat().as_bytes()))
        },
        str::to_owned,
    )
}

/// The checkpoint just past the request at `position` (counted from 1) with the key `key`.
fn checkpoint(position: usize, key: &str, generation: u32) -> Checkpoint {
    Checkpoint {
        generation,
        ..Checkpoint::new(position as u64, key.as_bytes())
    }
}

/// The checkpoint before every request.
fn start(generation: u32) -> Checkpoint {
    Checkpoint {
        generation,
        ..Checkpoint::new(0, b"")
    }
}

/// `value`, a time in milliseconds since the epoch, as VS Code stores times.
fn time_of(value: &Value) -> Option<Timestamp> {
    Timestamp::from_millisecond(value.as_i64()?).ok()
}

/// What the rows of one request's answer share.
struct Answer<'a> {
    key: &'a str,
    at: Option<Timestamp>,
    model: Option<Arc<str>>,
    provider: Option<Arc<str>>,
    context: &'a Arc<Context>,
}

impl Answer<'_> {
    fn row(&self, id: String, role: Role, content: Vec<Content>) -> VscodeMessage {
        let model = role == Role::Assistant;
        VscodeMessage {
            id,
            at: self.at,
            kind: Kind::Row {
                role,
                content,
                stop: None,
            },
            model: model.then(|| self.model.clone()).flatten(),
            provider: model.then(|| self.provider.clone()).flatten(),
            context: Arc::clone(self.context),
            previous: None,
        }
    }
}

fn request_rows(
    request: &Value,
    key: &str,
    created: Option<Timestamp>,
    context: &Arc<Context>,
) -> Vec<VscodeMessage> {
    let asked = time_of(&request["timestamp"]).or(created);
    let elapsed = request["result"]["timings"]["totalElapsed"].as_i64();
    let answered = asked
        .zip(elapsed)
        .and_then(|(at, elapsed)| at.checked_add(SignedDuration::from_millis(elapsed)).ok())
        .or(asked);
    let (provider, model) = match request["modelId"].as_str() {
        Some(id) => match id.split_once('/') {
            Some((provider, model)) => (Some(provider.into()), Some(model.into())),
            None => (None, Some(id.into())),
        },
        None => (None, None),
    };
    let answer = Answer {
        key,
        at: answered,
        model,
        provider,
        context,
    };

    let mut rows = Vec::new();
    if let Some(text) = request["message"]["text"].as_str().filter(|text| !text.trim().is_empty()) {
        let mut asking =
            answer.row(key.to_owned(), Role::User, vec![Content::Text(text.to_owned())]);
        asking.at = asked;
        rows.push(asking);
    }
    let metadata = &request["result"]["metadata"];
    match metadata["toolCallRounds"].as_array().filter(|rounds| !rounds.is_empty()) {
        Some(rounds) => round_rows(&answer, rounds, &metadata["toolCallResults"], &mut rows),
        None => shown_rows(
            &answer,
            request["response"].as_array().map_or(&[], Vec::as_slice),
            &mut rows,
        ),
    }
    end(&answer, request, &mut rows);
    rows
}

/// The rows of an answer from the model's record of its calls.
fn round_rows(
    answer: &Answer<'_>,
    rounds: &[Value],
    results: &Value,
    rows: &mut Vec<VscodeMessage>,
) {
    for (n, round) in rounds.iter().enumerate() {
        let round_key = round["id"].as_str().map_or_else(
            || format!("{}:round-{n}", answer.key),
            |id| format!("{}:{id}", answer.key),
        );
        if let Some(thinking) = nonblank(&round["thinking"]["text"]) {
            let content = vec![Content::Reasoning(thinking.to_owned())];
            rows.push(answer.row(format!("{round_key}:thinking"), Role::Assistant, content));
        }
        let calls: Vec<ToolUse> = round["toolCalls"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|call| {
                let input = match call["arguments"].as_str() {
                    Some(text) => serde_json::from_str(text)
                        .unwrap_or_else(|_| Value::String(text.to_owned())),
                    None => call["arguments"].clone(),
                };
                Some(ToolUse {
                    id: ToolCallId::from(call["id"].as_str()?.to_owned()),
                    name: call["name"].as_str()?.to_owned(),
                    input,
                })
            })
            .collect();
        let text = nonblank(&round["response"]).map(|text| Content::Text(text.to_owned()));
        let content: Vec<Content> =
            text.into_iter().chain(calls.iter().cloned().map(Content::ToolUse)).collect();
        if !content.is_empty() {
            let mut row = answer.row(round_key.clone(), Role::Assistant, content);
            if !calls.is_empty() {
                row = row.stopped(StopReason::ToolUse);
            }
            rows.push(row);
        }
        for call in &calls {
            let id: &str = call.id.as_ref();
            let Some(result) = results.get(id) else {
                continue;
            };
            let output = result_text(result);
            let error = match call.name.as_str() {
                TERMINAL_TOOL => command_failed(&output),
                CREATE_FILE_TOOL => write_failed(&output),
                _ => false,
            };
            let patch = patch_of(call).filter(|_| !error);
            let content = std::iter::once(Content::ToolResult(ToolResult {
                call: call.id.clone(),
                output: Value::String(output),
                error,
            }))
            .chain(patch.map(Content::Patch))
            .collect();
            rows.push(answer.row(format!("{}:{}", answer.key, call.id), Role::Tool, content));
        }
    }
}

/// The rows of an answer from what VS Code showed of it: its thinking, then its text and the
/// tools it called. A tool call shown this way has no arguments, unless it ran a command, and
/// no output.
fn shown_rows(answer: &Answer<'_>, parts: &[Value], rows: &mut Vec<VscodeMessage>) {
    let thinking: String = parts
        .iter()
        .filter(|part| part["kind"].as_str() == Some("thinking"))
        .filter_map(|part| part["value"].as_str())
        .collect();
    if !thinking.trim().is_empty() {
        let content = vec![Content::Reasoning(thinking)];
        rows.push(answer.row(format!("{}:thinking", answer.key), Role::Assistant, content));
    }
    let mut text = String::new();
    let mut calls = Vec::new();
    for part in parts {
        match part["kind"].as_str() {
            None => text.push_str(part["value"].as_str().unwrap_or_default()),
            Some("markdownContent" | "markdownVuln") => {
                text.push_str(part["content"]["value"].as_str().unwrap_or_default());
            }
            Some("inlineReference") => text.push_str(&reference_name(part)),
            Some("toolInvocationSerialized") => {
                let (Some(id), Some(name)) = (part["toolCallId"].as_str(), part["toolId"].as_str())
                else {
                    continue;
                };
                let command = &part["toolSpecificData"]["commandLine"]["original"];
                let input = command
                    .as_str()
                    .map_or_else(|| json!({}), |command| json!({"command": command}));
                calls.push(Content::ToolUse(ToolUse {
                    id: ToolCallId::from(id.to_owned()),
                    name: name.to_owned(),
                    input,
                }));
            }
            _ => {}
        }
    }
    let text = (!text.trim().is_empty()).then_some(Content::Text(text));
    let content: Vec<Content> = text.into_iter().chain(calls).collect();
    if !content.is_empty() {
        rows.push(answer.row(format!("{}:response", answer.key), Role::Assistant, content));
    }
}

/// How the answer ended: the last row says why it stopped, with the error VS Code reported when
/// the request failed. An answer whose last row isn't the model's text gets a row of its own for
/// the error.
fn end(answer: &Answer<'_>, request: &Value, rows: &mut Vec<VscodeMessage>) {
    let details = &request["result"]["errorDetails"];
    let cancelled = request["isCanceled"].as_bool() == Some(true)
        || details["code"].as_str() == Some("canceled");
    let error = details["message"].as_str().filter(|message| !message.trim().is_empty());
    let (stop, error) = match (cancelled, error) {
        (true, _) => (StopReason::Aborted, None),
        (false, Some(error)) => (StopReason::Error, Some(error)),
        (false, None) => (StopReason::EndTurn, None),
    };
    let text = rows.last_mut().and_then(|row| match &mut row.kind {
        Kind::Row {
            role: Role::Assistant,
            content,
            stop: stopped @ None,
        } if content.iter().any(|block| matches!(block, Content::Text(_))) => {
            Some((content, stopped))
        }
        _ => None,
    });
    if let Some((content, stopped)) = text {
        content.extend(error.map(|error| Content::Error(error.to_owned())));
        *stopped = Some(stop);
    } else if stop != StopReason::EndTurn {
        let content = error.map(|error| Content::Error(error.to_owned())).into_iter().collect();
        rows.push(
            answer.row(format!("{}:end", answer.key), Role::Assistant, content).stopped(stop),
        );
    }
}

fn nonblank(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

/// The name that VS Code shows for a reference to a file or a symbol in an answer's text.
fn reference_name(part: &Value) -> String {
    let reference = &part["inlineReference"];
    let name = part["name"].as_str().or_else(|| reference["name"].as_str());
    let path = || {
        let path = reference["path"].as_str().or_else(|| reference["uri"]["path"].as_str())?;
        Path::new(path).file_name()?.to_str()
    };
    name.or_else(path).map(|name| format!("`{name}`")).unwrap_or_default()
}

/// The text of a tool call's result: its parts' text, which VS Code keeps either as a string or
/// as a tree of text pieces.
fn result_text(result: &Value) -> String {
    let mut text = String::new();
    for part in result["content"].as_array().into_iter().flatten() {
        match &part["value"] {
            Value::String(value) => text.push_str(value),
            Value::Object(value) => pieces(value.get("node").unwrap_or(&Value::Null), &mut text),
            _ => {}
        }
    }
    text
}

/// The text of a tree of text pieces: each piece (`type` 2) in order, after a line break when it
/// asks for one.
fn pieces(node: &Value, text: &mut String) {
    if node["type"].as_u64() == Some(2) {
        if node["lineBreakBefore"].as_bool() == Some(true)
            && !text.is_empty()
            && !text.ends_with('\n')
        {
            text.push('\n');
        }
        text.push_str(node["text"].as_str().unwrap_or_default());
    }
    for child in node["children"].as_array().into_iter().flatten() {
        pieces(child, text);
    }
}

/// Whether a terminal command's output says that the command didn't run, or failed.
fn command_failed(output: &str) -> bool {
    let skipped = output.starts_with("The user chose to skip the tool call");
    let code = output
        .trim_end()
        .rsplit_once("Command exited with code ")
        .and_then(|(_, code)| code.parse::<i64>().ok());
    skipped || code.is_some_and(|code| code != 0)
}

/// Whether a `create_file` call's output says that it wrote nothing. For example, the tool
/// refuses to write over a file that already exists. Only the first line counts, because the
/// lint errors that follow a successful write can say anything.
fn write_failed(output: &str) -> bool {
    let first = output.lines().next().unwrap_or_default();
    first.get(..5).is_some_and(|start| start.eq_ignore_ascii_case("error"))
        || first.contains("already exists")
}

/// The file that a `create_file` call wrote, as a patch.
fn patch_of(call: &ToolUse) -> Option<Patch> {
    if call.name != CREATE_FILE_TOOL {
        return None;
    }
    let input: &Map<String, Value> = call.input.as_object()?;
    let path = input.get("filePath")?.as_str()?;
    let content = input.get("content")?.as_str()?;
    Some(Patch {
        call: call.id.clone(),
        files: vec![FilePatch::added(path.to_owned(), content)],
    })
}

#[derive(Debug, Clone)]
pub struct VscodeSession {
    id: SessionId,
    /// The chat file.
    path: PathBuf,
    context: Arc<Context>,
    /// Wakes [`messages`](Session::messages) when the file changes; `None` reads it once.
    changes: Option<watch::Receiver<FileStat>>,
    pool: BlockingPool,
}

impl VscodeSession {
    /// The session in the chat file at `path`, read once as it stands; `None` when `path` isn't
    /// named as a chat file is.
    #[must_use]
    pub fn open(path: PathBuf, pool: BlockingPool) -> Option<Self> {
        Some(Self {
            id: session_id(&path)?,
            context: Arc::new(Context::of(&path)),
            path,
            changes: None,
            pool,
        })
    }

    fn messages_at(
        self,
        from: Option<Checkpoint>,
    ) -> impl Stream<Item = Result<(Checkpoint, VscodeMessage), MessageError>> + Send + 'static
    {
        async_stream::stream! {
            let mut changes = self.changes.clone();
            // How many times this read started the session over: its checkpoints' generation.
            let mut starts = 0u32;
            // The position of the next request to read, and the checkpoint of the last one read.
            let mut position = 0usize;
            let mut last: Option<Checkpoint> = None;
            let mut resume = from.filter(|from| from.at > 0);
            let mut title: Option<TitleChange> = None;
            let mut titled = 0u32;
            // The last row read, which the next goes on from, and when it was written.
            let mut previous: Option<String> = None;
            let mut latest: Option<Timestamp> = None;
            loop {
                let path = self.path.clone();
                let read = self.pool.run(move || Snapshot::load(&path)).await;
                match read {
                    Ok(Ok(snapshot)) => {
                        if let Some(from) = resume.take() {
                            match snapshot.position_of(from) {
                                Some(at) => {
                                    position = at;
                                    last = Some(from);
                                    let before = snapshot.row_before(at, &self.context);
                                    latest = before.as_ref().and_then(|row| row.at);
                                    previous = before.map(|row| row.id);
                                }
                                None => starts += 1,
                            }
                        }
                        if let Some(at) = last
                            && snapshot.position_of(at).is_none()
                        {
                            tracing::debug!(path = %self.path.display(), "a VS Code chat's requests changed under a read; reading it again");
                            starts += 1;
                            position = 0;
                            last = None;
                            title = None;
                            titled = 0;
                            previous = None;
                            latest = None;
                        }
                        let reading = last.is_some()
                            || (position < snapshot.requests.len() && snapshot.settled(position));
                        if snapshot.title != title && reading {
                            let change = snapshot.title.clone().unwrap_or(TitleChange {
                                source: TitleSource::Generated,
                                text: None,
                            });
                            // The title goes before the rows it names, so capture stamps them with
                            // it. A read that starts over says it again: capture starts the
                            // session over too, and forgets it.
                            let when = snapshot.updated.or(snapshot.created).or(latest);
                            let at = last.unwrap_or(start(starts));
                            let written = snapshot.written.ok_or(titled);
                            yield Ok((at, VscodeMessage::title_row(change, written, when, &self.context)));
                            titled += 1;
                            title = snapshot.title.clone();
                        }
                        while position < snapshot.requests.len() && snapshot.settled(position) {
                            let rows = snapshot.rows(position, &self.context);
                            let before = last;
                            position += 1;
                            let at = checkpoint(position, &request_key(&snapshot.requests[position - 1], position), starts);
                            last = Some(at);
                            let count = rows.len();
                            for (n, mut row) in rows.into_iter().enumerate() {
                                row.previous = previous.replace(row.id.clone());
                                latest = row.at.or(latest);
                                // Every row but a request's last resumes before the request, so a
                                // read stopped between them reads the whole request again.
                                let row_at = if n + 1 == count { at } else { before.unwrap_or(start(starts)) };
                                yield Ok((row_at, row));
                            }
                        }
                    }
                    // VS Code may be partway through rewriting the file: the next change reads it
                    // whole.
                    Ok(Err(err)) if changes.is_some() => {
                        tracing::debug!(path = %self.path.display(), %err, "can't read a VS Code chat yet");
                    }
                    Ok(Err(err)) => {
                        tracing::warn!(path = %self.path.display(), %err, "can't read a VS Code chat");
                        yield Err(MessageError::Incomplete);
                    }
                    Err(cancelled) => {
                        tracing::warn!(path = %self.path.display(), %cancelled, "can't read a VS Code chat");
                        yield Err(MessageError::Incomplete);
                    }
                }
                let Some(wake) = changes.as_mut() else { break };
                if wake.changed().await.is_err() {
                    // The watch is gone: what changed since it last looked is read once more,
                    // then the session ends.
                    changes = None;
                }
            }
        }
    }
}

impl Session for VscodeSession {
    type Message = VscodeMessage;

    fn id(&self) -> SessionId {
        self.id.clone()
    }

    fn messages_from(
        self,
        from: Option<Checkpoint>,
    ) -> impl Stream<Item = Result<(Checkpoint, VscodeMessage), MessageError>> + Send + 'static
    {
        self.messages_at(from)
    }

    fn read(&self) -> impl Stream<Item = Result<VscodeMessage, MessageError>> + Send + 'static {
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

/// What a [`VscodeMessage`] is.
#[derive(Debug, Clone)]
enum Kind {
    Row {
        role: Role,
        content: Vec<Content>,
        stop: Option<StopReason>,
    },
    Title(TitleChange),
}

/// One row of a VS Code chat: part of a request, or a title row that the reader made.
#[derive(Debug, Clone)]
pub struct VscodeMessage {
    id: String,
    at: Option<Timestamp>,
    kind: Kind,
    model: Option<Arc<str>>,
    provider: Option<Arc<str>>,
    context: Arc<Context>,
    /// The row before this one, which it goes on from (none for a title row).
    previous: Option<String>,
}

impl VscodeMessage {
    fn stopped(mut self, reason: StopReason) -> Self {
        if let Kind::Row { stop, .. } = &mut self.kind {
            *stop = Some(reason);
        }
        self
    }

    /// A row that gives the chat the title `change`, which the chat file had when it was
    /// `written`, else as the `nth` title row of its read. Each write of the file is a new row, so
    /// a title that the chat is renamed back to is a new row. The same write read again is the
    /// same row.
    fn title_row(
        change: TitleChange,
        written: Result<SystemTime, u32>,
        at: Option<Timestamp>,
        context: &Arc<Context>,
    ) -> Self {
        let mut keyed = change.text.as_deref().unwrap_or_default().as_bytes().to_vec();
        match written {
            Ok(written) => {
                let since = written.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
                keyed.extend_from_slice(&since.as_nanos().to_le_bytes());
            }
            Err(nth) => keyed.extend_from_slice(&nth.to_le_bytes()),
        }
        Self {
            id: format!("{SYNTHETIC}title-{:016x}", xxh3_64(&keyed)),
            at,
            kind: Kind::Title(change),
            model: None,
            provider: None,
            context: Arc::clone(context),
            previous: None,
        }
    }
}

impl Message for VscodeMessage {
    fn id(&self) -> Option<MessageId> {
        Some(MessageId::from(self.id.clone()))
    }

    /// The rows of a request share a timestamp, and keep their order only by naming the row
    /// before them.
    fn parent_id(&self) -> Option<MessageId> {
        self.previous.clone().map(MessageId::from)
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
        self.model.as_deref().map(str::to_owned)
    }

    fn provider(&self) -> Option<String> {
        self.provider.as_deref().map(str::to_owned)
    }

    fn stop_reason(&self) -> Option<StopReason> {
        match &self.kind {
            Kind::Row { stop, .. } => stop.clone(),
            Kind::Title(_) => None,
        }
    }

    fn cwd(&self) -> Option<PathBuf> {
        self.context.cwd.clone()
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
