mod engine;
#[cfg(test)]
mod hooks;
mod import;
mod message_enricher;
mod policy;
mod recovery;
mod tools;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use atuin_client::ai_session::{
    AiSessionDatabase, AiSessionStore, Appended, AtuinSessionId, BuildError, CaptureContext,
    CaptureMark, DbError, Generation, HarnessKind, HarnessSession, Message, NewRow,
    PreparedMessage, PushError, ReprojectProgress, SearchTerms, Session, SessionFilter,
    SessionMatch, ThreadDeletion, Watermark,
};
use atuin_client::record::decode::map_parallel;
use atuin_client::record::sqlite_store::SqliteStore;
use atuin_common::encryption::paseto_v4::Key;
use atuin_common::harnesstools::session::pushed::PushedMessage;
use atuin_common::harnesstools::session::{AnyMessage, Content, Role, SessionId, ToolCallId};
use atuin_common::sync::BlockingPool;
use atuin_domain::record::{HostId, RecordId};
use engine::SessionCaptureEngine;
use futures::{FutureExt, Stream, StreamExt};
pub use import::ImportProgress;
use import::SessionImporter;
#[cfg(feature = "octavo")]
use jiff::Timestamp;
use message_enricher::MessageEnricher;
pub use policy::CapturePolicy;
use policy::Verdict;
use recovery::{Backoff, Coordinator, Msg};
use tokio::sync::{Mutex, broadcast, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::BroadcastStream;
pub use tools::ToolCapture;
use tracing::Instrument as _;

#[cfg(feature = "octavo")]
use crate::octavo::{Octavo, UserId};

const NOP_STORE_TIMEOUT: Duration = Duration::from_secs(5);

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
    Sidecar(#[from] DbError),
    #[error(transparent)]
    Push(#[from] PushError),
    #[error("deletion saved for sync, but applying it locally failed: {0}")]
    DeleteProjection(#[source] DbError),
    /// The store is unavailable (its recovery or a rebuild failed): its sidecar may be missing
    /// persisted messages, so the dedup gate cannot be trusted and nothing is written.
    #[error("the threads store is unavailable")]
    Unavailable,
    /// The append panicked, or the runtime is shutting down.
    #[error("thread capture stopped unexpectedly")]
    Aborted,
}

#[derive(Debug, thiserror::Error)]
pub enum RebuildError {
    /// Opening or recovering the store failed at startup: there is nothing to rebuild with until
    /// the daemon restarts, which rebuilds anyway. (A store that recovered but whose rebuild then
    /// failed can be rebuilt again.)
    #[error("the threads store is unavailable: it failed to open or recover at startup")]
    Unavailable,
    #[error(transparent)]
    Sidecar(#[from] DbError),
    /// The rebuild panicked, or the runtime is shutting down.
    #[error("the threads rebuild stopped unexpectedly")]
    Aborted,
}

#[derive(Default)]
enum PendingProjection {
    #[default]
    None,
    Messages(Arc<[Message]>),
    Deletion(RecordId, ThreadDeletion),
}

/// Capture's locks, as [`Sink::lock_ready`] takes them: the record being pushed or pushed but
/// not projected yet, and the sidecar's local projection lock. Owned, so a capture can hand them
/// to the task that finishes it (see [`Sink::append`]).
type CaptureLocks =
    (tokio::sync::OwnedMutexGuard<PendingProjection>, tokio::sync::OwnedMutexGuard<()>);

/// Cheap to clone: every clone shares the stores, the tail, the pending projection and the
/// state.
#[derive(Clone)]
pub(crate) struct Sink {
    records: AiSessionStore,
    sidecar: AiSessionDatabase,
    tail: broadcast::Sender<SessionTailEvent>,
    synced_tail: Arc<Mutex<SyncedTail>>,
    // Serialize the dedup gate + persistence across live capture and import. At most one batch
    // of records can be waiting for projection (or, after a push that failed or panicked, for
    // finding out whether it was stored); repair it before admitting another capture.
    pending_projection: Arc<Mutex<PendingProjection>>,
    /// The store's state: capture and import wait out a rebuild, and are refused while the store
    /// is unavailable (see `append`).
    state: watch::Receiver<StoreState>,
    /// What [`sanitize`] keeps of tool calls, live and imported alike.
    tools: ToolCapture,
    /// What capture keeps beyond that: the user's filters, credential files, redaction.
    policy: Arc<CapturePolicy>,
    /// Calls seen running a command whose output may carry a credential, and not answered yet:
    /// their results' output is never kept (see [`Self::withhold_unsafe_output`]).
    unsafe_calls: Arc<parking_lot::Mutex<HashMap<HarnessSession, UnsafeCalls>>>,
    /// Sessions identified as internal Atuin Interrupt judge runs (by prompt marker
    /// `[atuin-judge-thread]` or isolated `atuin-judge-thread` working directory): ignored so
    /// judge transcripts are never stored, projected, or uploaded to Atuin Hub.
    ignored_sessions: Arc<parking_lot::Mutex<HashSet<HarnessSession>>>,
    /// Where capture last moved this host's watermark (see [`AiSessionStore::advance_past_capture`]).
    capture_mark: Arc<parking_lot::Mutex<Option<CaptureMark>>>,
    /// Hears of every row this host captures, live or imported.
    #[cfg(feature = "octavo")]
    octavo: Arc<Octavo>,
    /// When capture last started. A row from before was written while nothing captured (the
    /// daemon stopped, or capture off), and is read as capture catches up, so it shares no
    /// thread: as with an import, the agent carrying on with the thread does.
    #[cfg(feature = "octavo")]
    captured_since: Arc<parking_lot::Mutex<Timestamp>>,
    #[cfg(test)]
    hooks: Option<Arc<dyn hooks::Hooks>>,
}

impl Sink {
    #[cfg(test)]
    pub(crate) fn new(records: AiSessionStore, sidecar: AiSessionDatabase) -> Self {
        Self::with_state(records, sidecar, ToolCapture::Names, watch::channel(StoreState::Ready).1)
    }

    fn with_state(
        records: AiSessionStore,
        sidecar: AiSessionDatabase,
        tools: ToolCapture,
        state: watch::Receiver<StoreState>,
    ) -> Self {
        let (tail, _) = broadcast::channel(128);
        Self {
            records,
            sidecar,
            tail,
            synced_tail: Arc::default(),
            pending_projection: Arc::default(),
            state,
            tools,
            policy: Arc::default(),
            unsafe_calls: Arc::default(),
            ignored_sessions: Arc::default(),
            capture_mark: Arc::default(),
            #[cfg(feature = "octavo")]
            octavo: Arc::new(Octavo::nop()),
            #[cfg(feature = "octavo")]
            captured_since: Arc::new(parking_lot::Mutex::new(Timestamp::now())),
            #[cfg(test)]
            hooks: None,
        }
    }

    /// Capture starts from `since`: a row written before it shares no thread (see
    /// `captured_since`).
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

    /// The backoff a warm-up of a resumed session waits out between failed attempts (see
    /// [`engine::warm`]).
    #[cfg_attr(not(test), expect(clippy::unused_self))]
    fn warm_backoff(&self) -> Backoff {
        #[cfg(test)]
        if let Some(hooks) = &self.hooks {
            return hooks.warm_backoff();
        }
        Backoff::DEFAULT
    }

    pub(crate) fn subscribe(&self) -> BroadcastStream<SessionTailEvent> {
        BroadcastStream::new(self.tail.subscribe())
    }

    /// Whether capture keeps the patches of calls (see
    /// [`MessageEnricher::keeping_patches`](message_enricher::MessageEnricher::keeping_patches)).
    pub(crate) fn keeps_patches(&self) -> bool {
        self.tools != ToolCapture::Names
    }

    /// Persist and project `msg`, unless its logical message is already projected.
    ///
    /// Only while the store is [`StoreState::Ready`]: this waits out a rebuild, and refuses with
    /// [`AppendError::Unavailable`] (writing nothing) while the store is unavailable, as the
    /// sidecar the dedup gate trusts may then be missing persisted messages.
    ///
    /// Cancel-safe: dropped while it waits for the store or its locks, it has written nothing;
    /// once it has them, the rest (capture policy, dedup check, push and projection) runs to the
    /// end in a task of its own, which dropping this does not stop. (Stopped between its push and
    /// its projection, the record would be in the record store but neither projected nor
    /// pending, so the next capture of the line would find it missing from the sidecar and push
    /// it again; stopped once policy forgot a credential command waiting for its output, the
    /// output appended again would be kept.)
    pub(crate) async fn append(&self, msg: Message) -> Result<Appended, AppendError> {
        let appended = self.append_live(vec![msg]).await?;
        Ok(appended[0])
    }

    /// [`Self::append_all`] for rows captured as they happen, which an import's aren't: each thread
    /// one written since capture started is stored new in may be shared.
    pub(crate) async fn append_live(
        &self,
        msgs: Vec<Message>,
    ) -> Result<Vec<Appended>, AppendError> {
        self.append_from(Origin::Live, msgs).await
    }

    /// [`Self::append`] each of `msgs`, in order (each session's lines as they come): their
    /// records pushed in one transaction and projected in another, as an import needs to be
    /// quick. Returns what became of each.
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
        let locks = self.lock_ready().await?;
        let sink = self.clone();
        // The locks go with the task: released when it ends, however it ends (a panic unwinding
        // included, which leaves a tokio mutex usable).
        let section = tokio::spawn(async move { sink.append_locked(locks, origin, msgs).await });
        match section.await {
            Ok(appended) => appended,
            // A panic: what it may have pushed is pending (see `append_locked`). Cancelled: the
            // runtime is shutting down, and startup recovery projects whatever it pushed.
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
        contexts: &HashMap<HarnessSession, CaptureContext>,
    ) -> Result<Vec<Message>, AppendError> {
        if self.tools == ToolCapture::Names {
            return Ok(msgs);
        }
        for (session, context) in contexts {
            // A local or synced deletion can invalidate the policy state of a live session.
            let warm = self.unsafe_calls.lock().get(session).is_some_and(|calls| {
                calls.last_removal == context.last_removal
                    && calls.deleted_cwd_at == context.deleted_cwd_at
            });
            if !warm {
                self.warm_unsafe_calls(session, context).await?;
            }
        }
        let heavy = msgs.len() > 1 || msgs.iter().any(bulky);
        let mut rows = Vec::with_capacity(msgs.len());
        {
            let mut sessions = self.unsafe_calls.lock();
            for msg in msgs {
                let calls = sessions.get_mut(&msg.session).expect("session warmed above");
                let cwd = calls.directory(&msg);
                let missing = cwd.is_none() && calls.deleted_cwd_at.is_some();
                rows.push((msg, cwd, missing));
            }
            drop(sessions);
        }

        let policy = self.policy.clone();
        let judged = off_runtime(rows, heavy, move |(msg, cwd, missing)| {
            let ignored_dir = missing || cwd.as_deref().is_some_and(|cwd| policy.ignores_dir(cwd));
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

        let mut sessions = self.unsafe_calls.lock();
        let mut msgs = Vec::with_capacity(judged.len());
        for (mut msg, cwd, ignored_dir, verdicts) in judged {
            let mut verdicts = verdicts.into_iter();
            let calls = sessions.get_mut(&msg.session).expect("session warmed above");
            // A patch can precede or follow the result in this row. Keep its verdict for both.
            let mut answered = HashMap::new();
            for block in &mut msg.content {
                match block {
                    Content::ToolUse(call) => {
                        let verdict = verdicts.next().unwrap_or(Verdict::Drop);
                        calls.remember(call.id.clone(), verdict != Verdict::Keep);
                        match verdict {
                            Verdict::Keep | Verdict::WithholdOutput => {}
                            Verdict::WithholdWritten => tools::withhold_written(&mut call.input),
                            Verdict::Drop => call.input = serde_json::Value::Null,
                        }
                    }
                    Content::ToolResult(result) => {
                        let withhold = calls
                            .pending
                            .remove(&result.call)
                            .unwrap_or(calls.last_removal.is_some());
                        if withhold || ignored_dir {
                            result.output = serde_json::Value::Null;
                        }
                        answered.insert(result.call.clone(), withhold);
                    }
                    _ => {}
                }
            }
            // A patch shows what was written: none of a call whose output is withheld, and none
            // touching a credential file, whatever the call said it did.
            msg.content.retain(|block| match block {
                Content::Patch(patch) => {
                    let withhold = answered
                        .get(&patch.call)
                        .or_else(|| calls.pending.get(&patch.call))
                        .copied()
                        .unwrap_or(calls.last_removal.is_some());
                    let unsafe_file = patch.files.iter().any(|file| {
                        std::iter::once(&file.path)
                            .chain(&file.moved_to)
                            .any(|path| self.policy.protects(path, cwd.as_deref()))
                    });
                    !(ignored_dir || withhold || unsafe_file)
                }
                _ => true,
            });
            msgs.push(msg);
        }
        drop(sessions);
        Ok(msgs)
    }

    /// Find the calls `session`'s stored rows made that a result must not be kept for, and are
    /// not answered yet, and where it runs: for a session [`Self::withhold_unsafe_output`] sees
    /// for the first time since the daemon started. A stored call whose input wasn't captured,
    /// or whose written content was withheld, can't be checked, so it counts.
    async fn warm_unsafe_calls(
        &self,
        session: &HarnessSession,
        context: &CaptureContext,
    ) -> Result<(), AppendError> {
        // Each call made since its last result, with where the session ran then: only these can
        // withhold a result still to come, so only they are judged, a few among a long session's
        // thousands. Few, and held to the payload limit when stored, they are judged here, with
        // the regex caches capture already keeps on the runtime's thread, rather than across
        // blocking threads that would each build and keep their own.
        let mut asked = HashMap::<_, Vec<_>>::new();
        let mut calls = UnsafeCalls {
            last_removal: context.last_removal,
            deleted_calls: if context.last_removal.is_some() {
                self.sidecar.deleted_tool_calls(session).await?
            } else {
                HashSet::new()
            },
            deleted_cwd_at: context.deleted_cwd_at,
            ..UnsafeCalls::default()
        };
        // The removal counter is shared. A deletion in another thread needn't make us
        // read this transcript again when the deleted calls and directory haven't changed.
        {
            let mut sessions = self.unsafe_calls.lock();
            if let Some(old) = sessions.get_mut(session)
                && old.last_removal.is_some()
                && old.last_removal <= calls.last_removal
                && old.deleted_cwd_at == calls.deleted_cwd_at
                && old.deleted_calls == calls.deleted_calls
            {
                old.last_removal = calls.last_removal;
                return Ok(());
            }
            drop(sessions);
        }
        let mut stored = std::pin::pin!(self.sidecar.messages(session));
        while let Some(stored) = stored.next().await {
            let stored = stored?;
            let cwd = calls.directory(&stored);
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

        for (id, requests) in asked {
            let withhold = requests.iter().any(|(call, cwd)| {
                call.input.is_null()
                    || tools::is_withheld(&call.input)
                    || (cwd.is_none() && calls.deleted_cwd_at.is_some())
                    || cwd.as_deref().is_some_and(|cwd| self.policy.ignores_dir(cwd))
                    || self.policy.judge(call, cwd.as_deref()) != Verdict::Keep
            });
            calls.remember(id, withhold);
        }
        self.unsafe_calls.lock().insert(session.clone(), calls);
        Ok(())
    }

    /// [`Self::append_all`] holding capture's locks, with the store found ready under them.
    async fn append_locked(
        self,
        (mut pending, local): CaptureLocks,
        #[cfg_attr(not(feature = "octavo"), expect(unused_variables))] origin: Origin,
        msgs: Vec<Message>,
    ) -> Result<Vec<Appended>, AppendError> {
        self.repair(&mut pending).await?;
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

        // Dedup gate: if this logical message is already projected it is already in the record
        // store too, so there is nothing to do. Stable source ids (see MessageEnricher::source_id)
        // make this reliable across re-captures and keep the record store free of duplicates.
        let mut stored = HashMap::<_, Vec<_>>::new();
        for (_, msg) in &kept {
            stored.entry(&msg.session).or_default().push(msg);
        }
        let mut seen = HashSet::new();
        for (session, incoming) in stored {
            let (ids, extra) = self.sidecar.capture_duplicates(session, &incoming).await?;
            for deletion in extra {
                self.delete_locked(&mut pending, deletion).await?;
            }
            seen.extend(ids.into_iter().map(|id| (session.clone(), id)));
        }
        let (positions, new): (Vec<_>, Vec<_>) = kept
            .into_iter()
            .filter(|(_, msg)| seen.insert((msg.session.clone(), msg.source_id.clone())))
            .unzip();
        if new.is_empty() {
            return Ok(appended);
        }

        // Apply capture policy before either persistence path or the live tail. Keep structural
        // rows (even with no content) so parent links and usage accounting remain intact.
        // Under the locks, the sidecar holds every local row (see `withhold_unsafe_output`).
        let mut contexts = HashMap::new();
        for msg in &new {
            if !contexts.contains_key(&msg.session) {
                let context = self.sidecar.capture_context(&msg.session).await?;
                contexts.insert(msg.session.clone(), context);
            }
        }
        let new = self.withhold_unsafe_output(new, &contexts).await?;
        let (tools, policy) = (self.tools, self.policy.clone());
        let heavy = new.len() > 1 || new.iter().any(bulky);
        let mut new = off_runtime(new, heavy, move |mut msg| {
            sanitize(&mut msg, tools, &policy);
            msg
        })
        .await;
        for msg in &mut new {
            // Captured here, so on this host; a reproject reads the same from the record envelope.
            msg.host = Some(self.records.host_id());
            // As the sidecar would store it, so the record synced never names an instant past it.
            msg.timestamp = msg.timestamp.clamp(Message::EARLIEST, Message::LATEST);
            // Under the locks the sidecar holds every local row, so this sees the session's id.
            let context = contexts.get_mut(&msg.session).expect("one context per session");
            msg.atuin_id =
                Some(*context.atuin_id.get_or_insert_with(|| AtuinSessionId::mint(msg.timestamp)));
        }
        let new: Arc<[Message]> = new.into();

        // Pending from before the push: should the push fail, or this task panic, once the
        // records may be stored, the next capture's repair finds out which were, and projects
        // them (see `repair`). Nothing else stops this task between its push and its projection.
        *pending = PendingProjection::Messages(Arc::clone(&new));
        // Where the last capture moved the watermark, or else the generation, read before the
        // push: an invalidation after it keeps the watermark from moving past it.
        let known = self.capture_mark().await?;
        // Queued before the push: a daemon that dies between the two leaves an id that the engine
        // expires, never a stored record that Octavo doesn't hear of. Rows a failed push left for
        // `repair` are queued already too. While the account is marked off, none are queued:
        // `start` uploads them once, and what a dead daemon or a failed push skips goes nowhere.
        #[cfg(feature = "octavo")]
        let upload = self.octavo.queue_thread_messages(&new).await;
        // Shared as the user the messages go up as, read once for both, so a login in between
        // can't queue the share under an account its thread never reaches.
        #[cfg(feature = "octavo")]
        let sharer = upload.user().filter(|_| origin == Origin::Live).cloned();
        // Write the record store first: it is the synced source of truth and the sidecar is a
        // pure projection of it. If the sidecar write fails afterwards a later rebuild repairs it;
        // the reverse ordering could strand a message in the sidecar only -- lost on rebuild and
        // never synced.
        #[cfg(test)]
        if self.hook(hooks::Point::CapturePushing).await == hooks::Fault::Panic {
            std::panic::panic_any(hooks::INJECTED_PANIC);
        }
        let pushed = self.records.push_all(&new).await?;
        #[cfg(feature = "octavo")]
        upload.start();
        #[cfg(test)]
        if self.hook(hooks::Point::CapturePushed).await == hooks::Fault::Panic {
            std::panic::panic_any(hooks::INJECTED_PANIC);
        }
        let count = new.len() as u64;
        let projected = self.project_and_broadcast(&new).await?;
        *pending = PendingProjection::None;
        // Once projected, as the sharer reads the thread's rows from the sidecar.
        #[cfg(feature = "octavo")]
        if let Some(user) = sharer {
            self.consider_sharing(&user, &new, &projected);
        }
        for (i, msg) in positions.into_iter().zip(projected) {
            appended[i] = msg;
        }
        // So a restart doesn't replay what capture projected since the last; one that doesn't
        // move (a reprojection running, say) leaves it to the next.
        if let Some(pushed) = pushed {
            self.advance_mark(known, pushed, count).await;
        }
        drop(local);
        drop(pending);
        Ok(appended)
    }

    /// Hands Octavo each thread `projected` stored a new row of, written since capture started,
    /// for `user` to share as its config files say.
    #[cfg(feature = "octavo")]
    fn consider_sharing(&self, user: &UserId, new: &[Message], projected: &[Appended]) {
        let since = *self.captured_since.lock();
        let sessions: HashSet<_> = new
            .iter()
            .zip(projected)
            .filter(|(msg, row)| **row == Appended::New && msg.timestamp >= since)
            .map(|(msg, _)| &msg.session)
            .collect();
        for session in sessions {
            self.octavo.consider_sharing(user.clone(), session.clone(), &self.sidecar);
        }
    }

    /// Take capture's locks with the store ready, so the sidecar holds every record and nothing
    /// empties it until they are released: what capture needs to trust the sidecar, for its
    /// dedup gate and for warming a resumed session's bookkeeping (see [`engine::warm`]).
    ///
    /// Waits out a rebuild (capture and import only start once startup recovery is over), and
    /// refuses with [`AppendError::Unavailable`] while the store is unavailable: a failed replay
    /// leaves a sidecar that may be missing persisted messages.
    async fn lock_ready(&self) -> Result<CaptureLocks, AppendError> {
        let mut state = self.state.clone();
        loop {
            if Self::settled(&mut state).await != StoreState::Ready {
                return Err(AppendError::Unavailable);
            }
            let pending = self.pending_projection.clone().lock_owned().await;
            // Keeps a reprojection of this host's records (after a sync) from projecting a
            // record capture pushes before capture does, and a rebuild from emptying the sidecar
            // between capture's check and its push. Taken after `pending`, never the other way
            // round.
            let local = self.sidecar.lock_local_projection().await;
            // Checked again under the lock: a rebuild says it is recovering before it takes the
            // lock to empty the sidecar, so one that began while this waited for the locks may
            // have emptied it already. Ready here, no rebuild can empty it until they are
            // released.
            let now = *state.borrow();
            match now {
                StoreState::Ready => return Ok((pending, local)),
                StoreState::Recovering => {}
                StoreState::Unavailable => return Err(AppendError::Unavailable),
            }
        }
    }

    async fn capture_mark(&self) -> Result<CaptureMark, DbError> {
        let last = *self.capture_mark.lock();
        Ok(match last {
            Some(known) => known,
            None => CaptureMark::Unknown(self.sidecar.projection_generation().await?),
        })
    }

    async fn advance_mark(&self, known: CaptureMark, pushed: Watermark, count: u64) {
        let moved = self.records.advance_past_capture(&self.sidecar, known, pushed, count);
        *self.capture_mark.lock() = moved.await.unwrap_or_else(|err| {
            tracing::warn!(?err, "failed to move the ai-session watermark past a capture");
            None
        });
    }

    async fn delete_locked(
        &self,
        pending: &mut PendingProjection,
        deletion: ThreadDeletion,
    ) -> Result<(), AppendError> {
        self.repair(pending).await?;
        let known = self.capture_mark().await?;
        let id = RecordId(atuin_common::utils::uuid_v7());
        *pending = PendingProjection::Deletion(id, deletion.clone());
        let (pushed, count) = self.records.push_deletion(id, &deletion).await?;
        self.sidecar.apply_deletion(deletion).await.map_err(AppendError::DeleteProjection)?;
        *pending = PendingProjection::None;
        self.advance_mark(known, pushed, count).await;
        Ok(())
    }

    /// Settle the records a capture was pushing when it failed or panicked, if any: projected
    /// if the record store holds them, dropped if not. The sidecar then holds every record again.
    async fn repair(&self, pending: &mut PendingProjection) -> Result<(), AppendError> {
        match pending {
            PendingProjection::None => return Ok(()),
            PendingProjection::Messages(messages) => {
                let mut held = Vec::new();
                for previous in messages.iter() {
                    if self.records.holds(previous.id).await? {
                        held.push(previous.clone());
                    }
                }
                self.project_and_broadcast(&held.into()).await?;
            }
            PendingProjection::Deletion(id, deletion) => {
                if self.records.holds(*id).await? {
                    self.sidecar.apply_deletion(deletion.clone()).await?;
                }
            }
        }
        *pending = PendingProjection::None;
        Ok(())
    }

    /// Wait out a rebuild or recovery, and say how it ended. A closed channel (the coordinator
    /// is gone, so the state can no longer change) reads as the state it was left in, with a
    /// recovery that never ended as unavailable.
    async fn settled(state: &mut watch::Receiver<StoreState>) -> StoreState {
        let waited = state.wait_for(|state| *state != StoreState::Recovering).await.map(|s| *s);
        let settled = waited.unwrap_or_else(|_| *state.borrow());
        if settled == StoreState::Recovering {
            StoreState::Unavailable
        } else {
            settled
        }
    }

    /// Project `msgs` in one transaction, and send the new ones to the tail. Returns what became
    /// of each.
    async fn project_and_broadcast(
        &self,
        msgs: &Arc<[Message]>,
    ) -> Result<Vec<Appended>, AppendError> {
        if msgs.is_empty() {
            return Ok(Vec::new());
        }
        let all = Arc::clone(msgs);
        let format = self.sidecar.format();
        let prepared = map_parallel((0..msgs.len()).collect(), move |i| {
            PreparedMessage::new(all[i].clone(), format)
        });
        let prepared: Vec<_> = prepared.await.into_iter().collect::<Result<_, _>>()?;
        // An invalidation (`atuin store` rewriting the record store) only asks for a replay, which
        // these rows survive: project them all the same.
        let new = loop {
            let generation = self.sidecar.projection_generation().await?;
            if let Some(new) = self.sidecar.append_all(prepared.clone(), generation).await? {
                break new;
            }
        };
        let projected: HashSet<_> = new.iter().map(|row| row.message.id).collect();
        if self.tail.receiver_count() > 0 {
            for row in new {
                let session = self.sidecar.get_session(&row.message.session).await?;
                send(&self.tail, session, row.started, row.message);
            }
        }
        Ok(msgs
            .iter()
            .map(|msg| {
                if projected.contains(&msg.id) {
                    Appended::New
                } else {
                    Appended::Duplicate
                }
            })
            .collect())
    }
}

/// Send `msg` to the tail, after its session as projected (started, if `msg` began it).
fn send(
    tail: &broadcast::Sender<SessionTailEvent>,
    session: Option<Session>,
    started: bool,
    msg: Message,
) {
    if let Some(session) = session {
        let event = if started {
            SessionTailEvent::SessionStarted(session)
        } else {
            SessionTailEvent::SessionUpdated(session)
        };
        let _ = tail.send(event);
    }
    let _ = tail.send(SessionTailEvent::Message(msg));
}

/// The unanswered calls and working directory of one session.
#[derive(Default)]
struct UnsafeCalls {
    /// Whether to withhold each outstanding result. In an edited thread the call itself
    /// can be missing, so we only keep output for a call we could positively judge.
    pending: HashMap<ToolCallId, bool>,
    last_removal: Option<i64>,
    deleted_calls: HashSet<ToolCallId>,
    deleted_cwd_at: Option<i64>,
    cwd: Option<PathBuf>,
}

impl UnsafeCalls {
    fn remember(&mut self, id: ToolCallId, withhold: bool) {
        if withhold || self.last_removal.is_some() {
            let withhold = withhold || self.deleted_calls.contains(&id);
            *self.pending.entry(id).or_default() |= withhold;
        }
    }

    /// An earlier directory cannot stand in for a later one that the user deleted.
    fn directory(&mut self, msg: &Message) -> Option<PathBuf> {
        if let Some(cwd) = &msg.cwd {
            if self.deleted_cwd_at.is_none_or(|t| msg.timestamp.as_millisecond() > t) {
                self.cwd = Some(cwd.clone());
            }
            return Some(cwd.clone());
        }
        self.cwd.clone()
    }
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
/// redacted as `policy` does, and text too long to redact is not kept.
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
    /// Startup recovery or a rebuild is reprojecting the sidecar; reads see what is projected so
    /// far.
    Recovering,
    /// The sidecar holds every record: capture (when enabled) and import are running.
    Ready,
    /// Opening or reprojecting the store failed; capture and import are refused (see
    /// [`Sink::append`]) until restart, or, once startup recovery had succeeded, until a rebuild
    /// succeeds.
    Unavailable,
}

/// A later page or host can delete an earlier row. Hold only ranges until every series
/// succeeds. Committed pages have advanced their watermarks, so a retry won't see them again.
#[derive(Debug, Default)]
struct SyncedTail {
    pages: VecDeque<(Generation, i64, i64)>,
    started: HashSet<HarnessSession>,
}

impl SyncedTail {
    fn remember(&mut self, rows: Vec<NewRow>) {
        if let (Some(first), Some(last)) = (rows.first(), rows.last()) {
            if self.pages.front().is_some_and(|&(generation, ..)| generation != first.generation) {
                *self = Self::default();
            }
            self.pages.push_back((first.generation, first.seq, last.seq));
            self.started.extend(rows.into_iter().filter(|r| r.started).map(|r| r.message.session));
        }
    }

    async fn publish(
        &mut self,
        sidecar: &AiSessionDatabase,
        tail: &broadcast::Sender<SessionTailEvent>,
    ) -> Result<(), DbError> {
        while let Some(&(generation, first, last)) = self.pages.front() {
            if tail.receiver_count() == 0 {
                break;
            }
            let rows = sidecar.projected_messages(generation, first, last).await?;
            // Finish every fallible read before sending any of the page, so it can be retried.
            let mut sessions = HashMap::new();
            for msg in &rows {
                let handle = &msg.session;
                if !sessions.contains_key(handle) {
                    sessions.insert(handle.clone(), sidecar.get_session(handle).await?);
                }
            }
            for msg in rows {
                let handle = &msg.session;
                if let Some(session) = &sessions[handle] {
                    send(tail, Some(session.clone()), self.started.remove(handle), msg);
                    // A page can outgrow the tail's buffer. Give subscribers a turn.
                    tokio::task::yield_now().await;
                }
            }
            self.pages.pop_front();
        }
        *self = Self::default();
        Ok(())
    }
}

/// The handle on recovery for projecting synced records: resolves once startup recovery is over,
/// whether it succeeded or not, and projects downloaded records beside capture.
#[derive(Debug, Clone)]
pub struct Recovery {
    state: watch::Receiver<StoreState>,
    /// The coordinator's mailbox, for a series only it may forget. Weak: the sync worker does
    /// not keep the coordinator alive. None without a persistent store.
    coordinator: Option<mpsc::WeakUnboundedSender<Msg>>,
    /// Capture's tail, which synced rows not projected before are sent to as well.
    tail: broadcast::Sender<SessionTailEvent>,
    synced_tail: Arc<Mutex<SyncedTail>>,
}

impl Recovery {
    pub async fn finished(&self) {
        // A closed channel means the coordinator is gone: recovery is over either way.
        let _ = self.state.clone().wait_for(|state| *state != StoreState::Recovering).await;
    }

    /// Project downloaded AI-session records into the sidecar: each signal (a sync downloaded
    /// some) reprojects everything past the watermarks, so records a failed or interrupted
    /// earlier one left out are retried too. Signals that queued up meanwhile are taken together.
    ///
    /// Nothing is projected until startup recovery is over, and each reprojection takes
    /// [`AiSessionDatabase::lock_reprojection`], so one runs at a time beside recovery's and
    /// rebuilds' replays: two at once would race each other's watermarks. A rebuild's wipe landing
    /// meanwhile fails its watermark moves (compare-and-set on the sidecar's generation), and it
    /// starts over. This host's own series is included, under capture's lock
    /// ([`AiSessionDatabase::lock_local_projection`]): its own records can arrive from the server
    /// (a reinstall that kept the host id), and capture dedups against the sidecar.
    ///
    /// This never sets the store's state, and never deletes a row of this host (see
    /// [`Self::project_synced`]): a series rewritten under its watermark whose forgetting would
    /// is handed to the recovery coordinator, which holds capture off while it forgets and replays
    /// it. The task ends once the sender is dropped.
    #[must_use]
    pub fn spawn_projector(
        self,
        store: AiSessionStore,
        db: AiSessionDatabase,
    ) -> mpsc::UnboundedSender<()> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.spawn_projector_for(store, db, rx);
        tx
    }

    /// Accept notifications queued by sync before the database opened.
    pub(crate) fn spawn_projector_for(
        self,
        store: AiSessionStore,
        db: AiSessionDatabase,
        mut rx: mpsc::UnboundedReceiver<()>,
    ) {
        tokio::spawn(async move {
            self.finished().await;
            while rx.recv().await.is_some() {
                while rx.try_recv().is_ok() {}
                self.project_synced(&store, &db).await;
            }
        });
    }

    /// Project what a sync downloaded into `sidecar`, beside capture
    /// ([`AiSessionStore::reproject_beside_capture`]). This never deletes a row of this host,
    /// which capture dedups against, and never sets the store's state: a series whose forgetting
    /// would is handed to the coordinator, which holds capture off first, as for a rebuild. A
    /// reprojection that kept being invalidated is left to the next sync.
    ///
    /// Rows not projected before reach the tail, as captured ones do; rows already projected
    /// (this host's own, coming back from the server) do not. Startup recovery and rebuilds
    /// replay without sending anything, and so does this once a rebuild or a series forgotten
    /// invalidates it.
    pub async fn project_synced(&self, records: &AiSessionStore, sidecar: &AiSessionDatabase) {
        let tail = &self.tail;
        // Both the sync worker and an explicit sync can be the one that retries.
        let mut pending = self.synced_tail.lock().await;
        if tail.receiver_count() == 0 {
            *pending = SyncedTail::default();
        }
        let remember = |rows: Vec<NewRow>| {
            if tail.receiver_count() > 0 {
                pending.remember(rows);
            }
            async {}
        };
        let host = match records.reproject_beside_capture(sidecar, remember).await {
            Ok(_) => {
                if let Err(err) = pending.publish(sidecar, tail).await {
                    tracing::warn!(?err, "failed to read synced messages for the tail");
                }
                return;
            }
            Err(BuildError::ForgetHeldOff(host)) => host,
            Err(BuildError::Incomplete) => {
                tracing::warn!(
                    "synced ai-session records kept being invalidated while projected; the next \
                     sync projects the rest"
                );
                return;
            }
            Err(err) => {
                tracing::error!(?err, "failed to project synced ai-session records");
                return;
            }
        };
        drop(pending);
        let Some(coordinator) =
            self.coordinator.as_ref().and_then(mpsc::WeakUnboundedSender::upgrade)
        else {
            tracing::warn!(%host, "ai-session records rewritten, with nothing to replay them");
            return;
        };
        let (reply, answer) = oneshot::channel();
        if coordinator.send(Msg::SeriesRewritten { host, reply }).is_err() {
            return;
        }
        drop(coordinator);
        match answer.await {
            // Replaying, or (startup recovery failed) capture never started and nothing replays
            // until restart; or the coordinator is gone.
            Ok(Ok(()) | Err(RebuildError::Unavailable)) | Err(_) => {}
            // The series is found again by the next sync.
            Ok(Err(err)) => {
                tracing::error!(?err, %host, "failed to forget rewritten ai-session records");
            }
        }
    }
}

/// Remember when the user enabled capture, even if the database is still migrating.
#[derive(Clone)]
pub(crate) struct CaptureSetting(watch::Sender<Option<SystemTime>>);

impl From<bool> for CaptureSetting {
    fn from(enabled: bool) -> Self {
        Self(watch::channel(enabled.then(SystemTime::now)).0)
    }
}

impl CaptureSetting {
    pub(crate) fn set(&self, enabled: bool) {
        self.0.send_if_modified(|since| {
            if since.is_some() == enabled {
                return false;
            }
            *since = enabled.then(SystemTime::now);
            tracing::info!(enabled, "thread capture switched");
            true
        });
    }
}

/// Keep the listener running while capture is enabled. A change to the start time
/// means capture was switched off and on again between polls.
async fn follow<T>(
    mut enabled: watch::Receiver<Option<SystemTime>>,
    mut start: impl FnMut(SystemTime) -> T,
) {
    loop {
        let _running = enabled.borrow_and_update().map(&mut start);
        if enabled.changed().await.is_err() {
            return;
        }
    }
}

pub struct AiHarnessSessionCapture {
    sink: Arc<Sink>,
    /// Runs the harness session file reads of capture and import.
    pool: BlockingPool,
    /// Written by the coordinator only (see [`recovery`]).
    state: watch::Receiver<StoreState>,
    /// The coordinator's mailbox, for rebuilds. None without a persistent store.
    coordinator: Option<mpsc::UnboundedSender<Msg>>,
    /// How far the replay running has got.
    progress: ReprojectProgress,
    /// Whether capture is enabled (`threads.enabled`), followed once the store is ready.
    capture: CaptureSetting,
    /// The coordinator, and the capture engine once startup recovery succeeds; aborted on drop.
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
    /// Serve the sidecar immediately and recover it from the record store in the background.
    ///
    /// Recovery is [`AiSessionStore::reproject`]: only the records past each series' watermark
    /// are replayed, and everything when the sidecar is fresh (a new install, or one deleted)
    /// or its watermarks were cleared (a migration that needs a backfill, a key change).
    ///
    /// Capture and import wait for recovery: the dedup gate trusts the sidecar, so writing before
    /// it holds every persisted message would push duplicate records. So does the sync worker's
    /// projection of downloaded records (see [`Recovery`]), so one reprojection runs at a time.
    /// Failed recovery leaves existing sessions readable but keeps both off until restart.
    #[must_use]
    pub fn open(
        records: AiSessionStore,
        sidecar: AiSessionDatabase,
        capture: bool,
        tools: ToolCapture,
        policy: CapturePolicy,
        pool: BlockingPool,
        #[cfg(feature = "octavo")] octavo: Arc<Octavo>,
    ) -> Self {
        Self::open_with(
            records,
            sidecar,
            capture,
            tools,
            policy,
            pool,
            #[cfg(feature = "octavo")]
            octavo,
            #[cfg(test)]
            None,
        )
    }

    #[cfg_attr(
        all(test, feature = "octavo"),
        expect(clippy::too_many_arguments, reason = "`open`'s arguments, and the test hooks")
    )]
    pub(crate) fn open_with(
        records: AiSessionStore,
        sidecar: AiSessionDatabase,
        capture: impl Into<CaptureSetting>,
        tools: ToolCapture,
        policy: CapturePolicy,
        pool: BlockingPool,
        #[cfg(feature = "octavo")] octavo: Arc<Octavo>,
        #[cfg(test)] hooks: Option<Arc<dyn hooks::Hooks>>,
    ) -> Self {
        let (state_tx, state) = watch::channel(StoreState::Recovering);
        let mut sink = Sink::with_state(records, sidecar, tools, state.clone());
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
        let progress = ReprojectProgress::default();
        // Tests wait out shorter backoffs.
        #[cfg(test)]
        let backoff = sink.hooks.as_ref().map_or(Backoff::DEFAULT, |hooks| hooks.backoff());
        #[cfg(not(test))]
        let backoff = Backoff::DEFAULT;
        let (coordinator, coordinating) =
            Coordinator::spawn(sink.clone(), state_tx, progress.clone(), backoff);

        // Capture is opt-in. When disabled we still serve existing sessions, but never spawn the
        // listeners that copy new transcripts into the synced record store. It starts once the
        // store is first ready: never, if startup recovery failed, as rebuilds are refused then.
        // (Not on the first state after recovering: a rebuild could have left the store
        // unavailable by the time this looks.) From then on it follows the setting
        // ([`Self::set_capture`]), so turning it on or off takes effect without a restart.
        // Stopping aborts the listeners mid-read, as a restart does: an append runs to the end on
        // its own (see [`Sink::append`]), and the checkpoint never passes a line not stored, so
        // turning capture back on reads again whatever was not. Rows a listener holds in memory
        // for a transcript replaced under it ([`engine::Held`]) go with it, as on a restart.
        let capture = capture.into();
        let enabled = capture.0.subscribe();
        let capturing = tokio::spawn({
            let sink = sink.clone();
            let pool = pool.clone();
            let mut state = state.clone();
            async move {
                if state.wait_for(|state| *state == StoreState::Ready).await.is_ok() {
                    follow(enabled, |since| SessionCaptureEngine::spawn(&sink, &pool, since)).await;
                }
            }
        });

        Self {
            sink,
            pool,
            state,
            coordinator: Some(coordinator),
            progress,
            capture,
            background: vec![coordinating, capturing],
        }
    }

    pub async fn nop() -> Self {
        Self::nop_in(watch::channel(StoreState::Unavailable).1).await
    }

    /// A nop facade whose recovery state the test drives.
    #[cfg(test)]
    pub(crate) async fn with_state(state: StoreState) -> (Self, watch::Sender<StoreState>) {
        let (tx, rx) = watch::channel(state);
        (Self::nop_in(rx).await, tx)
    }

    async fn nop_in(state: watch::Receiver<StoreState>) -> Self {
        let store = SqliteStore::in_memory(NOP_STORE_TIMEOUT)
            .await
            .expect("in-memory sqlite store must open for the nop ai-session capture facade");
        let records = AiSessionStore::builder()
            .store(store)
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .key(Key::generate())
            .build();
        let sidecar = AiSessionDatabase::in_memory().await.expect(
            "in-memory ai-session database must open for the nop ai-session capture facade",
        );

        Self {
            sink: Arc::new(Sink::with_state(records, sidecar, ToolCapture::Names, state.clone())),
            // Never runs anything: without a persistent store there is no capture or import.
            pool: BlockingPool::new(NonZeroUsize::MIN),
            state,
            // No coordinator: nothing to rebuild, and nothing sets the state a test drives but
            // the test.
            coordinator: None,
            progress: ReprojectProgress::default(),
            capture: false.into(),
            background: Vec::new(),
        }
    }

    /// Turn capture on or off, as `threads.enabled` is changed in a running daemon. Takes
    /// effect once the store is first ready, as at startup; a nop facade never captures.
    pub fn set_capture(&self, enabled: bool) {
        self.capture.set(enabled);
    }

    /// Rebuild the sidecar from the record store while serving, for the maintenance commands
    /// that delete records under it (`atuin store purge`, `atuin store pull --force`) or ask for
    /// a rebuild (`atuin store rebuild ai-session`): a reprojection only adds, so what deleted
    /// records projected would otherwise stay.
    ///
    /// Everything projected is deleted ([`AiSessionDatabase::reset`]) before this returns, then
    /// replayed in the background, recovering as at startup meanwhile: reads are refused as
    /// rebuilding with the replay's progress, and capture and import wait (their dedup gate
    /// trusts the sidecar). During startup recovery, or another rebuild, the replay running
    /// replays again after this reset before the store is ready (see the `recovery` module).
    ///
    /// Runs to the end once asked for, even if the caller stops waiting (a client
    /// disconnecting): the coordinator carries it out, not the caller.
    pub async fn rebuild(&self) -> Result<(), RebuildError> {
        let Some(coordinator) = &self.coordinator else {
            return Err(RebuildError::Unavailable);
        };
        let (reply, answer) = oneshot::channel();
        if coordinator.send(Msg::Rebuild(reply)).is_err() {
            return Err(RebuildError::Aborted);
        }
        answer.await.unwrap_or(Err(RebuildError::Aborted))
    }

    /// Project records another process synced into the record store (`atuin sync`), as the sync
    /// worker does those it downloads ([`Recovery::project_synced`]), once startup recovery is
    /// over. A nop facade has nothing to project.
    ///
    /// Runs to the end once asked for, even if the caller stops waiting (a client disconnecting):
    /// what it downloaded is not downloaded again, so nothing would ask a second time. A failure
    /// is logged, not returned: the next projection retries what this one left out.
    pub async fn project_synced(&self) {
        if self.coordinator.is_none() {
            return;
        }
        let recovery = self.recovery();
        let sink = self.sink.clone();
        let projecting = tokio::spawn(
            async move {
                recovery.finished().await;
                recovery.project_synced(&sink.records, &sink.sidecar).await;
            }
            .instrument(tracing::Span::current()),
        );
        if let Err(err) = projecting.await {
            tracing::error!(?err, "projecting synced ai-session records failed");
        }
    }

    /// A handle for waiting out startup recovery.
    #[must_use]
    pub fn recovery(&self) -> Recovery {
        Recovery {
            state: self.state.clone(),
            coordinator: self.coordinator.as_ref().map(mpsc::UnboundedSender::downgrade),
            tail: self.sink.tail.clone(),
            synced_tail: self.sink.synced_tail.clone(),
        }
    }

    /// Whether startup recovery or a rebuild is still projecting the sidecar, so reads may miss
    /// sessions and messages it has not restored yet. A closed channel means the coordinator is
    /// gone (it panicked, or the facade is going): nothing is in progress.
    #[must_use]
    pub fn is_recovering(&self) -> bool {
        *self.state.borrow() == StoreState::Recovering && self.state.has_changed().is_ok()
    }

    /// While [recovering](Self::is_recovering): the records replayed so far, and roughly how many
    /// there are to replay (see [`ReprojectProgress::get`]).
    #[must_use]
    pub fn recovery_progress(&self) -> (u64, u64) {
        self.progress.get()
    }

    /// Whether recovery succeeded and the persistent session store is ready for capture and
    /// import. `false` while recovering, or after opening or recovering the store failed.
    #[must_use]
    pub fn is_available(&self) -> bool {
        *self.state.borrow() == StoreState::Ready
    }

    /// Wait out startup recovery, then report whether the persistent session store is ready for
    /// capture and import. `false` means opening or recovering the store failed; any projected
    /// sessions remain readable.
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

    /// Start capturing messages an agent hands over for `session` (`atuin threads push`), as a
    /// transcript's lines are captured: rows already stored are duplicates, so a line pushed again
    /// is skipped.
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
                    engine::WarmError::Repair(err) => err,
                    engine::WarmError::Read(err) => AppendError::Sidecar(err),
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
        self.sink.sidecar.list_sessions(filter).await
    }

    pub async fn get_session(&self, session: &HarnessSession) -> Result<Option<Session>, DbError> {
        self.sink.sidecar.get_session(session).await
    }

    pub(crate) async fn session_candidates(&self, selector: &str) -> Result<Vec<Session>, DbError> {
        let db = &self.sink.sidecar;
        if selector.eq_ignore_ascii_case("latest") {
            db.recent_sessions(&SessionFilter::default(), 1).await
        } else {
            db.sessions_with_id_prefix(selector).await
        }
    }

    pub(crate) async fn message_deletions(
        &self,
        session: &HarnessSession,
        suffix: &str,
    ) -> Result<Vec<(String, ThreadDeletion)>, DbError> {
        self.sink.sidecar.message_deletions(session, suffix).await
    }

    pub(crate) async fn delete(&self, deletion: ThreadDeletion) -> Result<(), AppendError> {
        let locks = self.sink.lock_ready().await?;
        let sink = self.sink.clone();
        // Finish both writes even if the client disconnects after the first.
        tokio::spawn(async move {
            let (mut pending, _local) = locks;
            sink.delete_locked(&mut pending, deletion).await
        })
        .await
        .map_err(|_| AppendError::Aborted)?
    }

    pub fn messages(
        &self,
        session: &HarnessSession,
    ) -> impl Stream<Item = Result<Message, DbError>> + Send + 'static {
        self.sink.sidecar.messages(session)
    }

    pub(crate) fn reindex_progress(&self) -> Option<u8> {
        self.sink.sidecar.reindex_progress()
    }

    pub fn search(
        &self,
        terms: SearchTerms,
        filter: &SessionFilter,
        limit: u32,
        reindexing: bool,
    ) -> impl Stream<Item = Result<SessionMatch, DbError>> + Send + 'static {
        self.sink.sidecar.search_for_display(terms, filter, limit, None, reindexing)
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
    use std::sync::atomic::{AtomicBool, Ordering};

    use atuin_client::ai_session::{NativeSessionId, SourceId};
    use atuin_common::harnesstools::session::{
        TitleChange, TitleSource, ToolCallId, ToolResult, ToolUse, Usage,
    };
    use atuin_domain::record::{RecordId, RecordTag};
    use futures::StreamExt;
    use jiff::Timestamp;
    use rstest::rstest;
    use tokio_stream::wrappers::errors::BroadcastStreamRecvError;

    use super::*;

    async fn mem_store() -> AiSessionStore {
        let store = SqliteStore::in_memory(NOP_STORE_TIMEOUT).await.unwrap();
        AiSessionStore::builder()
            .store(store)
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .key(Key::generate())
            .build()
    }

    #[rstest]
    #[tokio::test]
    async fn downloaded_ai_sessions_are_projected_after_recovery() {
        let store = mem_store().await;
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let msg = sample_message();
        store.push(&msg).await.unwrap();
        let projected = async || db.contains_message(&msg.session, &msg.source_id).await.unwrap();

        let (capture, state) = AiHarnessSessionCapture::with_state(StoreState::Recovering).await;
        let projector = capture.recovery().spawn_projector(store, db.clone());
        // Accepted at once, so a sync never waits on recovery.
        projector.send(()).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!projected().await, "nothing is projected while recovery replays");

        state.send_replace(StoreState::Ready);
        tokio::time::timeout(Duration::from_secs(5), async {
            while !projected().await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("queued records are projected once recovery ends");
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

        let capture = CaptureSetting::from(false);
        let enabled = capture.0.subscribe();
        let (tx, mut running) = mpsc::unbounded_channel();
        let following = tokio::spawn(follow(enabled, move |_| {
            tx.send(true).unwrap();
            Running(tx.clone())
        }));
        let set = |on| capture.set(on);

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
        let sink = Sink::new(mem_store().await, AiSessionDatabase::in_memory().await.unwrap());
        let mut sub = sink.subscribe();
        let first = sample_message();
        let mut earlier = sample_message();
        earlier.id = RecordId(atuin_common::utils::uuid_v7());
        earlier.source_id = SourceId::from("earlier".to_owned());
        earlier.timestamp = first.timestamp - jiff::SignedDuration::from_hours(1);

        sink.append(first.clone()).await.unwrap();
        sink.append(earlier).await.unwrap();

        let fixed = sink.sidecar.get_session(&first.session).await.unwrap().unwrap().atuin_id;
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
        let sink = Sink::new(mem_store().await, AiSessionDatabase::in_memory().await.unwrap());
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
            async |handle| sink.sidecar.get_session(handle).await.unwrap().unwrap().atuin_id;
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
        let mut sink = Sink::new(mem_store().await, AiSessionDatabase::in_memory().await.unwrap());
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

    /// The size of a conversation's text alone decides whether it is kept.
    #[rstest]
    #[case::at_the_limit(policy::REDACT_LIMIT, true)]
    #[case::past_the_limit(policy::REDACT_LIMIT + 1, false)]
    fn text_too_long_to_redact_is_not_kept(#[case] len: usize, #[case] kept: bool) {
        let text = "x".repeat(len);
        let mut msg = sample_message();
        msg.content = vec![Content::Text(text.clone())];
        sanitize(&mut msg, ToolCapture::Names, &CapturePolicy::default());

        let want = if kept {
            text
        } else {
            tools::NOT_REDACTED.to_owned()
        };
        assert!(msg.content == [Content::Text(want)], "a text of {len} bytes, kept: {kept}");
    }

    #[rstest]
    #[case(Role::User)]
    #[case(Role::Assistant)]
    #[tokio::test]
    async fn capture_sanitizes_records_sidecar_and_tail(#[case] role: Role) {
        let sink = Sink::new(mem_store().await, AiSessionDatabase::in_memory().await.unwrap());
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
            Some(sink.sidecar.get_session(&msg.session).await.unwrap().unwrap().atuin_id);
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
            sink.sidecar.get_session(&msg.session).await.unwrap().unwrap().title,
            msg.session_title,
        );
        // The projection keeps titles and ids on sessions rather than individual messages.
        let title = msg.session_title.take();
        msg.atuin_id = None;
        let mut messages = Box::pin(sink.sidecar.messages(&msg.session));
        assert_eq!(messages.next().await.unwrap().unwrap(), msg);

        // Rebuilding from encrypted records must not restore discarded payloads.
        let rebuilt = AiSessionDatabase::in_memory().await.unwrap();
        sink.records.build(&rebuilt).await.unwrap();
        assert_eq!(rebuilt.get_session(&msg.session).await.unwrap().unwrap().title, title);
        let mut messages = Box::pin(rebuilt.messages(&msg.session));
        assert_eq!(messages.next().await.unwrap().unwrap(), msg);
        for query in [
            "PRIVATE_INPUT",
            "PRIVATE_OUTPUT",
            "PRIVATE_REASONING",
            "PRIVATE_ATTACHMENT",
            "TEXTSECRET",
        ] {
            let mut matches = Box::pin(sink.sidecar.search(
                SearchTerms::Typed(query.to_owned()),
                &SessionFilter::default(),
                10,
            ));
            assert!(matches.next().await.is_none(), "sensitive content indexed: {query}");
        }
    }

    /// With `threads.capture_tools`, a call's input and output reach the records, the sidecar and a
    /// rebuild, secrets redacted. Its input is searchable; its output is not indexed.
    #[rstest]
    #[tokio::test]
    async fn capture_with_tools_keeps_payloads() {
        let mut sink = Sink::new(mem_store().await, AiSessionDatabase::in_memory().await.unwrap());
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
        let rebuilt = AiSessionDatabase::in_memory().await.unwrap();
        sink.records.build(&rebuilt).await.unwrap();
        for db in [&sink.sidecar, &rebuilt] {
            let mut messages = Box::pin(db.messages(&msg.session));
            let stored = messages.next().await.unwrap().unwrap();
            assert_eq!(stored.content[0], msg.content[0], "input kept as it was");
            assert!(
                matches!(&stored.content[1], Content::ToolResult(r) if r.output == want_output)
            );
        }

        let search = |query: &str| {
            Box::pin(sink.sidecar.search(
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
        let mut sink = Sink::new(mem_store().await, AiSessionDatabase::in_memory().await.unwrap());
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

        let mut messages = Box::pin(sink.sidecar.messages(&rows[0].session));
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
            sink.sidecar.clone(),
            ToolCapture::Payloads,
            watch::channel(StoreState::Ready).1,
        );
        restarted.append(row(5, Role::User, vec![result("again")])).await.unwrap();
        assert_last_output_withheld(&sink.sidecar, &rows[0].session).await;

        // As is one made while `threads.capture_tools` was off, whose input wasn't kept to check,
        // answered after a restart that turned it on.
        let names = Sink::with_state(
            sink.records.clone(),
            sink.sidecar.clone(),
            ToolCapture::Names,
            watch::channel(StoreState::Ready).1,
        );
        names.append(row(6, Role::Assistant, vec![call("off", "atuin key")])).await.unwrap();
        let enabled = Sink::with_state(
            sink.records.clone(),
            sink.sidecar.clone(),
            ToolCapture::Payloads,
            watch::channel(StoreState::Ready).1,
        );
        enabled.append(row(7, Role::User, vec![result("off")])).await.unwrap();
        assert_last_output_withheld(&sink.sidecar, &rows[0].session).await;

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
            sink.sidecar.clone(),
            ToolCapture::Payloads,
            watch::channel(StoreState::Ready).1,
        );
        again.append(row(9, Role::User, vec![result("script")])).await.unwrap();
        assert_last_output_withheld(&sink.sidecar, &rows[0].session).await;
    }

    /// An append dropped once policy has forgotten the credential command waiting for its output
    /// still stores the row, its output withheld: appended again, the output is not kept.
    #[rstest]
    #[tokio::test]
    async fn an_append_dropped_once_its_output_is_withheld_still_withholds_it() {
        let mut sink = Sink::new(mem_store().await, AiSessionDatabase::in_memory().await.unwrap());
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
            && sink.unsafe_calls.lock().values().any(|calls| !calls.pending.is_empty())
        {
            tokio::task::yield_now().await;
        }
        drop(append);
        sink.append(answer.clone()).await.unwrap();
        assert_last_output_withheld(&sink.sidecar, &answer.session).await;
    }

    /// A deleted call can share an id with an earlier safe call. Another device can lack
    /// the directory this machine recorded. A live daemon and a restarted one must agree.
    #[rstest]
    #[tokio::test]
    async fn deleted_tool_context_does_not_expose_later_results(
        #[values(true, false)] restart: bool,
        #[values(true, false)] late_import: bool,
    ) {
        let mut sink = Sink::new(mem_store().await, AiSessionDatabase::in_memory().await.unwrap());
        sink.tools = ToolCapture::Payloads;
        sink.policy = Arc::new(policy::tests::policy());
        let db = sink.sidecar.clone();
        let row = |n: i64, content| {
            let mut msg = sample_message();
            msg.timestamp += jiff::SignedDuration::from_secs(n);
            msg.source_id = SourceId::from(n.to_string());
            msg.content = vec![content];
            msg
        };
        let call = |id: &str, command: &str| {
            Content::ToolUse(ToolUse {
                id: ToolCallId::from(id.to_owned()),
                name: "Bash".to_owned(),
                input: serde_json::json!({ "command": command }),
            })
        };
        let answer = |id: &str| {
            Content::ToolResult(ToolResult {
                call: ToolCallId::from(id.to_owned()),
                output: serde_json::json!("synthetic output"),
                error: false,
            })
        };
        let delete = async |msg: &Message| {
            let mut targets =
                db.message_deletions(&msg.session, &msg.id.0.simple().to_string()).await.unwrap();
            let (_, mut deletion) = targets.pop().unwrap();
            if let ThreadDeletion::Message { cwd_at, calls, .. } = &mut deletion {
                // The deleting peer did not see this host's directory or call ids.
                *cwd_at = None;
                calls.clear();
            }
            db.apply_deletion(deletion).await.unwrap();
        };
        let mut dir = row(1, Content::Text("where".to_owned()));
        dir.cwd = Some("/secret".into());
        sink.append(dir.clone()).await.unwrap();
        delete(&dir).await;
        // Reimporting an untimed line assigns it a new capture time on every pass.
        dir.timestamp += jiff::SignedDuration::from_secs(60);
        dir.used_capture_time = true;
        let (_, extra) = db.capture_duplicates(&dir.session, &[&dir]).await.unwrap();
        assert!(extra.is_empty());
        sink.append(row(2, call("cwd", "echo hello"))).await.unwrap();
        sink.append(row(3, answer("cwd"))).await.unwrap();
        assert_last_output_withheld(&db, &sample_handle()).await;

        let mut safe = row(4, call("shared", "echo safe"));
        safe.cwd = Some("/public".into());
        sink.append(safe).await.unwrap();
        let sensitive = row(5, call("shared", "atuin key"));
        if late_import {
            let mut peer = sensitive.clone();
            peer.content.clear();
            sink.append(peer).await.unwrap();
            delete(&sensitive).await;
            assert_eq!(sink.append(sensitive.clone()).await.unwrap(), Appended::Duplicate);
            let (_, extra) =
                db.capture_duplicates(&sensitive.session, &[&sensitive]).await.unwrap();
            assert!(extra.is_empty(), "another import must not write another deletion");
        } else {
            sink.append(sensitive.clone()).await.unwrap();
            delete(&sensitive).await;
        }
        let gone = row(6, call("gone", "echo test"));
        sink.append(gone.clone()).await.unwrap();
        delete(&gone).await;
        if restart {
            sink.unsafe_calls.lock().clear();
        }
        for (n, id) in [(7, "shared"), (8, "gone")] {
            sink.append(row(n, answer(id))).await.unwrap();
            assert_last_output_withheld(&db, &sample_handle()).await;
        }
        sink.append(row(9, call("safe", "echo hi"))).await.unwrap();
        sink.append(row(10, answer("safe"))).await.unwrap();
        assert_eq!(db.last_message(&sample_handle()).await.unwrap().unwrap().content, [answer(
            "safe"
        )]);
    }

    async fn assert_last_output_withheld(sidecar: &AiSessionDatabase, session: &HarnessSession) {
        let mut messages = Box::pin(sidecar.messages(session));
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

        let mut sink = Sink::new(mem_store().await, AiSessionDatabase::in_memory().await.unwrap());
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

        let mut messages = Box::pin(sink.sidecar.messages(&rows[0].session));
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
        let mut sink = Sink::new(mem_store().await, AiSessionDatabase::in_memory().await.unwrap());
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
            sink.sidecar.clone(),
            ToolCapture::Payloads,
            watch::channel(StoreState::Ready).1,
        );
        restarted.policy = sink.policy.clone();
        restarted.append(row(6, Role::Assistant, None, vec![ls("again")])).await.unwrap();
        restarted.append(row(7, Role::User, None, vec![result("again")])).await.unwrap();

        let mut messages = Box::pin(sink.sidecar.messages(&rows[0].session));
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
        let mut sink = Sink::new(mem_store().await, AiSessionDatabase::in_memory().await.unwrap());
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
            sink.sidecar.append(&msg).await.unwrap();
        }

        let context = sink.sidecar.capture_context(&sample_handle()).await.unwrap();
        sink.warm_unsafe_calls(&sample_handle(), &context).await.unwrap();
        let pending: std::collections::BTreeSet<_> = sink.unsafe_calls.lock()[&sample_handle()]
            .pending
            .keys()
            .map(ToString::to_string)
            .collect();
        assert_eq!(pending, want.iter().map(|id| (*id).to_owned()).collect());
    }

    #[rstest]
    #[case(None)]
    #[case(Some(185))]
    #[case(Some(0))]
    #[tokio::test]
    async fn reasoning_metadata_survives_storage(#[case] tokens: Option<u64>) {
        let sink = Sink::new(mem_store().await, AiSessionDatabase::in_memory().await.unwrap());
        let mut msg = sample_message();
        msg.role = Role::Assistant;
        msg.content = vec![Content::ReasoningSummary { tokens }];
        sink.append(msg.clone()).await.unwrap();
        let rebuilt = AiSessionDatabase::in_memory().await.unwrap();
        sink.records.build(&rebuilt).await.unwrap();
        let mut messages = Box::pin(rebuilt.messages(&msg.session));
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

    /// A failed write on either side, a restart and a replay leave one call counted once,
    /// live and after a rebuild from the records.
    #[rstest]
    #[case(false)]
    #[case(true)]
    #[tokio::test]
    async fn usage_survives_failed_writes_and_restart(#[case] fail_projection: bool) {
        let dir = tempfile::tempdir().unwrap();
        let records_path = dir.path().join("records.db");
        let sidecar_path = dir.path().join("sessions.db");
        let store = SqliteStore::new(records_path.as_os_str(), NOP_STORE_TIMEOUT).await.unwrap();
        let records = AiSessionStore::builder()
            .store(store)
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .key(Key::generate())
            .build();
        let sidecar = AiSessionDatabase::open(&sidecar_path).await.unwrap();
        let sink = Sink::new(records.clone(), sidecar.clone());
        let mut tail = sink.tail.subscribe();
        let path = if fail_projection {
            &sidecar_path
        } else {
            &records_path
        };
        let fault =
            atuin_common::db::sqlite::Sqlite::builder(path.as_os_str()).open().await.unwrap();
        let sql = if fail_projection {
            "CREATE TRIGGER fail_write BEFORE INSERT ON messages BEGIN SELECT RAISE(FAIL, \
             'injected failure'); END"
        } else {
            "CREATE TRIGGER fail_write BEFORE INSERT ON store BEGIN SELECT RAISE(FAIL, 'injected \
             failure'); END"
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
        atuin_common::db::query("DROP TRIGGER fail_write").execute(fault.pool()).await.unwrap();
        sink.append(message("second")).await.unwrap();
        let mut delivered = Vec::new();
        while let Ok(event) = tail.try_recv() {
            if let SessionTailEvent::Message(msg) = event {
                delivered.push(msg.source_id.to_string());
            }
        }
        let expected = if fail_projection {
            vec!["first", "second"]
        } else {
            vec!["second"]
        };
        assert_eq!(delivered, expected);
        drop(sink);
        // No in-memory dedup state survives this restart.
        let sink = Sink::new(records.clone(), sidecar.clone());
        sink.append(message("third")).await.unwrap();
        // A replay is also harmless.
        sink.append(message("second")).await.unwrap();
        assert_eq!(charged(&sidecar).await, (999, 185));
        let rebuilt = AiSessionDatabase::in_memory().await.unwrap();
        records.build(&rebuilt).await.unwrap();
        assert_eq!(charged(&rebuilt).await, (999, 185));
    }

    #[rstest]
    #[tokio::test]
    async fn incomplete_startup_recovery_disables_writers_until_repaired() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let records = mem_store().await;
        let sidecar = AiSessionDatabase::open(&path).await.unwrap();
        let mut msg = call_message("first", "call", 100, Some(42));
        // Simulate a crash after the record commit but before sidecar projection.
        records.push(&msg).await.unwrap();
        let fault =
            atuin_common::db::sqlite::Sqlite::builder(path.as_os_str()).open().await.unwrap();
        atuin_common::db::query(
            "CREATE TRIGGER fail_write BEFORE INSERT ON messages BEGIN SELECT RAISE(FAIL, \
             'injected failure'); END",
        )
        .execute(fault.pool())
        .await
        .unwrap();
        let capture = AiHarnessSessionCapture::open(
            records.clone(),
            sidecar.clone(),
            false,
            ToolCapture::Names,
            CapturePolicy::default(),
            BlockingPool::new(NonZeroUsize::MIN),
            #[cfg(feature = "octavo")]
            Arc::new(Octavo::nop()),
        );
        assert!(!capture.ready().await);
        let mut import = Box::pin(capture.import(None));
        assert!(matches!(import.next().await.unwrap(), ImportProgress::Finished {
            imported: 0,
            ..
        }));
        assert!(import.next().await.is_none());
        drop(capture);
        atuin_common::db::query("DROP TRIGGER fail_write").execute(fault.pool()).await.unwrap();
        let capture = AiHarnessSessionCapture::open(
            records,
            sidecar.clone(),
            false,
            ToolCapture::Names,
            CapturePolicy::default(),
            BlockingPool::new(NonZeroUsize::MIN),
            #[cfg(feature = "octavo")]
            Arc::new(Octavo::nop()),
        );
        assert!(capture.ready().await);
        assert_eq!(charged(&sidecar).await, (100, 42), "recovery projects the stranded record");
        msg.id = RecordId(atuin_common::utils::uuid_v7());
        msg.source_id = "later".to_owned().into();
        capture.sink.append(msg.clone()).await.unwrap();
        assert_eq!(charged(&sidecar).await, (100, 42));
    }

    #[rstest]
    #[case::ready(Some(StoreState::Ready))]
    #[case::failed(Some(StoreState::Unavailable))]
    #[case::aborted(None)]
    #[tokio::test]
    async fn recovery_finishes_however_it_ends(#[case] end: Option<StoreState>) {
        let (capture, state) = AiHarnessSessionCapture::with_state(StoreState::Recovering).await;
        let recovery = capture.recovery();
        let wait = Duration::from_millis(50);
        assert!(tokio::time::timeout(wait, recovery.finished()).await.is_err());

        match end {
            Some(end) => {
                state.send_replace(end);
            }
            None => drop(state),
        }
        assert!(tokio::time::timeout(wait, recovery.finished()).await.is_ok());
    }

    /// Records another process synced in are projected once asked for, even if the asker stops
    /// waiting at once: they are not downloaded again, so nothing would ask a second time.
    #[rstest]
    #[tokio::test]
    async fn synced_records_are_projected_though_the_asker_stops_waiting() {
        let records = mem_store().await;
        let sidecar = AiSessionDatabase::in_memory().await.unwrap();
        let capture = AiHarnessSessionCapture::open(
            records.clone(),
            sidecar.clone(),
            false,
            ToolCapture::Names,
            CapturePolicy::default(),
            BlockingPool::new(NonZeroUsize::MIN),
            #[cfg(feature = "octavo")]
            Arc::new(Octavo::nop()),
        );
        assert!(capture.ready().await);
        let msg = sample_message();
        records.push(&msg).await.unwrap();

        // Polled once, then dropped, as a client disconnecting does to its handler.
        let _ = tokio::time::timeout(Duration::ZERO, capture.project_synced()).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while !sidecar.contains_message(&msg.session, &msg.source_id).await.unwrap() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the projection stopped with its asker");
    }

    /// Rows that arrive by sync reach the tail as captured ones do, once each: replaying records
    /// already projected, this host's own among them, sends nothing.
    #[rstest]
    #[tokio::test]
    async fn synced_rows_reach_the_tail_once(#[values(false, true)] fail_then_retry: bool) {
        let store = SqliteStore::in_memory(NOP_STORE_TIMEOUT).await.unwrap();
        let key = Key::generate();
        let records_of = |host| {
            AiSessionStore::builder().store(store.clone()).host_id(host).key(key.clone()).build()
        };
        let records = records_of(HostId(atuin_common::utils::uuid_v7()));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("threads.db");
        let sidecar = AiSessionDatabase::open(&path).await.unwrap();
        let capture = AiHarnessSessionCapture::open(
            records,
            sidecar.clone(),
            false,
            ToolCapture::Names,
            CapturePolicy::default(),
            BlockingPool::new(NonZeroUsize::MIN),
            #[cfg(feature = "octavo")]
            Arc::new(Octavo::nop()),
        );
        assert!(capture.ready().await);
        let mut sub = capture.subscribe();
        capture.sink.append(message_of("local", "l1")).await.unwrap();
        while sub.next().now_or_never().is_some() {}

        // Downloaded from another host.
        let other = records_of(HostId(uuid::Uuid::from_u128(1)));
        let (first, second) = (message_of("synced", "s1"), message_of("synced", "s2"));
        other.push(&first).await.unwrap();
        other.push(&second).await.unwrap();
        let deleted = message_of("removed", "gone");
        other.push(&deleted).await.unwrap();
        // The later host's deletion must take effect before anyone sees the first host's rows.
        let remover = records_of(HostId(uuid::Uuid::from_u128(2)));
        remover
            .push_deletion(
                RecordId(atuin_common::utils::uuid_v7()),
                &ThreadDeletion::Threads(vec![deleted.session]),
            )
            .await
            .unwrap();
        if fail_then_retry {
            // Fail the second host after the first host's rows and watermark have committed.
            let fault =
                atuin_common::db::sqlite::Sqlite::builder(path.as_os_str()).open().await.unwrap();
            atuin_common::db::query(
                "CREATE TRIGGER fail_delete BEFORE INSERT ON deleted_threads BEGIN SELECT \
                 RAISE(ABORT, 'temporary failure'); END",
            )
            .execute(fault.pool())
            .await
            .unwrap();
            capture.project_synced().await;
            assert!(sidecar.get_session(&first.session).await.unwrap().is_some());
            assert!(sub.next().now_or_never().is_none(), "a deletion is still pending");
            atuin_common::db::query("DROP TRIGGER fail_delete")
                .execute(fault.pool())
                .await
                .unwrap();
        }
        capture.project_synced().await;

        let mut events = Vec::new();
        while let Some(event) = sub.next().now_or_never() {
            events.push(event.unwrap().unwrap());
        }
        let shown: Vec<_> = events
            .iter()
            .map(|event| match event {
                SessionTailEvent::SessionStarted(s) => format!("started {}", s.handle.session),
                SessionTailEvent::SessionUpdated(s) => format!("updated {}", s.handle.session),
                SessionTailEvent::Message(m) => format!("message {}", m.source_id),
            })
            .collect();
        assert_eq!(
            shown,
            ["started synced", "message s1", "updated synced", "message s2"],
            "synced rows reach the tail as captured ones do"
        );

        sidecar.clear_reproject_watermarks().await.unwrap();
        capture.project_synced().await;
        assert!(sub.next().now_or_never().is_none(), "known rows are not sent again");
    }

    /// A synced page of one session, far longer than the tail's buffer, reaches a subscriber
    /// whole on the daemon's single thread.
    #[rstest]
    #[tokio::test]
    async fn a_long_synced_session_reaches_the_tail_whole() {
        let store = SqliteStore::in_memory(NOP_STORE_TIMEOUT).await.unwrap();
        let key = Key::generate();
        let records_of = |host| {
            AiSessionStore::builder().store(store.clone()).host_id(host).key(key.clone()).build()
        };
        let capture = AiHarnessSessionCapture::open(
            records_of(HostId(atuin_common::utils::uuid_v7())),
            AiSessionDatabase::in_memory().await.unwrap(),
            false,
            ToolCapture::Names,
            CapturePolicy::default(),
            BlockingPool::new(NonZeroUsize::MIN),
            #[cfg(feature = "octavo")]
            Arc::new(Octavo::nop()),
        );
        assert!(capture.ready().await);
        let other = records_of(HostId(atuin_common::utils::uuid_v7()));
        for n in 0..300 {
            other.push(&message_of("synced", &format!("s{n}"))).await.unwrap();
        }

        let mut sub = capture.subscribe();
        let tail = tokio::spawn(async move {
            let mut messages = 0;
            while messages < 300 {
                if let SessionTailEvent::Message(_) = sub.next().await.unwrap()? {
                    messages += 1;
                }
            }
            Ok::<_, BroadcastStreamRecvError>(())
        });
        capture.project_synced().await;

        let tailed = tokio::time::timeout(Duration::from_secs(5), tail).await.unwrap().unwrap();
        assert_eq!(tailed, Ok(()), "the tail lagged behind a synced page");
    }

    /// A message of session `session`, from line `source`.
    fn message_of(session: &str, source: &str) -> Message {
        let mut msg = sample_message();
        msg.id = RecordId(atuin_common::utils::uuid_v7());
        msg.session.session = NativeSessionId::from(session.to_owned());
        msg.source_id = source.to_owned().into();
        msg
    }

    /// Capture moves the watermark past each record it projects, so a restart replays none of
    /// them; a capture while a reprojection runs leaves it to the reprojection.
    #[rstest]
    #[tokio::test]
    async fn capture_moves_the_watermark_past_what_it_projects() {
        let records = mem_store().await;
        let sidecar = AiSessionDatabase::in_memory().await.unwrap();
        // Startup recovery, before capture starts.
        records.reproject(&sidecar).await.unwrap();
        let sink = Sink::new(records.clone(), sidecar.clone());
        for source in ["a", "b"] {
            sink.append(message_of("s1", source)).await.unwrap();
        }
        assert_eq!(records.reproject(&sidecar).await.unwrap().replayed, 0);

        let replaying = sidecar.lock_reprojection().await;
        sink.append(message_of("s1", "c")).await.unwrap();
        drop(replaying);
        assert_eq!(records.reproject(&sidecar).await.unwrap().replayed, 1);
        sink.append(message_of("s1", "d")).await.unwrap();
        assert_eq!(records.reproject(&sidecar).await.unwrap().replayed, 0);

        // An invalidation (watermarks cleared) after capture last moved it: not moved past it.
        sidecar.clear_reproject_watermarks().await.unwrap();
        sink.append(message_of("s1", "e")).await.unwrap();
        assert_eq!(records.reproject(&sidecar).await.unwrap().replayed, 5);
        sink.append(message_of("s1", "f")).await.unwrap();
        assert_eq!(records.reproject(&sidecar).await.unwrap().replayed, 0);
    }

    /// A batch goes in whole: each row's outcome in its place (one stored before, or twice in the
    /// batch, a duplicate), each record stored once, and the watermark moved past them all.
    #[rstest]
    #[tokio::test]
    async fn a_batch_is_appended_whole() {
        let records = mem_store().await;
        let sidecar = AiSessionDatabase::in_memory().await.unwrap();
        records.reproject(&sidecar).await.unwrap();
        let sink = Sink::new(records.clone(), sidecar.clone());
        sink.append(message_of("s1", "a")).await.unwrap();

        let batch = [("s1", "a"), ("s1", "b"), ("s2", "c"), ("s1", "b")];
        let appended = sink.append_all(batch.map(|(s, source)| message_of(s, source)).into());
        let appended = appended.await.unwrap();

        use Appended::{Duplicate, New};
        assert_eq!(appended, [Duplicate, New, New, Duplicate]);
        assert_eq!(records.reproject(&sidecar).await.unwrap().replayed, 0);
        sidecar.clear_reproject_watermarks().await.unwrap();
        assert_eq!(records.reproject(&sidecar).await.unwrap().replayed, 3);
    }

    /// A rebuild (after a purge deleted records) takes out what the deleted records projected and
    /// replays the rest, reporting it is rebuilding meanwhile. Capture waits it out: its dedup gate
    /// would otherwise push a message the half-rebuilt sidecar has not got back yet a second time.
    #[rstest]
    #[tokio::test]
    async fn a_rebuild_replays_only_the_records_left_and_holds_capture() {
        let store = SqliteStore::in_memory(NOP_STORE_TIMEOUT).await.unwrap();
        let records = AiSessionStore::builder()
            .store(store.clone())
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .key(Key::generate())
            .build();
        let sidecar = AiSessionDatabase::in_memory().await.unwrap();
        let (kept, purged) = (message_of("kept", "k1"), message_of("purged", "p1"));
        records.push(&kept).await.unwrap();
        records.push(&purged).await.unwrap();
        let capture = AiHarnessSessionCapture::open(
            records,
            sidecar.clone(),
            false,
            ToolCapture::Names,
            CapturePolicy::default(),
            BlockingPool::new(NonZeroUsize::MIN),
            #[cfg(feature = "octavo")]
            Arc::new(Octavo::nop()),
        );
        assert!(capture.ready().await);
        assert_eq!(capture.list_sessions(&SessionFilter::default()).await.unwrap().len(), 2);

        store.delete(purged.id).await.unwrap();
        // Keep the replay from starting, to look at the rebuild midway.
        let replay = sidecar.lock_reprojection().await;
        capture.rebuild().await.unwrap();
        assert!(capture.is_recovering(), "reads are told it is rebuilding");
        assert!(capture.list_sessions(&SessionFilter::default()).await.unwrap().is_empty());
        let again = tokio::spawn({
            let sink = capture.sink.clone();
            let kept = kept.clone();
            async move { sink.append(kept).await.unwrap() }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!again.is_finished(), "capture waits for the rebuild");

        drop(replay);
        assert_eq!(again.await.unwrap(), Appended::Duplicate, "and then finds it projected");
        assert!(capture.ready().await);
        let listed: Vec<_> = capture
            .list_sessions(&SessionFilter::default())
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.handle)
            .collect();
        assert_eq!(listed, std::slice::from_ref(&kept.session));
        let stored = store.all_tagged(&atuin_domain::record::RecordTag::AiSession).await.unwrap();
        assert_eq!(stored.len(), 1, "nothing was pushed twice");
    }

    /// A capture already past its wait for a rebuild, but still waiting for its locks when one
    /// empties the sidecar, waits the rebuild out too rather than check an empty sidecar.
    #[rstest]
    #[tokio::test]
    async fn a_capture_overtaken_by_a_rebuild_waits_for_it() {
        let store = SqliteStore::in_memory(NOP_STORE_TIMEOUT).await.unwrap();
        let records = AiSessionStore::builder()
            .store(store.clone())
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .key(Key::generate())
            .build();
        let sidecar = AiSessionDatabase::in_memory().await.unwrap();
        let kept = message_of("kept", "k1");
        records.push(&kept).await.unwrap();
        let capture = AiHarnessSessionCapture::open(
            records,
            sidecar.clone(),
            false,
            ToolCapture::Names,
            CapturePolicy::default(),
            BlockingPool::new(NonZeroUsize::MIN),
            #[cfg(feature = "octavo")]
            Arc::new(Octavo::nop()),
        );
        assert!(capture.ready().await);

        let pending = capture.sink.pending_projection.lock().await;
        let again = tokio::spawn({
            let sink = capture.sink.clone();
            let kept = kept.clone();
            async move { sink.append(kept).await.unwrap() }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let replay = sidecar.lock_reprojection().await;
        capture.rebuild().await.unwrap();
        drop(pending);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!again.is_finished(), "capture waits for the rebuild");

        drop(replay);
        assert_eq!(again.await.unwrap(), Appended::Duplicate);
        let stored = store.all_tagged(&atuin_domain::record::RecordTag::AiSession).await.unwrap();
        assert_eq!(stored.len(), 1, "nothing was pushed twice");
    }

    /// Asked during startup recovery, a rebuild resets the sidecar and leaves the replay to the
    /// recovery running, which starts over; without a store there is nothing to rebuild.
    #[rstest]
    #[tokio::test]
    async fn a_rebuild_during_recovery_leaves_it_the_replay() {
        let records = mem_store().await;
        let sidecar = AiSessionDatabase::in_memory().await.unwrap();
        let msg = message_of("kept", "k1");
        records.push(&msg).await.unwrap();
        let recovery = sidecar.lock_reprojection().await;
        let capture = AiHarnessSessionCapture::open(
            records,
            sidecar.clone(),
            false,
            ToolCapture::Names,
            CapturePolicy::default(),
            BlockingPool::new(NonZeroUsize::MIN),
            #[cfg(feature = "octavo")]
            Arc::new(Octavo::nop()),
        );
        capture.rebuild().await.unwrap();
        assert!(capture.is_recovering());
        drop(recovery);
        assert!(capture.ready().await);
        assert!(sidecar.contains_message(&msg.session, &msg.source_id).await.unwrap());

        let nop = AiHarnessSessionCapture::nop().await;
        assert!(matches!(nop.rebuild().await, Err(RebuildError::Unavailable)));
    }

    /// Stops a replay between replaying and settling the store's state until released, telling
    /// the test it got there (see [`hooks::Point::ReplayBeforeSettle`]).
    #[derive(Debug)]
    struct Gate {
        reached: tokio::sync::Semaphore,
        released: tokio::sync::Semaphore,
        /// Panic the next replay released from the gate, as a replay failing unexpectedly would.
        panic_next: AtomicBool,
    }

    impl Default for Gate {
        fn default() -> Self {
            Self {
                reached: tokio::sync::Semaphore::new(0),
                released: tokio::sync::Semaphore::new(0),
                panic_next: AtomicBool::new(false),
            }
        }
    }

    impl hooks::Hooks for Gate {
        fn at(&self, point: hooks::Point) -> futures::future::BoxFuture<'_, hooks::Fault> {
            Box::pin(async move {
                if point != hooks::Point::ReplayBeforeSettle {
                    return hooks::Fault::None;
                }
                self.reached.add_permits(1);
                self.released.acquire().await.unwrap().forget();
                if self.panic_next.swap(false, Ordering::SeqCst) {
                    hooks::Fault::Panic
                } else {
                    hooks::Fault::None
                }
            })
        }
    }

    impl Gate {
        /// Wait for a replay to have replayed, and hold it there.
        async fn reached(&self) {
            let reached = tokio::time::timeout(Duration::from_secs(10), self.reached.acquire());
            reached.await.expect("no replay reached the gate").unwrap().forget();
        }

        fn release(&self) {
            self.released.add_permits(1);
        }
    }

    /// A rebuild landing after a replay (startup recovery's, or an earlier rebuild's) has
    /// replayed, but before it settled the store's state, empties the sidecar under it: the
    /// replay must replay again rather than call the empty sidecar ready, which would miss every
    /// record in reads and let capture push them all a second time.
    #[rstest]
    #[tokio::test]
    async fn a_rebuild_before_a_replay_settles_is_replayed_before_ready(
        #[values(false, true)] during_a_rebuild: bool,
    ) {
        let store = SqliteStore::in_memory(NOP_STORE_TIMEOUT).await.unwrap();
        let records = AiSessionStore::builder()
            .store(store.clone())
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .key(Key::generate())
            .build();
        let sidecar = AiSessionDatabase::in_memory().await.unwrap();
        let msg = message_of("kept", "k1");
        records.push(&msg).await.unwrap();
        let gate = Arc::new(Gate::default());
        let capture = AiHarnessSessionCapture::open_with(
            records,
            sidecar.clone(),
            false,
            ToolCapture::Names,
            CapturePolicy::default(),
            BlockingPool::new(NonZeroUsize::MIN),
            #[cfg(feature = "octavo")]
            Arc::new(Octavo::nop()),
            Some(gate.clone() as Arc<dyn hooks::Hooks>),
        );
        let projected = || sidecar.contains_message(&msg.session, &msg.source_id);

        gate.reached().await;
        if during_a_rebuild {
            // Recovery settles; a first rebuild's replay then replays, and stops at the gate.
            gate.release();
            assert!(capture.ready().await);
            capture.rebuild().await.unwrap();
            gate.reached().await;
        }
        assert!(projected().await.unwrap(), "the replay has replayed");
        assert!(capture.is_recovering());

        capture.rebuild().await.unwrap();
        assert!(!projected().await.unwrap(), "the rebuild emptied the sidecar");
        // The replay goes on to settle, sees the reset, and replays again.
        gate.release();
        gate.reached().await;
        assert!(capture.is_recovering(), "not ready before that replay settles");
        assert!(projected().await.unwrap(), "replayed after the reset");
        gate.release();
        assert!(capture.ready().await);
        assert!(projected().await.unwrap());

        // Capture trusts the sidecar again, rightly: nothing is pushed twice.
        assert_eq!(capture.sink.append(msg).await.unwrap(), Appended::Duplicate);
        let stored = store.all_tagged(&RecordTag::AiSession).await.unwrap();
        assert_eq!(stored.len(), 1);
    }

    /// A replay that panics leaves the store unavailable, not stuck recovering, and a later
    /// rebuild starts a replay of its own rather than wait on the one that panicked.
    #[rstest]
    #[tokio::test]
    async fn a_rebuild_after_a_replay_panicked_replays() {
        let records = mem_store().await;
        let sidecar = AiSessionDatabase::in_memory().await.unwrap();
        let msg = message_of("kept", "k1");
        records.push(&msg).await.unwrap();
        let gate = Arc::new(Gate::default());
        let capture = AiHarnessSessionCapture::open_with(
            records,
            sidecar.clone(),
            false,
            ToolCapture::Names,
            CapturePolicy::default(),
            BlockingPool::new(NonZeroUsize::MIN),
            #[cfg(feature = "octavo")]
            Arc::new(Octavo::nop()),
            Some(gate.clone() as Arc<dyn hooks::Hooks>),
        );
        gate.reached().await;
        gate.release();
        assert!(capture.ready().await);

        // A rebuild's replay panics before settling.
        gate.panic_next.store(true, Ordering::SeqCst);
        capture.rebuild().await.unwrap();
        gate.reached().await;
        gate.release();
        let mut state = capture.state.clone();
        let unavailable = state.wait_for(|state| *state == StoreState::Unavailable);
        tokio::time::timeout(Duration::from_secs(10), unavailable)
            .await
            .expect("the panicked replay left the store recovering")
            .unwrap();

        // The next rebuild replays, and the store is ready with the record back.
        capture.rebuild().await.unwrap();
        gate.reached().await;
        gate.release();
        let ready = tokio::time::timeout(Duration::from_secs(10), capture.ready());
        assert!(ready.await.expect("the rebuild never ended"));
        assert!(sidecar.contains_message(&msg.session, &msg.source_id).await.unwrap());
    }

    /// A replay that panics after a rebuild emptied the sidecar under it neither ends that
    /// rebuild unavailable nor stalls it: the coordinator replays again, and the store ends ready.
    #[rstest]
    #[tokio::test]
    async fn a_replay_panicking_after_a_rebuild_replays_again() {
        let records = mem_store().await;
        let sidecar = AiSessionDatabase::in_memory().await.unwrap();
        let msg = message_of("kept", "k1");
        records.push(&msg).await.unwrap();
        let gate = Arc::new(Gate::default());
        let capture = AiHarnessSessionCapture::open_with(
            records,
            sidecar.clone(),
            false,
            ToolCapture::Names,
            CapturePolicy::default(),
            BlockingPool::new(NonZeroUsize::MIN),
            #[cfg(feature = "octavo")]
            Arc::new(Octavo::nop()),
            Some(gate.clone() as Arc<dyn hooks::Hooks>),
        );
        // Startup recovery's replay has replayed; a rebuild empties the sidecar under it.
        gate.reached().await;
        capture.rebuild().await.unwrap();
        // Then it panics.
        gate.panic_next.store(true, Ordering::SeqCst);
        gate.release();
        // The replay after it holds at the gate: still recovering, not unavailable.
        gate.reached().await;
        assert!(capture.is_recovering());
        gate.release();
        let ready = tokio::time::timeout(Duration::from_secs(10), capture.ready());
        assert!(ready.await.expect("the rebuild never ended"));
        assert!(sidecar.contains_message(&msg.session, &msg.source_id).await.unwrap());
    }

    /// A rebuild whose caller gives up midway (a client disconnecting) still ends ready, rather
    /// than leave the store recovering with no replay to end it.
    #[rstest]
    #[tokio::test]
    async fn a_rebuild_given_up_on_still_ends_ready() {
        let records = mem_store().await;
        let sidecar = AiSessionDatabase::in_memory().await.unwrap();
        let msg = message_of("kept", "k1");
        records.push(&msg).await.unwrap();
        let capture = AiHarnessSessionCapture::open(
            records,
            sidecar.clone(),
            false,
            ToolCapture::Names,
            CapturePolicy::default(),
            BlockingPool::new(NonZeroUsize::MIN),
            #[cfg(feature = "octavo")]
            Arc::new(Octavo::nop()),
        );
        assert!(capture.ready().await);

        // The rebuild waits for capture's lock, and is given up on there.
        let local = sidecar.lock_local_projection().await;
        let wait = Duration::from_millis(50);
        assert!(tokio::time::timeout(wait, capture.rebuild()).await.is_err());
        let mut state = capture.state.clone();
        state.wait_for(|state| *state == StoreState::Recovering).await.unwrap();
        drop(local);
        let ready = tokio::time::timeout(Duration::from_secs(10), capture.ready());
        assert!(ready.await.expect("the rebuild never ended"));
        assert!(sidecar.contains_message(&msg.session, &msg.source_id).await.unwrap());
    }

    /// A rebuild whose replay fails after emptying the sidecar leaves it missing persisted
    /// messages: capture must not trust its dedup gate then. A line already in the record store is
    /// refused rather than pushed again, and its transcript is not checkpointed past, until a
    /// rebuild succeeds -- which then finds it projected.
    #[rstest]
    #[tokio::test]
    async fn a_failed_rebuild_refuses_capture_until_a_rebuild_succeeds() {
        use atuin_common::harnesstools::session::{Checkpoint, SessionId};

        use super::engine::store as capture_rows;
        use super::message_enricher::MessageEnricher;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let store = SqliteStore::in_memory(NOP_STORE_TIMEOUT).await.unwrap();
        let records = AiSessionStore::builder()
            .store(store.clone())
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .key(Key::generate())
            .build();
        let sidecar = AiSessionDatabase::open(&path).await.unwrap();
        let msg = message_of("kept", "k1");
        records.push(&msg).await.unwrap();
        let capture = AiHarnessSessionCapture::open(
            records,
            sidecar.clone(),
            false,
            ToolCapture::Names,
            CapturePolicy::default(),
            BlockingPool::new(NonZeroUsize::MIN),
            #[cfg(feature = "octavo")]
            Arc::new(Octavo::nop()),
        );
        assert!(capture.ready().await);
        let stored = async || store.all_tagged(&RecordTag::AiSession).await.unwrap().len();

        // The rebuild empties the sidecar, then its replay fails.
        let fault =
            atuin_common::db::sqlite::Sqlite::builder(path.as_os_str()).open().await.unwrap();
        atuin_common::db::query(
            "CREATE TRIGGER fail_write BEFORE INSERT ON messages BEGIN SELECT RAISE(FAIL, \
             'injected failure'); END",
        )
        .execute(fault.pool())
        .await
        .unwrap();
        capture.rebuild().await.unwrap();
        assert!(!capture.ready().await, "the replay failed");
        assert!(!sidecar.contains_message(&msg.session, &msg.source_id).await.unwrap());

        // Capture is refused, and pushes nothing.
        assert!(matches!(capture.sink.append(msg.clone()).await, Err(AppendError::Unavailable)));
        assert_eq!(stored().await, 1, "the persisted message was not pushed again");

        // The listener holds the line, unpushed and not checkpointed past.
        let session = SessionId::from("kept".to_owned());
        let enricher = MessageEnricher::new(HarnessKind::ClaudeCode);
        let handle = enricher.handle(&session);
        assert_eq!(handle, msg.session);
        let checkpoint = Checkpoint {
            at: 40,
            digest: 7,
            generation: 0,
        };
        let listener = tokio::spawn({
            let (sink, msg) = (capture.sink.clone(), msg.clone());
            async move {
                let mut stuck = std::collections::HashSet::new();
                let mut held = std::collections::HashMap::new();
                capture_rows(
                    &sink,
                    &enricher,
                    &mut stuck,
                    &mut held,
                    &session,
                    vec![msg],
                    checkpoint,
                )
                .await;
                stuck
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!listener.is_finished(), "capture pauses while the store is unavailable");
        assert_eq!(stored().await, 1);
        assert_eq!(sidecar.checkpoint(&handle).await.unwrap(), None, "no checkpoint past it");

        // A rebuild that succeeds makes the store ready again: the held line is captured as the
        // duplicate it is, and checkpointed past.
        atuin_common::db::query("DROP TRIGGER fail_write").execute(fault.pool()).await.unwrap();
        capture.rebuild().await.unwrap();
        assert!(capture.ready().await);
        let stuck = tokio::time::timeout(Duration::from_secs(10), listener).await;
        assert!(stuck.expect("capture never resumed").unwrap().is_empty());
        assert_eq!(sidecar.checkpoint(&handle).await.unwrap(), Some(checkpoint));
        assert_eq!(capture.sink.append(msg).await.unwrap(), Appended::Duplicate);
        assert_eq!(stored().await, 1, "nothing was pushed twice");
    }

    /// Rewrite `host`'s ai-session records in `store`: each comes back at its index under a new
    /// record id, as when the series is reset and pushed again. A reprojection finds it rewritten
    /// under its watermark.
    async fn rewrite_series(store: &SqliteStore, key: &Key, host: HostId) {
        for record in store.all_tagged(&RecordTag::AiSession).await.unwrap() {
            if record.host.id != host {
                continue;
            }
            let rewritten = atuin_domain::record::Record {
                id: RecordId(atuin_common::utils::uuid_v7()),
                ..record.decrypt(key).unwrap()
            };
            store.delete(record.id).await.unwrap();
            store.push(&rewritten.encrypt(key)).await.unwrap();
        }
    }

    /// Watches a wipe: the store's state, and whether the sidecar still held a line, as the wipe
    /// takes capture's lock; then holds the coordinator after the wipe until released.
    #[derive(Debug)]
    struct HoldAfterWipe {
        watched: std::sync::OnceLock<(watch::Receiver<StoreState>, AiSessionDatabase, Message)>,
        /// What the wipe saw under capture's lock: the state, and whether the line was there.
        seen: parking_lot::Mutex<Vec<(StoreState, bool)>>,
        reached: tokio::sync::Semaphore,
        released: tokio::sync::Semaphore,
    }

    impl Default for HoldAfterWipe {
        fn default() -> Self {
            Self {
                watched: std::sync::OnceLock::new(),
                seen: parking_lot::Mutex::default(),
                reached: tokio::sync::Semaphore::new(0),
                released: tokio::sync::Semaphore::new(0),
            }
        }
    }

    impl hooks::Hooks for HoldAfterWipe {
        fn at(&self, point: hooks::Point) -> futures::future::BoxFuture<'_, hooks::Fault> {
            Box::pin(async move {
                match point {
                    hooks::Point::WipeLocked => {
                        if let Some((state, sidecar, msg)) = self.watched.get() {
                            let held = sidecar.contains_message(&msg.session, &msg.source_id).await;
                            self.seen.lock().push((*state.borrow(), held.unwrap()));
                        }
                    }
                    hooks::Point::AfterWipe => {
                        self.reached.add_permits(1);
                        self.released.acquire().await.unwrap().forget();
                    }
                    _ => {}
                }
                hooks::Fault::None
            })
        }
    }

    /// This host's record series rewritten under its watermark, found by the sync worker while
    /// the store is ready: what it projected is forgotten by the coordinator, as a rebuild. So
    /// capture is held off before anything is deleted, and a capture of a line already
    /// persisted waits for the replay, then finds it projected, rather than check the sidecar
    /// missing it and push it again.
    #[rstest]
    #[tokio::test]
    async fn a_local_series_rewritten_while_ready_holds_capture_off() {
        let store = SqliteStore::in_memory(NOP_STORE_TIMEOUT).await.unwrap();
        let (key, host) = (Key::generate(), HostId(atuin_common::utils::uuid_v7()));
        let records =
            AiSessionStore::builder().store(store.clone()).host_id(host).key(key.clone()).build();
        let sidecar = AiSessionDatabase::in_memory().await.unwrap();
        let msg = message_of("kept", "k1");
        records.push(&msg).await.unwrap();
        let hooks = Arc::new(HoldAfterWipe::default());
        let capture = AiHarnessSessionCapture::open_with(
            records.clone(),
            sidecar.clone(),
            false,
            ToolCapture::Names,
            CapturePolicy::default(),
            BlockingPool::new(NonZeroUsize::MIN),
            #[cfg(feature = "octavo")]
            Arc::new(Octavo::nop()),
            Some(hooks.clone() as Arc<dyn hooks::Hooks>),
        );
        assert!(capture.ready().await);
        hooks.watched.set((capture.state.clone(), sidecar.clone(), msg.clone())).unwrap();
        let projected = || sidecar.contains_message(&msg.session, &msg.source_id);

        rewrite_series(&store, &key, host).await;
        let projector = capture.recovery().spawn_projector(records, sidecar.clone());
        projector.send(()).unwrap();
        let reached = tokio::time::timeout(Duration::from_secs(10), hooks.reached.acquire());
        reached.await.expect("the sync worker never had it forgotten").unwrap().forget();

        assert_eq!(
            *hooks.seen.lock(),
            [(StoreState::Recovering, true)],
            "recovering before anything was deleted"
        );
        assert!(capture.is_recovering());
        assert!(!projected().await.unwrap(), "forgotten");
        let again = tokio::spawn({
            let (sink, msg) = (capture.sink.clone(), msg.clone());
            async move { sink.append(msg).await.unwrap() }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!again.is_finished(), "capture waits for the replay");

        hooks.released.add_permits(1);
        let again = tokio::time::timeout(Duration::from_secs(10), again).await;
        assert_eq!(again.expect("capture never resumed").unwrap(), Appended::Duplicate);
        assert!(capture.ready().await);
        assert!(projected().await.unwrap());
        let stored = store.all_tagged(&RecordTag::AiSession).await.unwrap();
        assert_eq!(stored.len(), 1, "nothing was pushed twice");
    }

    /// Counts the replays that gave up, invalidated pass after pass, and has the coordinator
    /// back off between them for a short while.
    #[derive(Debug, Default)]
    struct CountIncomplete {
        incomplete: std::sync::atomic::AtomicUsize,
    }

    impl hooks::Hooks for CountIncomplete {
        fn at(&self, point: hooks::Point) -> futures::future::BoxFuture<'_, hooks::Fault> {
            if point == hooks::Point::ReplayIncomplete {
                self.incomplete.fetch_add(1, Ordering::SeqCst);
            }
            Box::pin(async { hooks::Fault::None })
        }

        fn backoff(&self) -> recovery::Backoff {
            recovery::Backoff {
                first: Duration::from_millis(5),
                max: Duration::from_millis(40),
            }
        }
    }

    /// A replay whose reprojection keeps being invalidated, pass after pass, until it gives up is
    /// replayed again and again, backing off between them, for as long as the invalidations last:
    /// the store stays recovering meanwhile (never ready with the sidecar possibly missing
    /// records, nor unavailable, which at startup would last until restart), and capture waits.
    /// Once they stop, the store is ready.
    #[rstest]
    #[tokio::test]
    async fn an_invalidation_storm_keeps_the_store_recovering_until_it_stops(
        #[values(false, true)] at_startup: bool,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let store = SqliteStore::in_memory(NOP_STORE_TIMEOUT).await.unwrap();
        let records = AiSessionStore::builder()
            .store(store.clone())
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .key(Key::generate())
            .build();
        let sidecar = AiSessionDatabase::open(&path).await.unwrap();
        let msg = message_of("kept", "k1");
        records.push(&msg).await.unwrap();
        // Every watermark move fails, as when an invalidation lands in the middle of each pass.
        let fault =
            atuin_common::db::sqlite::Sqlite::builder(path.as_os_str()).open().await.unwrap();
        let invalidate = async || {
            atuin_common::db::query(
                "CREATE TRIGGER invalidate BEFORE INSERT ON reproject_watermark BEGIN SELECT \
                 RAISE(IGNORE); END",
            )
            .execute(fault.pool())
            .await
            .unwrap();
        };
        if at_startup {
            invalidate().await;
        }
        let hooks = Arc::new(CountIncomplete::default());
        let capture = AiHarnessSessionCapture::open_with(
            records,
            sidecar.clone(),
            false,
            ToolCapture::Names,
            CapturePolicy::default(),
            BlockingPool::new(NonZeroUsize::MIN),
            #[cfg(feature = "octavo")]
            Arc::new(Octavo::nop()),
            Some(hooks.clone() as Arc<dyn hooks::Hooks>),
        );
        if !at_startup {
            assert!(capture.ready().await);
            invalidate().await;
            capture.rebuild().await.unwrap();
        }
        let again = tokio::spawn({
            let (sink, msg) = (capture.sink.clone(), msg.clone());
            async move { sink.append(msg).await.unwrap() }
        });

        // Recovering throughout the storm, however many replays it makes give up.
        let mut state = capture.state.clone();
        let storm = tokio::time::timeout(
            Duration::from_secs(10),
            state.wait_for(|state| *state != StoreState::Recovering),
        );
        let stormed = async {
            while hooks.incomplete.load(Ordering::SeqCst) < 5 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            settled = storm => panic!("settled during the storm: {:?}", settled.map(|s| *s.unwrap())),
            () = stormed => {}
        }
        assert!(capture.is_recovering());
        assert!(!again.is_finished(), "capture waits out the storm");

        atuin_common::db::query("DROP TRIGGER invalidate").execute(fault.pool()).await.unwrap();
        let ready = tokio::time::timeout(Duration::from_secs(10), capture.ready());
        assert!(ready.await.expect("never settled"), "ready once the storm is over");
        let again = tokio::time::timeout(Duration::from_secs(10), again).await;
        assert_eq!(again.expect("capture never resumed").unwrap(), Appended::Duplicate);
        let stored = store.all_tagged(&RecordTag::AiSession).await.unwrap();
        assert_eq!(stored.len(), 1, "nothing was pushed twice");
    }

    /// After a failed startup recovery, capture never started and the store stays unavailable
    /// until restart: a rebuild is refused.
    #[rstest]
    #[tokio::test]
    async fn a_failed_startup_recovery_refuses_rebuilds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let records = mem_store().await;
        let sidecar = AiSessionDatabase::open(&path).await.unwrap();
        let msg = message_of("kept", "k1");
        records.push(&msg).await.unwrap();
        let fault =
            atuin_common::db::sqlite::Sqlite::builder(path.as_os_str()).open().await.unwrap();
        atuin_common::db::query(
            "CREATE TRIGGER fail_write BEFORE INSERT ON messages BEGIN SELECT RAISE(FAIL, \
             'injected failure'); END",
        )
        .execute(fault.pool())
        .await
        .unwrap();
        let capture = AiHarnessSessionCapture::open(
            records,
            sidecar,
            false,
            ToolCapture::Names,
            CapturePolicy::default(),
            BlockingPool::new(NonZeroUsize::MIN),
            #[cfg(feature = "octavo")]
            Arc::new(Octavo::nop()),
        );
        assert!(!capture.ready().await);
        assert!(matches!(capture.sink.append(msg).await, Err(AppendError::Unavailable)));
        assert!(matches!(capture.rebuild().await, Err(RebuildError::Unavailable)));
        assert!(!capture.is_available());
    }

    /// Recovery replays only what the sidecar has not projected yet, and reports how far it got.
    #[rstest]
    #[tokio::test]
    async fn recovery_is_incremental_and_reports_progress() {
        let records = mem_store().await;
        let sidecar = AiSessionDatabase::in_memory().await.unwrap();
        for source in ["a", "b", "c"] {
            records.push(&call_message(source, source, 1, None)).await.unwrap();
        }
        let open = || {
            AiHarnessSessionCapture::open(
                records.clone(),
                sidecar.clone(),
                false,
                ToolCapture::Names,
                CapturePolicy::default(),
                BlockingPool::new(NonZeroUsize::MIN),
                #[cfg(feature = "octavo")]
                Arc::new(Octavo::nop()),
            )
        };

        let first = open();
        assert!(first.ready().await);
        assert_eq!(first.recovery_progress(), (3, 3), "a fresh sidecar replays everything");
        drop(first);

        let again = open();
        assert!(again.ready().await);
        assert_eq!(again.recovery_progress(), (0, 0), "nothing new to replay");
    }

    #[rstest]
    #[tokio::test]
    async fn concurrent_rows_of_one_call_count_usage_once() {
        let records = mem_store().await;
        let sink = Sink::new(records.clone(), AiSessionDatabase::in_memory().await.unwrap());
        let first = call_message("first", "call", 100, Some(42));
        let second = call_message("second", "call", 100, Some(42));
        let (a, b) = tokio::join!(sink.append(first), sink.append(second));
        a.unwrap();
        b.unwrap();
        let rebuilt = AiSessionDatabase::in_memory().await.unwrap();
        records.build(&rebuilt).await.unwrap();
        assert_eq!(charged(&rebuilt).await, (100, 42));
    }

    /// Reasoning is usage: a call's thinking tokens count once at the most any of its rows
    /// reported (a thinking line can carry the call's opening usage, a later line the final
    /// count), however its rows interleave with another call's. Markers stay presence markers,
    /// labelled from their own row's usage.
    #[rstest]
    #[tokio::test]
    async fn split_and_interleaved_calls_count_reasoning_once() {
        use futures::TryStreamExt;
        let sink = Sink::new(mem_store().await, AiSessionDatabase::in_memory().await.unwrap());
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
        assert_eq!(charged(&sink.sidecar).await, (1049, 227));
        let markers: Vec<(Vec<Content>, Option<u64>)> = sink
            .sidecar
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
        let sink = Sink::new(mem_store().await, AiSessionDatabase::in_memory().await.unwrap());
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
        let raw = SqliteStore::in_memory(NOP_STORE_TIMEOUT).await.unwrap();
        let records = AiSessionStore::builder()
            .store(raw.clone())
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .key(Key::generate())
            .build();
        let sink = Sink::new(records, AiSessionDatabase::in_memory().await.unwrap());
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
        assert_eq!(raw.all_tagged(&RecordTag::AiSession).await.unwrap().len(), 1);
        let messages: Vec<Message> =
            sink.sidecar.messages(&sample_handle()).map(Result::unwrap).collect().await;
        assert_eq!(messages.len(), 1);
        assert!(
            matches!(messages[0].content.as_slice(), [Content::ToolUse(u)] if u.input.is_null())
        );
    }

    #[rstest]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_appends_of_one_message_write_a_single_record() {
        let raw = SqliteStore::in_memory(NOP_STORE_TIMEOUT).await.unwrap();
        let records = AiSessionStore::builder()
            .store(raw.clone())
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .key(Key::generate())
            .build();
        let sink = Arc::new(Sink::new(records, AiSessionDatabase::in_memory().await.unwrap()));

        let outcomes = futures::future::join_all((0..8).map(|_| {
            let sink = Arc::clone(&sink);
            let msg = sample_message();
            async move { sink.append(msg).await.unwrap() }
        }))
        .await;

        assert_eq!(outcomes.iter().filter(|a| matches!(a, Appended::New)).count(), 1);
        assert_eq!(raw.all_tagged(&RecordTag::AiSession).await.unwrap().len(), 1);
        assert_eq!(
            sink.sidecar.get_session(&sample_handle()).await.unwrap().unwrap().message_count,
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

    /// A capture dropped once its push is stored (as the import RPC drops its stream, appends in
    /// flight and all, when its client disconnects) still projects its record: captured again,
    /// under a new record id as a re-read captures it, the line is a duplicate, stored once.
    ///
    /// The append is polled by hand, only once woken, and dropped as soon as a second handle on
    /// the record store sees its record, without being polled again. Were the dedup check, push
    /// and projection run in the caller's future, it would then be dropped between its push and
    /// its projection every time (the wake that tells the push is done comes once it is stored),
    /// leaving the record neither projected nor pending; the next capture of the line would push
    /// it again.
    #[rstest]
    #[tokio::test]
    async fn an_append_dropped_once_pushed_is_not_pushed_again() {
        use std::future::Future;
        use std::task::{Context, Poll, Waker};

        const ITERATIONS: usize = 50;
        let raw = SqliteStore::in_memory(NOP_STORE_TIMEOUT).await.unwrap();
        let records = AiSessionStore::builder()
            .store(raw.clone())
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .key(Key::generate())
            .build();
        let sink = Sink::new(records, AiSessionDatabase::in_memory().await.unwrap());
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
            let stored = raw.all_tagged(&RecordTag::AiSession).await.unwrap();
            assert_eq!(stored.len(), i + 1, "iteration {i}: the line pushed twice");
        }
        assert!(dropped > ITERATIONS / 2, "only {dropped} appends dropped once pushed");
        let session = sink.sidecar.get_session(&message_of("dropped", "").session).await;
        assert_eq!(session.unwrap().unwrap().message_count, ITERATIONS as u64);
    }

    /// The next capture must repair a deletion interrupted between the two commits. A pending
    /// deletion whose record never reached disk must leave the session alone.
    #[rstest]
    #[tokio::test]
    async fn capture_repairs_an_interrupted_deletion(#[values(false, true)] committed: bool) {
        let sink = Sink::new(mem_store().await, AiSessionDatabase::in_memory().await.unwrap());
        let msg = message_of("interrupted", "first");
        assert_eq!(sink.append(msg.clone()).await.unwrap(), Appended::New);
        let deletion = ThreadDeletion::Threads(vec![msg.session.clone()]);
        let id = RecordId(atuin_common::utils::uuid_v7());
        if committed {
            sink.records.push_deletion(id, &deletion).await.unwrap();
        }
        *sink.pending_projection.lock().await = PendingProjection::Deletion(id, deletion);
        let result = sink.append(message_of("interrupted", "next")).await.unwrap();
        let visible = sink.sidecar.get_session(&msg.session).await.unwrap();
        if committed {
            assert_eq!(result, Appended::Duplicate);
            assert!(visible.is_none());
        } else {
            assert_eq!(result, Appended::New);
            assert_eq!(visible.unwrap().message_count, 2);
        }
    }

    /// Panics a capture before its push, or once pushed before projecting, as the test says.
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

    /// A capture that panics leaves capture's locks usable and the line stored once. Its record
    /// is left pending either way: pushed, the next capture's repair projects it, and the line
    /// is then a duplicate; not pushed yet, the repair finds it missing from the record store and
    /// drops it, and the next capture pushes the line.
    #[rstest]
    #[case::before_its_push(hooks::Point::CapturePushing, Appended::New)]
    #[case::once_pushed(hooks::Point::CapturePushed, Appended::Duplicate)]
    #[tokio::test]
    async fn a_capture_that_panics_leaves_the_line_stored_once(
        #[case] at: hooks::Point,
        #[case] again: Appended,
    ) {
        let raw = SqliteStore::in_memory(NOP_STORE_TIMEOUT).await.unwrap();
        let records = AiSessionStore::builder()
            .store(raw.clone())
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .key(Key::generate())
            .build();
        let mut sink = Sink::new(records, AiSessionDatabase::in_memory().await.unwrap());
        let msg = message_of("panicked", "m");
        sink.hooks = Some(Arc::new(PanicCapture(at)));
        assert!(matches!(sink.append(msg.clone()).await, Err(AppendError::Aborted)));
        sink.hooks = None;

        let mut retry = msg.clone();
        retry.id = RecordId(atuin_common::utils::uuid_v7());
        let appended = tokio::time::timeout(Duration::from_secs(10), sink.append(retry));
        assert_eq!(appended.await.expect("capture's locks left held").unwrap(), again);
        assert_eq!(raw.all_tagged(&RecordTag::AiSession).await.unwrap().len(), 1);
        let row = sink.sidecar.get_session(&msg.session).await.unwrap().unwrap();
        assert_eq!(row.message_count, 1);
    }
}

/// The capture pipeline end to end: harness lines through the enricher, the sink and the
/// sidecar, including usage accounting across sessions and daemon restarts.
#[cfg(test)]
mod pipeline_tests {
    use atuin_client::ai_session::HarnessSession;
    use atuin_common::harnesstools::session::{AnyMessage, SessionId};
    use atuin_common::path::PathBufExt as _;
    use rstest::{fixture, rstest};

    use super::engine::{Start, warm};
    use super::message_enricher::MessageEnricher;
    use super::*;

    #[fixture]
    async fn sink() -> Sink {
        let store = SqliteStore::in_memory(NOP_STORE_TIMEOUT).await.unwrap();
        let records = AiSessionStore::builder()
            .store(store)
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .key(Key::generate())
            .build();
        Sink::new(records, AiSessionDatabase::in_memory().await.unwrap())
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
        sink.sidecar.get_session(handle).await.unwrap().unwrap().usage.output.unwrap()
    }

    /// Output tokens of every session, in the live sidecar and in one rebuilt from the synced
    /// records: the two must agree.
    async fn outputs(sink: &Sink) -> std::collections::BTreeMap<String, u64> {
        let collect = |sessions: Vec<Session>| {
            sessions
                .into_iter()
                .map(|s| (s.handle.session.to_string(), s.usage.output.unwrap()))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let live = collect(sink.sidecar.list_sessions(&SessionFilter::default()).await.unwrap());
        let rebuilt = AiSessionDatabase::in_memory().await.unwrap();
        sink.records.build(&rebuilt).await.unwrap();
        assert_eq!(
            collect(rebuilt.list_sessions(&SessionFilter::default()).await.unwrap()),
            live,
            "rebuild agrees"
        );
        // So does a startup reprojection over the live sidecar, which replays what it holds.
        sink.records.reproject(&sink.sidecar).await.unwrap();
        assert_eq!(
            collect(sink.sidecar.list_sessions(&SessionFilter::default()).await.unwrap()),
            live,
            "replay agrees"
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
            .sidecar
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
            sink.sidecar.get_session(&handle).await.unwrap().unwrap().message_count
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

    /// A facade over a fresh in-memory store, ready, holding a Codex session `s1` of two
    /// identical id-less prompts (ordinals 0 and 1); and its record store.
    async fn two_prompts() -> (AiHarnessSessionCapture, SqliteStore) {
        two_prompts_with(None).await
    }

    /// [`two_prompts`], with test hooks.
    async fn two_prompts_with(
        hooks: Option<Arc<dyn hooks::Hooks>>,
    ) -> (AiHarnessSessionCapture, SqliteStore) {
        let store = SqliteStore::in_memory(NOP_STORE_TIMEOUT).await.unwrap();
        let records = AiSessionStore::builder()
            .store(store.clone())
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .key(Key::generate())
            .build();
        let sidecar = AiSessionDatabase::in_memory().await.unwrap();
        let capture = AiHarnessSessionCapture::open_with(
            records,
            sidecar,
            false,
            ToolCapture::Names,
            CapturePolicy::default(),
            BlockingPool::new(NonZeroUsize::MIN),
            #[cfg(feature = "octavo")]
            Arc::new(Octavo::nop()),
            hooks,
        );
        assert!(capture.ready().await);
        let mut first = MessageEnricher::new(HarnessKind::Codex);
        let twice = [continue_prompt(), continue_prompt()];
        let outcomes = capture_all(&capture.sink, &mut first, &sid("s1"), &twice).await;
        assert_eq!(outcomes, vec![Appended::New, Appended::New]);
        (capture, store)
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
        let row = capture.sink.sidecar.get_session(&handle).await.unwrap().unwrap();
        assert_eq!(row.message_count, 3);
        let stored = store.all_tagged(&atuin_domain::record::RecordTag::AiSession).await.unwrap();
        assert_eq!(stored.len(), 3, "each line pushed once");
    }

    /// A transcript resumed while a rebuild has emptied the sidecar and not replayed it yet: its
    /// warm-up waits for the replay, rather than read a sidecar missing the session's rows,
    /// which would count the identical prompts from ordinal 0 again and have the next one taken
    /// for a duplicate of the first, and dropped.
    ///
    /// The replay refills the sidecar without a new generation, so the generation a warm-up read
    /// at is the one capture finds under its lock once the store is ready: a check of the
    /// generation alone would not tell this warm-up was stale.
    #[rstest]
    #[tokio::test]
    async fn a_session_resumed_during_a_rebuild_is_warmed_once_replayed() {
        let (capture, store) = two_prompts().await;
        let replay = capture.sink.sidecar.lock_reprojection().await;
        capture.rebuild().await.unwrap();
        let wiped = capture.sink.sidecar.projection_generation().await.unwrap();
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

        drop(replay);
        let warmed = tokio::time::timeout(Duration::from_secs(10), warming).await;
        let enricher = warmed.expect("the warm-up never ended").unwrap();
        assert!(capture.ready().await);
        let generation = capture.sink.sidecar.projection_generation().await.unwrap();
        assert_eq!(generation, wiped, "the replay refilled the sidecar in the wipe's generation");
        third_prompt_is_stored(&capture, &store, enricher).await;
        assert!(!early, "the warm-up waits for the replay");
    }

    /// A wipe landing between a warm-up and the capture after it (the rebuild done by then, or
    /// still replaying while capture waits) leaves the warmed bookkeeping right: the replay
    /// restores every row it was warmed from.
    #[rstest]
    #[tokio::test]
    async fn a_wipe_between_warm_up_and_capture_keeps_the_ordinals(
        #[values(false, true)] replaying: bool,
    ) {
        let (capture, store) = two_prompts().await;
        let enricher = resumed(&capture.sink, HarnessKind::Codex, &sid("s1")).await;
        let replay = capture.sink.sidecar.lock_reprojection().await;
        capture.rebuild().await.unwrap();
        if replaying {
            let released = async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                drop(replay);
            };
            tokio::join!(third_prompt_is_stored(&capture, &store, enricher), released);
        } else {
            drop(replay);
            assert!(capture.ready().await);
            third_prompt_is_stored(&capture, &store, enricher).await;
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
            Backoff {
                first: Duration::from_millis(1),
                max: Duration::from_millis(10),
            }
        }
    }

    /// A warm-up whose repair or read fails once is retried, not taken from a partial view: a
    /// synthetic-id read taken for none would count the identical prompts from ordinal 0 again,
    /// and the third be taken for a duplicate of the first, and dropped. Warmed so, the
    /// bookkeeping is the same as a warm-up that never failed.
    #[rstest]
    #[tokio::test]
    async fn a_warm_up_whose_read_fails_is_retried(
        #[values(
            hooks::WarmStep::Repair,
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
        let (capture, store) = two_prompts_with(Some(hooks.clone())).await;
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
        let stored = store.all_tagged(&atuin_domain::record::RecordTag::AiSession).await.unwrap();
        assert_eq!(stored.len(), 3, "each line pushed once");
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
        let fork_row = sink.sidecar.get_session(&handle(HarnessKind::Pi, "fork")).await.unwrap();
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
            .sidecar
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
    async fn two_hosts_continuing_a_restored_codex_session_diverge(#[future] sink: Sink) {
        use atuin_common::harnesstools::codex::session::CodexSession;
        use atuin_common::harnesstools::session::{Checkpoint, Session as _};
        use futures::TryStreamExt;

        let a = sink.await;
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
        let records = AiSessionStore::builder()
            .store(SqliteStore::in_memory(NOP_STORE_TIMEOUT).await.unwrap())
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .key(Key::generate())
            .build();
        let b = Sink::new(records, a.sidecar.clone());
        let handle = handle(HarnessKind::Codex, id);
        let session = a.sidecar.rehydrate_session(&handle, "/elsewhere".into()).await;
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
            let sidecar = a.sidecar.clone();
            let handle = handle.clone();
            let row = row.to_owned();
            async move {
                let rows: Vec<Message> = sidecar.messages(&handle).try_collect().await.unwrap();
                let row = rows.into_iter().find(|m| m.source_id.as_ref() == row).unwrap();
                row.parent_source_id.map(String::from)
            }
        };
        assert_eq!(parent("msg_r1").await.as_deref(), Some("msg_p1"));
        assert_eq!(parent("msg_b2").await.as_deref(), Some("msg_r1"));
        assert_eq!(parent("msg_b3").await.as_deref(), Some("msg_b2"));
        assert_eq!(parent("msg_a2").await.as_deref(), Some("msg_r1"));

        let analysis = a.sidecar.analyse(&handle).await.unwrap();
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
