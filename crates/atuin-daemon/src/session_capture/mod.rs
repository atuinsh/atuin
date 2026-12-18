mod engine;
#[cfg(test)]
mod hooks;
mod import;
mod message_enricher;
mod policy;
mod tools;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use atuin_client::ai_session::{
    AiSessionDatabase, AiSessionStore, Appended, AppendedRecord, AtuinSessionId, DbError,
    HarnessKind, HarnessSession, Message, PushError, SearchTerms, Session, SessionFilter,
    SessionMatch,
};
use atuin_client::legacy_migration::{
    LegacyMigrationSnapshot, LegacyMigrationStats, LegacyMigrationTask, MigrationOutcome,
};
use atuin_client::record::decode::map_parallel;
use atuin_client::record::sqlite_store::SqliteStore;
use atuin_common::futures::Backoff;
use atuin_common::harnesstools::session::pushed::PushedMessage;
use atuin_common::harnesstools::session::{AnyMessage, Content, Role, SessionId, ToolCallId};
use atuin_common::sync::BlockingPool;
use atuin_domain::record::HostId;
use engine::SessionCaptureEngine;
use futures::{FutureExt, Stream, StreamExt};
pub use import::ImportProgress;
use import::SessionImporter;
#[cfg(feature = "octavo")]
use jiff::Timestamp;
use message_enricher::MessageEnricher;
pub use policy::CapturePolicy;
use policy::Verdict;
use tokio::sync::{Mutex, broadcast, watch};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::BroadcastStream;
pub use tools::ToolCapture;

#[cfg(feature = "octavo")]
use crate::octavo::{Octavo, UserId};

const NOP_STORE_TIMEOUT: Duration = Duration::from_secs(5);

/// Backoff between failed warm-up reads for a resumed session.
const WARM_BACKOFF: Backoff = Backoff::Exponential {
    initial: Duration::from_millis(100),
    max: Duration::from_secs(30),
    factor: NonZeroU32::new(2).unwrap(),
};

/// Where appended rows come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Captured as they happen: each thread one written since capture started is stored new in
    /// may be shared.
    Live,
    /// Read from a harness's past sessions, whose threads no config file shares.
    Import,
}

#[derive(Debug, Clone)]
pub enum SessionTailEvent {
    SessionStarted(Session),
    SessionUpdated(Session),
    Message(Message),
}

