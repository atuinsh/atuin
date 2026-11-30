//! Antigravity CLI conversations: one directory per conversation under `brain/` in the CLI's data
//! directory, `brain/<conversation>/.system_generated/logs/`, holding `transcript_full.jsonl`, the
//! conversation's append-only transcript. The compact `transcript.jsonl` beside it encodes some
//! tool arguments as JSON strings and can cut fields short, so the reader reads the full one.
//!
//! The transcript is one step per line, `{step_index, source, type, status, created_at, content}`
//! (as of Antigravity CLI 1.5.20; the format is not documented). The steps that are conversation:
//! - `USER_INPUT`: what the user typed, inside `<USER_REQUEST>`. The blocks the CLI adds after it
//!   for the model (`<ADDITIONAL_METADATA>`, `<USER_SETTINGS_CHANGE>`) are left out.
//! - `PLANNER_RESPONSE`: the model's reply: `content`, its reasoning (`thinking`) and its tool
//!   calls (`tool_calls`, each `{name, args}`), with the model and the call's usage
//!   (`input_tokens`, `cache_read_tokens`, `output_tokens`).
//! - `GENERIC`: a tool's output. The steps after a reply answer its calls in order, one step per
//!   call. No step names a call, so the reader names each call by its step and position
//!   (`<step>:<n>`), and each output by the call it answers. The timing lines the CLI puts at the
//!   top of an output (`Created At:`, `Completed At:`) are left out. A step is `DONE` however its
//!   tool fared, so an output is an error when its step isn't `DONE`, or when it is a command's
//!   that exited with a code other than 0 (`Command exited with code 1.`).
//! - `SYSTEM_MESSAGE`: context given to the model, such as a hook's output or a notice from the
//!   CLI, read as a system row.
//!
//! Any other step is skipped.
//!
//! **Context.** No step says where the conversation works, and none names it. The CLI's
//! `conversation_summaries.db` does (see the `summary` module): the reader stamps its
//! directory on every row, and yields the title and directory as a row of their own whenever
//! either changes. That row holds nothing but the title and directory, and goes with the line it
//! was found after. Its id is made of the two, so a read started over names the
//! conversation under the same row. The CLI writes the summary only once a turn ends, so a reader
//! that follows the transcript also checks the summary every `SUMMARY_POLL` while it lacks the
//! directory, or the title for a while after the last line. A read resumed past a checkpoint
//! names the conversation at once, with the line the checkpoint was taken after.
//!
//! **Rows wait for the directory.** Capture leaves out the tool calls of a conversation in a
//! directory history ignores (`cwd_filter`), which it can only tell from the directory. So a
//! reader that follows the transcript holds its rows back while the summary names no directory,
//! and lets them go, with the directory, once it does. A conversation whose summary still names
//! none `SUMMARY_WAIT` after its last line lets them go without one. A read of the transcript as
//! it stands, such as an import, holds nothing. A row that goes without a directory goes without
//! its tool calls' input and output too, as capture keeps a call when `threads.capture_tools` is
//! off: the directory they ran in might be one history ignores. Capture also withholds the output
//! of such a call when the output comes in a later row, because a call without its input can't be
//! checked. A call that the transcript gives no arguments has an empty object as its input, so
//! only a call the reader withheld has none.
//!
//! **Ids and links.** A row's id is its `step_index`, unique within the transcript and kept when
//! the conversation is resumed. Steps name no parent, so the reader names each row's parent
//! itself: the conversation row before it in file order. A context row is no one's parent and
//! names none. There is no git branch.

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use futures::{Stream, StreamExt};
use jiff::Timestamp;
use serde::Deserialize;
use tokio::sync::watch;
use typed_builder::TypedBuilder;

