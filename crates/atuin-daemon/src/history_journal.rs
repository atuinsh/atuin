//! Exposes logic for managing the lifecycle of commands.
//!
//! The core structure is [`HistoryJournal`]. The [`HistoryJournal`] handles the creation and
//! termination of new commands.
//!
//! When users run new commands in the client, the client sends requests to the GRPC server. The
//! [`crate::grpc::HistoryService`] then "forwards" the request down into [`HistoryJournal`] --
//! requesting the start of a new shell command.
//!
//! The [`HistoryJournal`] is responsible for managing the lifecycle of this command. The main
//! entrypoint is [`HistoryJournal::start_cmd`] which marks the beginning of a command. This returns
//! the [`HistoryId`] of the command which has been started, but not finished.
//!
//! ## Commands in flight
//!
//! Commands-in-flight are commands which have been started but are already running. These commands
//! are uniquely identified by their [`HistoryId`].
//!
//! Commands in flight can be terminated in one of three ways:
//!
//!   - [`HistoryJournal::finish`] marks the command as finished, which will create and store a new
//!     history entry.
//!   - [`HistoryJournal::cancel`] cancels the command, disposing of any in-memory resources, but
//!     without the logic of persisting the history entry. This will discard any captured output
//!     too.
//!   - [`HistoryJournal::delete`] deletes a history entry which will dispose of a command, if it is
//!     in flight, announcing the command as "cancelled". This will discard any captured output
//!     too.
//!
//! ## Streaming
//!
//! It is possible to stream events out of [`HistoryJournal`] via [`HistoryJournal::subscribe`]
//! which returns a new [`futures::Stream`] of [`Result<CmdEvent, _>`] events.
//!
//! ## Output Capture
//!
//! When deleting entries from the history journal, we have to be careful to gracefully handle
//! output command capture.
//!
//! A command can be in one of many states:
//!
//!   1. The command is considered "in flight", ie. it has been started but not stopped. In this
//!      case, it will be a member of the `active_cmds` hashmap.
//!   2. The command is considered "settled", ie. it has been stopped and committed into the
//!      database.
//!   3. A command is deleted, ie. it has been added at some point, and has been subsequently
//!      deleted through [`HistoryJournal::delete`].
//!
//! In all of these states, the note that a caller can request a command can have associated output
//! capture enter out-of-band, via [`HistoryJournal::register_command_output`]. This **must** be
//! rejected if the command is deleted.
//!
//! ## Deletion
//!
//! Deletion is handled through [`HistoryJournal::delete`]. This is a potentially long process and
//! requires the following invariants be upheld:
//!
//!   - During deletion, [`HistoryJournal::register_command_output`] requests going in parallel must
//!     be rejected.
//!
//! ## Concurrency
//!
//! Concurrency in this module is quite difficult. Here are the important things to know about:
//!
//!   - [`HistoryJournal::deleting`] is a hashmap which refcounts each history ID which is currently
//!     under the process of deletion. This enables us to reject any command output capture requests
//!     which run in parallel to a deletion.
//!   - [`HistoryJournal::lifecycle_mutex`] is a [sharded
//!     mutex](http://quinnftw.com/sharding-to-reduce-mutex-contention/) which guards [`HistoryId`]s
//!     as they transition between states. _**Note to maintainers**: This sharded mutex **can
//!     deadlock** if you are awaiting a [`HistoryId`], while holding the same or another
//!     [`HistoryId`]. **Always** avoid nesting [`HistoryJournal::lifecycle_mutex`] accesses._
//!
//!     This utility is critical as it prevents parallel [`HistoryJournal::cancel`],
//!     [`HistoryJournal::delete`], [`HistoryJournal::register_command_output`], etc. requests from
//!     stomping over each other and putting us in an inconsistent state.
//!   - [`InFlightCmd::finalization_mutex`] is used to prevent the cancellation of a command as it
//!     is being finalized. It is acquired at the start of [`HistoryJournal::finish`],
//!     [`HistoryJournal::cancel`] and for each in-flight entry deleted during
//!     [`HistoryJournal::delete`].
//!

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use atuin_client::database::Sqlite as HistoryDatabase;
use atuin_client::history::live_changes::LiveHistoryChanges;
use atuin_client::history::store::{
    DeleteBatchError, DeletedLiveRows, HistoryMigrationStats, HistoryStore,
};
use atuin_client::history::{CommandCapture, History, HistoryId};
use atuin_client::legacy_migration::{HistoryMigrationOutcome, LegacyMigrationTask};
use atuin_client::settings::{OutputCapture, Search};
use atuin_client::stores::Stores;
use atuin_common::secrets::files::SensitiveFiles;
use atuin_common::sync::AsyncShardedMutex;
use atuin_domain::caps::{CapClient, PackfileCap};
use atuin_domain::record::{RecordId, RecordIdx};
use dashmap::DashMap;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio_stream::wrappers::BroadcastStream;
use tracing::field::Empty;
use tracing::{Instrument, Span};

use crate::daemon::DaemonHandle;
use crate::output_capture::{CaptureError, GetOutputError, OutputCaptureEngine};
use crate::search::{FrecencyMultipliers, RebuildSettings, SearchIndexSettings, SharedSearchIndex};

/// An event describing a change in the lifecycle of a command.
#[derive(Debug, Clone)]
pub enum CmdEvent {
    /// A command has been started. See [`HistoryJournal::start_cmd`].
    Started(History),
    /// A command has been successfully finished. See [`HistoryJournal::finish`].
    Finished(History),
    /// A command has been cancelled. See [`HistoryJournal::cancel`].
    Cancelled(History),
}