#[derive(Debug, thiserror::Error)]
pub enum AppendError {
    #[error(transparent)]
    Database(#[from] DbError),
    #[error(transparent)]
    Push(#[from] PushError),
    /// The threads store failed to open or to finish its startup migration, so the thread tables
    /// may be missing stored messages. Capture can't trust its dedup check then, so it writes
    /// nothing until the daemon restarts.
    #[error("the threads store is unavailable")]
    Unavailable,
    /// The append panicked, or the runtime is shutting down.
    #[error("thread capture stopped unexpectedly")]
    Aborted,
}

#[derive(Debug, thiserror::Error)]
pub enum RebuildError {
    /// The threads store failed to open or to finish its startup migration, so the daemon can't
    /// rebuild the thread tables until it restarts. A store whose earlier rebuild failed can be
    /// rebuilt again.
    #[error("the threads store is unavailable: it failed to open or recover at startup")]
    Unavailable,
    #[error(transparent)]
    Database(#[from] DbError),
    /// The rebuild panicked, or the runtime is shutting down.
    #[error("the threads rebuild stopped unexpectedly")]
    Aborted,
}

/// Owned mutex guard serializing session capture, warm-up reads, and derived-table rebuilds.
type CaptureLock = tokio::sync::OwnedMutexGuard<()>;

/// Cheap to clone because every clone shares the stores, the tail channel, the capture lock, and
/// the store state.
#[derive(Clone)]
pub(crate) struct Sink {
    records: AiSessionStore,
    tail: broadcast::Sender<SessionTailEvent>,
    /// Serializes dedup checks, capture policy, atomic writes, warm-ups, and derived rebuilds.
    capture_lock: Arc<Mutex<()>>,
    /// Store lifecycle state that pauses capture during migration or rebuild and blocks writes
    /// when unavailable.
    state: watch::Receiver<StoreState>,
    /// What [`sanitize`] keeps of tool calls, live and imported alike.
    tools: ToolCapture,
    /// What capture keeps beyond that: the user's filters, credential files, and redaction.
    policy: Arc<CapturePolicy>,
    /// Calls seen running a command whose output may carry a credential, and not answered yet:
    /// their results' output is never kept (see [`Self::withhold_unsafe_output`]).
    unsafe_calls: Arc<parking_lot::Mutex<UnsafeCalls>>,
    /// Sessions identified as internal Atuin Interrupt judge runs (by prompt marker
    /// `[atuin-judge-thread]` or isolated `atuin-judge-thread` working directory): ignored so
    /// judge transcripts are never stored, projected, or uploaded to Atuin Hub.
    ignored_sessions: Arc<parking_lot::Mutex<HashSet<HarnessSession>>>,
    /// Hears of every row that this host captures, live or imported.
    #[cfg(feature = "octavo")]
    octavo: Arc<Octavo>,
    /// Timestamp when capture last started. Rows written before this instant do not trigger
    /// automatic sharing.
    #[cfg(feature = "octavo")]
    captured_since: Arc<parking_lot::Mutex<Timestamp>>,
    #[cfg(test)]
    hooks: Option<Arc<dyn hooks::Hooks>>,
}

impl Sink {
    #[cfg(test)]
    pub(crate) fn new(records: AiSessionStore) -> Self {
        Self::with_state(records, ToolCapture::Names, watch::channel(StoreState::Ready).1)
    }

    fn with_state(
        records: AiSessionStore,
        tools: ToolCapture,
        state: watch::Receiver<StoreState>,
    ) -> Self {
        let (tail, _) = broadcast::channel(128);
        Self {
            records,
            tail,
            capture_lock: Arc::default(),
            state,
            tools,
            policy: Arc::default(),
            unsafe_calls: Arc::default(),
            ignored_sessions: Arc::default(),
            #[cfg(feature = "octavo")]
            octavo: Arc::new(Octavo::nop()),
            #[cfg(feature = "octavo")]
            captured_since: Arc::new(parking_lot::Mutex::new(Timestamp::now())),
            #[cfg(test)]
            hooks: None,
        }
    }

    /// Records `since` as the start time of live capture so earlier rows do not trigger sharing.
    #[cfg(feature = "octavo")]
    fn capturing_since(&self, since: SystemTime) {
        // A clock past what a Timestamp can name is broken; capturing everything beats
        // capturing nothing.
        *self.captured_since.lock() = Timestamp::try_from(since).unwrap_or(Timestamp::MIN);
    }

    #[cfg(test)]
    async fn hook(&self, point: hooks::Point) -> hooks::Fault {
        match &self.hooks {
            Some(hooks) => hooks.at(point).await,
            None => hooks::Fault::None,
        }
    }

    /// Returns the backoff that warm-up of a resumed session waits out between failed attempts.
    #[cfg_attr(not(test), expect(clippy::unused_self))]
    fn warm_backoff(&self) -> Backoff {
        #[cfg(test)]
        if let Some(hooks) = &self.hooks {
            return hooks.warm_backoff();
        }
        WARM_BACKOFF
    }

    pub(crate) fn subscribe(&self) -> BroadcastStream<SessionTailEvent> {
        BroadcastStream::new(self.tail.subscribe())
    }

    /// Whether capture keeps the patches of calls (see
    /// [`MessageEnricher::keeping_patches`](message_enricher::MessageEnricher::keeping_patches)).
    pub(crate) fn keeps_patches(&self) -> bool {
        self.tools != ToolCapture::Names
    }

    /// Persists `msg` to the record store and thread tables atomically unless the logical message
    /// is already stored.
    ///
    /// Runs only when the store is [`StoreState::Ready`]. Waits for an active migration or rebuild
    /// to settle, and returns [`AppendError::Unavailable`] when the store is unavailable.
    ///
    /// Cancel-safe: dropping the future during the wait for the store state or lock writes nothing.
    /// Once the lock is held, policy evaluation, deduplication, atomic persistence, and tail
    /// broadcasting run to completion in a spawned task.
    pub(crate) async fn append(&self, msg: Message) -> Result<Appended, AppendError> {
        let appended = self.append_live(vec![msg]).await?;
        Ok(appended[0])
    }

    /// Appends rows captured live so newly stored rows written since capture started can trigger
    /// automatic sharing.
    pub(crate) async fn append_live(
        &self,
        msgs: Vec<Message>,
    ) -> Result<Vec<Appended>, AppendError> {
        self.append_from(Origin::Live, msgs).await
    }

    /// Appends `msgs` in order from an import in one atomic transaction and returns the outcome
    /// for each message.
    pub(crate) async fn append_all(
        &self,
        msgs: Vec<Message>,
    ) -> Result<Vec<Appended>, AppendError> {
        self.append_from(Origin::Import, msgs).await
    }

    async fn append_from(
        &self,
        origin: Origin,
        msgs: Vec<Message>,
    ) -> Result<Vec<Appended>, AppendError> {
        #[cfg(test)]
        self.hook(hooks::Point::Appending).await;
        let guard = self.lock_ready().await?;
        let sink = self.clone();
        // Move the capture lock into the spawned task so cancellation or unwinding releases the
        // lock cleanly.
        let section = tokio::spawn(async move { sink.append_locked(guard, origin, msgs).await });
        match section.await {
            Ok(appended) => appended,
            Err(err) => {
                tracing::error!(?err, "an ai-session capture stopped unexpectedly");
                Err(AppendError::Aborted)
            }
        }
    }

    /// Apply [`CapturePolicy`] to the tool calls of `msgs` (see [`Verdict`]): drop what a call
    /// that history would ignore was given, and what one writing to a credential file wrote, and
    /// the output of either, or of a call whose output may hold a credential (`atuin key`,
    /// `gh auth token`, a read of `.env`), as shell output capture never stores it either; and,
    /// in a directory `cwd_filter` matches, every call's.
    ///
    /// A result usually comes in a later line than its call, so the call is remembered until it
    /// is answered: a session's lines come here in order, live and imported. One made before the
    /// daemon (re)started is found among the session's stored rows, the first time the session
    /// comes in, which capture's locks (held) make trustworthy; so is where the session runs. A stored call whose input
    /// wasn't captured (made while `threads.capture_tools` was off, or dropped), or whose written
    /// content was withheld, can't be checked, so its output is withheld too.
    ///
    /// Judging a call is the costly part (its input, whole files at times, is searched for
    /// credential commands and files), so it is done across cores, off the runtime's thread;
    /// what depends on the rows before (where a session runs, its unanswered calls) in order.
    async fn withhold_unsafe_output(
        &self,
        msgs: Vec<Message>,
    ) -> Result<Vec<Message>, AppendError> {
        if self.tools == ToolCapture::Names {
            return Ok(msgs);
        }
        let heavy = msgs.len() > 1 || msgs.iter().any(bulky);
        let mut rows = Vec::with_capacity(msgs.len());
        for msg in msgs {
            if !self.unsafe_calls.lock().warmed.contains(&msg.session) {
                self.warm_unsafe_calls(&msg.session).await?;
            }
            let mut calls = self.unsafe_calls.lock();
            // Most rows don't say where the session runs (Codex says it in its context rows, Pi
            // in its header): the last row that did does.
            let cwd = match &msg.cwd {
                Some(cwd) => {
                    calls.cwds.insert(msg.session.clone(), cwd.clone());
                    Some(cwd.clone())
                }
                None => calls.cwds.get(&msg.session).cloned(),
            };
            rows.push((msg, cwd));
        }

        let policy = self.policy.clone();
        let judged = off_runtime(rows, heavy, move |(msg, cwd)| {
            let ignored_dir = cwd.as_deref().is_some_and(|cwd| policy.ignores_dir(cwd));
            let verdicts: Vec<_> = msg
                .content
                .iter()
                .filter_map(|block| match block {
                    Content::ToolUse(_) if ignored_dir => Some(Verdict::Drop),
                    Content::ToolUse(call) => Some(policy.judge(call, cwd.as_deref())),
                    _ => None,
                })
                .collect();
            (msg, cwd, ignored_dir, verdicts)
        })
        .await;

        let mut calls = self.unsafe_calls.lock();
        let mut msgs = Vec::with_capacity(judged.len());
        for (mut msg, cwd, ignored_dir, verdicts) in judged {
            let mut verdicts = verdicts.into_iter();
            // The calls whose results this row withholds: a patch of one is withheld too,
            // whether it comes before the result (Codex) or after it, in the same row (the rest).
            let mut withheld = HashSet::new();
            for block in &mut msg.content {
                match block {
                    Content::ToolUse(call) => {
                        match verdicts.next().unwrap_or(Verdict::Drop) {
                            Verdict::Keep => continue,
                            Verdict::WithholdOutput => {}
                            Verdict::WithholdWritten => tools::withhold_written(&mut call.input),
                            Verdict::Drop => call.input = serde_json::Value::Null,
                        }
                        calls.pending.insert((msg.session.clone(), call.id.clone()));
                    }
                    Content::ToolResult(result) => {
                        let key = (msg.session.clone(), result.call.clone());
                        if calls.pending.remove(&key) || ignored_dir {
                            result.output = serde_json::Value::Null;
                            withheld.insert(result.call.clone());
                        }
                    }
                    _ => {}
                }
            }
            // A patch shows what was written: none of a call whose output is withheld, and none
            // touching a credential file, whatever the call said it did.
            msg.content.retain(|block| match block {
                Content::Patch(patch) => {
                    let call = (msg.session.clone(), patch.call.clone());
                    let unsafe_file = patch.files.iter().any(|file| {
                        std::iter::once(&file.path)
                            .chain(&file.moved_to)
                            .any(|path| self.policy.protects(path, cwd.as_deref()))
                    });
                    !(ignored_dir
                        || withheld.contains(&patch.call)
                        || calls.pending.contains(&call)
                        || unsafe_file)
                }
                _ => true,
            });
            msgs.push(msg);
        }
        drop(calls);
        Ok(msgs)
    }

    /// Find the calls `session`'s stored rows made that a result must not be kept for, and are
    /// not answered yet, and where it runs: for a session [`Self::withhold_unsafe_output`] sees
    /// for the first time since the daemon started. A stored call whose input wasn't captured,
    /// or whose written content was withheld, can't be checked, so it counts.
    async fn warm_unsafe_calls(&self, session: &HarnessSession) -> Result<(), AppendError> {
        // Each call made since its last result, with where the session ran then: only these can
        // withhold a result still to come, so only they are judged, a few among a long session's
        // thousands. Few, and held to the payload limit when stored, they are judged here, with
        // the regex caches capture already keeps on the runtime's thread, rather than across
        // blocking threads that would each build and keep their own.
        let mut asked = HashMap::<_, Vec<_>>::new();
        let mut cwd = None;
        let mut stored = std::pin::pin!(self.records.db().messages(session));
        while let Some(stored) = stored.next().await {
            let stored = stored?;
            cwd = stored.cwd.or(cwd);
            for block in stored.content {
                match block {
                    Content::ToolUse(call) => {
                        asked.entry(call.id.clone()).or_default().push((call, cwd.clone()));
                    }
                    Content::ToolResult(result) => {
                        asked.remove(&result.call);
                    }
                    _ => {}
                }
            }
        }

        let unanswered: HashSet<_> = asked
            .into_values()
            .flatten()
            .filter(|(call, cwd)| {
                call.input.is_null()
                    || tools::is_withheld(&call.input)
                    || cwd.as_deref().is_some_and(|cwd| self.policy.ignores_dir(cwd))
                    || self.policy.judge(call, cwd.as_deref()) != Verdict::Keep
            })
            .map(|(call, _)| call.id)
            .collect();
        let mut calls = self.unsafe_calls.lock();
        calls.warmed.insert(session.clone());
        calls.pending.extend(unanswered.into_iter().map(|id| (session.clone(), id)));
        if let Some(cwd) = cwd {
            calls.cwds.insert(session.clone(), cwd);
        }
        drop(calls);
        Ok(())
    }

    /// Persists `msgs` atomically under `guard` once the store is ready.
    async fn append_locked(
        self,
        guard: CaptureLock,
        #[cfg_attr(not(feature = "octavo"), expect(unused_variables))] origin: Origin,
        msgs: Vec<Message>,
    ) -> Result<Vec<Appended>, AppendError> {
        // Drop internal Atuin Interrupt judge sessions before they can ever enter the record
        // store, sidecar, or Atuin Hub (prevents feedback loops and leaking judge prompts).
        {
            let mut ignored = self.ignored_sessions.lock();
            for msg in &msgs {
                if is_judge_thread_message(msg) {
                    ignored.insert(msg.session.clone());
                }
            }
        }
        let mut appended = vec![Appended::Duplicate; msgs.len()];
        let kept: Vec<(usize, Message)> = {
            let ignored = self.ignored_sessions.lock();
            msgs.into_iter()
                .enumerate()
                .filter(|(_, msg)| !ignored.contains(&msg.session))
                .collect()
        };
        if kept.is_empty() {
            return Ok(appended);
        }

        // Deduplicate against stored canonical rows and within this batch so re-captured lines
        // never insert duplicate `store` log rows.
        let mut stored = HashMap::<_, Vec<_>>::new();
        for (_, msg) in &kept {
            stored.entry(&msg.session).or_default().push(&msg.source_id);
        }
        let mut seen = HashSet::new();
        for (session, source_ids) in stored {
            for source_id in self.records.db().stored_source_ids(session, &source_ids).await? {
                seen.insert((session.clone(), source_id));
            }
        }
        let (positions, new): (Vec<_>, Vec<_>) = kept
            .into_iter()
            .filter(|(_, msg)| seen.insert((msg.session.clone(), msg.source_id.clone())))
            .unzip();
        if new.is_empty() {
            return Ok(appended);
        }

        // Apply capture policy before persistence and tail broadcasting. Structural rows remain
        // even when empty so parent links and usage accounting stay intact.
        let new = self.withhold_unsafe_output(new).await?;
        let (tools, policy) = (self.tools, self.policy.clone());
        let heavy = new.len() > 1 || new.iter().any(bulky);
        let mut new = off_runtime(new, heavy, move |mut msg| {
            sanitize(&mut msg, tools, &policy);
            msg
        })
        .await;
        let mut ids = HashMap::new();
        for msg in &mut new {
            msg.host = Some(self.records.host_id());
            msg.timestamp = msg.timestamp.clamp(Message::EARLIEST, Message::LATEST);
            let id = match ids.get(&msg.session) {
                Some(&id) => id,
                None => {
                    let id = match self.records.db().get_session(&msg.session).await? {
                        Some(session) => session.atuin_id,
                        None => AtuinSessionId::mint(msg.timestamp),
                    };
                    ids.insert(msg.session.clone(), id);
                    id
                }
            };
            msg.atuin_id = Some(id);
        }

        // Pre-queue before the commit so a crash between queueing and committing only leaves an
        // id that expires, rather than a stored record that Octavo misses.
        #[cfg(feature = "octavo")]
        let upload = self.octavo.queue_thread_messages(&new).await;
        // Read the uploading user once for both message uploads and automatic sharing.
        #[cfg(feature = "octavo")]
        let sharer = upload.user().filter(|_| origin == Origin::Live).cloned();

        #[cfg(test)]
        if self.hook(hooks::Point::CapturePushing).await == hooks::Fault::Panic {
            std::panic::panic_any(hooks::INJECTED_PANIC);
        }
        let pushed = self.records.push_all(new).await?;
        #[cfg(feature = "octavo")]
        upload.start();

        for (position, record) in positions.into_iter().zip(&pushed.records) {
            appended[position] = record.appended;
        }
        #[cfg(feature = "octavo")]
        if let Some(user) = sharer {
            self.consider_sharing(&user, &pushed.messages, &pushed.records);
        }

        self.broadcast_tail(pushed.messages, &pushed.records).await?;

        drop(guard);
        Ok(appended)
    }

    /// Hands Octavo each unique session in `new` that stored a newly captured message written at
    /// or after [`Self::captured_since`].
    #[cfg(feature = "octavo")]
    fn consider_sharing(&self, user: &UserId, new: &[Message], results: &[AppendedRecord]) {
        let since = *self.captured_since.lock();
        let sessions: HashSet<&HarnessSession> = new
            .iter()
            .zip(results)
            .filter(|(msg, record)| record.appended == Appended::New && msg.timestamp >= since)
            .map(|(msg, _)| &msg.session)
            .collect();
        for session in sessions {
            self.octavo.consider_sharing(user.clone(), session.clone(), self.records.db());
        }
    }

    /// Acquires the capture lock only once the store state is [`StoreState::Ready`].
    ///
    /// Waits for startup migration or a derived-table rebuild to settle, and returns
    /// [`AppendError::Unavailable`] when the store is unavailable.
    async fn lock_ready(&self) -> Result<CaptureLock, AppendError> {
        let mut state = self.state.clone();
        loop {
            if Self::settled(&mut state).await != StoreState::Ready {
                return Err(AppendError::Unavailable);
            }
            let guard = self.capture_lock.clone().lock_owned().await;
            // Re-check under the lock because a rebuild broadcasts `Recovering` under the
            // capture lock.
            let now = *state.borrow();
            match now {
                StoreState::Ready => return Ok(guard),
                StoreState::Recovering => {}
                StoreState::Unavailable => return Err(AppendError::Unavailable),
            }
        }
    }

    /// Waits for startup migration or a rebuild to leave [`StoreState::Recovering`] and returns
    /// the resulting state.
    async fn settled(state: &mut watch::Receiver<StoreState>) -> StoreState {
        let waited = state.wait_for(|state| *state != StoreState::Recovering).await.map(|s| *s);
        let settled = waited.unwrap_or_else(|_| *state.borrow());
        if settled == StoreState::Recovering {
            StoreState::Unavailable
        } else {
            settled
        }
    }

    /// Broadcasts newly persisted messages and their session events to active tail subscribers.
    async fn broadcast_tail(
        &self,
        msgs: Vec<Message>,
        results: &[AppendedRecord],
    ) -> Result<(), AppendError> {
        if self.tail.receiver_count() == 0 {
            return Ok(());
        }
        for (msg, record) in msgs.into_iter().zip(results) {
            if record.appended != Appended::New {
                continue;
            }
            let session = self.records.db().get_session(&msg.session).await?;
            let kind = if record.started {
                SessionEventKind::Started
            } else {
                SessionEventKind::Updated
            };
            send(&self.tail, session, kind, msg);
        }
        Ok(())
    }
}

/// Lifecycle transition of a session event emitted on the live tail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionEventKind {
    Started,
    Updated,
}

/// Sends `msg` to `tail` after emitting its session event when `session` is present.
fn send(
    tail: &broadcast::Sender<SessionTailEvent>,
    session: Option<Session>,
    kind: SessionEventKind,
    msg: Message,
) {
    if let Some(session) = session {
        let event = match kind {
            SessionEventKind::Started => SessionTailEvent::SessionStarted(session),
            SessionEventKind::Updated => SessionTailEvent::SessionUpdated(session),
        };
        let _ = tail.send(event);
    }
    let _ = tail.send(SessionTailEvent::Message(msg));
}

/// The calls [`Sink::withhold_unsafe_output`] withholds the results of.
#[derive(Default)]
struct UnsafeCalls {
    /// Calls running a credential command, not answered yet.
    pending: HashSet<(HarnessSession, ToolCallId)>,
    /// Sessions whose stored rows were looked through for such calls since the daemon started.
    warmed: HashSet<HarnessSession>,
    /// Where each session runs, as its last row to say did.
    cwds: HashMap<HarnessSession, PathBuf>,
}

/// `f` on each of `items`, in order: when `heavy`, off the runtime's thread, which the daemon's
/// every other request shares, and across cores; otherwise (one small row, say) here, as handing
/// it to a blocking thread costs more than the work.
async fn off_runtime<I, T>(
    items: Vec<I>,
    heavy: bool,
    f: impl Fn(I) -> T + Send + Sync + 'static,
) -> Vec<T>
where
    I: Send + 'static,
    T: Send + 'static,
{
    if heavy {
        map_parallel(items, f).await
    } else {
        items.into_iter().map(f).collect()
    }
}

/// Whether `msg` holds enough text that [`sanitize`] may take a while: past [`BULKY`] bytes of it.
/// Most rows hold far less, and handing each to a blocking thread costs more than sanitizing it:
/// the thread's own allocator arena holds on to memory, tens of megabytes across a busy ingest.
fn bulky(msg: &Message) -> bool {
    fn size(value: &serde_json::Value, left: &mut usize) {
        match value {
            serde_json::Value::String(text) => *left = left.saturating_sub(text.len()),
            serde_json::Value::Array(items) => items.iter().for_each(|item| size(item, left)),
            serde_json::Value::Object(object) => {
                object.iter().for_each(|(key, item)| {
                    *left = left.saturating_sub(key.len());
                    size(item, left);
                });
            }
            serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {
                *left = left.saturating_sub(8);
            }
        }
    }
    let mut left = BULKY;
    for block in &msg.content {
        match block {
            Content::Text(text) | Content::Summary(text) | Content::Error(text) => {
                left = left.saturating_sub(text.len());
            }
            Content::ToolUse(tool) => size(&tool.input, &mut left),
            Content::ToolResult(result) => size(&result.output, &mut left),
            Content::Patch(patch) => {
                let lines = patch.files.iter().flat_map(|f| &f.hunks).flat_map(|h| &h.lines);
                left = left.saturating_sub(lines.map(String::len).sum());
            }
            Content::Reasoning(_)
            | Content::ReasoningSummary { .. }
            | Content::Other(_)
            | Content::Unknown(_) => {}
        }
        if left == 0 {
            return true;
        }
    }
    false
}

/// See [`bulky`].
const BULKY: usize = 256 * 1024;

/// Returns `true` when `msg` belongs to an internal Atuin Interrupt background judge session,
/// identified either by the `[atuin-judge-thread]` prompt prefix or by running inside the
/// dedicated `atuin-judge-thread-*` working directory.
fn is_judge_thread_message(msg: &Message) -> bool {
    if let Some(cwd) = &msg.cwd
        && cwd.components().any(|comp| {
            comp.as_os_str()
                .to_str()
                .is_some_and(|s| s.starts_with(crate::interrupt::judge::JUDGE_WORKDIR_PREFIX))
        })
    {
        return true;
    }
    if matches!(msg.role, Role::User | Role::System) {
        for block in &msg.content {
            if let Content::Text(text) = block
                && text.trim_start().starts_with(crate::interrupt::evaluator::JUDGE_THREAD_MARKER)
            {
                return true;
            }
        }
    }
    false
}

/// Retain conversation text, and of tool calls what `tools` keeps: their inputs and outputs,
/// unless `threads.capture_tools` is off, `policy` withholds them, or they are over the size limit
/// (then null, which keeps the wire format without storing them). Reasoning is kept only as a
/// marker; raw blocks, and text on roles other than user and assistant, are dropped. Text is
/// redacted as `policy` does, and text that takes too long to redact is not kept.
fn sanitize(msg: &mut Message, tools: ToolCapture, policy: &CapturePolicy) {
    let redact = |text: &mut String| match policy.redact(text) {
        Some(Cow::Borrowed(_)) => {}
        Some(Cow::Owned(redacted)) => *text = redacted,
        None => tools::NOT_REDACTED.clone_into(text),
    };
    let conversation = matches!(msg.role, Role::User | Role::Assistant);
    msg.content.retain_mut(|block| match block {
        Content::Text(text) if conversation => {
            redact(text);
            true
        }
        Content::ToolUse(tool) => {
            tools.apply(&mut tool.input, policy);
            true
        }
        Content::ToolResult(result) => {
            tools.apply(&mut result.output, policy);
            true
        }
        Content::Patch(patch) => tools.apply_patch(patch, policy),
        Content::Reasoning(_) => {
            *block = Content::ReasoningSummary { tokens: None };
            true
        }
        // Model-written summaries and failure reasons are conversation, whatever the role.
        Content::Summary(text) | Content::Error(text) => {
            redact(text);
            true
        }
        Content::ReasoningSummary { .. } => true,
        Content::Text(_) | Content::Other(_) | Content::Unknown(_) => false,
    });
    // Both titles a row carries: the session's, and the one its own line set.
    let change = msg.title_change.as_mut().and_then(|change| change.text.as_mut());
    for title in msg.session_title.iter_mut().chain(change) {
        redact(title);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoreState {
    /// Startup legacy migration or a derived-table rebuild is running.
    Recovering,
    /// The threads store is ready for reads, capture, and import.
    Ready,
    /// Opening or migrating the threads store failed, so capture and import are disabled until
    /// restart.
    Unavailable,
}

/// Restores [`StoreState::Ready`] when [`AiHarnessSessionCapture::rebuild`] finishes, errors, or
/// unwinds.
struct RebuildStateGuard {
    state_tx: Arc<watch::Sender<StoreState>>,
}

impl Drop for RebuildStateGuard {
    fn drop(&mut self) {
        self.state_tx.send_replace(StoreState::Ready);
    }
}

/// Returns the state that capture settles in once `migration` has ended.
///
/// Capture is ready after a failed migration only if the threads have nothing left to migrate.
async fn settled_state(records: &AiSessionStore, migration: &LegacyMigrationTask) -> StoreState {
    match migration.finished().await {
        MigrationOutcome::Migrated(_) => StoreState::Ready,
        MigrationOutcome::Failed => match records.needs_migration().await {
            Ok(false) => StoreState::Ready,
            Ok(true) => {
                tracing::error!(
                    "the legacy migration left thread data pending, so capture and import are \
                     disabled until restart"
                );
                StoreState::Unavailable
            }
            Err(err) => {
                tracing::error!(
                    ?err,
                    "failed to check for pending legacy thread data, so capture and import are \
                     disabled until restart"
                );
                StoreState::Unavailable
            }
        },
    }
}

/// Publishes the state that capture settles in once `migration` has ended, then releases
/// `capture_guard`.
async fn settle_after_migration(
    capture_guard: CaptureLock,
    sink: Arc<Sink>,
    migration: LegacyMigrationTask,
    state_tx: Arc<watch::Sender<StoreState>>,
    started_ready: Arc<AtomicBool>,
) {
    let state = settled_state(&sink.records, &migration).await;
    started_ready.store(state == StoreState::Ready, Ordering::Release);
    state_tx.send_replace(state);
    drop(capture_guard);
}

/// Keeps the value that `start` returns alive when `enabled` is true, and drops that value when
/// `enabled` becomes false, until the sender closes.
async fn follow<T>(mut enabled: watch::Receiver<bool>, mut start: impl FnMut() -> T) {
    let mut running = None;
    loop {
        let on = *enabled.borrow_and_update();
        if on != running.is_some() {
            tracing::info!(enabled = on, "ai-session capture");
            running = on.then(&mut start);
        }
        if enabled.changed().await.is_err() {
            return;
        }
    }
}

pub struct AiHarnessSessionCapture {
    sink: Arc<Sink>,
    /// Runs the harness session file reads of capture and import.
    pool: BlockingPool,
    /// Current lifecycle state of the threads store.
    state: watch::Receiver<StoreState>,
    /// State publisher for persistent stores; `None` for nop or test-driven facades.
    state_tx: Option<Arc<watch::Sender<StoreState>>>,
    /// Records whether startup reached [`StoreState::Ready`] so failed startup refuses rebuilds.
    started_ready: Arc<AtomicBool>,
    /// The legacy migration that capture waits for at startup.
    migration: LegacyMigrationTask,
    /// Whether capture is enabled (`threads.enabled`), followed once the store is ready.
    capture: watch::Sender<bool>,
    /// Background tasks for startup migration and live capture, aborted on drop.
    background: Vec<JoinHandle<()>>,
}

impl Drop for AiHarnessSessionCapture {
    fn drop(&mut self) {
        for task in &self.background {
            task.abort();
        }
    }
}

impl AiHarnessSessionCapture {
    /// Opens session capture over `records`. Capture and import wait for `migration` to end.
    ///
    /// Capture reports recovering status while `migration` is running, then becomes available.
    /// If `migration` fails and leaves thread data pending, capture and import stay disabled until
    /// restart.
    #[must_use]
    pub async fn open(
        records: AiSessionStore,
        migration: LegacyMigrationTask,
        capture: bool,
        tools: ToolCapture,
        policy: CapturePolicy,
        pool: BlockingPool,
        #[cfg(feature = "octavo")] octavo: Arc<Octavo>,
    ) -> Self {
        Self::open_with(
            records,
            migration,
            capture,
            tools,
            policy,
            pool,
            #[cfg(feature = "octavo")]
            octavo,
            #[cfg(test)]
            None,
        )
        .await
    }

    #[cfg_attr(
        all(test, feature = "octavo"),
        expect(clippy::too_many_arguments, reason = "`open`'s arguments, and the test hooks")
    )]
    async fn open_with(
        records: AiSessionStore,
        migration: LegacyMigrationTask,
        capture: bool,
        tools: ToolCapture,
        policy: CapturePolicy,
        pool: BlockingPool,
        #[cfg(feature = "octavo")] octavo: Arc<Octavo>,
        #[cfg(test)] hooks: Option<Arc<dyn hooks::Hooks>>,
    ) -> Self {
        let initial = if migration.is_running() {
            StoreState::Recovering
        } else {
            settled_state(&records, &migration).await
        };

        let (state_tx, state) = watch::channel(initial);
        let state_tx = Arc::new(state_tx);
        let started_ready = Arc::new(AtomicBool::new(initial == StoreState::Ready));
        let mut sink = Sink::with_state(records, tools, state.clone());
        sink.policy = Arc::new(policy);
        #[cfg(feature = "octavo")]
        {
            sink.octavo = octavo;
        }
        #[cfg(test)]
        {
            sink.hooks = hooks;
        }
        let sink = Arc::new(sink);
        let mut background = Vec::new();

        if initial == StoreState::Recovering {
            // Acquire the capture lock before returning, so that an immediate `rebuild()` waits
            // until capture has published the state that the migration leaves.
            let capture_guard = sink
                .capture_lock
                .clone()
                .try_lock_owned()
                .expect("freshly created capture_lock is unlocked");
            background.push(tokio::spawn(settle_after_migration(
                capture_guard,
                Arc::clone(&sink),
                migration.clone(),
                Arc::clone(&state_tx),
                Arc::clone(&started_ready),
            )));
        }

        let mut started = capture.then(SystemTime::now);
        let (capture, enabled) = watch::channel(capture);
        if initial != StoreState::Unavailable {
            // Capture starts once the store reaches `Ready` and follows `threads.enabled` without
            // requiring a daemon restart. When capture is enabled from startup, `started` is fixed
            // before startup migration so sessions written during migration count as live.
            let capturing = tokio::spawn({
                let sink = Arc::clone(&sink);
                let pool = pool.clone();
                let state = state.clone();
                async move {
                    if Self::wait_ready(state).await {
                        if enabled.has_changed().unwrap_or(true) {
                            started = None;
                        }
                        follow(enabled, || {
                            let since = started.take().unwrap_or_else(SystemTime::now);
                            SessionCaptureEngine::spawn(&sink, &pool, since)
                        })
                        .await;
                    }
                }
            });
            background.push(capturing);
        }

        Self {
            sink,
            pool,
            state,
            state_tx: Some(state_tx),
            started_ready,
            migration,
            capture,
            background,
        }
    }

    pub async fn nop() -> Self {
        Self::nop_in(watch::channel(StoreState::Unavailable).1).await
    }

    /// Creates a nop facade whose recovery state the caller drives through the returned sender.
    #[cfg(test)]
    pub(crate) async fn with_state(state: StoreState) -> (Self, watch::Sender<StoreState>) {
        let (tx, rx) = watch::channel(state);
        (Self::nop_in(rx).await, tx)
    }

    async fn nop_in(state: watch::Receiver<StoreState>) -> Self {
        let store = SqliteStore::in_memory(NOP_STORE_TIMEOUT)
            .await
            .expect("in-memory sqlite store must open for the nop ai-session capture facade");
        let threads = AiSessionDatabase::from_store(&store).expect(
            "in-memory ai-session database must open for the nop ai-session capture facade",
        );
        let records = AiSessionStore::builder()
            .store(store)
            .db(threads)
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .build();

        Self {
            sink: Arc::new(Sink::with_state(records, ToolCapture::Names, state.clone())),
            // A nop facade does not own a persistent store, so capture and import never run.
            pool: BlockingPool::new(NonZeroUsize::MIN),
            state,
            state_tx: None,
            started_ready: Arc::new(AtomicBool::new(false)),
            migration: LegacyMigrationTask::ended_with(MigrationOutcome::Migrated(
                LegacyMigrationStats::default(),
            )),
            capture: watch::channel(false).0,
            background: Vec::new(),
        }
    }

    /// Turns live capture on or off when `threads.enabled` changes in a running daemon.
    pub fn set_capture(&self, enabled: bool) {
        self.capture.send_if_modified(|on| std::mem::replace(on, enabled) != enabled);
    }

    /// Rebuilds derived thread tables from canonical stored thread messages.
    ///
    /// Reports recovering status during the rebuild, serializes against concurrent capture, and
    /// restores availability once the rebuild finishes. The rebuild runs to completion even if the
    /// caller drops the returned future.
    pub async fn rebuild(&self) -> Result<(), RebuildError> {
        let Some(state_tx) = self.state_tx.as_ref().map(Arc::clone) else {
            return Err(RebuildError::Unavailable);
        };
        let sink = Arc::clone(&self.sink);
        let started_ready = Arc::clone(&self.started_ready);
        let task = tokio::spawn(async move {
            // Capture holds this lock from `open` until it has published the state that the
            // startup migration leaves.
            let _capture_guard = sink.capture_lock.clone().lock_owned().await;
            if !started_ready.load(Ordering::Acquire) {
                return Err(RebuildError::Unavailable);
            }
            let _state_guard = RebuildStateGuard {
                state_tx: Arc::clone(&state_tx),
            };
            state_tx.send_replace(StoreState::Recovering);
            #[cfg(test)]
            sink.hook(hooks::Point::RebuildLocked).await;
            sink.records.db().rebuild_derived().await?;
            Ok(())
        });
        task.await.unwrap_or(Err(RebuildError::Aborted))
    }

    /// Returns whether startup legacy migration or a derived-table rebuild is currently running.
    #[must_use]
    pub fn is_recovering(&self) -> bool {
        *self.state.borrow() == StoreState::Recovering && self.state.has_changed().is_ok()
    }

    /// Returns whether capture is still waiting for the startup legacy migration.
    #[must_use]
    pub fn is_migrating(&self) -> bool {
        self.is_recovering() && !self.started_ready.load(Ordering::Acquire)
    }

    /// Returns the progress of the startup legacy migration while capture waits for it.
    ///
    /// The snapshot is empty during a rebuild, which doesn't count its progress.
    #[must_use]
    pub fn recovery_progress(&self) -> LegacyMigrationSnapshot {
        if self.started_ready.load(Ordering::Acquire) {
            LegacyMigrationSnapshot::default()
        } else {
            self.migration.progress()
        }
    }

    /// Returns whether the persistent session store is currently ready for capture and import.
    #[must_use]
    pub fn is_available(&self) -> bool {
        *self.state.borrow() == StoreState::Ready
    }

    /// Waits for startup migration or a rebuild to settle and reports whether the store is ready.
    pub async fn ready(&self) -> bool {
        Self::wait_ready(self.state.clone()).await
    }

    async fn wait_ready(mut state: watch::Receiver<StoreState>) -> bool {
        // A closed channel means recovery panicked or was aborted.
        state
            .wait_for(|state| *state != StoreState::Recovering)
            .await
            .is_ok_and(|state| *state == StoreState::Ready)
    }

    /// Starts capturing messages that an agent pushes for `session` through `atuin threads push`.
    pub async fn push(
        &self,
        harness: HarnessKind,
        session: &SessionId,
        origin: Origin,
    ) -> Result<Push, AppendError> {
        let sink = self.sink.clone();
        let mut enricher = MessageEnricher::new(harness).keeping_patches(sink.keeps_patches());
        let handle = enricher.handle(session);
        let warmed =
            engine::read_warm(&sink, &handle, sink.lock_ready().await?, engine::Start::Resumed)
                .await
                .map_err(|err| match err {
                    engine::WarmError::Read(err) => AppendError::Database(err),
                    #[cfg(test)]
                    engine::WarmError::Injected => AppendError::Aborted,
                })?;
        // Without the content-addressed ids stored: a line without an id pushed again is the
        // same line, not the next one like it.
        enricher.resume(session, warmed.row.as_ref(), &warmed.titles, warmed.last.as_ref(), &[]);
        Ok(Push {
            sink,
            enricher,
            session: session.clone(),
            origin,
        })
    }

    pub fn import(
        &self,
        harness: Option<HarnessKind>,
    ) -> impl Stream<Item = ImportProgress> + Send + 'static {
        let state = self.state.clone();
        let sink = self.sink.clone();
        let pool = self.pool.clone();
        async move {
            if Self::wait_ready(state).await {
                SessionImporter::new(sink, pool).run(harness).right_stream()
            } else {
                futures::stream::once(async {
                    ImportProgress::Finished {
                        sessions: 0,
                        imported: 0,
                        skipped: 0,
                        failed: 0,
                    }
                })
                .left_stream()
            }
        }
        .flatten_stream()
    }

    #[must_use]
    pub fn subscribe(&self) -> BroadcastStream<SessionTailEvent> {
        self.sink.subscribe()
    }

    pub async fn list_sessions(&self, filter: &SessionFilter) -> Result<Vec<Session>, DbError> {
        self.sink.records.db().list_sessions(filter).await
    }

    pub async fn get_session(&self, session: &HarnessSession) -> Result<Option<Session>, DbError> {
        self.sink.records.db().get_session(session).await
    }

    pub fn messages(
        &self,
        session: &HarnessSession,
    ) -> impl Stream<Item = Result<Message, DbError>> + Send + 'static {
        self.sink.records.db().messages(session)
    }

