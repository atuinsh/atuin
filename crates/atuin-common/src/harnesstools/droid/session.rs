//! Reading Factory Droid sessions.
//!
//! Droid keeps each session as `~/.factory/sessions/<project>/<id>.jsonl`, where `<project>` is
//! the session's directory with each `/` written as `-`. A `<id>.settings.json` beside it holds
//! the session's settings and token totals, and is not read.
//!
//! The transcript's first line is a `session_start` header with the session's id, title and
//! directory. The lines after it are `message` lines, which hold an Anthropic-style message
//! (`text`, `thinking`, `tool_use` and `tool_result` blocks) and link to the line before with
//! `parentId`. A `compaction_state` line carries the summary that stands in for the turns before
//! it. Droid also writes bookkeeping lines (`todo_state`, `agent_turn_outcome`), which hold no
//! conversation.
//!
//! The lines name no directory, so each row takes the one in the header.

use std::io::BufRead as _;
use std::path::{Path, PathBuf};

use futures::{Stream, StreamExt};
use jiff::Timestamp;
use serde::Deserialize;
use tokio::sync::watch;
use typed_builder::TypedBuilder;

use crate::fs::tree_watcher::{FileStat, TreeWatcher};
use crate::harnesstools::ccode::session::CcodeMessage;
use crate::harnesstools::droid::{Droid, factory_dir};
use crate::harnesstools::resume;
use crate::harnesstools::session::model::{
    Content, MessageId, Role, SessionId, TitleChange, TitleSource,
};
use crate::harnesstools::session::{
    Checkpoint, Listener, Message, MessageError, Observable, RuntimeError, Session, Sessions,
    WatchError, checkpoint_offset, modified_after, scan_sessions,
};
use crate::io::{FollowLines, PathLineReader, PooledReadLines};
use crate::json::jsonl::JsonlExt;
use crate::path::{AbsPathBuf, PathBufExt as _};
use crate::sync::BlockingPool;

/// Droid's sessions directory: `~/.factory/sessions`.
pub(crate) fn default_root() -> PathBuf {
    factory_dir().joined("sessions")
}

/// The transcript of session `id` under the sessions directory `root`: `<project>/<id>.jsonl`,
/// in whichever project holds it.
pub(crate) fn locate(root: &Path, id: &str) -> Option<PathBuf> {
    if !resume::is_plain_name(id) {
        return None;
    }
    let name = format!("{id}.jsonl");
    std::fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .filter(|project| project.file_type().is_ok_and(|t| t.is_dir()))
        .map(|project| project.path().joined(&name))
        .find(|path| path.is_file())
}

/// Whether `path`, under the sessions directory `root`, is a transcript:
/// `<project>/<id>.jsonl`.
fn is_transcript(root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    relative.components().count() == 2
        && relative.extension().is_some_and(|extension| extension == "jsonl")
}

/// The session id a transcript's file name carries.
fn session_id(path: &Path) -> Option<SessionId> {
    Some(SessionId::from(path.file_stem()?.to_string_lossy().into_owned()))
}

#[derive(Debug, Clone, TypedBuilder)]
pub struct DroidSessions {
    #[builder(default, setter(strip_option, into))]
    root: Option<PathBuf>,
    /// Runs every file read of the sessions this finds.
    pool: BlockingPool,
}

impl DroidSessions {
    fn resolve_root(&self) -> PathBuf {
        self.root.clone().unwrap_or_else(default_root)
    }
}

impl Sessions for DroidSessions {
    type Listener = DroidListener;

    fn last_active(&self) -> Option<std::time::SystemTime> {
        crate::fs::newest_modified_where(self.resolve_root(), |entry| {
            entry.path().extension().is_some_and(|extension| extension == "jsonl")
        })
    }

    fn listener(&self) -> Result<DroidListener, RuntimeError> {
        let root = self.resolve_root();
        if !root.is_dir() {
            return Err(RuntimeError::NotFound(root));
        }
        Ok(DroidListener {
            root,
            pool: self.pool.clone(),
        })
    }