/// Structure returned by [`HistoryJournal::finish`] which encodes the stored record identifier
/// and index.
pub struct FinishedCmd {
    pub history_record_id: RecordId,
    pub history_record_idx: RecordIdx,
}

/// In-flight command state held in [`HistoryJournal::active_cmds`].
#[derive(Debug)]
struct InFlightCmd {
    history: History,
    span: Span,
    /// Suppose that a command is in flight -- `active_cmds` holds an entry for it.
    /// Suppose two requests come concurrently -- finish the command and delete the command.
    ///
    /// ```text
    /// finish is supposed to:
    ///   1. x := read(active_cmds, cmd)
    ///      ^--- BORROW (not pop) the command from the shared active_cmds map into the stack.
    ///   2. history_store.push(x).await
    ///      ^--- atomically append the creation record and live history row in `store.db`.
    ///   3. pop(active_cmds, cmd)
    ///      ^--- remove the entry from the active_cmds
    ///
    /// delete is supposed to:
    ///   1. x := pop(active_cmds, cmd)
    ///      ^--- remove the command from the active cmds
    ///       -> Some(x) means that the command was in-flight, in which case we're good to go
    ///       -> None means that the command was already persisted by finish:3
    ///          which means we need to do history_store.delete_batch([id])
    /// ```
    ///
    /// BUT! What might happen is that _while_ we're finishing a command (ie. between finish:1 and
    /// finish:3), we get a delete. The delete sees that pop(active_cmds, cmd) is Some, and it pops
    /// it and then exits, thinking that there is nothing else to handle there. But guess what --
    /// the data is just about to be inserted.
    ///
    /// Really, we need a critical section between finish:1-3 and delete:1.
    finalization_mutex: Arc<tokio::sync::Mutex<()>>,
}

/// Increments each id's entry in [`HistoryJournal::deleting`] on creation and decrements it on
/// drop, so `deleting[id] > 0` for exactly as long as some [`HistoryJournal::delete`] is running
/// against `id`.
struct DeletingGuard<'s, 'i> {
    deleting: &'s DashMap<HistoryId, usize>,
    ids: &'i [HistoryId],
    marked: usize,
}

impl Drop for DeletingGuard<'_, '_> {
    fn drop(&mut self) {
        for id in &self.ids[..self.marked] {
            self.deleting.remove_if_mut(id, |_, count| {
                *count -= 1;
                *count == 0
            });
        }
    }
}

/// Registry of in-flight commands which performs output capture, management, storage and retrieval.
#[derive(Debug)]
pub struct HistoryJournal {
    /// Capabilities client used for packing.
    ///
    /// TODO(markovejnovic): This probably shouldn't be injected in [`HistoryJournal`]. Perhaps a
    /// better option is to have a type "`Packer`" which is the type we inject, rather than this
    /// `caps` field.
    caps: Arc<CapClient>,

    /// Store backing both history records and live history rows in `store.db`.
    history_store: HistoryStore,

    /// Read handle over the live history in `store.db`.
    history_db: HistoryDatabase,

    /// Map which holds all commands which are considered to be in flight.
    ///
    /// An "in-flight" command is a command which has been started, but we're still waiting for it
    /// to be completed.
    active_cmds: DashMap<HistoryId, InFlightCmd>,

    /// We hold a reference to the search index which allows us to add a new history record into it.
    search_index: Arc<SharedSearchIndex>,

    /// Channel used to broadcast command events to other threads. See [`CmdEvent`] and
    /// [`Self::subscribe`].
    broadcast: broadcast::Sender<CmdEvent>,

    /// Durable store for captured command output.
    output_capture: OutputCaptureEngine,

    /// Ids a [`Self::delete`] is currently tearing down, reference-counted across concurrent
    /// deletes. [`Self::register_command_output`] refuses these, so no capture can land between a
    /// delete's output removal and its record removal.
    deleting: DashMap<HistoryId, usize>,

    /// Serialises the lifecycle check + write in [`Self::register_command_output`] against the
    /// marking in [`Self::delete`] and the teardown in [`Self::cancel`], one shard per history id.
    ///
    /// Please see the [moduledoc](self) for a (hopefully better) explanation.
    lifecycle_mutex: AsyncShardedMutex<HistoryId>,
}

/// The task of [`HistoryJournal::reload_after_migration`], which stops when it's dropped.
#[derive(Debug)]
pub struct MigrationReload {
    task: JoinHandle<()>,
}