    pub fn search(
        &self,
        terms: SearchTerms,
        filter: &SessionFilter,
        limit: u32,
    ) -> impl Stream<Item = Result<SessionMatch, DbError>> + Send + 'static {
        self.sink.records.db().search(terms, filter, limit)
    }
}

/// One push being captured (see [`AiHarnessSessionCapture::push`]): its lines are read as one
/// transcript is, however many batches they come in.
pub struct Push {
    sink: Arc<Sink>,
    enricher: MessageEnricher,
    session: SessionId,
    /// An import's rows share no thread.
    origin: Origin,
}

impl Push {
    /// Capture `lines`, the next of the push. Returns what became of each row stored now: a row
    /// whose line had no time waits for the next line that has one.
    pub async fn lines(&mut self, lines: Vec<PushedMessage>) -> Result<Vec<Appended>, AppendError> {
        let mut rows = Vec::new();
        for line in lines {
            rows.extend(self.enricher.capture(&self.session, &AnyMessage::Pushed(line)));
        }
        self.sink.append_from(self.origin, rows).await
    }

    /// The push is over: store what was waiting.
    pub async fn finish(mut self) -> Result<Vec<Appended>, AppendError> {
        let rows = self.enricher.finish(&self.session);
        self.sink.append_from(self.origin, rows).await
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};

    use atuin_client::ai_session::{AiSessionRecord, Loaded, NativeSessionId, SourceId};
    use atuin_client::legacy_migration::test_support::{StoreWriteLock, in_legacy};
    use atuin_client::record::sqlite_store::LegacyDatabase;
    use atuin_common::encryption::paseto_v4::{EncryptedData, Key};
    use atuin_common::harnesstools::session::{
        Checkpoint, TitleChange, TitleSource, ToolCallId, ToolResult, ToolUse, Usage,
    };
    use atuin_domain::record::{DecryptedData, Host, Record, RecordId, RecordTag};
    use futures::StreamExt;
    use jiff::Timestamp;
    use rstest::rstest;
    use tokio::sync::mpsc;

    use super::*;

    struct TestSessionStore {
        store: SqliteStore,
        db: AiSessionDatabase,
        records: AiSessionStore,
        key: Key,
    }

    async fn mem_session_store() -> TestSessionStore {
        let store = SqliteStore::in_memory(NOP_STORE_TIMEOUT).await.unwrap();
        let db = AiSessionDatabase::from_store(&store).unwrap();
        let key = Key::generate();
        let records = AiSessionStore::builder()
            .store(store.clone())
            .db(db.clone())
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .build();
        TestSessionStore {
            store,
            db,
            records,
            key,
        }
    }

    async fn mem_store() -> AiSessionStore {
        mem_session_store().await.records
    }

    /// A legacy migration that had nothing to do.
    pub(super) fn no_migration() -> LegacyMigrationTask {
        LegacyMigrationTask::ended_with(MigrationOutcome::Migrated(LegacyMigrationStats::default()))
    }

    /// Spawns the legacy migration of `store` under `key`, with the other databases in `dir`.
    async fn spawn_migration(store: &SqliteStore, dir: &Path, key: &Key) -> LegacyMigrationTask {
        let settings = Arc::new(crate::test_support::settings_in(dir));
        LegacyMigrationTask::spawn(store.clone(), settings, key.clone()).await.unwrap()
    }

    /// Opens capture over `records` with live capture off. Capture waits for `migration` to end.
    async fn open_capture(
        records: AiSessionStore,
        migration: LegacyMigrationTask,
    ) -> AiHarnessSessionCapture {
        AiHarnessSessionCapture::open(
            records,
            migration,
            false,
            ToolCapture::Names,
            CapturePolicy::default(),
            BlockingPool::new(NonZeroUsize::MIN),
            #[cfg(feature = "octavo")]
            Arc::new(Octavo::nop()),
        )
        .await
    }

    fn encrypted_legacy_record(
        msg: &Message,
        host_id: HostId,
        idx: u64,
        key: &Key,
    ) -> Record<EncryptedData> {
        let record = AiSessionRecord::Message(msg.clone());
        let version = record.version();
        let payload = record.serialize_for_version(&version);
        Record::builder()
            .id(msg.id)
            .host(Host::new(host_id))
            .idx(idx)
            .tag(RecordTag::AiSession)
            .version(version)
            .data(DecryptedData(payload))
            .build()
            .encrypt(key)
    }

    /// Pauses [`AiHarnessSessionCapture::rebuild`] after the rebuild acquires the capture lock
    /// and broadcasts [`StoreState::Recovering`], until the test releases the gate.
    #[derive(Debug)]
    pub(super) struct RebuildGate {
        reached: tokio::sync::Semaphore,
        released: tokio::sync::Semaphore,
    }

    impl Default for RebuildGate {
        fn default() -> Self {
            Self {
                reached: tokio::sync::Semaphore::new(0),
                released: tokio::sync::Semaphore::new(0),
            }
        }
    }