use super::summary::{Summary, SummaryWatch};
use crate::fs::tree_watcher::{FileStat, TreeWatcher};
use crate::harnesstools::agy::{Agy, home};
use crate::harnesstools::resume;
use crate::harnesstools::session::model::{
    Content, MessageId, Role, StopReason, TitleChange, TitleSource, ToolCallId, ToolResult,
    ToolUse, Usage,
};
use crate::harnesstools::session::synthetic::SYNTHETIC;
use crate::harnesstools::session::{
    Checkpoint, Listener, Message, MessageError, Observable, RuntimeError, Session, SessionId,
    Sessions, WatchError, checkpoint_offset, modified_after, scan_sessions,
};
use crate::io::{FollowLines, Line, PathLineReader, PooledReadLines};
use crate::json::jsonl::JsonlExt;
use crate::path::{AbsPathBuf, PathBufExt as _};
use crate::sync::BlockingPool;

/// The directory under the data directory holding a directory per conversation.
pub(crate) const BRAIN_DIR: &str = "brain";
/// A conversation's transcript, under its directory's [`LOGS_DIR`].
pub(crate) const TRANSCRIPT_FILE: &str = "transcript_full.jsonl";
/// Where a conversation's directory keeps its transcript.
const LOGS_DIR: [&str; 2] = [".system_generated", "logs"];

/// How often a followed transcript's summary is looked at between its lines, while the reader
/// waits for it (see the module docs).
const SUMMARY_POLL: Duration = Duration::from_secs(2);

/// How long after a followed transcript's last line the reader goes on waiting for the summary: for
/// a title, which the CLI gives an interactive conversation as its first turn ends and a
/// print-mode one never; and for a directory, before the rows it held go on without one.
const SUMMARY_WAIT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, TypedBuilder)]
pub struct AgySessions {
    /// The CLI's data directory; its default when `None`.
    #[builder(default, setter(strip_option, into))]
    home: Option<PathBuf>,
    /// Runs every file read of the sessions this finds.
    pool: BlockingPool,
}

impl AgySessions {
    fn resolve_home(&self) -> PathBuf {
        self.home.clone().unwrap_or_else(home)
    }
}

/// The transcript of conversation `id` in the data directory `home`, whether or not it is there.
pub(crate) fn transcript(home: &Path, id: &str) -> Option<PathBuf> {
    resume::is_plain_name(id).then(|| {
        LOGS_DIR
            .iter()
            .fold(home.join(BRAIN_DIR).joined(id), |path, part| path.joined(part))
            .joined(TRANSCRIPT_FILE)
    })
}

/// The transcript of conversation `id` in the data directory `home`, when it is there.
pub(crate) fn locate(home: &Path, id: &str) -> Option<PathBuf> {
    transcript(home, id).filter(|path| path.is_file())
}