    fn existing(
        &self,
    ) -> Result<impl Stream<Item = Result<DroidSession, RuntimeError>> + Send + 'static, RuntimeError>
    {
        let root = self.resolve_root();
        if !root.is_dir() {
            return Err(RuntimeError::NotFound(root));
        }
        let pool = self.pool.clone();
        Ok(async_stream::stream! {
            let sessions_pool = pool.clone();
            let scan = pool
                .run(move || {
                    let projects = root.clone();
                    scan_sessions(root, |path, is_file| {
                        if !is_file || !is_transcript(&projects, path) {
                            return None;
                        }
                        let id = session_id(path)?;
                        Some(DroidSession::open(id, path.to_path_buf(), sessions_pool.clone()))
                    })
                })
                .await;
            match scan {
                Ok(items) => {
                    for item in items {
                        yield item;
                    }
                }
                Err(cancelled) => yield Err(RuntimeError::Io(std::io::Error::other(cancelled))),
            }
        })
    }
}

impl Observable for Droid {
    type Sessions = DroidSessions;

    fn sessions(&self, pool: BlockingPool) -> DroidSessions {
        DroidSessions::builder().pool(pool).build()
    }
}

#[derive(Debug, Clone)]
pub struct DroidListener {
    root: PathBuf,
    pool: BlockingPool,
}

impl Listener for DroidListener {
    type Session = DroidSession;

    fn watch(self) -> impl Stream<Item = Result<DroidSession, WatchError>> + Send + 'static {
        let root = self.root;
        let pool = self.pool;
        async_stream::stream! {
            // The watcher reports paths under the canonical root.
            let projects = AbsPathBuf::canonicalize(&root).map_or_else(|_| root.clone(), PathBuf::from);
            let files = TreeWatcher::builder()
                .filter(move |path| is_transcript(&projects, path))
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
                let Some(id) = session_id(&path) else { continue };
                yield Ok(DroidSession {
                    id,
                    path: path.to_path_buf(),
                    changes: Some(stat),
                    pool: pool.clone(),
                });
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct DroidSession {
    id: SessionId,
    path: PathBuf,
    /// Wakes [`messages`](Session::messages) on each change to the file; `None` reads it once.
    changes: Option<watch::Receiver<FileStat>>,
    pool: BlockingPool,
}

impl DroidSession {
    /// A session over the file as it stands: [`messages`](Session::messages) ends at its end.
    #[must_use]
    pub fn open(id: SessionId, path: PathBuf, pool: BlockingPool) -> Self {
        Self {
            id,
            path,
            changes: None,
            pool,
        }
    }

    /// The directory the transcript's header names. A read from a checkpoint starts past the
    /// header, so the header is read on its own.
    async fn cwd(&self) -> Option<PathBuf> {
        let path = self.path.clone();
        self.pool.run(move || header_cwd(&path)).await.ok().flatten()
    }
}

/// The `cwd` of the `session_start` line that opens the transcript at `path`.
fn header_cwd(path: &Path) -> Option<PathBuf> {
    let mut first = Vec::new();
    std::io::BufReader::new(std::fs::File::open(path).ok()?).read_until(b'\n', &mut first).ok()?;
    let header = DroidMessage::decode(&first).ok()?;
    (header.kind == "session_start").then_some(header.cwd).flatten()
}

impl Session for DroidSession {
    type Message = DroidMessage;

    fn id(&self) -> SessionId {
        self.id.clone()
    }

    fn messages_from(
        self,
        from: Option<Checkpoint>,
    ) -> impl Stream<Item = Result<(Checkpoint, DroidMessage), MessageError>> + Send + 'static {
        async_stream::stream! {
            let mut cwd = self.cwd().await;
            let start = match from {
                Some(from) => checkpoint_offset(&self.path, &self.pool, from).await,
                None => 0,
            };
            // A checkpoint names a line's end, never 0: read from there, it no longer held.
            let over = from.is_some() && start == 0;
            let lines = FollowLines::new(PooledReadLines::new(
                PathLineReader::at(&self.path, start),
                self.pool,
            ));
            let messages = match self.changes {
                Some(changes) => lines.follow(changes).left_stream(),
                None => lines.read_to_end().right_stream(),
            }
            .json_with(DroidMessage::decode);
            for await item in messages {
                yield match item {
                    Ok((line, message)) => {
                        if message.kind == "session_start" {
                            cwd.clone_from(&message.cwd);
                        }
                        let message = message.in_dir(cwd.clone());
                        Ok((Checkpoint::after(&line).started_over(over), message))
                    }
                    Err(err) => Err(MessageError::from(err)),
                };
            }
        }
    }

    fn read(&self) -> impl Stream<Item = Result<DroidMessage, MessageError>> + Send + 'static {
        let session = Self::open(self.id.clone(), self.path.clone(), self.pool.clone());
        session.messages_from(None).map(|item| item.map(|(_, message)| message))
    }