    impl hooks::Hooks for RebuildGate {
        fn at(&self, point: hooks::Point) -> futures::future::BoxFuture<'_, hooks::Fault> {
            Box::pin(async move {
                if point == hooks::Point::RebuildLocked {
                    self.reached.add_permits(1);
                    self.released.acquire().await.unwrap().forget();
                }
                hooks::Fault::None
            })
        }
    }

    impl RebuildGate {
        pub(super) async fn reached(&self) {
            let reached = tokio::time::timeout(Duration::from_secs(10), self.reached.acquire());
            reached.await.expect("rebuild never reached the lock gate").unwrap().forget();
        }

        pub(super) fn release(&self) {
            self.released.add_permits(1);
        }
    }

    fn sample_handle() -> HarnessSession {
        HarnessSession {
            harness: HarnessKind::ClaudeCode,
            session: NativeSessionId::from("native-session".to_owned()),
        }
    }

    fn sample_message() -> Message {
        Message::builder()
            .id(RecordId(atuin_common::utils::uuid_v7()))
            .session(sample_handle())
            .source_id(SourceId::from("source-id".to_owned()))
            .timestamp(Timestamp::UNIX_EPOCH)
            .role(Role::User)
            .content(vec![Content::Text("hello".to_owned())])
            .build()
    }

    /// Turning `threads.enabled` on or off in a running daemon starts or stops capture,
    /// without a restart; setting it to what it already is leaves capture running as it was.
    #[rstest]
    #[tokio::test]
    async fn capture_follows_the_setting() {
        struct Running(mpsc::UnboundedSender<bool>);
        impl Drop for Running {
            fn drop(&mut self) {
                let _ = self.0.send(false);
            }
        }

        let (capture, enabled) = watch::channel(false);
        let (tx, mut running) = mpsc::unbounded_channel();
        let following = tokio::spawn(follow(enabled, move || {
            tx.send(true).unwrap();
            Running(tx.clone())
        }));
        let set = |on: bool| capture.send_if_modified(|was| std::mem::replace(was, on) != on);

        set(true);
        assert_eq!(running.recv().await, Some(true));
        set(true);
        set(false);
        assert_eq!(running.recv().await, Some(false));
        set(true);
        assert_eq!(running.recv().await, Some(true));

        // Gone with the facade's sender.
        drop(capture);
        following.await.unwrap();
        assert_eq!(running.recv().await, Some(false));
        assert_eq!(running.recv().await, None);
    }

    #[rstest]
    #[tokio::test]
    async fn every_row_of_a_session_carries_its_first_rows_id() {
        let sink = Sink::new(mem_store().await);
        let mut sub = sink.subscribe();
        let first = sample_message();
        let mut earlier = sample_message();
        earlier.id = RecordId(atuin_common::utils::uuid_v7());
        earlier.source_id = SourceId::from("earlier".to_owned());
        earlier.timestamp = first.timestamp - jiff::SignedDuration::from_hours(1);

        sink.append(first.clone()).await.unwrap();
        sink.append(earlier).await.unwrap();

        let fixed = sink.records.db().get_session(&first.session).await.unwrap().unwrap().atuin_id;
        let mut carried = Vec::new();
        while carried.len() < 2 {
            if let SessionTailEvent::Message(m) = sub.next().await.unwrap().unwrap() {
                carried.push(m.atuin_id);
            }
        }
        assert_eq!(carried, [Some(fixed), Some(fixed)]);
        assert_eq!(uuid::Uuid::from(fixed).get_version(), Some(uuid::Version::SortRand));
    }

    /// A continuation (`atuin threads resume --in`) or a fork (`--fork`) is a new session: it gets an
    /// atuin id of its own, not the one of the session it came from, whose rows keep theirs.
    #[rstest]
    #[case::continuation(atuin_common::harnesstools::session::ParentKind::Continuation)]
    #[case::fork(atuin_common::harnesstools::session::ParentKind::Fork)]
    #[tokio::test]
    async fn a_continuation_gets_its_own_atuin_id(
        #[case] kind: atuin_common::harnesstools::session::ParentKind,
    ) {
        let sink = Sink::new(mem_store().await);
        let original = sample_message();
        let mut continued = sample_message();
        continued.id = RecordId(atuin_common::utils::uuid_v7());
        continued.session = HarnessSession {
            harness: HarnessKind::Pi,
            session: NativeSessionId::from("continued".to_owned()),
        };
        continued.parent = Some(original.session.clone());
        continued.parent_kind = Some(kind);

        sink.append(original.clone()).await.unwrap();
        sink.append(continued.clone()).await.unwrap();

        let id_of =
            async |handle| sink.records.db().get_session(handle).await.unwrap().unwrap().atuin_id;
        let (from, to) = (id_of(&original.session).await, id_of(&continued.session).await);
        assert_ne!(from, to);
        assert_eq!(uuid::Uuid::from(to).get_version(), Some(uuid::Version::SortRand));
    }

    /// An import brings in old conversations by the thousand, which config files must leave
    /// alone: it covers what is captured from now on, as is, and a row seen before is no news. Nor
    /// is one written before capture started, which a restart reads as it catches up. A thread is
    /// shared as the user its messages went up as.
    #[cfg(feature = "octavo")]
    #[rstest]
    #[tokio::test]
    async fn only_rows_newly_captured_live_consider_sharing() {
        let octavo = crate::octavo::RecordingOctavoClient::default();
        let mut sink = Sink::new(mem_store().await);
        sink.octavo = Arc::new(Octavo::recording(octavo.clone()));
        let started = Timestamp::UNIX_EPOCH + jiff::SignedDuration::from_hours(1);
        sink.capturing_since(SystemTime::try_from(started).unwrap());
        let at = |secs, source: &str| Message {
            id: RecordId(atuin_common::utils::uuid_v7()),
            source_id: SourceId::from(source.to_owned()),
            timestamp: started + jiff::SignedDuration::from_secs(secs),
            ..sample_message()
        };
        let msg = at(0, "imported");

        sink.append_all(vec![msg.clone()]).await.unwrap();
        assert_eq!(octavo.considered(), []);

        sink.append(msg.clone()).await.unwrap();
        assert_eq!(octavo.considered(), []);

        sink.append(at(-1, "written while capture was off")).await.unwrap();
        assert_eq!(octavo.considered(), []);

        sink.append(at(0, "later")).await.unwrap();
        let user = crate::octavo::UserId::new(crate::octavo::RecordingOctavoClient::USER);
        assert_eq!(octavo.considered(), [(user, msg.session)]);
    }

    #[rstest]
    #[case(Role::User)]
    #[case(Role::Assistant)]
    #[tokio::test]
    async fn capture_sanitizes_records_thread_tables_and_tail(#[case] role: Role) {
        let sink = Sink::new(mem_store().await);
        let mut sub = sink.subscribe();
        let mut msg = sample_message();
        msg.role = role;
        msg.parent_source_id = Some("parent".to_owned().into());
        msg.turn_id = Some("turn".to_owned());
        msg.usage = Some(Usage {
            input: Some(42),
            output: Some(0),
            cache_read: Some(0),
            cache_write: Some(0),
            reasoning: None,
        });
        msg.session_title = Some("AWS_SECRET_ACCESS_KEY=TITLESECRET".to_owned());
        msg.title_change =
            Some(TitleChange::new(TitleSource::Named, "AWS_SECRET_ACCESS_KEY=CHANGESECRET"));
        msg.content = vec![
            Content::Text("AWS_SECRET_ACCESS_KEY=TEXTSECRET".to_owned()),
            Content::ToolUse(ToolUse {
                id: ToolCallId::from("call".to_owned()),
                name: "Bash".to_owned(),
                input: serde_json::json!({"command": "PRIVATE_INPUT"}),
            }),
            Content::ToolResult(ToolResult {
                call: ToolCallId::from("call".to_owned()),
                output: serde_json::json!({"text": "PRIVATE_OUTPUT"}),
                error: true,
            }),
            Content::Reasoning("PRIVATE_REASONING".to_owned()),
            Content::Other(serde_json::json!({"attachment": "PRIVATE_ATTACHMENT"})),
        ];
        sink.append(msg.clone()).await.unwrap();
        sanitize(&mut msg, ToolCapture::Names, &CapturePolicy::default());
        // Capture stamps the local host, and the session's id.
        msg.host = Some(sink.records.host_id());
        msg.atuin_id =
            Some(sink.records.db().get_session(&msg.session).await.unwrap().unwrap().atuin_id);
        assert_eq!(msg.content.len(), 4);
        assert_eq!(msg.content[3], Content::ReasoningSummary { tokens: None });
        assert_eq!(msg.content[0], Content::Text("AWS_SECRET_ACCESS_KEY=****".to_owned()));
        assert!(matches!(&msg.content[1], Content::ToolUse(t)
            if t.name == "Bash" && t.id.as_ref() == "call" && t.input.is_null()));
        assert!(matches!(&msg.content[2], Content::ToolResult(t)
            if t.call.as_ref() == "call" && t.error && t.output.is_null()));
        assert_eq!(msg.session_title.as_deref(), Some("AWS_SECRET_ACCESS_KEY=****"));
        assert_eq!(
            msg.title_change.as_ref().and_then(|t| t.text.as_deref()),
            Some("AWS_SECRET_ACCESS_KEY=****"),
        );

        let event = sub.next().await.unwrap().unwrap();
        assert!(matches!(event, SessionTailEvent::SessionStarted(_)));
        let SessionTailEvent::Message(tail) = sub.next().await.unwrap().unwrap() else {
            panic!("expected message");
        };
        assert_eq!(tail, msg);
        assert_eq!(
            sink.records.db().get_session(&msg.session).await.unwrap().unwrap().title,
            msg.session_title,
        );
        let mut messages = Box::pin(sink.records.db().messages(&msg.session));
        assert_eq!(messages.next().await.unwrap().unwrap(), msg);

        // Rebuilding derived tables must not restore discarded payloads, and stored records must
        // match the sanitized message.
        let loaded = sink.records.load(&[msg.id]).await.unwrap();
        assert_eq!(loaded, vec![(msg.id, Loaded::Message(Box::new(msg.clone())))]);
        sink.records.db().rebuild_derived().await.unwrap();
        assert_eq!(
            sink.records.db().get_session(&msg.session).await.unwrap().unwrap().title,
            msg.session_title,
        );
        let mut messages = Box::pin(sink.records.db().messages(&msg.session));
        assert_eq!(messages.next().await.unwrap().unwrap(), msg);
        for query in [
            "PRIVATE_INPUT",
            "PRIVATE_OUTPUT",
            "PRIVATE_REASONING",
            "PRIVATE_ATTACHMENT",
            "TEXTSECRET",
        ] {
            let mut matches = Box::pin(sink.records.db().search(
                SearchTerms::Typed(query.to_owned()),
                &SessionFilter::default(),
                10,
            ));
            assert!(matches.next().await.is_none(), "sensitive content indexed: {query}");
        }
    }

    /// With `threads.capture_tools`, a call's input and output reach the records, the thread tables
    /// and a rebuild, secrets redacted. Its input is searchable; its output is not indexed.
    #[rstest]
    #[tokio::test]
    async fn capture_with_tools_keeps_payloads() {
        let mut sink = Sink::new(mem_store().await);
        sink.tools = ToolCapture::Payloads;
        let mut msg = sample_message();
        msg.role = Role::Assistant;
        msg.content = vec![
            Content::ToolUse(ToolUse {
                id: ToolCallId::from("call".to_owned()),
                name: "Bash".to_owned(),
                input: serde_json::json!({"command": "cargo test --package flubber"}),
            }),
            Content::ToolResult(ToolResult {
                call: ToolCallId::from("call".to_owned()),
                output: serde_json::json!("AWS_SECRET_ACCESS_KEY=OUTSECRET\ntest wibble ... ok"),
                error: false,
            }),
        ];
        sink.append(msg.clone()).await.unwrap();

        let want_output = serde_json::json!("AWS_SECRET_ACCESS_KEY=****\ntest wibble ... ok");
        sink.records.db().rebuild_derived().await.unwrap();
        let mut messages = Box::pin(sink.records.db().messages(&msg.session));
        let stored = messages.next().await.unwrap().unwrap();
        assert_eq!(stored.content[0], msg.content[0], "input kept as it was");
        assert!(matches!(&stored.content[1], Content::ToolResult(r) if r.output == want_output));
        let loaded = sink.records.load(&[msg.id]).await.unwrap();
        assert!(matches!(
            loaded.as_slice(),
            [(id, Loaded::Message(loaded_msg))]
                if *id == msg.id
                    && loaded_msg.content[0] == msg.content[0]
                    && matches!(&loaded_msg.content[1], Content::ToolResult(r) if r.output == want_output)
        ));

        let search = |query: &str| {
            Box::pin(sink.records.db().search(
                SearchTerms::Typed(query.to_owned()),
                &SessionFilter::default(),
                10,
            ))
        };
        assert!(search("flubber").next().await.is_some(), "input is searchable");
        assert!(search("wibble").next().await.is_none(), "output is not indexed");
    }

    /// The output of a call running `atuin key` (or `login`, ...) is never kept, answered in a
    /// later line or the same one, while the call itself is, and so are other calls' outputs.
    #[rstest]
    #[tokio::test]
    async fn credential_command_output_is_never_kept() {
        let mut sink = Sink::new(mem_store().await);
        sink.tools = ToolCapture::Payloads;
        let call = |id: &str, command: &str| {
            Content::ToolUse(ToolUse {
                id: ToolCallId::from(id.to_owned()),
                name: "Bash".to_owned(),
                input: serde_json::json!({ "command": command }),
            })
        };
        let result = |id: &str| {
            Content::ToolResult(ToolResult {
                call: ToolCallId::from(id.to_owned()),
                output: serde_json::json!("abandon ability able about above absent"),
                error: false,
            })
        };
        let row = |n: u32, role, content| {
            let mut msg = sample_message();
            msg.id = RecordId(atuin_common::utils::uuid_v7());
            msg.source_id = SourceId::from(format!("line-{n}"));
            msg.timestamp += jiff::SignedDuration::from_secs(n.into());
            msg.role = role;
            msg.content = content;
            msg
        };
        let rows = [
            row(1, Role::Assistant, vec![call("key", "atuin key"), call("ls", "ls")]),
            row(2, Role::User, vec![result("key"), result("ls")]),
            row(3, Role::Assistant, vec![call("login", "atuin login -u me"), result("login")]),
        ];
        for msg in &rows {
            sink.append(msg.clone()).await.unwrap();
        }

        let mut messages = Box::pin(sink.records.db().messages(&rows[0].session));
        let mut outputs = Vec::new();
        while let Some(stored) = messages.next().await {
            for block in stored.unwrap().content {
                match block {
                    Content::ToolResult(r) => outputs.push((r.call.to_string(), r.output)),
                    // `atuin login` is a command history doesn't keep (`secrets_filter`): nor
                    // is what the call was given.
                    Content::ToolUse(u) => {
                        assert_eq!(u.input.is_null(), u.id.as_ref() == "login", "{u:?}");
                    }
                    _ => {}
                }
            }
        }
        assert_eq!(outputs, [
            ("key".to_owned(), serde_json::Value::Null),
            ("ls".to_owned(), serde_json::json!("abandon ability able about above absent")),
            ("login".to_owned(), serde_json::Value::Null),
        ]);

        // A call made before the daemon restarted is still withheld once answered after it.
        sink.append(row(4, Role::Assistant, vec![call("again", "{ atuin key; }")])).await.unwrap();
        let restarted = Sink::with_state(
            sink.records.clone(),
            ToolCapture::Payloads,
            watch::channel(StoreState::Ready).1,
        );
        restarted.append(row(5, Role::User, vec![result("again")])).await.unwrap();
        assert_last_output_withheld(sink.records.db(), &rows[0].session).await;

        // As is one made while `threads.capture_tools` was off, whose input wasn't kept to check,
        // answered after a restart that turned it on.
        let names = Sink::with_state(
            sink.records.clone(),
            ToolCapture::Names,
            watch::channel(StoreState::Ready).1,
        );
        names.append(row(6, Role::Assistant, vec![call("off", "atuin key")])).await.unwrap();
        let enabled = Sink::with_state(
            sink.records.clone(),
            ToolCapture::Payloads,
            watch::channel(StoreState::Ready).1,
        );
        enabled.append(row(7, Role::User, vec![result("off")])).await.unwrap();
        assert_last_output_withheld(sink.records.db(), &rows[0].session).await;

        // And a Codex script that wrote a credential file, stored without what it wrote (which
        // leaves no call to judge again).
        let script = Content::ToolUse(ToolUse {
            id: ToolCallId::from("script".to_owned()),
            name: "exec".to_owned(),
            input: serde_json::json!(
                "await tools.apply_patch(\"*** Begin Patch\\n*** Add File: .env\\n+A=1\\n*** End \
                 Patch\");"
            ),
        });
        enabled.append(row(8, Role::Assistant, vec![script])).await.unwrap();
        let again = Sink::with_state(
            sink.records.clone(),
            ToolCapture::Payloads,
            watch::channel(StoreState::Ready).1,
        );
        again.append(row(9, Role::User, vec![result("script")])).await.unwrap();
        assert_last_output_withheld(sink.records.db(), &rows[0].session).await;
    }

    /// An append dropped once policy has forgotten the credential command waiting for its output
    /// still stores the row, its output withheld: appended again, the output is not kept.
    #[rstest]
    #[tokio::test]
    async fn an_append_dropped_once_its_output_is_withheld_still_withholds_it() {
        let mut sink = Sink::new(mem_store().await);
        sink.tools = ToolCapture::Payloads;
        let row = |n: u32, role, content| {
            let mut msg = sample_message();
            msg.id = RecordId(atuin_common::utils::uuid_v7());
            msg.source_id = SourceId::from(format!("line-{n}"));
            msg.role = role;
            msg.content = vec![content];
            msg
        };
        let call = row(
            1,
            Role::Assistant,
            Content::ToolUse(ToolUse {
                id: ToolCallId::from("key".to_owned()),
                name: "Bash".to_owned(),
                input: serde_json::json!({ "command": "atuin key" }),
            }),
        );
        let answer = row(
            2,
            Role::User,
            Content::ToolResult(ToolResult {
                call: ToolCallId::from("key".to_owned()),
                output: serde_json::json!("abandon ability able about above absent"),
                error: false,
            }),
        );
        sink.append(call).await.unwrap();

        let mut append = Box::pin(sink.append(answer.clone()));
        while futures::poll!(&mut append).is_pending()
            && !sink.unsafe_calls.lock().pending.is_empty()
        {
            tokio::task::yield_now().await;
        }
        drop(append);
        sink.append(answer.clone()).await.unwrap();
        assert_last_output_withheld(sink.records.db(), &answer.session).await;
    }

    async fn assert_last_output_withheld(threads: &AiSessionDatabase, session: &HarnessSession) {
        let mut messages = Box::pin(threads.messages(session));
        let mut last = None;
        while let Some(stored) = messages.next().await {
            last = Some(stored.unwrap());
        }
        let last = last.unwrap();
        assert!(
            matches!(&last.content[..], [Content::ToolResult(r)] if r.output.is_null()),
            "{last:?}"
        );
    }

    /// A patch shows what a call wrote: it is kept with the call's output, and dropped where that
    /// is withheld (a write to `.env`, before its result or beside it), where it touches a
    /// credential file whatever the call said, and in a directory `cwd_filter` matches.
    #[rstest]
    #[tokio::test]
    async fn a_patch_is_kept_out_with_what_its_call_wrote() {
        use atuin_common::harnesstools::session::{Change, FilePatch, Hunk, Patch};

        let mut sink = Sink::new(mem_store().await);
        sink.tools = ToolCapture::Payloads;
        sink.policy = Arc::new(policy::tests::policy());
        let call = |id: &str, name: &str, input: serde_json::Value| {
            Content::ToolUse(ToolUse {
                id: ToolCallId::from(id.to_owned()),
                name: name.to_owned(),
                input,
            })
        };
        let result = |id: &str| {
            Content::ToolResult(ToolResult {
                call: ToolCallId::from(id.to_owned()),
                output: serde_json::json!("done"),
                error: false,
            })
        };
        let patch = |id: &str, path: &str| {
            Content::Patch(Patch {
                call: ToolCallId::from(id.to_owned()),
                files: vec![FilePatch {
                    path: path.to_owned(),
                    change: Change::Update,
                    moved_to: None,
                    hunks: vec![Hunk {
                        old_start: 1,
                        old_lines: 1,
                        new_start: 1,
                        new_lines: 1,
                        lines: vec!["-A=0".to_owned(), "+A=violetmeadow".to_owned()],
                    }],
                }],
            })
        };
        let row = |n: u32, role, cwd: Option<&str>, content| {
            let mut msg = sample_message();
            msg.id = RecordId(atuin_common::utils::uuid_v7());
            msg.source_id = SourceId::from(format!("line-{n}"));
            msg.timestamp += jiff::SignedDuration::from_secs(n.into());
            msg.role = role;
            msg.cwd = cwd.map(Into::into);
            msg.content = content;
            msg
        };
        let edit = |id: &str, path: &str| {
            call(
                id,
                "Edit",
                serde_json::json!({"file_path": path, "old_string": "A=0",
                "new_string": "A=1"}),
            )
        };
        let rows = [
            row(1, Role::Assistant, Some("/w"), vec![
                edit("src", "src/a.rs"),
                edit("env", ".env"),
                call(
                    "codex",
                    "apply_patch",
                    serde_json::json!(
                        "*** Begin Patch\n*** Update File: .env\n+A=1\n*** End Patch"
                    ),
                ),
                edit("lies", "src/b.rs"),
            ]),
            row(2, Role::Tool, None, vec![result("src"), patch("src", "src/a.rs")]),
            row(3, Role::Tool, None, vec![result("env"), patch("env", ".env")]),
            // Codex keeps a patch on a row of its own, before the result.
            row(4, Role::Tool, None, vec![patch("codex", ".env")]),
            row(5, Role::Tool, None, vec![result("codex")]),
            row(6, Role::Tool, None, vec![result("lies"), patch("lies", ".env")]),
            row(7, Role::User, Some("/secret/project"), vec![]),
            row(8, Role::Assistant, None, vec![edit("there", "src/c.rs")]),
            row(9, Role::Tool, None, vec![result("there"), patch("there", "src/c.rs")]),
        ];
        for msg in &rows {
            sink.append(msg.clone()).await.unwrap();
        }

        let mut messages = Box::pin(sink.records.db().messages(&rows[0].session));
        let mut patches = Vec::new();
        while let Some(stored) = messages.next().await {
            for block in stored.unwrap().content {
                if let Content::Patch(patch) = block {
                    patches.push(patch.call.to_string());
                }
            }
        }
        assert_eq!(patches, ["src"]);
    }

    /// What history and the credential files keep out, capture keeps out of a session: a read of
    /// `.env` loses its output, a write to it what it wrote, a command history ignores all but
    /// its name, and every call in a directory `cwd_filter` matches its input and output.
    #[rstest]
    #[tokio::test]
    async fn the_users_filters_and_credential_files_are_kept_out() {
        let mut sink = Sink::new(mem_store().await);
        sink.tools = ToolCapture::Payloads;
        sink.policy = Arc::new(policy::tests::policy());
        let call = |id: &str, name: &str, input: serde_json::Value| {
            Content::ToolUse(ToolUse {
                id: ToolCallId::from(id.to_owned()),
                name: name.to_owned(),
                input,
            })
        };
        let result = |id: &str| {
            Content::ToolResult(ToolResult {
                call: ToolCallId::from(id.to_owned()),
                output: serde_json::json!("abandon ability able about above absent"),
                error: false,
            })
        };
        let row = |n: u32, role, cwd: Option<&str>, content| {
            let mut msg = sample_message();
            msg.id = RecordId(atuin_common::utils::uuid_v7());
            msg.source_id = SourceId::from(format!("line-{n}"));
            msg.timestamp += jiff::SignedDuration::from_secs(n.into());
            msg.role = role;
            msg.cwd = cwd.map(Into::into);
            msg.content = content;
            msg
        };
        let ls = |id: &str| call(id, "Bash", serde_json::json!({"command": "ls"}));
        let rows = [
            row(1, Role::Assistant, Some("/w"), vec![
                call("read", "Read", serde_json::json!({"file_path": ".env"})),
                call("write", "Write", serde_json::json!({"file_path": ".env", "content": "A=1"})),
                call("psql", "Bash", serde_json::json!({"command": "psql -c 'select 1'"})),
                ls("ls"),
            ]),
            row(2, Role::User, Some("/w"), vec![
                result("read"),
                result("write"),
                result("psql"),
                result("ls"),
            ]),
            // Codex and Pi say where a session runs on a row of its own; its calls' rows don't.
            row(3, Role::User, Some("/secret/project"), vec![]),
            row(4, Role::Assistant, None, vec![ls("there")]),
            row(5, Role::User, None, vec![result("there")]),
        ];
        for msg in &rows {
            sink.append(msg.clone()).await.unwrap();
        }
        // Still so after a restart.
        let mut restarted = Sink::with_state(
            sink.records.clone(),
            ToolCapture::Payloads,
            watch::channel(StoreState::Ready).1,
        );
        restarted.policy = sink.policy.clone();
        restarted.append(row(6, Role::Assistant, None, vec![ls("again")])).await.unwrap();
        restarted.append(row(7, Role::User, None, vec![result("again")])).await.unwrap();

        let mut messages = Box::pin(sink.records.db().messages(&rows[0].session));
        let (mut inputs, mut outputs) = (Vec::new(), Vec::new());
        while let Some(stored) = messages.next().await {
            for block in stored.unwrap().content {
                match block {
                    Content::ToolUse(u) => inputs.push((u.id.to_string(), u.input)),
                    Content::ToolResult(r) => {
                        outputs.push((r.call.to_string(), !r.output.is_null()));
                    }
                    _ => {}
                }
            }
        }
        let withheld = "[not captured: a file holding credentials]";
        assert_eq!(inputs, [
            ("read".to_owned(), serde_json::json!({"file_path": ".env"})),
            ("write".to_owned(), serde_json::json!({"file_path": ".env", "content": withheld})),
            ("psql".to_owned(), serde_json::Value::Null),
            ("ls".to_owned(), serde_json::json!({"command": "ls"})),
            ("there".to_owned(), serde_json::Value::Null),
            ("again".to_owned(), serde_json::Value::Null),
        ]);
        assert_eq!(outputs, [
            ("read".to_owned(), false),
            ("write".to_owned(), false),
            ("psql".to_owned(), false),
            ("ls".to_owned(), true),
            ("there".to_owned(), false),
            ("again".to_owned(), false),
        ]);
    }

    /// A stored row of a session, for [`warming_finds_the_unsafe_calls_left_unanswered`].
    enum Stored {
        /// A row saying where the session runs from here on.
        Cwd(&'static str),
        /// A call to a tool, with its input as stored.
        Call(&'static str, &'static str, serde_json::Value),
        /// A call's result.
        Result(&'static str),
    }

    /// Warming a resumed session finds the stored calls whose results must not be kept and that no
    /// later row answers: a call counts when one made after its last result does, judged where
    /// the session ran then.
    #[rstest]
    #[case::answered(vec![
        Stored::Call("key", "Bash", serde_json::json!({"command": "atuin key"})),
        Stored::Result("key"),
    ], &[])]
    #[case::unanswered(vec![
        Stored::Call("key", "Bash", serde_json::json!({"command": "atuin key"})),
    ], &["key"])]
    #[case::unanswered_but_kept(vec![
        Stored::Call("ls", "Bash", serde_json::json!({"command": "ls"})),
    ], &[])]
    #[case::another_answered(vec![
        Stored::Call("key", "Bash", serde_json::json!({"command": "atuin key"})),
        Stored::Call("token", "Bash", serde_json::json!({"command": "gh auth token"})),
        Stored::Result("key"),
    ], &["token"])]
    #[case::asked_again_once_answered(vec![
        Stored::Call("key", "Bash", serde_json::json!({"command": "atuin key"})),
        Stored::Result("key"),
        Stored::Call("key", "Bash", serde_json::json!({"command": "atuin key"})),
    ], &["key"])]
    #[case::answered_once_asked_again(vec![
        Stored::Call("key", "Bash", serde_json::json!({"command": "atuin key"})),
        Stored::Call("key", "Bash", serde_json::json!({"command": "atuin key"})),
        Stored::Result("key"),
    ], &[])]
    #[case::asked_again_safely(vec![
        Stored::Call("key", "Bash", serde_json::json!({"command": "atuin key"})),
        Stored::Call("key", "Bash", serde_json::json!({"command": "ls"})),
    ], &["key"])]
    #[case::in_an_ignored_dir(vec![
        Stored::Cwd("/secret/project"),
        Stored::Call("ls", "Bash", serde_json::json!({"command": "ls"})),
    ], &["ls"])]
    #[case::out_of_an_ignored_dir(vec![
        Stored::Cwd("/secret/project"),
        Stored::Cwd("/w"),
        Stored::Call("ls", "Bash", serde_json::json!({"command": "ls"})),
    ], &[])]
    #[case::uncaptured(vec![
        Stored::Call("off", "Bash", serde_json::Value::Null),
    ], &["off"])]
    #[case::written_withheld(vec![
        Stored::Call("write", "Write", serde_json::json!({"file_path": "notes.txt",
            "content": "[not captured: a file holding credentials]"})),
    ], &["write"])]
    #[tokio::test]
    async fn warming_finds_the_unsafe_calls_left_unanswered(
        #[case] rows: Vec<Stored>,
        #[case] want: &[&str],
    ) {
        let mut sink = Sink::new(mem_store().await);
        sink.tools = ToolCapture::Payloads;
        sink.policy = Arc::new(policy::tests::policy());
        for (n, row) in (0..).zip(rows) {
            let mut msg = sample_message();
            msg.id = RecordId(atuin_common::utils::uuid_v7());
            msg.source_id = SourceId::from(format!("line-{n}"));
            msg.timestamp += jiff::SignedDuration::from_secs(n);
            msg.content = match row {
                Stored::Cwd(cwd) => {
                    msg.cwd = Some(cwd.into());
                    Vec::new()
                }
                Stored::Call(id, name, input) => vec![Content::ToolUse(ToolUse {
                    id: ToolCallId::from(id.to_owned()),
                    name: name.to_owned(),
                    input,
                })],
                Stored::Result(id) => vec![Content::ToolResult(ToolResult {
                    call: ToolCallId::from(id.to_owned()),
                    output: serde_json::json!("abandon ability able about above absent"),
                    error: false,
                })],
            };
            sink.records.db().append(&msg).await.unwrap();
        }

        sink.warm_unsafe_calls(&sample_handle()).await.unwrap();
        let pending: std::collections::BTreeSet<_> =
            sink.unsafe_calls.lock().pending.iter().map(|(_, id)| id.to_string()).collect();
        assert_eq!(pending, want.iter().map(|id| (*id).to_owned()).collect());
    }

    #[rstest]
    #[case(None)]
    #[case(Some(185))]
    #[case(Some(0))]
    #[tokio::test]
    async fn reasoning_metadata_survives_storage(#[case] tokens: Option<u64>) {
        let sink = Sink::new(mem_store().await);
        let mut msg = sample_message();
        msg.role = Role::Assistant;
        msg.content = vec![Content::ReasoningSummary { tokens }];
        sink.append(msg.clone()).await.unwrap();
        sink.records.db().rebuild_derived().await.unwrap();
        let mut messages = Box::pin(sink.records.db().messages(&msg.session));
        let stored = messages.next().await.unwrap().unwrap();
        assert_eq!(stored.content, msg.content);
        let block =
            crate::grpc::ai::agent::pb::ContentBlock::of(stored.content[0].clone()).unwrap();
        assert_eq!(
            block.block,
            Some(crate::grpc::ai::agent::pb::content_block::Block::ReasoningSummary(
                crate::grpc::ai::agent::pb::ReasoningSummary { tokens }
            ))
        );
    }

    /// A row of model call `turn` reporting `output` tokens, `reasoning` of them thinking.
    fn call_message(source: &str, turn: &str, output: u64, reasoning: Option<u64>) -> Message {
        let mut msg = sample_message();
        msg.id = RecordId(atuin_common::utils::uuid_v7());
        msg.source_id = source.to_owned().into();
        msg.role = Role::Assistant;
        msg.turn_id = Some(turn.to_owned());
        msg.usage = Some(Usage {
            output: Some(output),
            reasoning,
            ..Usage::default()
        });
        msg
    }

    /// Output and reasoning tokens a session is charged.
    async fn charged(db: &AiSessionDatabase) -> (u64, u64) {
        let usage = db.get_session(&sample_handle()).await.unwrap().unwrap().usage;
        (usage.output.unwrap(), usage.reasoning.unwrap())
    }

    /// Table whose insert trigger injects a write failure during an atomic append.
    #[derive(Debug, Clone, Copy)]
    enum FailedTable {
        Store,
        ThreadMessages,
    }

    /// A failed atomic write rolls back both `store` and `thread_messages`, and subsequent writes
    /// plus a derived-table rebuild count one model call once.
    #[rstest]
    #[case::store(FailedTable::Store)]
    #[case::thread_messages(FailedTable::ThreadMessages)]
    #[tokio::test]
    async fn usage_survives_failed_writes_and_restart(#[case] failed: FailedTable) {
        let dir = tempfile::tempdir().unwrap();
        let records_path = dir.path().join("store.db");
        let store = SqliteStore::new(records_path.as_os_str(), NOP_STORE_TIMEOUT).await.unwrap();
        let threads = AiSessionDatabase::from_store(&store).unwrap();
        let records = AiSessionStore::builder()
            .store(store.clone())
            .db(threads.clone())
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .build();
        let sink = Sink::new(records.clone());
        let mut tail = sink.tail.subscribe();
        let fault = atuin_common::db::sqlite::Sqlite::builder(records_path.as_os_str())
            .open()
            .await
            .unwrap();
        let sql = match failed {
            FailedTable::Store => {
                "CREATE TRIGGER fail_write BEFORE INSERT ON store BEGIN SELECT RAISE(FAIL, \
                 'injected failure'); END"
            }
            FailedTable::ThreadMessages => {
                "CREATE TRIGGER fail_write BEFORE INSERT ON thread_messages BEGIN SELECT \
                 RAISE(FAIL, 'injected failure'); END"
            }
        };
        atuin_common::db::query(sql).execute(fault.pool()).await.unwrap();
        let message = |source: &str| {
            let mut msg = call_message(source, "call", 999, Some(185));
            // Exercise compressed content too.
            msg.content = vec![Content::Text("hello ".repeat(100)), Content::ReasoningSummary {
                tokens: None,
            }];
            msg
        };
        assert!(sink.append(message("first")).await.is_err());
        assert_eq!(store.len_tag(&RecordTag::AiSession).await.unwrap(), 0);
        assert!(threads.get_session(&sample_handle()).await.unwrap().is_none());

        atuin_common::db::query("DROP TRIGGER fail_write").execute(fault.pool()).await.unwrap();
        sink.append(message("second")).await.unwrap();
        let mut delivered = Vec::new();
        while let Ok(event) = tail.try_recv() {
            if let SessionTailEvent::Message(msg) = event {
                delivered.push(msg.source_id.to_string());
            }
        }
        assert_eq!(delivered, vec!["second"]);
        drop(sink);
        // No in-memory dedup state survives this restart.
        let sink = Sink::new(records);
        sink.append(message("third")).await.unwrap();
        // A replay is also harmless.
        sink.append(message("second")).await.unwrap();
        assert_eq!(charged(&threads).await, (999, 185));
        threads.rebuild_derived().await.unwrap();
        assert_eq!(charged(&threads).await, (999, 185));
    }

    /// A message of session `session`, from line `source`.
    fn message_of(session: &str, source: &str) -> Message {
        let mut msg = sample_message();
        msg.id = RecordId(atuin_common::utils::uuid_v7());
        msg.session.session = NativeSessionId::from(session.to_owned());
        msg.source_id = source.to_owned().into();
        msg
    }

    /// Appending a message commits `store` and thread tables atomically and emits tail events.
    ///
    /// Re-appending the same `(session, source_id)` is deduplicated without adding a second
    /// `store` row.
    #[rstest]
    #[tokio::test]
    async fn capture_commits_log_and_thread_tables_atomically() {
        let TestSessionStore {
            store, db, records, ..
        } = mem_session_store().await;
        let sink = Sink::new(records);
        let mut sub = sink.subscribe();

        let first = message_of("atomic-session", "line-1");
        assert_eq!(sink.append(first.clone()).await.unwrap(), Appended::New);

        assert_eq!(store.len_tag(&RecordTag::AiSession).await.unwrap(), 1);
        assert!(store.contains(first.id).await.unwrap());
        assert!(db.contains_message(&first.session, &first.source_id).await.unwrap());
        let session = db.get_session(&first.session).await.unwrap().unwrap();
        assert_eq!(session.message_count, 1);

        let started = sub.next().await.unwrap().unwrap();
        assert!(
            matches!(started, SessionTailEvent::SessionStarted(s) if s.handle == first.session)
        );
        let message = sub.next().await.unwrap().unwrap();
        assert!(matches!(
            message,
            SessionTailEvent::Message(m) if m.id == first.id && m.source_id == first.source_id
        ));

        let mut duplicate = first.clone();
        duplicate.id = RecordId(atuin_common::utils::uuid_v7());
        assert_eq!(sink.append(duplicate).await.unwrap(), Appended::Duplicate);
        assert_eq!(store.len_tag(&RecordTag::AiSession).await.unwrap(), 1);
        assert_eq!(db.get_session(&first.session).await.unwrap().unwrap().message_count, 1);
        assert!(sub.next().now_or_never().is_none());
    }

    /// Opening while the legacy migration decodes legacy `ai-session` rows goes from `Recovering`
    /// to `Ready`, and capture reads serve the decoded rows.
    #[rstest]
    #[tokio::test]
    async fn startup_migrates_legacy_records_then_becomes_ready() {
        use futures::TryStreamExt;

        let dir = tempfile::tempdir().unwrap();
        let TestSessionStore {
            store,
            records,
            key,
            ..
        } = mem_session_store().await;
        let host_id = records.host_id();
        let seeded = [
            message_of("legacy-a", "m1"),
            message_of("legacy-a", "m2"),
            message_of("legacy-b", "m1"),
        ];
        for (idx, msg) in seeded.iter().enumerate() {
            let legacy = encrypted_legacy_record(msg, host_id, idx as u64, &key);
            store.push_legacy_record(&legacy).await.unwrap();
        }
        assert!(records.has_legacy_encrypted_records().await.unwrap());

        let migration = spawn_migration(&store, dir.path(), &key).await;
        let capture = open_capture(records.clone(), migration.clone()).await;
        assert!(capture.is_recovering(), "legacy records start migration in Recovering");
        assert!(!capture.is_available());

        assert!(capture.ready().await);
        assert!(capture.is_available());
        assert!(!capture.is_recovering());
        assert_eq!(migration.progress(), LegacyMigrationSnapshot {
            processed: 3,
            total: 3,
        });
        assert!(!records.has_legacy_encrypted_records().await.unwrap());

        let sessions = capture.list_sessions(&SessionFilter::default()).await.unwrap();
        assert_eq!(sessions.len(), 2);
        let a_msgs: Vec<_> = capture.messages(&seeded[0].session).try_collect().await.unwrap();
        assert_eq!(a_msgs.len(), 2);
        let b_msgs: Vec<_> = capture.messages(&seeded[2].session).try_collect().await.unwrap();
        assert_eq!(b_msgs.len(), 1);
    }

    /// Capture reports the progress of the migration while capture waits for the migration.
    #[rstest]
    #[tokio::test]
    async fn recovery_progress_follows_the_startup_migration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.db");
        let store = SqliteStore::new(path.as_os_str(), NOP_STORE_TIMEOUT).await.unwrap();
        let key = Key::generate();
        let records = AiSessionStore::builder()
            .store(store.clone())
            .db(AiSessionDatabase::from_store(&store).unwrap())
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .build();
        for idx in 0..2 {
            let msg = message_of("progress", &idx.to_string());
            let legacy = encrypted_legacy_record(&msg, records.host_id(), idx, &key);
            store.push_legacy_record(&legacy).await.unwrap();
        }
        let lock = StoreWriteLock::hold(&path);

        let capture = open_capture(records, spawn_migration(&store, dir.path(), &key).await).await;
        let counted = tokio::time::timeout(Duration::from_secs(1), async {
            while capture.recovery_progress().total == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        counted.await.expect("the migration never counted the pending records");
        assert!(capture.is_recovering());
        assert!(capture.is_migrating());
        assert_eq!(capture.recovery_progress(), LegacyMigrationSnapshot {
            processed: 0,
            total: 2,
        });
        drop(lock);

        assert!(capture.ready().await);
        assert!(!capture.is_migrating());
        assert_eq!(capture.recovery_progress(), LegacyMigrationSnapshot::default());
    }

    /// Calling `rebuild()` immediately after `open()` on legacy records waits for startup
    /// migration to hold and release the capture lock, then succeeds.
    #[rstest]
    #[tokio::test]
    async fn rebuild_immediately_after_open_waits_for_startup_migration() {
        use futures::TryStreamExt;

        let dir = tempfile::tempdir().unwrap();
        let TestSessionStore {
            store,
            records,
            key,
            ..
        } = mem_session_store().await;
        let host_id = records.host_id();
        let seeded = [message_of("legacy-rebuild", "m1"), message_of("legacy-rebuild", "m2")];
        for (idx, msg) in seeded.iter().enumerate() {
            let legacy = encrypted_legacy_record(msg, host_id, idx as u64, &key);
            store.push_legacy_record(&legacy).await.unwrap();
        }

        let migration = spawn_migration(&store, dir.path(), &key).await;
        let capture = open_capture(records.clone(), migration).await;
        assert!(capture.is_recovering());

        capture.rebuild().await.unwrap();
        assert!(capture.is_available());
        assert!(!capture.is_recovering());
        assert!(!records.has_legacy_encrypted_records().await.unwrap());
        let msgs: Vec<_> = capture.messages(&seeded[0].session).try_collect().await.unwrap();
        assert_eq!(msgs.len(), 2);
    }

    /// Opening while the legacy migration imports a legacy threads database goes from
    /// `Recovering` to `Ready`.
    ///
    /// By then the database's checkpoints are in `store.db`, the import is recorded, and the
    /// database file is in `legacy/`.
    #[rstest]
    #[tokio::test]
    async fn startup_migrates_legacy_sidecar_checkpoints_and_moves_file() {
        let dir = tempfile::tempdir().unwrap();
        let legacy_path = dir.path().join("threads.db");
        let legacy_store = SqliteStore::new(&legacy_path, NOP_STORE_TIMEOUT).await.unwrap();
        let legacy_db = AiSessionDatabase::from_store(&legacy_store).unwrap();
        let handle = sample_handle();
        let checkpoint = Checkpoint {
            at: 256,
            digest: 99,
            generation: 0,
        };
        legacy_db.set_checkpoint(&handle, checkpoint).await.unwrap();
        drop(legacy_db);
        drop(legacy_store);
        assert!(legacy_path.exists());

        let TestSessionStore {
            store,
            db,
            records,
            key,
        } = mem_session_store().await;
        let migration = spawn_migration(&store, dir.path(), &key).await;
        let capture = open_capture(records, migration).await;
        assert!(capture.is_recovering());
        assert!(capture.ready().await);
        assert!(capture.is_available());
        assert_eq!(db.checkpoint(&handle).await.unwrap(), Some(checkpoint));
        assert!(!legacy_path.exists());
        assert!(in_legacy(&legacy_path).exists());
        assert!(store.legacy_database_imported(LegacyDatabase::Threads).await.unwrap());
    }

    /// Capture stores a line only after the legacy migration has ended, so that a line that the
    /// legacy data already holds counts as a duplicate.
    ///
    /// The line lies past the checkpoint that the migration imports. For example, an earlier
    /// daemon could store the line and stop before it checkpointed past the line.
    #[rstest]
    #[tokio::test]
    async fn capture_waits_for_the_migration_and_stores_no_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.db");
        let store = SqliteStore::new(path.as_os_str(), NOP_STORE_TIMEOUT).await.unwrap();
        let db = AiSessionDatabase::from_store(&store).unwrap();
        let key = Key::generate();
        let records = AiSessionStore::builder()
            .store(store.clone())
            .db(db.clone())
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .build();
        let stored = message_of("resumed", "line-1");
        let legacy = encrypted_legacy_record(&stored, records.host_id(), 0, &key);
        store.push_legacy_record(&legacy).await.unwrap();
        let imported = Checkpoint {
            at: 100,
            digest: 1,
            generation: 0,
        };
        let legacy_threads =
            SqliteStore::new(&dir.path().join("threads.db"), NOP_STORE_TIMEOUT).await.unwrap();
        let legacy_db = AiSessionDatabase::from_store(&legacy_threads).unwrap();
        legacy_db.set_checkpoint(&stored.session, imported).await.unwrap();
        drop(legacy_db);
        drop(legacy_threads);

        let lock = StoreWriteLock::hold(&path);
        let migration = spawn_migration(&store, dir.path(), &key).await;
        let capture = open_capture(records, migration).await;
        assert!(capture.is_recovering());

        let past = Checkpoint {
            at: 200,
            digest: 2,
            generation: 0,
        };
        let storing = tokio::spawn({
            let sink = Arc::clone(&capture.sink);
            let again = message_of("resumed", "line-1");
            async move {
                let enricher = MessageEnricher::new(HarnessKind::ClaudeCode);
                let session = SessionId::from("resumed".to_owned());
                let (mut stuck, mut held) = (HashSet::new(), engine::Held::new());
                let rows = vec![again];
                engine::store(&sink, &enricher, &mut stuck, &mut held, &session, rows, past).await;
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!storing.is_finished(), "capture waits for the migration");
        drop(lock);

        assert!(capture.ready().await);
        storing.await.unwrap();
        assert_eq!(store.len_tag(&RecordTag::AiSession).await.unwrap(), 1);
        assert_eq!(db.get_session(&stored.session).await.unwrap().unwrap().message_count, 1);
        assert_eq!(db.checkpoint(&stored.session).await.unwrap(), Some(past));
    }

    /// Opening on a `store.db` whose search indexes don't cover its threads builds the indexes
    /// before capture becomes available. The migration that splits the search indexes leaves a
    /// `store.db` with threads in this state.
    #[rstest]
    #[tokio::test]
    async fn startup_builds_search_indexes_that_do_not_cover_the_stored_threads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.db");
        let store = SqliteStore::new(path.as_os_str(), NOP_STORE_TIMEOUT).await.unwrap();
        let db = AiSessionDatabase::from_store(&store).unwrap();
        let records = AiSessionStore::builder()
            .store(store.clone())
            .db(db.clone())
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .build();
        let mut msg = message_of("unindexed", "m1");
        msg.session_title = Some("Unindexed Title".to_owned());
        msg.content = vec![Content::Text("unindexed needle".to_owned())];
        records.push(msg.clone()).await.unwrap();

        let raw = atuin_common::db::sqlite::Sqlite::builder(path.as_os_str()).open().await.unwrap();
        for sql in [
            "DELETE FROM msg_meta",
            "INSERT INTO messages_fts (messages_fts) VALUES ('delete-all')",
            "INSERT INTO sessions_fts (sessions_fts) VALUES ('delete-all')",
            "UPDATE store_meta SET threads_search_index_ready = 0 WHERE id = 0",
        ] {
            atuin_common::db::query(sql).execute(raw.pool()).await.unwrap();
        }
        assert!(records.needs_migration().await.unwrap());

        let migration = spawn_migration(&store, dir.path(), &Key::generate()).await;
        let capture = open_capture(records.clone(), migration).await;
        assert!(capture.is_recovering(), "unindexed threads start a migration");

        assert!(capture.ready().await);
        assert!(!records.needs_migration().await.unwrap());
        for query in ["needle", "Unindexed Title"] {
            let hits: Vec<_> = capture
                .search(SearchTerms::Typed(query.to_owned()), &SessionFilter::default(), 10)
                .collect()
                .await;
            assert_eq!(hits.len(), 1, "{query} matches after startup");
        }
    }

    /// Opening on a clean `store.db` without legacy encrypted rows or a legacy sidecar starts
    /// directly in `StoreState::Ready`.
    #[rstest]
    #[tokio::test]
    async fn startup_without_legacy_records_is_ready_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let TestSessionStore {
            store,
            records,
            key,
            ..
        } = mem_session_store().await;
        let migration = spawn_migration(&store, dir.path(), &key).await;
        assert!(!migration.is_running());
        let capture = open_capture(records, migration).await;

        assert_eq!(*capture.state.borrow(), StoreState::Ready);
        assert!(capture.is_available());
        assert!(!capture.is_recovering());
        assert_eq!(capture.recovery_progress(), LegacyMigrationSnapshot::default());
        assert!(capture.ready().await);
    }

    /// Rebuilding under the capture lock broadcasts `Recovering`, pauses concurrent capture, and
    /// restores `sessions`, `calls`, and the search indexes from canonical `thread_messages`
    /// rows.
    #[rstest]
    #[tokio::test]
    async fn rebuild_reconstructs_derived_tables_under_capture_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.db");
        let store = SqliteStore::new(path.as_os_str(), NOP_STORE_TIMEOUT).await.unwrap();
        let db = AiSessionDatabase::from_store(&store).unwrap();
        let records = AiSessionStore::builder()
            .store(store)
            .db(db.clone())
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .build();
        let raw = atuin_common::db::sqlite::Sqlite::builder(path.as_os_str()).open().await.unwrap();
        let gate = Arc::new(RebuildGate::default());
        let capture = Arc::new(
            AiHarnessSessionCapture::open_with(
                records,
                no_migration(),
                false,
                ToolCapture::Names,
                CapturePolicy::default(),
                BlockingPool::new(NonZeroUsize::MIN),
                #[cfg(feature = "octavo")]
                Arc::new(Octavo::nop()),
                Some(gate.clone() as Arc<dyn hooks::Hooks>),
            )
            .await,
        );
        assert!(capture.is_available());

        let mut msg = call_message("m1", "turn-1", 42, Some(7));
        msg.session_title = Some("Rebuild Title".to_owned());
        msg.content = vec![Content::Text("searchable rebuild needle".to_owned())];
        assert_eq!(capture.sink.append(msg.clone()).await.unwrap(), Appended::New);

        let before = capture.get_session(&msg.session).await.unwrap().unwrap();
        assert_eq!(before.message_count, 1);
        assert_eq!(before.title.as_deref(), Some("Rebuild Title"));
        assert_eq!(before.usage.output, Some(42));
        assert_eq!(before.usage.reasoning, Some(7));

        // Corrupt derived columns on `sessions` and wipe `calls` and the search indexes, keeping
        // `(id, harness, session_id)` intact for `thread_messages.session`.
        atuin_common::db::query(
            "UPDATE sessions SET message_count = 0, usage_input = 0, usage_output = 0, \
             usage_cache_read = 0, usage_cache_write = 0, usage_reasoning = 0, title = NULL, \
             title_source = NULL, preview = NULL, last_reply = NULL, last_reply_at = NULL",
        )
        .execute(raw.pool())
        .await
        .unwrap();
        for sql in [
            "DELETE FROM calls",
            "DELETE FROM msg_meta",
            "INSERT INTO messages_fts (messages_fts) VALUES ('delete-all')",
            "INSERT INTO sessions_fts (sessions_fts) VALUES ('delete-all')",
        ] {
            atuin_common::db::query(sql).execute(raw.pool()).await.unwrap();
        }

        let corrupted = capture.get_session(&msg.session).await.unwrap().unwrap();
        assert_eq!(corrupted.message_count, 0);
        assert_eq!(corrupted.title, None);
        assert_eq!(corrupted.usage.output, Some(0));
        let empty_hits: Vec<_> = capture
            .search(SearchTerms::Typed("needle".to_owned()), &SessionFilter::default(), 10)
            .collect()
            .await;
        assert!(empty_hits.is_empty());

        let rebuilding = tokio::spawn({
            let capture = Arc::clone(&capture);
            async move { capture.rebuild().await }
        });
        gate.reached().await;
        assert!(capture.is_recovering(), "rebuild broadcasts Recovering when locked");
        assert!(!capture.is_migrating(), "a rebuild isn't the startup migration");

        let mut concurrent = call_message("m2", "turn-2", 8, None);
        concurrent.session.session = NativeSessionId::from("concurrent-session".to_owned());
        concurrent.content = vec![Content::Text("after rebuild".to_owned())];
        let concurrent_session = concurrent.session.clone();
        let appending = tokio::spawn({
            let sink = capture.sink.clone();
            async move { sink.append(concurrent).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!appending.is_finished(), "capture waits on the capture lock during rebuild");

        gate.release();
        rebuilding.await.unwrap().unwrap();
        assert_eq!(appending.await.unwrap().unwrap(), Appended::New);
        assert!(capture.is_available());
        assert!(!capture.is_recovering());

        let restored = db.get_session(&msg.session).await.unwrap().unwrap();
        assert_eq!(restored.message_count, 1);
        assert_eq!(restored.title.as_deref(), Some("Rebuild Title"));
        assert_eq!(restored.usage.output, Some(42));
        assert_eq!(restored.usage.reasoning, Some(7));
        let concurrent_row = db.get_session(&concurrent_session).await.unwrap().unwrap();
        assert_eq!(concurrent_row.message_count, 1);
        assert_eq!(concurrent_row.usage.output, Some(8));

        let call_count: i64 = atuin_common::db::query_scalar("SELECT count(*) FROM calls")
            .fetch_one(raw.pool())
            .await
            .unwrap();
        assert_eq!(call_count, 2);

        let hits: Vec<_> = capture
            .search(SearchTerms::Typed("needle".to_owned()), &SessionFilter::default(), 10)
            .collect()
            .await;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].as_ref().unwrap().session.handle, msg.session);

        let nop = AiHarnessSessionCapture::nop().await;
        assert!(matches!(nop.rebuild().await, Err(RebuildError::Unavailable)));
    }

    /// A batch goes in atomically with each outcome in its original slot and duplicates skipped.
    #[rstest]
    #[tokio::test]
    async fn a_batch_is_appended_whole() {
        let TestSessionStore {
            store, db, records, ..
        } = mem_session_store().await;
        let sink = Sink::new(records);
        sink.append(message_of("s1", "a")).await.unwrap();

        let batch = [("s1", "a"), ("s1", "b"), ("s2", "c"), ("s1", "b")];
        let appended = sink.append_all(batch.map(|(s, source)| message_of(s, source)).into());
        let appended = appended.await.unwrap();

        use Appended::{Duplicate, New};
        assert_eq!(appended, [Duplicate, New, New, Duplicate]);
        assert_eq!(store.len_tag(&RecordTag::AiSession).await.unwrap(), 3);
        assert_eq!(db.list_sessions(&SessionFilter::default()).await.unwrap().len(), 2);
    }

    /// A rebuild whose caller disconnects still runs to completion and restores `StoreState::Ready`.
    #[rstest]
    #[tokio::test]
    async fn a_rebuild_given_up_on_still_ends_ready() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.db");
        let store = SqliteStore::new(path.as_os_str(), NOP_STORE_TIMEOUT).await.unwrap();
        let db = AiSessionDatabase::from_store(&store).unwrap();
        let records = AiSessionStore::builder()
            .store(store)
            .db(db.clone())
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .build();
        let raw = atuin_common::db::sqlite::Sqlite::builder(path.as_os_str()).open().await.unwrap();
        let capture = open_capture(records, no_migration()).await;
        let msg = message_of("kept", "k1");
        capture.sink.append(msg.clone()).await.unwrap();
        atuin_common::db::query("UPDATE sessions SET message_count = 0")
            .execute(raw.pool())
            .await
            .unwrap();

        let held = capture.sink.capture_lock.clone().lock_owned().await;
        let wait = Duration::from_millis(50);
        assert!(tokio::time::timeout(wait, capture.rebuild()).await.is_err());
        drop(held);

        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if db.get_session(&msg.session).await.unwrap().unwrap().message_count == 1
                    && capture.is_available()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("dropped rebuild still ran to completion and restored Ready");
    }

    /// A failed startup legacy migration marks the store unavailable, disables capture, import,
    /// and rebuilds, and succeeds cleanly after restart once the fault clears.
    #[rstest]
    #[tokio::test]
    async fn a_failed_startup_migration_disables_capture_and_rebuilds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.db");
        let store = SqliteStore::new(path.as_os_str(), NOP_STORE_TIMEOUT).await.unwrap();
        let threads = AiSessionDatabase::from_store(&store).unwrap();
        let key = Key::generate();
        let host_id = HostId(atuin_common::utils::uuid_v7());
        let records = AiSessionStore::builder()
            .store(store.clone())
            .db(threads.clone())
            .host_id(host_id)
            .build();
        let mut msg = call_message("first", "call", 100, Some(42));
        store.push_legacy_record(&encrypted_legacy_record(&msg, host_id, 0, &key)).await.unwrap();
        let fault =
            atuin_common::db::sqlite::Sqlite::builder(path.as_os_str()).open().await.unwrap();

        atuin_common::db::query(
            "CREATE TRIGGER fail_migration BEFORE INSERT ON thread_messages BEGIN SELECT \
             RAISE(FAIL, 'injected failure'); END",
        )
        .execute(fault.pool())
        .await
        .unwrap();

        let migration = spawn_migration(&store, dir.path(), &key).await;
        let capture = open_capture(records.clone(), migration.clone()).await;
        assert!(!capture.ready().await);
        assert_eq!(migration.finished().await, MigrationOutcome::Failed);
        assert!(!capture.is_available());
        assert!(!capture.is_migrating(), "a failed migration isn't waited for");
        assert!(matches!(capture.sink.append(msg.clone()).await, Err(AppendError::Unavailable)));
        assert!(matches!(capture.rebuild().await, Err(RebuildError::Unavailable)));
        let mut import = Box::pin(capture.import(None));
        assert!(matches!(import.next().await.unwrap(), ImportProgress::Finished {
            imported: 0,
            ..
        }));
        assert!(import.next().await.is_none());
        drop(capture);

        atuin_common::db::query("DROP TRIGGER fail_migration").execute(fault.pool()).await.unwrap();
        let migration = spawn_migration(&store, dir.path(), &key).await;
        let capture = open_capture(records, migration).await;
        assert!(capture.ready().await);
        assert_eq!(charged(&threads).await, (100, 42));
        msg.id = RecordId(atuin_common::utils::uuid_v7());
        msg.source_id = "later".to_owned().into();
        capture.sink.append(msg).await.unwrap();
        assert_eq!(charged(&threads).await, (100, 42));
    }

    #[rstest]
    #[tokio::test]
    async fn concurrent_rows_of_one_call_count_usage_once() {
        let records = mem_store().await;
        let sink = Sink::new(records);
        let first = call_message("first", "call", 100, Some(42));
        let second = call_message("second", "call", 100, Some(42));
        let (a, b) = tokio::join!(sink.append(first), sink.append(second));
        a.unwrap();
        b.unwrap();
        assert_eq!(charged(sink.records.db()).await, (100, 42));
        sink.records.db().rebuild_derived().await.unwrap();
        assert_eq!(charged(sink.records.db()).await, (100, 42));
    }

    /// Reasoning is usage: a call's thinking tokens count once at the most any of its rows
    /// reported (a thinking line can carry the call's opening usage, a later line the final
    /// count), however its rows interleave with another call's. Markers stay presence markers,
    /// labelled from their own row's usage.
    #[rstest]
    #[tokio::test]
    async fn split_and_interleaved_calls_count_reasoning_once() {
        use futures::TryStreamExt;
        let sink = Sink::new(mem_store().await);
        for (index, (turn, marker, output, reasoning)) in [
            ("a", true, 10, None),
            ("b", true, 50, Some(42)),
            ("a", false, 999, Some(185)),
            ("a", false, 999, Some(185)),
        ]
        .into_iter()
        .enumerate()
        {
            let mut msg = call_message(&format!("u{index}"), turn, output, reasoning);
            msg.content = if marker {
                vec![Content::ReasoningSummary { tokens: None }]
            } else {
                vec![Content::Text("hello".to_owned())]
            };
            sink.append(msg).await.unwrap();
        }
        assert_eq!(charged(sink.records.db()).await, (1049, 227));
        let markers: Vec<(Vec<Content>, Option<u64>)> = sink
            .records
            .db()
            .messages(&sample_handle())
            .map(|msg| msg.map(|msg| (msg.content, msg.usage.and_then(|usage| usage.reasoning))))
            .take(2)
            .try_collect()
            .await
            .unwrap();
        let marker = || vec![Content::ReasoningSummary { tokens: None }];
        assert_eq!(markers, [(marker(), None), (marker(), Some(42))]);
    }

    #[rstest]
    fn adapters_keep_reasoning_presence_without_payloads() {
        use atuin_common::harnesstools::session::{AnyMessage, Message as _};
        let claude = AnyMessage::Ccode(
            serde_json::from_value(serde_json::json!({
                "type": "assistant", "message": {"role": "assistant",
                    "content": [{"type": "thinking", "thinking": "PRIVATE_REASONING"}],
                    "usage": {"output_tokens": 999}}
            }))
            .unwrap(),
        );
        let pi = AnyMessage::Pi(
            serde_json::from_value(serde_json::json!({
                "type": "message", "id": "p1", "message": {"role": "assistant",
                    "content": [{"type": "thinking", "thinking": "PRIVATE_REASONING"}]}
            }))
            .unwrap(),
        );
        let codex = AnyMessage::Codex(
            serde_json::from_value(serde_json::json!({
                "type": "response_item", "payload": {"type": "reasoning",
                    "summary": [{"type": "summary_text", "text": "PRIVATE_REASONING"}],
                    "encrypted_content": "PRIVATE_ENCRYPTED"}
            }))
            .unwrap(),
        );
        for m in [claude, pi, codex] {
            assert_eq!(m.content(), vec![Content::ReasoningSummary { tokens: None }]);
        }
    }

    #[rstest]
    #[case(Role::System)]
    #[case(Role::Tool)]
    #[case(Role::Other("custom".to_owned()))]
    fn non_conversation_text_is_omitted(#[case] role: Role) {
        let mut msg = sample_message();
        msg.role = role;
        sanitize(&mut msg, ToolCapture::Names, &CapturePolicy::default());
        assert!(msg.content.is_empty());
    }

    /// Model-written summaries and failure reasons are conversation whatever the row's role.
    #[rstest]
    fn summaries_and_errors_survive_sanitize(
        #[values(Role::System, Role::Other("compact".to_owned()))] role: Role,
    ) {
        let mut msg = sample_message();
        msg.role = role;
        msg.content = vec![
            Content::Summary("earlier: AWS_SECRET_ACCESS_KEY=SUMMARYSECRET".to_owned()),
            Content::Error("overloaded".to_owned()),
        ];
        sanitize(&mut msg, ToolCapture::Names, &CapturePolicy::default());
        assert_eq!(msg.content, vec![
            Content::Summary("earlier: AWS_SECRET_ACCESS_KEY=****".to_owned()),
            Content::Error("overloaded".to_owned()),
        ]);
    }

    /// A line naming an instant past the years a date can name is captured at the nearest one
    /// stored, so the record synced never carries it.
    #[rstest]
    #[case::late(Timestamp::MAX, Message::LATEST)]
    #[case::early(Timestamp::MIN, Message::EARLIEST)]
    #[tokio::test]
    async fn capture_holds_a_timestamp_to_the_range_stored(
        #[case] timestamp: Timestamp,
        #[case] want: Timestamp,
    ) {
        let sink = Sink::new(mem_store().await);
        let mut sub = sink.subscribe();
        let mut msg = sample_message();
        msg.timestamp = timestamp;
        sink.append(msg).await.unwrap();

        let _started = sub.next().await.unwrap().unwrap();
        let SessionTailEvent::Message(pushed) = sub.next().await.unwrap().unwrap() else {
            panic!("expected message");
        };
        assert_eq!(pushed.timestamp, want);
    }

    /// A restored transcript writes a call captured without its input back as a note in its
    /// row's text. Re-captured, that row comes back under the source id already synced, with
    /// other content: it is a duplicate, never pushed again, and the synced row stands.
    #[rstest]
    #[tokio::test]
    async fn a_row_back_with_other_content_is_a_duplicate() {
        let TestSessionStore {
            store: raw,
            records,
            ..
        } = mem_session_store().await;
        let sink = Sink::new(records);
        let mut synced = sample_message();
        synced.role = Role::Assistant;
        synced.content = vec![Content::ToolUse(ToolUse {
            id: ToolCallId::from("c1".to_owned()),
            name: "Bash".to_owned(),
            input: serde_json::json!({"command": "ls"}),
        })];
        let mut restored = synced.clone();
        restored.id = RecordId(atuin_common::utils::uuid_v7());
        restored.content = vec![Content::Text("Looking.\n\n[ran a shell command]".to_owned())];

        assert_eq!(sink.append(synced).await.unwrap(), Appended::New);
        assert_eq!(sink.append(restored).await.unwrap(), Appended::Duplicate);
        assert_eq!(raw.len_tag(&RecordTag::AiSession).await.unwrap(), 1);
        let messages: Vec<Message> =
            sink.records.db().messages(&sample_handle()).map(Result::unwrap).collect().await;
        assert_eq!(messages.len(), 1);
        assert!(
            matches!(messages[0].content.as_slice(), [Content::ToolUse(u)] if u.input.is_null())
        );
    }

    #[rstest]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_appends_of_one_message_write_a_single_record() {
        let TestSessionStore {
            store: raw,
            records,
            ..
        } = mem_session_store().await;
        let sink = Arc::new(Sink::new(records));

        let outcomes = futures::future::join_all((0..8).map(|_| {
            let sink = Arc::clone(&sink);
            let msg = sample_message();
            async move { sink.append(msg).await.unwrap() }
        }))
        .await;

        assert_eq!(outcomes.iter().filter(|a| matches!(a, Appended::New)).count(), 1);
        assert_eq!(raw.len_tag(&RecordTag::AiSession).await.unwrap(), 1);
        assert_eq!(
            sink.records.db().get_session(&sample_handle()).await.unwrap().unwrap().message_count,
            1
        );
    }

    /// Says when the future polled with it was woken.
    #[derive(Debug, Default)]
    struct Woken(AtomicBool);

    impl std::task::Wake for Woken {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// A capture dropped once its atomic commit completes still finishes cleanly so a re-capture
    /// under a new record id is deduplicated without writing a second record.
    #[rstest]
    #[tokio::test]
    async fn an_append_dropped_once_pushed_is_not_pushed_again() {
        use std::future::Future;
        use std::task::{Context, Poll, Waker};

        const ITERATIONS: usize = 50;
        let TestSessionStore {
            store: raw,
            records,
            ..
        } = mem_session_store().await;
        let sink = Sink::new(records);
        let seen = raw.clone();

        let mut dropped = 0;
        for i in 0..ITERATIONS {
            let msg = message_of("dropped", &format!("m{i}"));
            let woken = Arc::new(Woken(AtomicBool::new(true)));
            let waker = Waker::from(woken.clone());
            let mut cx = Context::from_waker(&waker);
            let mut append = Box::pin(sink.append(msg.clone()));
            let mut ended = false;
            while !seen.contains(msg.id).await.unwrap() {
                if woken.0.swap(false, Ordering::SeqCst)
                    && let Poll::Ready(appended) = append.as_mut().poll(&mut cx)
                {
                    assert_eq!(appended.unwrap(), Appended::New);
                    ended = true;
                    break;
                }
                tokio::task::yield_now().await;
            }
            drop(append);
            dropped += usize::from(!ended);

            let mut again = msg.clone();
            again.id = RecordId(atuin_common::utils::uuid_v7());
            assert_eq!(sink.append(again).await.unwrap(), Appended::Duplicate, "iteration {i}");
            assert_eq!(
                raw.len_tag(&RecordTag::AiSession).await.unwrap(),
                (i + 1) as u64,
                "iteration {i}: the line pushed twice"
            );
        }
        assert!(dropped > ITERATIONS / 2, "only {dropped} appends dropped once pushed");
        let session = sink.records.db().get_session(&message_of("dropped", "").session).await;
        assert_eq!(session.unwrap().unwrap().message_count, ITERATIONS as u64);
    }

    /// Panics capture right before `push_all`.
    #[derive(Debug)]
    struct PanicCapture(hooks::Point);

    impl hooks::Hooks for PanicCapture {
        fn at(&self, point: hooks::Point) -> futures::future::BoxFuture<'_, hooks::Fault> {
            let fault = if point == self.0 {
                hooks::Fault::Panic
            } else {
                hooks::Fault::None
            };
            Box::pin(async move { fault })
        }
    }

    /// A capture that panics before committing releases the capture lock cleanly and leaves
    /// nothing half-written, so retrying stores the line once.
    #[rstest]
    #[tokio::test]
    async fn a_capture_that_panics_leaves_the_line_stored_once() {
        let TestSessionStore {
            store: raw,
            records,
            ..
        } = mem_session_store().await;
        let mut sink = Sink::new(records);
        let msg = message_of("panicked", "m");
        sink.hooks = Some(Arc::new(PanicCapture(hooks::Point::CapturePushing)));
        assert!(matches!(sink.append(msg.clone()).await, Err(AppendError::Aborted)));
        sink.hooks = None;

        let mut retry = msg.clone();
        retry.id = RecordId(atuin_common::utils::uuid_v7());
        let appended = tokio::time::timeout(Duration::from_secs(10), sink.append(retry));
        assert_eq!(appended.await.expect("capture's lock left held").unwrap(), Appended::New);
        assert_eq!(raw.len_tag(&RecordTag::AiSession).await.unwrap(), 1);
        let row = sink.records.db().get_session(&msg.session).await.unwrap().unwrap();
        assert_eq!(row.message_count, 1);
    }
}