impl Drop for MigrationReload {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Errors returned by [`HistoryJournal::finish`].
#[derive(Debug, thiserror::Error)]
pub enum CmdFinishError {
    #[error("command {0} is not in flight")]
    NotFound(HistoryId),
    #[error("storing into history store failed: {0}")]
    HistoryStoreFailed(eyre::Report),
}

/// Errors returned by [`HistoryJournal::delete`].
#[derive(Debug, thiserror::Error)]
pub enum CmdDeleteError {
    #[error("deleting from history store failed: {0}")]
    HistoryStoreFailed(eyre::Report),
}

/// The `settings` callback of a search index rebuild that applies `search_settings`. See
/// [`SharedSearchIndex::rebuild`].
fn index_settings(
    search_settings: &Search,
) -> impl Fn(RebuildSettings<'_>) -> Option<SearchIndexSettings> {
    let frecency_multipliers = FrecencyMultipliers::from(search_settings);
    move |settings| {
        Some(SearchIndexSettings {
            frecency_multipliers,
            ..settings.latest.clone()
        })
    }
}

/// Errors returned by [`HistoryJournal::rebuild`].
#[derive(Debug, thiserror::Error)]
pub enum CmdRebuildError {
    #[error("rebuilding history db from store failed: {0}")]
    HistoryStoreFailed(eyre::Report),
}

/// Errors returned by [`HistoryJournal::cancel`].
#[derive(Debug, thiserror::Error)]
pub enum CmdCancelError {
    #[error("command {0} is not in flight")]
    NotFound(HistoryId),
}

/// Errors returned by [`HistoryJournal::register_command_output`].
#[derive(Debug, thiserror::Error)]
pub enum RegisterOutputError {
    #[error("command {0} is neither in flight nor persisted; refusing its output")]
    NotLive(HistoryId),
    #[error("checking the history db failed: {0}")]
    HistoryDbFailed(eyre::Report),
    #[error(transparent)]
    Capture(#[from] CaptureError),
}

/// Errors returned by [`HistoryJournal::get`].
#[derive(Debug, thiserror::Error)]
pub enum GetCmdInFlightError {
    #[error("command {0} is not in flight")]
    NotFound(HistoryId),
}

impl HistoryJournal {
    /// Create a new command registry that stores history in `stores` and attributes the commands
    /// that it finishes to this machine.
    pub fn new(
        caps: Arc<CapClient>,
        stores: &Stores,
        search_index: Arc<SharedSearchIndex>,
        output_capture: OutputCaptureEngine,
    ) -> Self {
        const DEFAULT_LIFECYCLE_SHARDS: NonZeroUsize = NonZeroUsize::new(64).unwrap();

        let history_store = stores.history();
        let history_db = stores.history_db();
        let (broadcast, _) = broadcast::channel(128);
        Self {
            caps,
            history_store,
            history_db,
            active_cmds: DashMap::new(),
            search_index,
            broadcast,
            output_capture,
            deleting: DashMap::new(),
            lifecycle_mutex: AsyncShardedMutex::new(DEFAULT_LIFECYCLE_SHARDS),
        }
    }

    /// Notify the registry that a command has been started.
    ///
    /// Returns the [`HistoryId`] identifying the in-flight command, which is later used to
    /// [`HistoryJournal::finish`] or [`HistoryJournal::cancel`] it.
    #[must_use]
    pub fn start_cmd(&self, history: History) -> HistoryId {
        let id = history.id;

        let span = tracing::trace_span!(
            "command",
            history_id = %id,
            command = %history.command,
            exit_code = Empty,
            duration = Empty,
        );

        if self.broadcast.receiver_count() > 0 {
            let _ = self.broadcast.send(CmdEvent::Started(history.clone()));
        }

        self.active_cmds.insert(id, InFlightCmd {
            history,
            span,
            finalization_mutex: Arc::new(tokio::sync::Mutex::new(())),
        });
        id
    }

    /// The in-flight command recorded under `history_id`.
    ///
    /// Returns an owned clone, releasing the map's shard lock before returning, so callers never
    /// hold a borrow into the journal across [`HistoryJournal::finish`] / [`HistoryJournal::cancel`].
    pub fn get(&self, history_id: HistoryId) -> Result<History, GetCmdInFlightError> {
        self.active_cmds
            .get(&history_id)
            .map(|cmd| cmd.history.clone())
            .ok_or(GetCmdInFlightError::NotFound(history_id))
    }

    /// Mark a command as finished, persisting it atomically to `store.db` and indexing it.
    ///
    /// `duration` is the measured runtime of the command; callers that don't have one can derive it
    /// from the start timestamp via [`HistoryJournal::get`].
    #[expect(
        clippy::significant_drop_tightening,
        reason = "false positive: the index permit is consumed by add_history right after the push"
    )]
    pub async fn finish(
        &self,
        history_id: HistoryId,
        exit_code: i64,
        duration: Duration,
    ) -> Result<FinishedCmd, CmdFinishError> {
        // Careful! We need to ensure that the finalization_mutex gets guarded _while_ under the
        // dashmap lock.
        //
        // Make sure you read the docs of [`InFlightCmd::finalization_mutex`].
        let mutex = self
            .active_cmds
            .get(&history_id)
            .map(|cmd| cmd.finalization_mutex.clone())
            .ok_or(CmdFinishError::NotFound(history_id))?;
        let lock = mutex.lock().await;

        let (mut history, span) = {
            let cmd =
                self.active_cmds.get(&history_id).ok_or(CmdFinishError::NotFound(history_id))?;
            (cmd.history.clone(), cmd.span.clone())
        };

        history.exit = exit_code;
        history.duration = i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX);
        span.record("exit_code", exit_code);
        span.record("duration", history.duration);

        // Register the entry with any search index rebuild in progress before writing it to
        // `store.db`. The rebuilt index then keeps the entry even if the rebuild's scan misses
        // it. See `AddPermit`.
        let index_permit = self.search_index.begin_add().await;
        index_permit.register([&history]);

        let pushed = match self.history_store.push(&history).instrument(span.clone()).await {
            Ok(pushed) => pushed,
            Err(e) => {
                index_permit.unregister([history_id]);
                drop(index_permit);
                return Err(CmdFinishError::HistoryStoreFailed(e));
            }
        };

        // Add to the search index and drop the entry from `active_cmds` before releasing `lock`,
        // without await points in between, so that a waiting `delete` always sees the persisted row
        // and its indexed entry.
        index_permit.add_history([&history]);
        self.active_cmds.remove(&history_id);
        drop(lock);

        // TODO(markovejnovic): This is a little bit hacked-together. I'm thinking it would be good
        // to have a Packer type for this kind of logic. It can wraps the Caps.
        if let Err(e) = self
            .history_store
            .try_pack(self.caps.get_server::<PackfileCap>().await.ok().flatten())
            .instrument(span)
            .await
        {
            tracing::warn!("packing failed: {e}");
        }

        if self.broadcast.receiver_count() > 0 {
            let _ = self.broadcast.send(CmdEvent::Finished(history));
        }