/// The conversation whose transcript `path` is, under the `brain` directory `brain`:
/// `<brain>/<conversation>/.system_generated/logs/transcript_full.jsonl`. The rest of a
/// conversation's directory (the compact transcript, its `chunks/`, `steps/`, `scratch/`) is not
/// read.
fn conversation_of(brain: &Path, path: &Path) -> Option<SessionId> {
    let relative = path.strip_prefix(brain).ok()?;
    let parts: Vec<&std::ffi::OsStr> = relative
        .components()
        .map(|part| match part {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect::<Option<_>>()?;
    match parts[..] {
        [id, generated, logs, file]
            if generated == LOGS_DIR[0] && logs == LOGS_DIR[1] && file == TRANSCRIPT_FILE =>
        {
            Some(SessionId::from(id.to_string_lossy().into_owned()))
        }
        _ => None,
    }
}

impl Sessions for AgySessions {
    type Listener = AgyListener;

    fn last_active(&self) -> Option<SystemTime> {
        crate::fs::newest_modified_where(self.resolve_home().joined(BRAIN_DIR), |entry| {
            entry.file_type().is_ok_and(|t| t.is_dir()) || entry.file_name() == TRANSCRIPT_FILE
        })
    }

    fn listener(&self) -> Result<AgyListener, RuntimeError> {
        let home = self.resolve_home();
        let brain = home.join(BRAIN_DIR);
        if !brain.is_dir() {
            return Err(RuntimeError::NotFound(brain));
        }
        Ok(AgyListener {
            home,
            pool: self.pool.clone(),
        })
    }

    fn existing(
        &self,
    ) -> Result<impl Stream<Item = Result<AgySession, RuntimeError>> + Send + 'static, RuntimeError>
    {
        let home = self.resolve_home();
        let brain = home.join(BRAIN_DIR);
        if !brain.is_dir() {
            return Err(RuntimeError::NotFound(brain));
        }
        let pool = self.pool.clone();
        Ok(async_stream::stream! {
            let sessions_pool = pool.clone();
            let scan = pool
                .run(move || {
                    let root = brain.clone();
                    scan_sessions(brain, |path, is_file| {
                        let id = conversation_of(&root, path).filter(|_| is_file)?;
                        Some(AgySession::open(id, path.to_path_buf(), home.clone(), sessions_pool.clone()))
                    })
                })
                .await;
            match scan {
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

impl Observable for Agy {
    type Sessions = AgySessions;

    fn sessions(&self, pool: BlockingPool) -> AgySessions {
        AgySessions::builder().pool(pool).build()
    }
}

#[derive(Debug, Clone)]
pub struct AgyListener {
    home: PathBuf,
    pool: BlockingPool,
}

impl Listener for AgyListener {
    type Session = AgySession;

    fn watch(self) -> impl Stream<Item = Result<AgySession, WatchError>> + Send + 'static {
        let (home, pool) = (self.home, self.pool);
        async_stream::stream! {
            let root = home.join(BRAIN_DIR);
            // The watcher reports paths under the canonical root.
            let brain = AbsPathBuf::canonicalize(&root).map_or_else(|_| root.clone(), PathBuf::from);
            let files = {
                let brain = brain.clone();
                TreeWatcher::builder()
                    .filter(move |path| conversation_of(&brain, path).is_some())
                    .watch(&root)
            };
            let files = match files {
                Ok(files) => files,
                Err(err) => {
                    yield Err(WatchError::from(err));
                    return;
                }
            };
            for await file in files {
                let (path, stat) = file.into_parts();
                let Some(id) = conversation_of(&brain, &path) else { continue };
                yield Ok(AgySession {
                    changes: Some(stat),
                    ..AgySession::open(id, path.to_path_buf(), home.clone(), pool.clone())
                });
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct AgySession {
    id: SessionId,
    /// The transcript.
    path: PathBuf,
    /// The CLI's data directory, which holds the summary database.
    home: PathBuf,
    /// Wakes [`messages`](Session::messages) on each change to the transcript; `None` reads it
    /// once.
    changes: Option<watch::Receiver<FileStat>>,
    pool: BlockingPool,
    /// How long a followed transcript's rows wait for the summary to name the directory.
    summary_wait: Duration,
}

impl AgySession {
    /// A conversation over the transcript `path` as it stands, with its summary in the data
    /// directory `home`: [`messages`](Session::messages) ends at the transcript's end.
    #[must_use]
    pub const fn open(id: SessionId, path: PathBuf, home: PathBuf, pool: BlockingPool) -> Self {
        Self {
            id,
            path,
            home,
            changes: None,
            pool,
            summary_wait: SUMMARY_WAIT,
        }
    }

    /// This conversation, its rows waiting `wait` for the summary rather than `SUMMARY_WAIT`.
    #[cfg(test)]
    fn waiting_for_the_summary(mut self, wait: Duration) -> Self {
        self.summary_wait = wait;
        self
    }

    /// The messages of the transcript from byte `start`, each with the checkpoint just past its
    /// line, following the transcript when `changes` is given.
    fn messages_at(
        self,
        start: u64,
        over: bool,
    ) -> impl Stream<Item = Result<(Checkpoint, AgyMessage), MessageError>> + Send + 'static {
        async_stream::stream! {
            let (path, pool) = (self.path.clone(), self.pool.clone());
            let reading = pool.run(move || Reading::before(&path, start)).await;
            let mut reading = match reading.map_err(io::Error::other).and_then(|read| read) {
                Ok(reading) => reading,
                Err(err) => {
                    tracing::warn!(
                        ?err,
                        path = %self.path.display(),
                        "failed to read the steps before a checkpoint; reading on without them"
                    );
                    Reading::default()
                }
            };
            let mut summary = SummaryWatch::new(self.home.clone(), self.id.to_string());
            // The summary first: every row carries the directory it names.
            let mut renamed = summary.refresh().await;
            let following = self.changes.is_some();
            // The checkpoint and time of the last line read, which a context row goes with: for a
            // read resumed past a checkpoint, the line the checkpoint was taken after.
            let mut last: Option<(Checkpoint, Option<Timestamp>)> = None;
            if start > 0 {
                let path = self.path.clone();
                let before = pool
                    .run(move || std::fs::File::open(path).and_then(|file| Line::ending_at(&file, start)))
                    .await;
                if let Ok(Ok(Some(line))) = before {
                    let at = Step::decode(&line.bytes).ok().and_then(|step| step.timestamp());
                    last = Some((Checkpoint::after(&line).started_over(over), at));
                }
            }
            // A resumed read whose summary is there names the conversation at once, rather than
            // with the next line, which may never come.
            if let Some((checkpoint, at)) = last
                && std::mem::take(&mut renamed)
                && let Some(row) = context_row(summary.current(), at)
            {
                yield Ok((checkpoint, row));
            }
            let lines = FollowLines::new(PooledReadLines::new(
                PathLineReader::at(&self.path, start),
                self.pool.clone(),
            ));
            let steps = match self.changes.clone() {
                Some(changes) => lines.follow(changes).left_stream(),
                None => lines.read_to_end().right_stream(),
            }
            .json_with(Step::decode);
            futures::pin_mut!(steps);
            let mut poll = tokio::time::interval(SUMMARY_POLL);
            poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut generation = None;
            let mut last_read = tokio::time::Instant::now();
            // The rows of a followed transcript read while its directory is unknown (see the
            // module docs), each with its checkpoint.
            let mut held: Vec<(Checkpoint, AgyMessage)> = Vec::new();
            loop {
                let waiting = following
                    && last.is_some()
                    && (summary.current().cwd.is_none()
                        || (summary.current().title.is_none() && last_read.elapsed() < self.summary_wait));
                tokio::select! {
                    biased;
                    item = steps.next() => {
                        let Some(item) = item else { break };
                        let (line, step) = match item {
                            Ok(item) => item,
                            Err(err) => {
                                yield Err(MessageError::from(err));
                                continue;
                            }
                        };
                        // Started over from the transcript's first byte: nothing read before
                        // counts, and the conversation is named again.
                        if generation.replace(line.generation).is_some_and(|seen| seen != line.generation) {
                            reading = Reading::default();
                            held.clear();
                            renamed = true;
                        }
                        let checkpoint = Checkpoint::after(&line).started_over(over);
                        renamed |= summary.refresh().await;
                        for released in release(&mut held, summary.current(), false) {
                            yield Ok(released);
                        }
                        let at = step.timestamp();
                        if let Some(mut message) = reading.absorb(&step, &self.id, summary.current()) {
                            match (summary.current().cwd.is_some(), following) {
                                (true, _) => yield Ok((checkpoint, message)),
                                (false, true) => held.push((checkpoint, message)),
                                (false, false) => {
                                    message.withhold_tool_payloads();
                                    yield Ok((checkpoint, message));
                                }
                            }
                        }
                        last = Some((checkpoint, at));
                        last_read = tokio::time::Instant::now();
                        // The context after the line's own row, so a crash between the two loses
                        // only the context row, which the next read names again. Not past a held
                        // row: its checkpoint would skip that row.
                        if held.is_empty()
                            && std::mem::take(&mut renamed)
                            && let Some(row) = context_row(summary.current(), at)
                        {
                            yield Ok((checkpoint, row));
                        }
                    }
                    _ = poll.tick(), if waiting => {
                        renamed |= summary.refresh().await;
                        // Gone quiet with no directory: the summary isn't coming, so the rows go
                        // on without one.
                        let quiet = last_read.elapsed() >= self.summary_wait;
                        for released in release(&mut held, summary.current(), quiet) {
                            yield Ok(released);
                        }
                        if held.is_empty()
                            && let Some((checkpoint, at)) = last
                            && std::mem::take(&mut renamed)
                            && let Some(row) = context_row(summary.current(), at)
                        {
                            yield Ok((checkpoint, row));
                        }
                    }
                }
            }
            for released in release(&mut held, summary.current(), true) {
                yield Ok(released);
            }
        }
    }
}

/// The rows `held` while the conversation's directory was unknown, stamped with the directory
/// `summary` names now: all of them once it names one, or when `anyway`; else none. Let go
/// without a directory, they go without their tool calls' input and output (see the module docs).
fn release(
    held: &mut Vec<(Checkpoint, AgyMessage)>,
    summary: &Summary,
    anyway: bool,
) -> Vec<(Checkpoint, AgyMessage)> {
    if summary.cwd.is_none() && !anyway {
        return Vec::new();
    }
    let mut released = std::mem::take(held);
    for (_, message) in &mut released {
        message.cwd.clone_from(&summary.cwd);
        if message.cwd.is_none() {
            message.withhold_tool_payloads();
        }
    }
    released
}

impl Session for AgySession {
    type Message = AgyMessage;

    fn id(&self) -> SessionId {
        self.id.clone()
    }

    fn messages_from(
        self,
        from: Option<Checkpoint>,
    ) -> impl Stream<Item = Result<(Checkpoint, AgyMessage), MessageError>> + Send + 'static {
        async_stream::stream! {
            let start = match from {
                Some(from) => checkpoint_offset(&self.path, &self.pool, from).await,
                None => 0,
            };
            // A checkpoint names a line's end, never 0: read from there, it no longer held.
            let over = from.is_some() && start == 0;
            for await item in self.messages_at(start, over) {
                yield item;
            }
        }
    }

    fn read(&self) -> impl Stream<Item = Result<AgyMessage, MessageError>> + Send + 'static {
        Self {
            changes: None,
            ..self.clone()
        }
        .messages_at(0, false)
        .map(|item| item.map(|(_, message)| message))
    }

    async fn changed_after(mut self, since: SystemTime) -> Option<Self> {
        modified_after(self.changes.as_mut(), since).await?;
        Some(self)
    }
}

/// One step of the transcript, with the fields the reader reads. A step whose shape a newer CLI
/// changed still parses: every field but its type may be missing.
#[derive(Debug, Clone, Deserialize)]
struct Step {
    step_index: Option<u64>,
    #[serde(rename = "type")]
    kind: String,
    status: Option<String>,
    created_at: Option<String>,
    content: Option<String>,
    thinking: Option<String>,
    model: Option<String>,
    input_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    output_tokens: Option<u64>,
    #[serde(default)]
    tool_calls: Vec<StepCall>,
}

#[derive(Debug, Clone, Deserialize)]
struct StepCall {
    #[serde(default)]
    name: String,
    #[serde(default)]
    args: serde_json::Value,
}

impl Step {
    fn decode(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }

    fn timestamp(&self) -> Option<Timestamp> {
        self.created_at.as_deref().and_then(|at| at.parse().ok())
    }

    /// Whether the step finished. A step that didn't (a tool the user denied, a call that
    /// failed) has another status.
    fn done(&self) -> bool {
        self.status.as_deref().is_none_or(|status| status == "DONE")
    }

    fn usage(&self) -> Option<Usage> {
        let (input, cache_read, output) =
            (self.input_tokens, self.cache_read_tokens, self.output_tokens);
        (input.is_some() || cache_read.is_some() || output.is_some()).then_some(Usage {
            input,
            output,
            cache_read,
            cache_write: None,
            reasoning: None,
        })
    }
}

/// What the user typed, from a `USER_INPUT` step's content: the text inside `<USER_REQUEST>`, or
/// the whole content when it has no such block.
fn user_request(content: &str) -> &str {
    const OPEN: &str = "<USER_REQUEST>";
    const CLOSE: &str = "</USER_REQUEST>";
    let Some((_, rest)) = content.split_once(OPEN) else {
        return content.trim();
    };
    rest.split_once(CLOSE).map_or(rest, |(request, _)| request).trim()
}

/// A tool's output, from a `GENERIC` step's content, without the timing lines at its top.
fn tool_output(content: &str) -> &str {
    let mut rest = content;
    while rest.starts_with("Created At: ") || rest.starts_with("Completed At: ") {
        rest = rest.split_once('\n').map_or("", |(_, after)| after);
    }
    rest
}

/// Whether a tool's output is that of a command that exited with a code other than 0: the CLI
/// opens a `run_command` output with `Command exited with code <n>.`, and marks its step `DONE`
/// whatever the code.
fn command_failed(output: &str) -> bool {
    output
        .strip_prefix("Command exited with code ")
        .and_then(|rest| rest.split_once('.'))
        .and_then(|(code, _)| code.parse::<i64>().ok())
        .is_some_and(|code| code != 0)
}

/// The context a `SYSTEM_MESSAGE` step gave the model: the text inside its `<SYSTEM_MESSAGE>`
/// block, or the whole content when it has none. The CLI names the tag in its preamble too, so
/// the block is the last opening tag's.
fn system_message(content: &str) -> &str {
    const OPEN: &str = "<SYSTEM_MESSAGE>";
    const CLOSE: &str = "</SYSTEM_MESSAGE>";
    let Some((_, rest)) = content.rsplit_once(OPEN) else {
        return content.trim();
    };
    rest.rsplit_once(CLOSE).map_or(rest, |(message, _)| message).trim()
}

/// What the reader carries from one step to the ones after it.
#[derive(Debug, Default)]
struct Reading {
    /// The id of the last conversation row, which the next names as its parent.
    last_row: Option<String>,
    /// The calls of the last reply that no output has answered yet, in order.
    pending: VecDeque<ToolCallId>,
}

impl Reading {
    /// The state as of byte `start` of the transcript at `path`: what the steps before it say,
    /// for a read that resumes from a checkpoint there. A line that doesn't parse says nothing.
    fn before(path: &Path, start: u64) -> io::Result<Self> {
        let mut reading = Self::default();
        if start == 0 {
            return Ok(reading);
        }
        let lines = BufReader::new(std::fs::File::open(path)?.take(start));
        let id = SessionId::from(String::new());
        for line in lines.split(b'\n') {
            if let Ok(step) = Step::decode(&line?) {
                reading.absorb(&step, &id, &Summary::default());
            }
        }
        Ok(reading)
    }

    /// Take `step` of conversation `id` in: the row it is, or `None` for a step the reader
    /// skips.
    fn absorb(&mut self, step: &Step, id: &SessionId, summary: &Summary) -> Option<AgyMessage> {
        let index = step.step_index?;
        let at = step.timestamp();
        let text = step.content.as_deref().unwrap_or_default();
        let (role, content) = match step.kind.as_str() {
            "USER_INPUT" => {
                let request = user_request(text);
                if request.is_empty() {
                    return None;
                }
                (Role::User, vec![Content::Text(request.to_owned())])
            }
            "PLANNER_RESPONSE" => {
                let mut content = Vec::new();
                if let Some(thinking) = step.thinking.as_deref().filter(|t| !t.trim().is_empty()) {
                    content.push(Content::Reasoning(thinking.to_owned()));
                }
                if !text.trim().is_empty() {
                    content.push(Content::Text(text.to_owned()));
                }
                self.pending.clear();
                for (n, call) in step.tool_calls.iter().enumerate() {
                    let call_id = ToolCallId::from(format!("{index}:{n}"));
                    self.pending.push_back(call_id.clone());
                    content.push(Content::ToolUse(ToolUse {
                        id: call_id,
                        name: call.name.clone(),
                        input: if call.args.is_null() {
                            serde_json::Value::Object(serde_json::Map::new())
                        } else {
                            call.args.clone()
                        },
                    }));
                }
                (Role::Assistant, content)
            }
            "GENERIC" => {
                let call =
                    self.pending.pop_front().unwrap_or_else(|| ToolCallId::from(index.to_string()));
                let output = tool_output(text);
                let result = ToolResult {
                    call,
                    output: serde_json::Value::String(output.to_owned()),
                    error: !step.done() || command_failed(output),
                };
                (Role::Tool, vec![Content::ToolResult(result)])
            }
            "SYSTEM_MESSAGE" => {
                let message = system_message(text);
                if message.is_empty() {
                    return None;
                }
                (Role::System, vec![Content::Text(message.to_owned())])
            }
            _ => return None,
        };
        let replied = role == Role::Assistant;
        let calls = replied && !step.tool_calls.is_empty();
        let row = index.to_string();
        Some(AgyMessage {
            parent_row: self.last_row.replace(row.clone()),
            id: row,
            role,
            content,
            at,
            model: step.model.clone().filter(|_| replied),
            usage: step.usage().filter(|_| replied),
            stop_reason: (replied && step.done()).then_some(if calls {
                StopReason::ToolUse
            } else {
                StopReason::EndTurn
            }),
            turn: replied.then(|| format!("{id}/{index}")),
            cwd: summary.cwd.clone(),
            title: None,
        })
    }
}

/// The kind of the reader's own context rows, which no step has: their role, as Copilot's title
/// rows are read under theirs.
const CONTEXT_ROW: &str = "atuin-title";

/// A row naming the conversation's title and directory as `summary` gives them, read with a line
/// of time `at` (see the module docs); `None` when the summary names neither.
fn context_row(summary: &Summary, at: Option<Timestamp>) -> Option<AgyMessage> {
    if summary.title.is_none() && summary.cwd.is_none() {
        return None;
    }
    let key = format!(
        "{}\0{}",
        summary.title.as_deref().unwrap_or_default(),
        summary.cwd.as_deref().map(Path::to_string_lossy).unwrap_or_default()
    );
    Some(AgyMessage {
        id: format!("{SYNTHETIC}context-{:016x}", xxhash_rust::xxh3::xxh3_64(key.as_bytes())),
        role: Role::Other(CONTEXT_ROW.to_owned()),
        content: Vec::new(),
        at,
        model: None,
        usage: None,
        stop_reason: None,
        turn: None,
        cwd: summary.cwd.clone(),
        parent_row: None,
        title: summary
            .title
            .as_deref()
            .map(|title| TitleChange::new(TitleSource::Generated, title)),
    })
}

/// One conversation row of an Antigravity transcript, or a context row (see the module docs).
#[derive(Debug, Clone)]
pub struct AgyMessage {
    id: String,
    role: Role,
    content: Vec<Content>,
    at: Option<Timestamp>,
    model: Option<String>,
    usage: Option<Usage>,
    stop_reason: Option<StopReason>,
    /// The model call, on a reply: the conversation and the step.
    turn: Option<String>,
    cwd: Option<PathBuf>,
    /// The row before this one; none on a context row.
    parent_row: Option<String>,
    title: Option<TitleChange>,
}

impl AgyMessage {
    /// Drop what its tool calls were given and what they returned, keeping which tools ran.
    fn withhold_tool_payloads(&mut self) {
        for block in &mut self.content {
            match block {
                Content::ToolUse(call) => call.input = serde_json::Value::Null,
                Content::ToolResult(result) => result.output = serde_json::Value::Null,
                _ => {}
            }
        }
    }
}

impl Message for AgyMessage {
    fn id(&self) -> Option<MessageId> {
        Some(MessageId::from(self.id.clone()))
    }

    fn role(&self) -> Role {
        self.role.clone()
    }

    fn timestamp(&self) -> Option<Timestamp> {
        self.at
    }

    fn content(&self) -> Vec<Content> {
        self.content.clone()
    }

    fn model(&self) -> Option<String> {
        self.model.clone()
    }

    fn usage(&self) -> Option<Usage> {
        self.usage
    }

    fn stop_reason(&self) -> Option<StopReason> {
        self.stop_reason.clone()
    }

    fn cwd(&self) -> Option<PathBuf> {
        self.cwd.clone()
    }

    fn parent_id(&self) -> Option<MessageId> {
        self.parent_row.clone().map(MessageId::from)
    }

    fn turn_id(&self) -> Option<String> {
        self.turn.clone()
    }

    fn title(&self) -> Option<TitleChange> {
        self.title.clone()
    }
}

#[cfg(test)]
pub(crate) mod tests;