/// The capture pipeline end to end: harness lines through the enricher, the sink and the
/// thread tables, including usage accounting across sessions and daemon restarts.
#[cfg(test)]
mod pipeline_tests {
    use atuin_client::ai_session::HarnessSession;
    use atuin_common::harnesstools::session::{AnyMessage, SessionId};
    use atuin_common::path::PathBufExt as _;
    use rstest::{fixture, rstest};

    use super::engine::{Start, warm};
    use super::message_enricher::MessageEnricher;
    use super::tests::{RebuildGate, no_migration};
    use super::*;

    #[fixture]
    async fn sink() -> Sink {
        let store = SqliteStore::in_memory(NOP_STORE_TIMEOUT).await.unwrap();
        let db = AiSessionDatabase::from_store(&store).unwrap();
        let records = AiSessionStore::builder()
            .store(store)
            .db(db)
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .build();
        Sink::new(records)
    }

    fn ccode(raw: serde_json::Value) -> AnyMessage {
        AnyMessage::Ccode(serde_json::from_value(raw).unwrap())
    }

    fn codex(raw: serde_json::Value) -> AnyMessage {
        AnyMessage::Codex(serde_json::from_value(raw).unwrap())
    }

    fn pi(raw: serde_json::Value) -> AnyMessage {
        AnyMessage::Pi(serde_json::from_value(raw).unwrap())
    }