        Ok(FinishedCmd {
            history_record_id: pushed.record_id,
            history_record_idx: pushed.idx,
        })
    }

    /// Cancel a command, discarding its in-memory state -- and any output captured for it.
    pub async fn cancel(&self, history_id: HistoryId) -> Result<(), CmdCancelError> {
        let _lifecycle = self.lifecycle_mutex.lock(&history_id).await;

        let lock = self
            .active_cmds
            .get(&history_id)
            .map(|cmd| cmd.finalization_mutex.clone())
            .ok_or(CmdCancelError::NotFound(history_id))?;
        let _guard = lock.lock().await;

        if !self.active_cmds.contains_key(&history_id) {
            return Err(CmdCancelError::NotFound(history_id));
        }

        if let Err(err) = self.output_capture.remove([history_id]).await {
            tracing::error!(
                %history_id,
                ?err,
                "failed to discard the captured output of a cancelled command"
            );
        }

        let (_id, cmd) = self
            .active_cmds
            .remove(&history_id)
            .expect("still present: re-checked under the finalization mutex every remover holds");

        let _ = self.broadcast.send(CmdEvent::Cancelled(cmd.history));

        Ok(())
    }

    /// Delete the given history entries from Atuin's memory completely, including any captured
    /// output they have, and refuse output for them from then on.
    ///
    /// The search index rebuilds just the commands that lost a run. It reloads whole when it can't:
    /// when the delete touches too many commands or runs, when the index is being rebuilt, or when
    /// an entry's row was already gone. `search_settings` is needed to rebuild the index's frecency
    /// after the deletion. The index then has correct rankings immediately rather than after the
    /// next refresh.
    ///
    /// Returns how many history entries Atuin forgot.
    ///
    /// This function is serialized on the **bundle** of the `ids` you're passing in, eg. if you
    /// pass `ids = [1, 2]` and then in parallel another delete call with `ids = [2, 3]`, the latter
    /// will wait for the former request to completely go through.
    pub async fn delete(
        &self,
        ids: &[HistoryId],
        search_settings: &Search,
    ) -> Result<usize, CmdDeleteError> {
        // This delete guard is important since it serializes, per HistoryId, the deletion of
        // history IDs.
        //
        // In effect, if concurrent `delete`s come through here, they'll have to wait on ids.
        let _delete_guard = self.guard_deleting(ids).await;

        if let Err(err) = self.output_capture.remove(ids.iter().copied()).await {
            tracing::error!(
                ?ids,
                ?err,
                "failed to remove captured output while deleting history; deleting the entry \
                 anyway. the orphaned output will be reclaimed by the store's garbage collector",
            );
        }

        let mut deleted: usize = 0;
        let mut to_delete = Vec::with_capacity(ids.len());
        for &id in ids {
            match self.take_in_flight(id).await {
                Some(cmd) => {
                    let _ = self.broadcast.send(CmdEvent::Cancelled(cmd.history));
                    deleted += 1;
                }
                None => to_delete.push(id),
            }
        }

        if to_delete.is_empty() {
            return Ok(deleted);
        }

        self.delete_settled(&to_delete, search_settings).await?;
        Ok(deleted + to_delete.len())
    }

    /// Remove the in-flight command `id`, waiting for any `finish` of it that is running.
    ///
    /// Returns `None` if `id` isn't in flight, including when a `finish` persisted it meanwhile.
    async fn take_in_flight(&self, id: HistoryId) -> Option<InFlightCmd> {
        let mutex = self.active_cmds.get(&id).map(|cmd| cmd.finalization_mutex.clone())?;
        let _lock = mutex.lock().await;
        self.active_cmds.remove(&id).map(|(_id, cmd)| cmd)
    }

    /// Delete the persisted entries `ids` from `store.db`, then update the search index for
    /// every entry that was deleted durably, even if a later batch failed.
    async fn delete_settled(
        &self,
        ids: &[HistoryId],
        search_settings: &Search,
    ) -> Result<(), CmdDeleteError> {
        match self.history_store.delete_batch(ids.iter().copied()).await {
            Ok(removed) => {
                self.repair_index_after_delete(ids, removed, search_settings).await;
                Ok(())
            }
            Err(DeleteBatchError {
                committed_ids,
                committed,
                error,
            }) => {
                let committed_ids = &ids[..committed_ids];
                self.repair_index_after_delete(committed_ids, committed, search_settings).await;
                Err(CmdDeleteError::HistoryStoreFailed(error))
            }
        }
    }

    /// Drop the commands of the deleted entries `ids` from the search index, given the live rows
    /// that the delete `removed`.
    async fn repair_index_after_delete(
        &self,
        ids: &[HistoryId],
        removed: DeletedLiveRows,
        search_settings: &Search,
    ) {
        let missing = ids.iter().filter(|&&id| !removed.contains(id)).count();
        if missing > 0 {
            // Some rows were already gone from live history, so their commands might still remain
            // in the index. Reloading the whole index drops them.
            tracing::info!(
                "{missing} deleted ids did not have a live row in the history db, reloading the \
                 whole search index"
            );
            self.reload_search_index(search_settings).await;
        } else if !removed.is_empty() {
            let settings = index_settings(search_settings);
            self.search_index
                .sync_changes(
                    &self.history_db,
                    LiveHistoryChanges::from_changed_commands(removed.into_commands()),
                    settings,
                )
                .await;
        }
    }

    /// Rebuild live history from the stored history records, then reload the search index.
    pub async fn rebuild(&self, search_settings: &Search) -> Result<(), CmdRebuildError> {
        self.history_store.rebuild().await.map_err(CmdRebuildError::HistoryStoreFailed)?;

        self.reload_search_index(search_settings).await;

        Ok(())
    }

    /// Reloads the search index unless `outcome` says that the history step of a legacy migration
    /// left history unchanged.
    ///
    /// A failed step reloads the index too, because the step can fail after it has migrated part
    /// of history.
    pub async fn after_history_migration(
        &self,
        outcome: HistoryMigrationOutcome,
        search_settings: &Search,
    ) {
        let unchanged = HistoryMigrationOutcome::Migrated(HistoryMigrationStats::default());
        if outcome != unchanged {
            self.reload_search_index(search_settings).await;
        }
    }

    /// Spawns a task that waits for the history step of `migration`, then reloads the search
    /// index as [`Self::after_history_migration`] describes.
    ///
    /// The reload reads the search settings that `handle` holds at that time.
    #[must_use]
    pub fn reload_after_migration(
        self: Arc<Self>,
        migration: LegacyMigrationTask,
        handle: DaemonHandle,
    ) -> MigrationReload {
        let task = tokio::spawn(async move {
            let outcome = migration.history_migrated().await;
            let settings = handle.settings().await.clone();
            self.after_history_migration(outcome, &settings.search).await;
        });
        MigrationReload { task }
    }

    /// Reload the search index from the history database.
    pub async fn reload_search_index(&self, search_settings: &Search) {
        let rebuilt = self.search_index.rebuild(&self.history_db, index_settings(search_settings));
        if let Err(e) = rebuilt.await {
            // TODO(markovejnovic): This is obviously incorrect behavior, keeping the previous
            //                      index is almost certainly wrong, however, is the legacy
            //                      behavior we had.
            //
            //                      Arguably, we could completely delete the index/crash the
            //                      daemon, since at this point, Atuin is as good as useless.
            //
            //                      We could also just mark the index as hot garbo and have the
            //                      next request attempt to rebuild it. Not sure why the next
            //                      request would succeed but a retry is always good.
            tracing::error!("failed to reload search index; keeping previous index: {e}");
        }
    }

    /// Claim `ids` for a running delete. See [`DeletingGuard`].
    async fn guard_deleting<'i>(&self, ids: &'i [HistoryId]) -> DeletingGuard<'_, 'i> {
        let mut marks = DeletingGuard {
            deleting: &self.deleting,
            ids,
            marked: 0,
        };

        for &id in ids {
            let _lifecycle = self.lifecycle_mutex.lock(&id).await;
            *self.deleting.entry(id).or_insert(0) += 1;
            marks.marked += 1;
        }

        marks
    }

    /// Store a command's captured output as `output` allows: nothing while capture is disabled,
    /// nothing for a command its `command_filter` matches, and nothing for one that may print a
    /// credential (`atuin key`, `gh auth token`) or names one of `files` (`cat .env`).
    ///
    /// If the output is received for an unknown command, this returns a
    /// [`RegisterOutputError::NotLive`].
    pub async fn register_command_output(
        &self,
        id: HistoryId,
        capture: CommandCapture,
        output: &OutputCapture,
        files: &SensitiveFiles,
    ) -> Result<(), RegisterOutputError> {
        let _lifecycle = self.lifecycle_mutex.lock(&id).await;

        if self.deleting.contains_key(&id) {
            return Err(RegisterOutputError::NotLive(id));
        }

        // Resolve the command backing this id: an in-flight entry wins, otherwise the non-deleted
        // history row. `None` means the command is gone or already deleted.
        let command = if let Some(cmd) = self.active_cmds.get(&id) {
            Some((cmd.history.command.clone(), cmd.history.cwd.clone()))
        } else {
            self.history_db
                .load(id)
                .await
                .map_err(|e| RegisterOutputError::HistoryDbFailed(e.into()))?
                .filter(|h| h.deleted_at.is_none())
                .map(|h| (h.command, h.cwd))
        };

        let Some((command, cwd)) = command else {
            return Err(RegisterOutputError::NotLive(id));
        };

        // Capture turned off on a running daemon: proxies started before it keep sending output
        // until their shells restart.
        let OutputCapture::Enabled(limits) = output else {
            return Ok(());
        };

        // Never persist output for commands that may carry secrets, or that the user excluded.
        if atuin_common::secrets::output_unsafe(&command)
            || limits.command_filter.is_match(&command)
            || files.named_in_command(&command, Some(std::path::Path::new(&cwd)))
        {
            return Ok(());
        }

        self.output_capture.capture(id, capture).await?;
        Ok(())
    }

    /// Retrieve a command's captured output, if any.
    pub async fn get_command_output(
        &self,
        id: HistoryId,
    ) -> Result<Option<CommandCapture>, GetOutputError> {
        self.output_capture.get(id).await
    }

    /// Create a new stream of [`CmdEvent`] objects.
    ///
    /// Note that the resulting channel is potentially lossy -- if there is too much backpressure on
    /// any subscriber, there is potential for loss of data.
    #[must_use]
    pub fn subscribe(&self) -> BroadcastStream<CmdEvent> {
        BroadcastStream::new(self.broadcast.subscribe())
    }
}