    async fn changed_after(mut self, since: std::time::SystemTime) -> Option<Self> {
        modified_after(self.changes.as_mut(), since).await?;
        Some(self)
    }
}

/// One line of a Droid transcript (`~/.factory/sessions/<project>/<id>.jsonl`).
///
/// Loosely typed fields stay [`serde_json::Value`]: a line whose shape a newer Droid changed must
/// still parse.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DroidMessage {
    #[serde(rename = "type")]
    kind: String,
    id: Option<String>,
    parent_id: Option<String>,
    timestamp: Option<String>,
    message: Option<Box<serde_json::Value>>,
    /// The session's title, on the `session_start` line.
    title: Option<String>,
    /// Whether the user named the session, on the `session_start` line.
    is_session_title_manually_set: Option<bool>,
    /// The session's directory: on the `session_start` line, and on every row once read.
    cwd: Option<PathBuf>,
    /// The summary a `compaction_state` line carries.
    summary_text: Option<String>,
}

impl DroidMessage {
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }

    fn in_dir(mut self, cwd: Option<PathBuf>) -> Self {
        self.cwd = cwd;
        self
    }

    /// The message a `message` line holds.
    fn message(&self) -> Option<&serde_json::Value> {
        self.message.as_deref().filter(|_| self.kind == "message")
    }

    fn raw_role(&self) -> Option<&str> {
        self.message()?["role"].as_str()
    }

    /// A user-role line Droid wrote itself: context only the model sees (`llm_only`), or a notice
    /// only the user sees (`systemNotice`), such as "Skill activated".
    fn injected(&self) -> bool {
        self.message().is_some_and(|message| {
            message["visibility"].as_str() == Some("llm_only")
                || message["systemNotice"].as_bool() == Some(true)
        })
    }

    fn blocks(&self) -> &[serde_json::Value] {
        self.message().and_then(|message| message["content"].as_array()).map_or(&[], Vec::as_slice)
    }

    /// A user line carrying only tools' results.
    fn tool_result_line(&self) -> bool {
        let blocks = self.blocks();
        !blocks.is_empty() && blocks.iter().all(|b| b["type"].as_str() == Some("tool_result"))
    }
}

impl Message for DroidMessage {
    /// A `message` line's id. A `compaction_state` line names no parent, and the messages after
    /// it go on from the message before it, so the summary takes no id and stays beside the
    /// conversation.
    fn id(&self) -> Option<MessageId> {
        self.id.clone().filter(|_| self.kind == "message").map(MessageId::from)
    }

    fn role(&self) -> Role {
        match self.kind.as_str() {
            "message" => match self.raw_role() {
                Some("user") if self.injected() => Role::System,
                Some("user") if self.tool_result_line() => Role::Tool,
                Some("user") => Role::User,
                Some("assistant") => Role::Assistant,
                Some("system") => Role::System,
                other => Role::Other(other.unwrap_or("message").to_owned()),
            },
            "compaction_state" => Role::System,
            other => Role::Other(other.to_owned()),
        }
    }

    fn timestamp(&self) -> Option<Timestamp> {
        self.timestamp.as_deref().and_then(|s| s.parse::<Timestamp>().ok())
    }

    fn content(&self) -> Vec<Content> {
        if self.kind == "compaction_state" {
            return self.summary_text.clone().map(Content::Summary).into_iter().collect();
        }
        if let Some(text) = self.message().and_then(|m| m["content"].as_str()) {
            return vec![Content::Text(text.to_owned())];
        }
        self.blocks().iter().map(CcodeMessage::block).collect()
    }

    fn model(&self) -> Option<String> {
        self.message()?["modelId"].as_str().map(str::to_owned)
    }

    fn provider(&self) -> Option<String> {
        self.message()?["apiProvider"].as_str().map(str::to_owned)
    }

    fn cwd(&self) -> Option<PathBuf> {
        self.cwd.clone()
    }

    fn parent_id(&self) -> Option<MessageId> {
        self.parent_id.clone().filter(|_| self.kind == "message").map(MessageId::from)
    }

    /// The title on the `session_start` line: the user's, when they named the session, else the
    /// one Droid generated.
    fn title(&self) -> Option<TitleChange> {
        if self.kind != "session_start" {
            return None;
        }
        let source = if self.is_session_title_manually_set == Some(true) {
            TitleSource::Named
        } else {
            TitleSource::Generated
        };
        self.title.as_deref().map(|text| TitleChange::new(source, text))
    }
}

#[cfg(test)]
pub(crate) mod tests;