    fn sid(id: &str) -> SessionId {
        SessionId::from(id.to_owned())
    }

    /// A Claude Code assistant row of model call `turn`, reporting `output` tokens.
    fn cc_assistant(uuid: &str, turn: &str, output: u64, ts: &str) -> AnyMessage {
        ccode(serde_json::json!({
            "type": "assistant", "uuid": uuid, "sessionId": "s1", "timestamp": ts,
            "message": {"role": "assistant", "id": turn,
                "content": [{"type": "tool_use", "id": format!("t-{uuid}"), "name": "Bash", "input": {}}],
                "usage": {"input_tokens": 2, "output_tokens": output}},
        }))
    }

    fn cc_tool_result(uuid: &str, ts: &str) -> AnyMessage {
        ccode(serde_json::json!({
            "type": "user", "uuid": uuid, "sessionId": "s1", "timestamp": ts,
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t", "content": "ok"}]},
        }))
    }

    /// Capture a whole transcript of `lines` the way import does.
    async fn capture_all(
        sink: &Sink,
        enricher: &mut MessageEnricher,
        session: &SessionId,
        lines: &[AnyMessage],
    ) -> Vec<Appended> {
        let mut out = Vec::new();
        for m in lines {
            for msg in enricher.capture(session, m) {
                out.push(sink.append(msg).await.unwrap());
            }
        }
        for msg in enricher.finish(session) {
            out.push(sink.append(msg).await.unwrap());
        }
        out
    }

    /// Capture each `(session, lines)` transcript with a fresh enricher.
    async fn capture_sessions(sink: &Sink, kind: HarnessKind, sessions: &[(&str, &[AnyMessage])]) {
        for (session, lines) in sessions {
            capture_all(sink, &mut MessageEnricher::new(kind), &sid(session), lines).await;
        }
    }

    /// What the engine does for a transcript resumed from its checkpoint after a restart.
    async fn resumed(sink: &Sink, kind: HarnessKind, session: &SessionId) -> MessageEnricher {
        let mut enricher = MessageEnricher::new(kind);
        warm(sink, &mut enricher, session, Start::Resumed).await;
        enricher
    }

    fn handle(kind: HarnessKind, session: &str) -> HarnessSession {
        HarnessSession {
            harness: kind,
            session: atuin_client::ai_session::NativeSessionId::from(session.to_owned()),
        }
    }

    async fn output_of(sink: &Sink, handle: &HarnessSession) -> u64 {
        sink.records.db().get_session(handle).await.unwrap().unwrap().usage.output.unwrap()
    }