#[cfg(test)]
mod tests {
    use atuin_client::legacy_migration::MigrationOutcome;
    #[cfg(feature = "ai")]
    use atuin_client::legacy_migration::test_support::LegacyThreadsDbLock;
    use atuin_client::legacy_migration::test_support::{
        push_legacy_history_record, push_legacy_unsupported_record, sample_history,
    };
    use atuin_client::record::sqlite_store::SqliteStore;
    use atuin_client::settings::{Settings, SyncMode};
    use atuin_common::utils::uuid_v7;
    use atuin_domain::record::{CmdOrigin, HostId};
    use rstest::{fixture, rstest};

    use super::*;
    use crate::Daemon;
    use crate::search::SearchIndex;
    use crate::test_support::{fail_marking_skipped, settings_in};

    /// A journal wired to a temporary `store.db`, keeping the backing temp dir alive.
    struct TestJournal {
        journal: HistoryJournal,
        tmp: tempfile::TempDir,
    }

    impl TestJournal {
        async fn open(output_capture: OutputCaptureEngine) -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let timeout = Duration::from_secs(5);
            let store = SqliteStore::new(tmp.path().join("store.db"), timeout).await.unwrap();
            let search_index = Arc::new(SearchIndex::default().into());
            let caps =
                CapClient::new("http://127.0.0.1:1".parse().unwrap(), reqwest::Client::new());
            let stores = Stores::from_parts(store, HostId(uuid_v7()));
            let journal = HistoryJournal::new(caps, &stores, search_index, output_capture);
            Self { journal, tmp }
        }