    /// Output tokens of every session before and after rebuilding derived tables: the two must
    /// agree.
    async fn outputs(sink: &Sink) -> std::collections::BTreeMap<String, u64> {
        let collect = |sessions: Vec<Session>| {
            sessions
                .into_iter()
                .map(|s| (s.handle.session.to_string(), s.usage.output.unwrap()))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let live =
            collect(sink.records.db().list_sessions(&SessionFilter::default()).await.unwrap());
        sink.records.db().rebuild_derived().await.unwrap();
        assert_eq!(
            collect(sink.records.db().list_sessions(&SessionFilter::default()).await.unwrap()),
            live,
            "rebuild agrees"
        );
        live
    }

    /// Claude Code writes the tool_use blocks of one response on separate lines with the user
    /// tool_result lines between them (see fixtures/ccode/session1.jsonl). A restart that
    /// resumes between two rows of one call still counts the call once.
    #[rstest]
    #[tokio::test]
    async fn restart_mid_call_counts_its_usage_once(#[future] sink: Sink) {
        let sink = sink.await;
        let session = sid("s1");
        let lines = [
            cc_assistant("a1", "msg_X", 152, "2026-09-18T10:00:00.000Z"),
            cc_tool_result("u1", "2026-09-18T10:00:01.000Z"),
            cc_assistant("a2", "msg_X", 152, "2026-09-18T10:00:02.000Z"),
        ];

        // Daemon runs, captures the first two lines, then restarts.
        let mut before = MessageEnricher::new(HarnessKind::ClaudeCode);
        capture_all(&sink, &mut before, &session, &lines[..2]).await;
        let mut after = resumed(&sink, HarnessKind::ClaudeCode, &session).await;
        capture_all(&sink, &mut after, &session, &lines[2..]).await;

        assert_eq!(outputs(&sink).await["s1"], 152, "one model call, counted once");
    }

    /// When the split rows of one call report growing usage (streamed snapshots), the largest
    /// counts, as ccusage keeps the largest duplicate (`should_replace_deduped_entry`). Each
    /// row still carries what it reported.
    #[rstest]
    #[tokio::test]
    async fn split_rows_count_the_largest_usage(#[future] sink: Sink) {
        let sink = sink.await;
        capture_sessions(&sink, HarnessKind::ClaudeCode, &[("s1", &[
            cc_assistant("a1", "msg_A", 25, "2026-09-18T10:00:00.000Z"),
            cc_assistant("a2", "msg_A", 250, "2026-09-18T10:00:01.000Z"),
        ])])
        .await;
        assert_eq!(outputs(&sink).await["s1"], 250);
        let rows: Vec<_> = sink
            .records
            .db()
            .messages(&handle(HarnessKind::ClaudeCode, "s1"))
            .map(|m| m.unwrap().usage.unwrap().output.unwrap())
            .collect()
            .await;
        assert_eq!(rows, vec![25, 250]);
    }

    /// Two Codex `token_usage_record` lines written in the same millisecond (rollout timestamps
    /// are ms precision) with different usage are distinct rows, each counted.
    #[rstest]
    #[tokio::test]
    async fn idless_lines_in_one_millisecond_keep_their_usage(#[future] sink: Sink) {
        let sink = sink.await;
        let usage = |response: &str, output: u64| {
            codex(serde_json::json!({
                "type": "token_usage_record", "timestamp": "2026-09-18T10:00:00.123Z",
                "payload": {"turn_id": "t1", "response_id": response,
                    "usage": {"input_tokens": 1, "output_tokens": output}},
            }))
        };
        let mut enricher = MessageEnricher::new(HarnessKind::Codex);
        let outcomes =
            capture_all(&sink, &mut enricher, &sid("s1"), &[usage("r1", 5), usage("r2", 7)]).await;
        assert_eq!(outcomes, vec![Appended::New, Appended::New]);
        assert_eq!(output_of(&sink, &enricher.handle(&sid("s1"))).await, 12);
    }

    /// Two id-less user prompts identical in every field (a Codex rollout replaying history in
    /// one burst) are two rows, and stay two rows across a re-read from the start and a
    /// restart resumed after them -- where a third identical line is a third row.
    #[rstest]
    #[tokio::test]
    async fn identical_idless_lines_stay_distinct_rows(#[future] sink: Sink) {
        let sink = sink.await;
        let session = sid("s1");
        let prompt = codex(serde_json::json!({
            "type": "response_item", "timestamp": "2026-09-18T10:00:00.123Z",
            "payload": {"type": "message", "role": "user",
                "content": [{"type": "input_text", "text": "continue"}]},
        }));
        let twice = [prompt.clone(), prompt.clone()];
        let count = async || {
            let handle = handle(HarnessKind::Codex, "s1");
            sink.records.db().get_session(&handle).await.unwrap().unwrap().message_count
        };

        let mut first = MessageEnricher::new(HarnessKind::Codex);
        let outcomes = capture_all(&sink, &mut first, &session, &twice).await;
        assert_eq!(outcomes, vec![Appended::New, Appended::New]);
        let mut reread = MessageEnricher::new(HarnessKind::Codex);
        let outcomes = capture_all(&sink, &mut reread, &session, &twice).await;
        assert_eq!(outcomes, vec![Appended::Duplicate, Appended::Duplicate]);
        assert_eq!(count().await, 2);

        let mut after = resumed(&sink, HarnessKind::Codex, &session).await;
        let third = capture_all(&sink, &mut after, &session, &[prompt]).await;
        assert_eq!(third, vec![Appended::New]);
        assert_eq!(count().await, 3);
    }

    /// An id-less Codex prompt: identical lines of it are told apart by their ordinal alone.
    fn continue_prompt() -> AnyMessage {
        codex(serde_json::json!({
            "type": "response_item", "timestamp": "2026-09-18T10:00:00.123Z",
            "payload": {"type": "message", "role": "user",
                "content": [{"type": "input_text", "text": "continue"}]},
        }))
    }

    /// Ready facade and backing record store seeded with two identical id-less Codex prompts.
    struct PromptFixture {
        capture: Arc<AiHarnessSessionCapture>,
        store: SqliteStore,
    }

    async fn two_prompts_with(hooks: Option<Arc<dyn hooks::Hooks>>) -> PromptFixture {
        let store = SqliteStore::in_memory(NOP_STORE_TIMEOUT).await.unwrap();
        let threads = AiSessionDatabase::from_store(&store).unwrap();
        let records = AiSessionStore::builder()
            .store(store.clone())
            .db(threads)
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .build();
        let capture = Arc::new(
            AiHarnessSessionCapture::open_with(
                records,
                no_migration(),
                false,
                ToolCapture::Names,
                CapturePolicy::default(),
                BlockingPool::new(NonZeroUsize::MIN),
                #[cfg(feature = "octavo")]
                Arc::new(Octavo::nop()),
                hooks,
            )
            .await,
        );
        assert!(capture.ready().await);
        let mut first = MessageEnricher::new(HarnessKind::Codex);
        let twice = [continue_prompt(), continue_prompt()];
        let outcomes = capture_all(&capture.sink, &mut first, &sid("s1"), &twice).await;
        assert_eq!(outcomes, vec![Appended::New, Appended::New]);
        PromptFixture { capture, store }
    }

    /// A third identical prompt, captured with `enricher` (warmed on resuming `s1`), is a third
    /// row: stored once, never dropped as a duplicate of the first two.
    async fn third_prompt_is_stored(
        capture: &AiHarnessSessionCapture,
        store: &SqliteStore,
        mut enricher: MessageEnricher,
    ) {
        let (session, lines) = (sid("s1"), [continue_prompt()]);
        let third = capture_all(&capture.sink, &mut enricher, &session, &lines);
        let third = tokio::time::timeout(Duration::from_secs(10), third).await;
        assert_eq!(third.expect("capture never resumed"), vec![Appended::New], "dropped");
        let handle = handle(HarnessKind::Codex, "s1");
        let row = capture.sink.records.db().get_session(&handle).await.unwrap().unwrap();
        assert_eq!(row.message_count, 3);
        let stored = store.len_tag(&atuin_domain::record::RecordTag::AiSession).await.unwrap();
        assert_eq!(stored, 3, "each line pushed once");
    }

    /// A transcript resumed during a derived-table rebuild waits for the rebuild to finish before
    /// reading warm-up state, preserving synthetic ordinal tracking.
    #[rstest]
    #[tokio::test]
    async fn a_session_resumed_during_a_rebuild_is_warmed_once_replayed() {
        let gate = Arc::new(RebuildGate::default());
        let PromptFixture { capture, store } =
            two_prompts_with(Some(gate.clone() as Arc<dyn hooks::Hooks>)).await;
        let rebuilding = tokio::spawn({
            let capture = Arc::clone(&capture);
            async move { capture.rebuild().await.unwrap() }
        });
        gate.reached().await;

        let warming = tokio::spawn({
            let sink = capture.sink.clone();
            async move {
                let mut enricher = MessageEnricher::new(HarnessKind::Codex);
                warm(&sink, &mut enricher, &sid("s1"), Start::Resumed).await;
                enricher
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let early = warming.is_finished();

        gate.release();
        rebuilding.await.unwrap();
        let warmed = tokio::time::timeout(Duration::from_secs(10), warming).await;
        let enricher = warmed.expect("the warm-up never ended").unwrap();
        assert!(capture.ready().await);
        third_prompt_is_stored(&capture, &store, enricher).await;
        assert!(!early, "the warm-up waits for the rebuild");
    }

    /// Timing of a rebuild relative to capture after warm-up.
    #[derive(Debug, Clone, Copy)]
    enum RebuildTiming {
        FinishedBeforeCapture,
        ConcurrentWithCapture,
    }

    /// A derived-table rebuild running between warm-up and capture keeps warmed synthetic ordinals
    /// intact whether the rebuild finishes before capture or runs concurrently with capture.
    #[rstest]
    #[tokio::test]
    async fn a_wipe_between_warm_up_and_capture_keeps_the_ordinals(
        #[values(RebuildTiming::FinishedBeforeCapture, RebuildTiming::ConcurrentWithCapture)]
        timing: RebuildTiming,
    ) {
        let gate = Arc::new(RebuildGate::default());
        let PromptFixture { capture, store } =
            two_prompts_with(Some(gate.clone() as Arc<dyn hooks::Hooks>)).await;
        let enricher = resumed(&capture.sink, HarnessKind::Codex, &sid("s1")).await;
        let rebuilding = tokio::spawn({
            let capture = Arc::clone(&capture);
            async move { capture.rebuild().await.unwrap() }
        });
        gate.reached().await;

        match timing {
            RebuildTiming::ConcurrentWithCapture => {
                let released = async {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    gate.release();
                };
                tokio::join!(third_prompt_is_stored(&capture, &store, enricher), released);
                rebuilding.await.unwrap();
            }
            RebuildTiming::FinishedBeforeCapture => {
                gate.release();
                rebuilding.await.unwrap();
                assert!(capture.ready().await);
                third_prompt_is_stored(&capture, &store, enricher).await;
            }
        }
    }

    /// Fails one step of a warm-up, the first time it runs.
    #[derive(Debug)]
    struct FailWarmStep {
        step: hooks::WarmStep,
        failed: std::sync::atomic::AtomicUsize,
    }

    impl hooks::Hooks for FailWarmStep {
        fn at(&self, point: hooks::Point) -> futures::future::BoxFuture<'_, hooks::Fault> {
            use std::sync::atomic::Ordering;

            let fault = if point == hooks::Point::WarmRead(self.step)
                && self.failed.fetch_add(1, Ordering::SeqCst) == 0
            {
                hooks::Fault::Fail
            } else {
                hooks::Fault::None
            };
            Box::pin(async move { fault })
        }

        fn warm_backoff(&self) -> Backoff {
            Backoff::Constant(Duration::from_millis(1))
        }
    }

    /// A warm-up whose database read fails once retries until every query succeeds rather than
    /// warming from a partial view.
    #[rstest]
    #[tokio::test]
    async fn a_warm_up_whose_read_fails_is_retried(
        #[values(
            hooks::WarmStep::Session,
            hooks::WarmStep::Last,
            hooks::WarmStep::Synthetic,
            hooks::WarmStep::Titles
        )]
        step: hooks::WarmStep,
    ) {
        use std::sync::atomic::Ordering;

        let hooks = Arc::new(FailWarmStep {
            step,
            failed: std::sync::atomic::AtomicUsize::new(0),
        });
        let PromptFixture { capture, store } = two_prompts_with(Some(hooks.clone())).await;
        let session = sid("s1");
        let warming = resumed(&capture.sink, HarnessKind::Codex, &session);
        let mut retried = tokio::time::timeout(Duration::from_secs(10), warming)
            .await
            .expect("the warm-up never ended");
        let attempts = hooks.failed.load(Ordering::SeqCst);
        let mut clean = resumed(&capture.sink, HarnessKind::Codex, &session).await;

        let rows = retried.capture(&session, &continue_prompt());
        for row in rows.clone() {
            assert_eq!(capture.sink.append(row).await.unwrap(), Appended::New, "dropped");
        }
        let stored = store.len_tag(&atuin_domain::record::RecordTag::AiSession).await.unwrap();
        assert_eq!(stored, 3, "each line pushed once");
        let without_ids = |rows: Vec<Message>| -> Vec<Message> {
            rows.into_iter()
                .map(|mut row| {
                    row.id = atuin_domain::record::RecordId(uuid::Uuid::nil());
                    row
                })
                .collect()
        };
        let expected = clean.capture(&session, &continue_prompt());
        assert_eq!(without_ids(rows), without_ids(expected), "warmed the same");
        assert_eq!(attempts, 2, "failed once, then read again");
    }

    /// Which of a parent and its fork (or subagent replay) were captured, in what order.
    #[derive(Clone, Copy, Debug)]
    enum Captured {
        ParentFirst,
        ForkFirst,
        /// The parent's transcript is gone: the fork is the only record of the copied calls.
        ForkOnly,
    }

    impl Captured {
        /// Capture the two transcripts accordingly and return what each session is charged.
        async fn charge(
            self,
            sink: &Sink,
            kind: HarnessKind,
            parent: (&str, &[AnyMessage]),
            fork: (&str, &[AnyMessage]),
        ) -> std::collections::BTreeMap<String, u64> {
            let order = match self {
                Self::ParentFirst => vec![parent, fork],
                Self::ForkFirst => vec![fork, parent],
                Self::ForkOnly => vec![fork],
            };
            capture_sessions(sink, kind, &order).await;
            outputs(sink).await
        }

        /// The parent keeps the calls copied into the fork, which is charged only for its own
        /// -- unless the parent was never captured, when the copies count once, in the fork.
        fn expected(
            self,
            parent: (&str, u64),
            fork: (&str, u64),
        ) -> std::collections::BTreeMap<String, u64> {
            match self {
                Self::ParentFirst | Self::ForkFirst => {
                    [(parent.0.to_owned(), parent.1), (fork.0.to_owned(), fork.1)].into()
                }
                Self::ForkOnly => [(fork.0.to_owned(), parent.1 + fork.1)].into(),
            }
        }
    }

    /// Pi `forkFrom` / `createBranchedSession` copy every entry verbatim (same ids, same usage,
    /// same timestamps) into a new session file whose header names `parentSession`.
    #[rstest]
    #[tokio::test]
    async fn pi_fork_counts_copied_usage_once(
        #[future] sink: Sink,
        #[values(Captured::ParentFirst, Captured::ForkFirst, Captured::ForkOnly)]
        captured: Captured,
    ) {
        let sink = sink.await;
        let entry = |id: &str, ts: &str, response: &str, output: u64| {
            pi(serde_json::json!({
                "type": "message", "id": id, "timestamp": ts,
                "message": {"role": "assistant", "responseId": response,
                    "content": [{"type": "text", "text": "hi"}],
                    "usage": {"input": 100, "output": output}},
            }))
        };
        let copied = entry("m1", "2026-09-18T10:00:00.000Z", "resp_1", 10);
        let parent: &[AnyMessage] = &[
            pi(serde_json::json!({
                "type": "session", "id": "parent", "timestamp": "2026-09-18T10:00:00.000Z",
                "cwd": "/w",
            })),
            copied.clone(),
        ];
        let fork: &[AnyMessage] = &[
            pi(serde_json::json!({
                "type": "session", "id": "fork", "timestamp": "2026-09-18T11:00:00.000Z",
                "cwd": "/w", "parentSession": "/sessions/1700000000_parent.jsonl",
            })),
            copied,
            entry("m2", "2026-09-18T11:00:01.000Z", "resp_2", 3),
        ];
        let charged =
            captured.charge(&sink, HarnessKind::Pi, ("parent", parent), ("fork", fork)).await;
        assert_eq!(charged, captured.expected(("parent", 10), ("fork", 3)));
        let fork_row =
            sink.records.db().get_session(&handle(HarnessKind::Pi, "fork")).await.unwrap();
        assert_eq!(
            fork_row.unwrap().parent.map(|p| p.session.to_string()).as_deref(),
            Some("parent"),
            "fork is linked to its parent session"
        );
    }

    /// Claude Code `/branch` / `--fork-session` copies the original session's lines (same uuid,
    /// message.id and usage, `sessionId` rewritten, origin in `forkedFrom`) into a new file;
    /// `/btw` side-question files replay parent lines the same way (ccusage #913), their lines
    /// naming the parent session.
    #[rstest]
    #[case::fork("new", serde_json::json!({"sessionId": "new",
        "forkedFrom": {"sessionId": "orig", "messageUuid": "u1"}}))]
    #[case::btw_replay("agent-aside", serde_json::json!({"sessionId": "orig", "isSidechain": true}))]
    #[tokio::test]
    async fn copied_claude_code_lines_count_usage_once(
        #[future] sink: Sink,
        #[case] copy: &str,
        #[case] extra: serde_json::Value,
        #[values(Captured::ParentFirst, Captured::ForkFirst, Captured::ForkOnly)]
        captured: Captured,
    ) {
        let sink = sink.await;
        let line = |uuid: &str, turn: &str, output: u64, extra: &serde_json::Value| {
            let mut raw = serde_json::json!({
                "type": "assistant", "uuid": uuid, "sessionId": "orig",
                "requestId": format!("req_{turn}"), "timestamp": "2026-09-23T22:41:00Z",
                "message": {"role": "assistant", "id": turn, "model": "claude-opus-5-5",
                    "content": [{"type": "text", "text": "hi"}],
                    "usage": {"input_tokens": 2, "output_tokens": output,
                        "cache_read_input_tokens": 1000, "cache_creation_input_tokens": 10}},
            });
            raw.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            ccode(raw)
        };
        let orig: &[AnyMessage] = &[line("u1", "msg_A", 100, &serde_json::json!({}))];
        let copied: &[AnyMessage] =
            &[line("u1", "msg_A", 100, &extra), line("u2", "msg_B", 5, &extra)];
        let charged =
            captured.charge(&sink, HarnessKind::ClaudeCode, ("orig", orig), (copy, copied)).await;
        assert_eq!(charged, captured.expected(("orig", 100), (copy, 5)));
    }

    /// A forked Codex rollout copies the parent's rollout items (session_meta, messages,
    /// token_usage_record, ...) ahead of the child's own, stamped when copied (codex-rs
    /// `core/src/session/mod.rs`, `InitialHistory::Forked` + `ForkPersistence::Copied`).
    #[rstest]
    #[tokio::test]
    async fn codex_fork_counts_copied_usage_once(
        #[future] sink: Sink,
        #[values(Captured::ParentFirst, Captured::ForkFirst, Captured::ForkOnly)]
        captured: Captured,
    ) {
        let sink = sink.await;
        let usage_record = |ts: &str, response: &str, output: u64| {
            codex(serde_json::json!({
                "timestamp": ts, "type": "token_usage_record",
                "payload": {"turn_id": "t1", "response_id": response,
                    "usage": {"input_tokens": 10, "cached_input_tokens": 0, "output_tokens": output}},
            }))
        };
        let parent_meta = codex(serde_json::json!({
            "timestamp": "2026-09-18T10:00:00.000Z", "type": "session_meta",
            "payload": {"id": "parent", "cwd": "/work"},
        }));
        let parent_prompt = codex(serde_json::json!({
            "timestamp": "2026-09-18T10:00:00.001Z", "type": "response_item",
            "payload": {"type": "message", "id": "msg_p", "role": "user",
                "content": [{"type": "input_text", "text": "parent prompt"}]},
        }));
        let parent: &[AnyMessage] = &[
            parent_meta.clone(),
            parent_prompt.clone(),
            usage_record("2026-09-18T10:00:00.002Z", "resp_parent", 1_000),
        ];
        let child: &[AnyMessage] = &[
            codex(serde_json::json!({
                "timestamp": "2026-09-18T11:00:00.000Z", "type": "session_meta",
                "payload": {"id": "child", "forked_from_id": "parent", "cwd": "/work"},
            })),
            parent_meta,
            parent_prompt,
            usage_record("2026-09-18T11:00:00.002Z", "resp_parent", 1_000),
            // The child's own turn.
            codex(serde_json::json!({
                "timestamp": "2026-09-18T11:00:05.000Z", "type": "response_item",
                "payload": {"type": "message", "id": "msg_c", "role": "user",
                    "content": [{"type": "input_text", "text": "child prompt"}]},
            })),
            usage_record("2026-09-18T11:00:06.000Z", "resp_child", 7),
        ];
        let charged =
            captured.charge(&sink, HarnessKind::Codex, ("parent", parent), ("child", child)).await;
        assert_eq!(charged, captured.expected(("parent", 1_000), ("child", 7)));
    }

    /// Claude Code's compaction summary (`isCompactSummary`) is model-written conversation
    /// text: the parser emits it as `Content::Summary`, which capture policy keeps whatever the
    /// row's role (see `summaries_and_errors_survive_sanitize`).
    #[rstest]
    fn compact_summary_text_survives_capture() {
        let m = ccode(serde_json::json!({
            "type": "user", "uuid": "c1", "isCompactSummary": true,
            "timestamp": "2026-09-18T10:00:00.000Z",
            "message": {"role": "user", "content": "This session is being continued... Summary: X"},
        }));
        let mut msg =
            MessageEnricher::new(HarnessKind::ClaudeCode).capture(&sid("s1"), &m).pop().unwrap();
        sanitize(&mut msg, ToolCapture::Names, &CapturePolicy::default());
        assert!(!msg.content.is_empty(), "summary text retained");
    }

    /// A continuation's marker (`atuin threads resume --in`) is harness-injected text, which is not
    /// synced; the link it makes is, as every row's parent, so it survives sync and reprojection.
    #[rstest]
    fn a_continuation_marker_is_dropped_but_its_parent_is_kept() {
        use atuin_common::harnesstools::{AnyHarness, continuation};
        let marker =
            continuation::marker_text(AnyHarness::from_name("pi").unwrap(), "0199-orig", None);
        let m = ccode(serde_json::json!({
            "type": "user", "uuid": "c1", "isMeta": true, "timestamp": "2026-09-18T10:00:00.000Z",
            "message": {"role": "user", "content": marker},
        }));
        let mut msg =
            MessageEnricher::new(HarnessKind::ClaudeCode).capture(&sid("s1"), &m).pop().unwrap();
        sanitize(&mut msg, ToolCapture::Names, &CapturePolicy::default());
        assert!(msg.content.is_empty(), "{:?}", msg.content);
        let parent = msg.parent.clone().expect("the marker names the parent");
        assert_eq!(parent.harness, HarnessKind::Pi);
        assert_eq!(parent.session.as_ref(), "0199-orig");
        let record = atuin_client::ai_session::AiSessionRecord::Message(msg).serialize();
        let version = atuin_client::ai_session::AiSessionRecord::VERSION;
        let back =
            atuin_client::ai_session::AiSessionRecord::deserialize(&record, &version).unwrap();
        assert!(format!("{back:?}").contains("0199-orig"), "the record carries the parent");
    }

    /// Execution payloads that Claude Code records as user text (`<local-command-stdout>`) must
    /// not be synced. The parser strips them; capture policy stays harness-agnostic.
    #[rstest]
    fn local_command_stdout_is_not_captured() {
        let m = ccode(serde_json::json!({
            "type": "user", "uuid": "c1", "timestamp": "2026-09-18T10:00:00.000Z",
            "message": {"role": "user", "content":
                "<local-command-stdout>PRIVATE_OUTPUT</local-command-stdout>"},
        }));
        let mut msg =
            MessageEnricher::new(HarnessKind::ClaudeCode).capture(&sid("s1"), &m).pop().unwrap();
        sanitize(&mut msg, ToolCapture::Names, &CapturePolicy::default());
        assert!(
            !format!("{:?}", msg.content).contains("PRIVATE_OUTPUT"),
            "command output is an execution payload"
        );
    }

    /// Write `session` out as Codex would find it, under a temporary `CODEX_HOME`.
    async fn rehydrate_codex(
        session: &atuin_common::harnesstools::rehydrate::RehydrateSession,
        home: &std::path::Path,
    ) -> std::path::PathBuf {
        // The mock is thread-local. `rehydrate` reads `CODEX_HOME` before it first yields.
        let env = atuin_common::env::MockEnv::install();
        env.set("CODEX_HOME", home);
        let written = atuin_common::harnesstools::codex::rehydrate::rehydrate(session).await;
        drop(env);
        let path = written.unwrap();
        // Make sure we wrote to `CODEX_HOME` and not the real `~/.codex`.
        assert!(path.starts_with(home), "{} is outside the test's CODEX_HOME", path.display());
        path
    }

    /// A Codex rollout's lines, read as capture reads them.
    async fn codex_rollout(id: &str, path: std::path::PathBuf) -> Vec<AnyMessage> {
        use atuin_common::harnesstools::codex::session::CodexSession;
        use atuin_common::harnesstools::session::Session as _;
        use futures::TryStreamExt;
        CodexSession::open(sid(id), path, BlockingPool::new(NonZeroUsize::MIN))
            .read()
            .map_ok(AnyMessage::from)
            .try_collect()
            .await
            .unwrap()
    }

    /// A Codex session written back out from its synced rows (rehydrated, to be resumed on
    /// another machine) and captured again there pushes no record: every line resolves to a row
    /// already synced.
    #[rstest]
    #[case::legacy_forked_subagent("legacy-forked-subagent.jsonl")]
    #[case::paginated_with_compaction("paginated-compacted.jsonl")]
    #[case::custom_tools_and_records("session1.jsonl")]
    #[case::legacy_without_ids_or_timestamps("legacy-bare.jsonl")]
    #[tokio::test]
    async fn a_rehydrated_codex_session_recaptures_as_nothing_new(
        #[future] sink: Sink,
        #[case] name: &str,
    ) {
        let sink = sink.await;
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../atuin-common/tests/fixtures/codex")
            .joined(name);
        let first: serde_json::Value = serde_json::from_str(
            std::fs::read_to_string(&fixture).unwrap().lines().next().unwrap(),
        )
        .unwrap();
        let id = first["payload"]["id"].as_str().or(first["id"].as_str()).unwrap().to_owned();

        let lines = codex_rollout(&id, fixture).await;
        let mut enricher = MessageEnricher::new(HarnessKind::Codex);
        let captured = capture_all(&sink, &mut enricher, &sid(&id), &lines).await;
        assert!(captured.contains(&Appended::New));

        let handle = handle(HarnessKind::Codex, &id);
        let session = sink
            .records
            .db()
            .rehydrate_session(&handle, std::path::PathBuf::from("/elsewhere"))
            .await
            .unwrap()
            .unwrap();
        let home = tempfile::tempdir().unwrap();
        let path = rehydrate_codex(&session, home.path()).await;

        // Written in Codex's paginated history mode.
        let text = std::fs::read_to_string(&path).unwrap();
        let header: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(header["payload"]["history_mode"], "paginated");
        let again = codex_rollout(&id, path).await;
        let mut enricher = MessageEnricher::new(HarnessKind::Codex);
        let outcomes = capture_all(&sink, &mut enricher, &sid(&id), &again).await;
        let new = outcomes.iter().filter(|o| **o == Appended::New).count();
        assert_eq!(new, 0, "re-capturing the rehydrated rollout pushed {new} records");
    }

    fn codex_item(id: &str, role: &str, text: &str, at: &str) -> serde_json::Value {
        let kind = if role == "user" {
            "input_text"
        } else {
            "output_text"
        };
        serde_json::json!({
            "timestamp": at, "type": "response_item",
            "payload": {"type": "message", "id": id, "role": role,
                "content": [{"type": kind, "text": text}]},
        })
    }

    /// A Codex session restored on a second host (written back out from its synced rows) and
    /// continued there links its new rows onto the restored ones, even when capture restarts
    /// in between and resumes the rollout past its checkpoint; the first host carrying on from
    /// the same row as well leaves the session diverged, a head on each host.
    #[rstest]
    #[tokio::test]
    async fn two_hosts_continuing_a_restored_codex_session_diverge() {
        use atuin_common::harnesstools::codex::session::CodexSession;
        use atuin_common::harnesstools::session::{Checkpoint, Session as _};
        use futures::TryStreamExt;

        let store = SqliteStore::in_memory(NOP_STORE_TIMEOUT).await.unwrap();
        let db = AiSessionDatabase::from_store(&store).unwrap();
        let sink_for = |host| {
            let records =
                AiSessionStore::builder().store(store.clone()).db(db.clone()).host_id(host).build();
            Sink::new(records)
        };
        let a = sink_for(HostId(atuin_common::utils::uuid_v7()));
        let id = "01a0d147-e745-7ae2-a941-ce48e7888470";
        let mut on_a = MessageEnricher::new(HarnessKind::Codex);
        let started = [
            codex(serde_json::json!({
                "timestamp": "2026-09-24T03:00:00.000Z", "type": "session_meta",
                "payload": {"id": id, "cwd": "/work"},
            })),
            codex(codex_item("msg_p1", "user", "hello", "2026-09-24T03:00:01.000Z")),
            codex(codex_item("msg_r1", "assistant", "hi", "2026-09-24T03:00:02.000Z")),
        ];
        capture_all(&a, &mut on_a, &sid(id), &started).await;

        // Host B restores the session from the synced rows.
        let b = sink_for(HostId(atuin_common::utils::uuid_v7()));
        let handle = handle(HarnessKind::Codex, id);
        let session = a.records.db().rehydrate_session(&handle, "/elsewhere".into()).await;
        let home = tempfile::tempdir().unwrap();
        let path = rehydrate_codex(&session.unwrap().unwrap(), home.path()).await;

        // B captures the restored rollout, checkpointing as the engine does: past the last line
        // that made a row.
        let pool = BlockingPool::new(NonZeroUsize::MIN);
        let lines: Vec<(Checkpoint, _)> = CodexSession::open(sid(id), path.clone(), pool.clone())
            .messages_from(None)
            .try_collect()
            .await
            .unwrap();
        let mut on_b = MessageEnricher::new(HarnessKind::Codex);
        let mut checkpoint = None;
        let mut last = None;
        for (at, line) in lines {
            for row in on_b.capture(&sid(id), &AnyMessage::from(line)) {
                last = Some(row.source_id.clone());
                checkpoint = Some(at);
                assert_eq!(b.append(row).await.unwrap(), Appended::Duplicate);
            }
        }
        assert_eq!(last.as_ref().map(AsRef::as_ref), Some("msg_r1"));

        // Codex carries on in the restored rollout while capture is down; capture resumes it.
        let more = [
            codex_item("msg_b2", "user", "on b", "2026-09-25T00:00:00.000Z"),
            codex_item("msg_b3", "assistant", "ok", "2026-09-25T00:00:01.000Z"),
        ];
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        for line in &more {
            std::io::Write::write_all(&mut file, format!("{line}\n").as_bytes()).unwrap();
        }
        let continued: Vec<_> = CodexSession::open(sid(id), path, pool)
            .messages_from(checkpoint)
            .map_ok(|(_, line)| AnyMessage::from(line))
            .try_collect()
            .await
            .unwrap();
        let mut on_b = resumed(&b, HarnessKind::Codex, &sid(id)).await;
        let rows = capture_all(&b, &mut on_b, &sid(id), &continued).await;
        assert_eq!(rows, [Appended::New, Appended::New]);

        // A carries on from the same row.
        let more_on_a = [codex(codex_item("msg_a2", "user", "on a", "2026-09-25T00:00:05.000Z"))];
        capture_all(&a, &mut on_a, &sid(id), &more_on_a).await;

        let parent = |row: &str| {
            let threads = a.records.db().clone();
            let handle = handle.clone();
            let row = row.to_owned();
            async move {
                let rows: Vec<Message> = threads.messages(&handle).try_collect().await.unwrap();
                let row = rows.into_iter().find(|m| m.source_id.as_ref() == row).unwrap();
                row.parent_source_id.map(String::from)
            }
        };
        assert_eq!(parent("msg_r1").await.as_deref(), Some("msg_p1"));
        assert_eq!(parent("msg_b2").await.as_deref(), Some("msg_r1"));
        assert_eq!(parent("msg_b3").await.as_deref(), Some("msg_b2"));
        assert_eq!(parent("msg_a2").await.as_deref(), Some("msg_r1"));

        let analysis = a.records.db().analyse(&handle).await.unwrap();
        assert!(analysis.diverged());
        let heads: Vec<&str> = analysis.heads().iter().map(|h| h.source_id.as_ref()).collect();
        assert_eq!(heads, ["msg_a2", "msg_b3"]);
        let path: Vec<String> = analysis
            .path_to(&analysis.heads()[1].source_id)
            .iter()
            .map(|m| m.source_id.to_string())
            .collect();
        assert_eq!(path[path.len() - 3..], ["msg_r1", "msg_b2", "msg_b3"]);
    }

    /// Capture restarting past a Codex line with no id of its own (a `turn_context`, keyed on its
    /// content) links the next row to that line's row, which the reader names the way capture
    /// keyed it: the newest of identical lines.
    #[rstest]
    #[tokio::test]
    async fn a_resumed_codex_read_links_past_a_content_keyed_row(#[future] sink: Sink) {
        use atuin_common::harnesstools::codex::session::CodexSession;
        use atuin_common::harnesstools::session::{Checkpoint, Session as _};
        use futures::TryStreamExt;

        let sink = sink.await;
        let id = "01a0d147-e745-7ae2-a941-ce48e7888470";
        let context = serde_json::json!({"timestamp": "2026-09-24T03:00:02.000Z",
            "type": "turn_context", "payload": {"cwd": "/work", "model": "gpt-5"}});
        let lines = [
            serde_json::json!({"timestamp": "2026-09-24T03:00:00.000Z", "type": "session_meta",
                "payload": {"id": id, "cwd": "/work"}}),
            codex_item("msg_p1", "user", "hello", "2026-09-24T03:00:01.000Z"),
            context.clone(),
            context,
        ];
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("rollout-2026-09-24T03-00-00-{id}.jsonl"));
        let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(&path, body).unwrap();

        let pool = BlockingPool::new(NonZeroUsize::MIN);
        let read: Vec<(Checkpoint, _)> = CodexSession::open(sid(id), path.clone(), pool.clone())
            .messages_from(None)
            .try_collect()
            .await
            .unwrap();
        let mut enricher = MessageEnricher::new(HarnessKind::Codex);
        let (mut checkpoint, mut last) = (None, None);
        for (at, line) in read {
            for row in enricher.capture(&sid(id), &AnyMessage::from(line)) {
                last = Some(row.source_id.clone());
                checkpoint = Some(at);
                sink.append(row).await.unwrap();
            }
        }
        let last = last.unwrap();
        assert!(last.as_ref().starts_with("syn-") && last.as_ref().ends_with("-1"), "{last}");

        let more = codex_item("msg_p2", "user", "again", "2026-09-24T03:00:03.000Z");
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut file, format!("{more}\n").as_bytes()).unwrap();
        let continued: Vec<AnyMessage> = CodexSession::open(sid(id), path, pool)
            .messages_from(checkpoint)
            .map_ok(|(_, line)| AnyMessage::from(line))
            .try_collect()
            .await
            .unwrap();
        let mut enricher = resumed(&sink, HarnessKind::Codex, &sid(id)).await;
        let rows: Vec<Message> =
            continued.iter().flat_map(|m| enricher.capture(&sid(id), m)).collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].parent_source_id, Some(last));
    }

    /// A thread pushed again stores each row once, a line without an id
    /// included, and keeps the title an earlier push gave it.
    #[rstest]
    #[tokio::test]
    async fn pushing_a_thread_again_stores_only_what_is_new() {
        let (capture, _state) = AiHarnessSessionCapture::with_state(StoreState::Ready).await;
        let line = |raw: serde_json::Value| serde_json::from_value::<PushedMessage>(raw).unwrap();
        let first = vec![
            line(serde_json::json!({
                "v": 1, "id": "m1", "role": "user", "time": "2026-10-16T10:00:00Z",
                "title": {"text": "fix the tests", "source": "named"},
                "content": [{"type": "text", "text": "fix the tests"}]
            })),
            line(serde_json::json!({
                "v": 1, "role": "system", "time": "2026-10-16T10:00:01Z",
                "content": [{"type": "text", "text": "no id"}]
            })),
        ];
        let mut second = first.clone();
        second.push(line(serde_json::json!({
            "v": 1, "id": "m2", "parent": "m1", "role": "assistant", "time": "2026-10-16T10:00:02Z",
            "content": [{"type": "text", "text": "done"}]
        })));
        let session = SessionId::from("T-1".to_owned());
        let push = |lines| async {
            let mut push = capture.push(HarnessKind::Pi, &session, Origin::Live).await?;
            let mut appended = push.lines(lines).await?;
            appended.extend(push.finish().await?);
            Ok::<_, AppendError>(appended)
        };

        assert_eq!(push(first).await.unwrap(), vec![Appended::New; 2]);
        assert_eq!(push(second).await.unwrap(), vec![
            Appended::Duplicate,
            Appended::Duplicate,
            Appended::New
        ]);
        let handle = HarnessSession {
            harness: HarnessKind::Pi,
            session: "T-1".to_owned().into(),
        };
        let messages: Vec<_> = capture.messages(&handle).map(Result::unwrap).collect().await;
        assert_eq!(messages.len(), 3);
        let row = capture.get_session(&handle).await.unwrap().unwrap();
        assert_eq!(row.title.as_deref(), Some("fix the tests"));
    }

    /// An import pushes past threads (Amp's), which config files must leave alone, while an agent
    /// pushing its thread as it happens may share it.
    #[cfg(feature = "octavo")]
    #[rstest]
    #[case::import(Origin::Import, false)]
    #[case::live(Origin::Live, true)]
    #[tokio::test]
    async fn only_a_push_as_it_happens_considers_sharing(
        #[case] origin: Origin,
        #[case] considered: bool,
    ) {
        let octavo = crate::octavo::RecordingOctavoClient::default();
        let (mut capture, _state) = AiHarnessSessionCapture::with_state(StoreState::Ready).await;
        let sink = Arc::get_mut(&mut capture.sink).expect("a sink nothing else holds yet");
        sink.octavo = Arc::new(Octavo::recording(octavo.clone()));
        // Written after capture started, as only such a row shares its thread.
        let time = (Timestamp::now() + jiff::SignedDuration::from_hours(1)).to_string();
        let line = serde_json::from_value::<PushedMessage>(serde_json::json!({
            "v": 1, "id": "m1", "role": "user", "time": time,
            "content": [{"type": "text", "text": "hi"}]
        }))
        .unwrap();

        let session = SessionId::from("T-1".to_owned());
        let mut push = capture.push(HarnessKind::Amp, &session, origin).await.unwrap();
        push.lines(vec![line]).await.unwrap();
        push.finish().await.unwrap();

        assert_eq!(!octavo.considered().is_empty(), considered);
    }

    /// A push in several batches is read as one: identical lines without an id in different
    /// batches are two rows, and a line without a time takes the next timed line's, even when
    /// that comes in a later batch.
    #[rstest]
    #[tokio::test]
    async fn a_push_split_into_batches_reads_as_one() {
        let (capture, _state) = AiHarnessSessionCapture::with_state(StoreState::Ready).await;
        let line = |raw: serde_json::Value| serde_json::from_value::<PushedMessage>(raw).unwrap();
        let ping = || {
            line(serde_json::json!({
                "v": 1, "role": "system", "time": "2026-10-16T10:00:00Z",
                "content": [{"type": "text", "text": "ping"}]
            }))
        };
        let untimed = line(serde_json::json!({
            "v": 1, "id": "m1", "role": "user", "content": [{"type": "text", "text": "hi"}]
        }));
        let timed = line(serde_json::json!({
            "v": 1, "id": "m2", "parent": "m1", "role": "assistant", "time": "2026-10-16T10:00:05Z",
            "content": [{"type": "text", "text": "hello"}]
        }));
        let session = SessionId::from("T-1".to_owned());
        let mut push = capture.push(HarnessKind::Amp, &session, Origin::Live).await.unwrap();
        push.lines(vec![untimed]).await.unwrap();
        push.lines(vec![ping(), timed]).await.unwrap();
        push.lines(vec![ping()]).await.unwrap();
        push.finish().await.unwrap();

        let handle = HarnessSession {
            harness: HarnessKind::Amp,
            session: "T-1".to_owned().into(),
        };
        let messages: Vec<_> = capture.messages(&handle).map(Result::unwrap).collect().await;
        assert_eq!(messages.len(), 4, "both pings are kept");
        let hi = messages.iter().find(|m| m.source_id.as_ref() == "m1").unwrap();
        assert_eq!(hi.timestamp.as_second(), 1_792_144_800, "the first ping's time");
    }

    #[rstest]
    #[tokio::test]
    async fn judge_threads_are_ignored_by_capture() {
        let (capture, _state) = AiHarnessSessionCapture::with_state(StoreState::Ready).await;
        let line = |raw: serde_json::Value| serde_json::from_value::<PushedMessage>(raw).unwrap();

        // Marked by `[atuin-judge-thread]` prompt prefix: both user prompt and assistant reply
        // must be dropped and never stored in the sidecar.
        let judge_session = SessionId::from("judge-marker-1".to_owned());
        let mut push =
            capture.push(HarnessKind::Antigravity, &judge_session, Origin::Live).await.unwrap();
        push.lines(vec![
            line(serde_json::json!({
                "v": 1, "id": "j1", "role": "user", "time": "2026-10-16T10:00:00Z",
                "content": [{"type": "text", "text": "[atuin-judge-thread]\nYou are a quiet judge"}]
            })),
            line(serde_json::json!({
                "v": 1, "id": "j2", "parent": "j1", "role": "assistant", "time": "2026-10-16T10:00:02Z",
                "content": [{"type": "text", "text": "{\"action\":\"silent\"}"}]
            })),
        ])
        .await
        .unwrap();
        push.finish().await.unwrap();

        let handle = HarnessSession {
            harness: HarnessKind::Antigravity,
            session: "judge-marker-1".to_owned().into(),
        };
        let messages: Vec<_> = capture.messages(&handle).map(Result::unwrap).collect().await;
        assert!(messages.is_empty(), "judge thread should never be captured: {messages:?}");
    }
}