        async fn exec_sql(&self, sql: &'static str) {
            let mut conn = <sqlx::SqliteConnection as sqlx::Connection>::connect_with(
                &sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(self.tmp.path().join("store.db")),
            )
            .await
            .unwrap();
            atuin_common::db::query(sql).execute(&mut conn).await.unwrap();
            sqlx::Connection::close(conn).await.unwrap();
        }

        async fn count_sql(&self, sql: &'static str) -> i64 {
            let mut conn = <sqlx::SqliteConnection as sqlx::Connection>::connect_with(
                &sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(self.tmp.path().join("store.db")),
            )
            .await
            .unwrap();
            let count: i64 =
                atuin_common::db::query_scalar(sql).fetch_one(&mut conn).await.unwrap();
            sqlx::Connection::close(conn).await.unwrap();
            count
        }
    }

    #[fixture]
    async fn failing_output_journal() -> TestJournal {
        TestJournal::open(OutputCaptureEngine::failing()).await
    }

    fn entry(cmd: &str) -> History {
        History::daemon()
            .timestamp(jiff::Timestamp::now())
            .command(cmd)
            .cwd("/tmp")
            .session(uuid_v7().as_simple().to_string())
            .cmd_origin(CmdOrigin::try_from("test-host:test-user").unwrap())
            .shell("bash")
            .author("test-user")
            .build()
            .into()
    }

    /// A delete removes the entry that the user asked to forget even when the output store is
    /// broken.
    #[rstest]
    #[tokio::test]
    async fn delete_survives_a_broken_output_store(
        #[future(awt)] failing_output_journal: TestJournal,
    ) {
        let test = failing_output_journal;
        let id = test.journal.start_cmd(entry("echo goodbye"));
        test.journal.finish(id, 0, Duration::from_millis(1)).await.unwrap();

        let deleted = test
            .journal
            .delete(&[id], &Search::default())
            .await
            .expect("a failed output removal must not fail the whole delete");
        assert_eq!(deleted, 1);
        assert!(test.journal.history_db.load(id).await.unwrap().is_none());
    }

    /// A failure when making the new entry live rolls back the whole `store.db` transaction.
    ///
    /// The command stays in flight, and it is unregistered from the search index and any pending
    /// rebuild.
    #[rstest]
    #[tokio::test]
    async fn failed_make_live_rolls_back_atomically_and_keeps_command_in_flight(
        #[future(awt)] failing_output_journal: TestJournal,
    ) {
        let test = failing_output_journal;
        test.exec_sql(
            "create trigger fail_make_live before update on history_entries when old.live = 0 and \
             new.live = 1 begin select raise(abort, 'no'); end",
        )
        .await;

        let pending_rebuild = test.journal.search_index.start_test_rebuild().await;
        let id = test.journal.start_cmd(entry("echo atomic"));
        let Err(err) = test.journal.finish(id, 0, Duration::from_millis(1)).await else {
            panic!("finish must fail when making the entry live aborts");
        };
        assert!(matches!(err, CmdFinishError::HistoryStoreFailed(_)), "{err:?}");
        assert!(test.journal.get(id).is_ok(), "command stays in flight after rolled-back push");
        assert!(test.journal.history_db.load(id).await.unwrap().is_none());
        assert_eq!(test.count_sql("select count(*) from store").await, 0);
        assert_eq!(test.count_sql("select count(*) from history_entries").await, 0);
        assert_eq!(test.journal.search_index.read().invocations("echo atomic"), 0);

        // Installing the pending rebuild confirms that the rolled-back entry was unregistered.
        let loaded = pending_rebuild.load(&test.journal.history_db).await.unwrap();
        let installed = pending_rebuild.install(loaded).await;
        assert_eq!(installed.invocations("echo atomic"), 0);
        drop(installed);

        // Once the trigger is removed, retrying `finish` persists atomically and indexes the entry.
        test.exec_sql("drop trigger fail_make_live").await;
        test.journal.finish(id, 0, Duration::from_millis(1)).await.unwrap();

        assert!(test.journal.get(id).is_err());
        assert!(test.journal.history_db.load(id).await.unwrap().is_some());
        assert_eq!(test.count_sql("select count(*) from store").await, 1);
        assert_eq!(test.count_sql("select count(*) from history_entries").await, 1);
        assert_eq!(test.journal.search_index.read().invocations("echo atomic"), 1);
    }

    /// A delete that names an id twice reports it twice, as every id that it processed counts.
    /// It updates the index in place because every live row was accounted for.
    #[rstest]
    #[tokio::test]
    async fn delete_of_a_repeated_id_updates_the_index_in_place(
        #[future(awt)] failing_output_journal: TestJournal,
    ) {
        let test = failing_output_journal;
        let id = test.journal.start_cmd(entry("echo twice"));
        test.journal.finish(id, 0, Duration::from_millis(1)).await.unwrap();
        // Only the index has this entry. A reload of the index would drop it.
        let sentinel = entry("index-only sentinel");
        {
            let permit = test.journal.search_index.begin_add().await;
            permit.register([&sentinel]);
            permit.add_history([&sentinel]);
        }

        let deleted = test.journal.delete(&[id, id], &Search::default()).await.unwrap();

        assert_eq!(deleted, 2);
        let index = test.journal.search_index.read();
        assert_eq!(index.invocations("echo twice"), 0);
        assert_eq!(index.invocations("index-only sentinel"), 1, "the index wasn't reloaded");
    }

    /// Deleting a batch that includes an id whose live row was already gone reloads the search
    /// index so that the missing row's command is dropped too.
    #[rstest]
    #[tokio::test]
    async fn delete_with_a_missing_row_reloads_the_index(
        #[future(awt)] failing_output_journal: TestJournal,
    ) {
        let test = failing_output_journal;
        let live_id = test.journal.start_cmd(entry("echo live"));
        test.journal.finish(live_id, 0, Duration::from_millis(1)).await.unwrap();

        let gone_id = test.journal.start_cmd(entry("echo gone"));
        test.journal.finish(gone_id, 0, Duration::from_millis(1)).await.unwrap();
        test.journal.history_db.delete_rows([gone_id]).await.unwrap();
        assert_eq!(test.journal.search_index.read().invocations("echo gone"), 1);

        test.journal.delete(&[live_id, gone_id], &Search::default()).await.unwrap();

        let index = test.journal.search_index.read();
        assert_eq!(index.invocations("echo gone"), 0, "the index was reloaded");
        assert_eq!(index.invocations("echo live"), 0);
    }

    /// The state of the history db row of the entry in a delete's first chunk.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum FirstRow {
        Live,
        AlreadyGone,
    }

    /// A delete whose second chunk fails still updates the index for the first chunk and rolls
    /// back the failed chunk atomically.
    #[rstest]
    #[case::row_already_gone(FirstRow::AlreadyGone, 0)]
    #[case::all_rows_live(FirstRow::Live, 1)]
    #[tokio::test]
    async fn delete_with_a_failed_chunk_updates_the_index(
        #[future(awt)] failing_output_journal: TestJournal,
        #[case] first_row: FirstRow,
        #[case] sentinels_left: u32,
    ) {
        let test = failing_output_journal;
        let first = test.journal.start_cmd(entry("echo first"));
        test.journal.finish(first, 0, Duration::from_millis(1)).await.unwrap();
        let poison = test.journal.start_cmd(entry("echo poison"));
        test.journal.finish(poison, 0, Duration::from_millis(1)).await.unwrap();
        // Only the index has this entry. A reload of the index would drop it.
        let sentinel = entry("index-only sentinel");
        {
            let permit = test.journal.search_index.begin_add().await;
            permit.register([&sentinel]);
            permit.add_history([&sentinel]);
        }
        if first_row == FirstRow::AlreadyGone {
            // An earlier delete removed this row without updating the index.
            test.journal.history_db.delete_rows([first]).await.unwrap();
        }
        test.exec_sql(
            "create trigger fail_poison before update on history_entries when old.live = 1 and \
             new.live = 0 and old.command = 'echo poison' begin select raise(abort, 'no'); end",
        )
        .await;
        // The repeats fill the first chunk, so `poison` lands in the second one.
        let mut ids = vec![first; HistoryStore::BATCH_SIZE];
        ids.push(poison);

        let err = test
            .journal
            .delete(&ids, &Search::default())
            .await
            .expect_err("the second chunk fails");
        assert!(matches!(err, CmdDeleteError::HistoryStoreFailed(_)), "{err:?}");

        assert!(
            test.journal.history_db.load(poison).await.unwrap().is_some(),
            "the failed chunk rolled back live history"
        );
        assert_eq!(
            test.count_sql(
                "select count(*) from history_deletes where history_id = (select id from history \
                 where command = 'echo poison')"
            )
            .await,
            0,
            "the failed chunk rolled back its delete tombstone too"
        );
        let index = test.journal.search_index.read();
        assert_eq!(index.invocations("echo first"), 0);
        assert_eq!(index.invocations("echo poison"), 1, "the failed chunk removed nothing");
        assert_eq!(index.invocations("index-only sentinel"), sentinels_left);
    }

    /// A history step that changed history, or that failed, reloads the search index. A step that
    /// left history unchanged keeps the index.
    #[rstest]
    #[case::unchanged(HistoryMigrationOutcome::Migrated(HistoryMigrationStats::default()), 1)]
    #[case::migrated(
        HistoryMigrationOutcome::Migrated(HistoryMigrationStats {
            migrated_records: 1,
            ..HistoryMigrationStats::default()
        }),
        0
    )]
    #[case::failed(HistoryMigrationOutcome::Failed, 0)]
    #[tokio::test]
    async fn a_history_migration_reloads_the_index_unless_history_is_unchanged(
        #[future(awt)] failing_output_journal: TestJournal,
        #[case] outcome: HistoryMigrationOutcome,
        #[case] sentinels_left: u32,
    ) {
        let test = failing_output_journal;
        // Only the index has this entry. A reload of the index would drop it.
        let sentinel = entry("index-only sentinel");
        {
            let permit = test.journal.search_index.begin_add().await;
            permit.register([&sentinel]);
            permit.add_history([&sentinel]);
        }

        test.journal.after_history_migration(outcome, &Search::default()).await;

        let index = test.journal.search_index.read();
        assert_eq!(index.invocations("index-only sentinel"), sentinels_left);
    }

    /// How long a test waits for the search index to find migrated history while the thread step
    /// of the migration waits for a [`LegacyThreadsDbLock`]. It's shorter than the 5 seconds that
    /// the thread step waits for the lock.
    const RELOAD_WAIT: Duration = Duration::from_secs(3);

    /// A journal over a daemon whose user isn't logged in and whose sync is off.
    struct UnsyncedDaemon {
        _tmp: tempfile::TempDir,
        settings: Arc<Settings>,
        handle: DaemonHandle,
        index: Arc<SharedSearchIndex>,
        journal: Arc<HistoryJournal>,
    }

    #[fixture]
    async fn unsynced_daemon() -> UnsyncedDaemon {
        let tmp = tempfile::tempdir().unwrap();
        let mut settings = settings_in(tmp.path());
        settings.auto_sync = false;
        settings.sync.mode = SyncMode::Off;
        let settings = Arc::new(settings);
        assert!(!settings.logged_in().await.unwrap());
        let store = SqliteStore::new(settings.store_path(), Duration::from_secs(5)).await.unwrap();
        let stores = Stores::from_parts(store, settings.host_id().await.unwrap());
        let daemon = Daemon::builder(Arc::clone(&settings)).stores(stores).build().unwrap();
        let handle = daemon.handle();
        let index = Arc::new(SharedSearchIndex::unfilled(SearchIndexSettings::default()));
        let journal = Arc::new(HistoryJournal::new(
            handle.caps().clone(),
            handle.stores(),
            Arc::clone(&index),
            OutputCaptureEngine::nop(),
        ));
        UnsyncedDaemon {
            _tmp: tmp,
            settings,
            handle,
            index,
            journal,
        }
    }

    /// The legacy migration that an [`UnsyncedDaemon`] started, and the reload that waits for it.
    struct Upgrade {
        migration: LegacyMigrationTask,
        _reload: MigrationReload,
    }

    impl UnsyncedDaemon {
        /// Stores a legacy encrypted history record of `command`, as an earlier version did.
        async fn push_legacy_history(&self, command: &str) {
            let host_id = self.handle.stores().host_id();
            let key = self.handle.encryption_key();
            push_legacy_history_record(self.handle.store(), host_id, key, &sample_history(command))
                .await;
        }

        /// Stores a legacy encrypted record with a tag that this build doesn't recognize. The
        /// migration marks such a record skipped after the history step.
        async fn push_legacy_unsupported(&self) {
            let host_id = self.handle.stores().host_id();
            let key = self.handle.encryption_key();
            push_legacy_unsupported_record(self.handle.store(), host_id, key, "future-widget")
                .await;
        }

        /// Loads the history that is migrated so far into the search index, as the daemon does
        /// when it starts. Then spawns the legacy migration and the reload that the daemon runs.
        async fn start(&self) -> Upgrade {
            self.index.fill(self.handle.history_db()).await.unwrap();
            let store = self.handle.store().clone();
            let key = self.handle.encryption_key().clone();
            let migration =
                LegacyMigrationTask::spawn(store, Arc::clone(&self.settings), key).await.unwrap();
            let reload = Arc::clone(&self.journal)
                .reload_after_migration(migration.clone(), self.handle.clone());
            Upgrade {
                migration,
                _reload: reload,
            }
        }

        /// Waits up to `wait` for the search index to find `command`. Returns whether it did.
        async fn finds(&self, command: &str, wait: Duration) -> bool {
            let found = async {
                while self.index.read().invocations(command) == 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::time::timeout(wait, found).await.is_ok()
        }
    }

    #[rstest]
    #[tokio::test]
    async fn migrated_history_reaches_the_search_index(
        #[future(awt)] unsynced_daemon: UnsyncedDaemon,
    ) {
        let daemon = unsynced_daemon;
        daemon.push_legacy_history("echo legacy-history").await;

        let upgrade = daemon.start().await;

        assert!(matches!(upgrade.migration.finished().await, MigrationOutcome::Migrated(_)));
        assert!(daemon.finds("echo legacy-history", RELOAD_WAIT).await);
    }

    /// The search index finds migrated history while the thread step of the migration is still
    /// waiting for the legacy threads database.
    #[cfg(feature = "ai")]
    #[rstest]
    #[tokio::test]
    async fn migrated_history_is_searchable_before_the_thread_step_ends(
        #[future(awt)] unsynced_daemon: UnsyncedDaemon,
    ) {
        let daemon = unsynced_daemon;
        daemon.push_legacy_history("echo legacy-history").await;
        let threads = LegacyThreadsDbLock::create(&daemon.settings.threads_db_path());

        let upgrade = daemon.start().await;

        assert!(
            daemon.finds("echo legacy-history", RELOAD_WAIT).await,
            "the search index waited for the thread step"
        );
        assert!(
            upgrade.migration.is_running(),
            "the thread step ended before the history was found"
        );
        drop(threads);
        assert!(matches!(upgrade.migration.finished().await, MigrationOutcome::Migrated(_)));
    }

    /// The search index finds the history that the legacy migration migrated, even if a later
    /// step of that migration failed.
    #[rstest]
    #[tokio::test]
    async fn history_that_a_failed_migration_migrated_is_searchable(
        #[future(awt)] unsynced_daemon: UnsyncedDaemon,
    ) {
        let daemon = unsynced_daemon;
        daemon.push_legacy_history("echo legacy-history").await;
        daemon.push_legacy_unsupported().await;
        fail_marking_skipped(&daemon.settings.store_path()).await;

        let upgrade = daemon.start().await;

        assert_eq!(upgrade.migration.finished().await, MigrationOutcome::Failed);
        assert!(daemon.finds("echo legacy-history", RELOAD_WAIT).await);
    }
}
