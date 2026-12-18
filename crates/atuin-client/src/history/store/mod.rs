use std::borrow::Borrow;
use std::collections::HashSet;

use atuin_common::db;
use atuin_domain::caps::PackfileCap;
use atuin_domain::record::{
    HostId, RecordId, RecordIdx, RecordSeriesKey, RecordTag, RecordVersion,
};
use eyre::Result;
use tracing::{instrument, warn};

use self::rows::{append_create, append_delete, append_import, insert_unrecorded_live_entry_in_tx};
use crate::history::{History, HistoryId, Version};
use crate::packfile::{self, PackingError};
use crate::record::log::LocalAppend;
use crate::record::sqlite_store::SqliteStore;

/// Builds an `update` statement that blanks the sensitive columns of the `history_entries` rows
/// that `$condition` selects, and clears their `live` flag.
macro_rules! blank_history_entries_sql {
    ($condition:literal) => {
        concat!(
            "update history_entries set command = '', command_hash = ",
            $crate::history::store::blank_command_hash_sql!(),
            ", cwd = '', intent = null, session = '', live = 0 where ",
            $condition
        )
    };
}

/// Builds a condition that holds if no live entry has the history id `id`, and no live entry has
/// the `timestamp`, `cwd` and `command` together.
///
/// Each argument is an SQL expression. For example, an argument can be a parameter or a column of
/// the outer statement. The two lookups stay in separate clauses, so that each clause probes one
/// index.
// rustfmt mangles matchers with named arguments, so this macro is formatted by hand.
#[rustfmt::skip]
macro_rules! no_live_conflict_sql {
    (
        id = $id:literal,
        timestamp = $timestamp:literal,
        cwd = $cwd:literal,
        command = $command:literal $(,)?
    ) => {
        concat!(
            "not exists (select 1 from history_entries e where e.live = 1 and e.history_id = ",
            $id,
            ") and not exists (select 1 from history_entries e where e.live = 1 and e.cwd = ",
            $cwd,
            " and e.timestamp = ",
            $timestamp,
            " and e.command = ",
            $command,
            ")"
        )
    };
}
#[cfg(any(test, feature = "test-support"))]
pub(crate) use no_live_conflict_sql;

/// Maximum number of history records written in a single local transaction.
///
/// A transaction over 100k+ entries would hold the SQLite write lock past the busy timeout that
/// concurrent writers, such as the daemon finishing a command, wait for.
const APPEND_BATCH_SIZE: usize = 1000;

mod codec;
mod command_hash;
mod legacy;
mod rebuild;
mod rows;
mod sync;

#[cfg(test)]
pub(crate) use self::codec::decode_synced_history_record;
pub use self::codec::{HistoryRecord, HistoryRecordDecodeError};
pub(crate) use self::codec::{
    StoredHistoryPackError, SyncedHistoryEntry, decode_unpacked_history_record,
};
pub use self::command_hash::CommandHash;
pub(crate) use self::command_hash::blank_command_hash_sql;
pub use self::legacy::{HistoryMigrationStats, LegacyHistoryState, pending_legacy_history_db_path};
#[cfg(feature = "sync")]
pub(crate) use self::sync::LooseHistory;
pub use self::sync::SyncedHistoryOutcome;
#[cfg(any(test, feature = "sync"))]
pub(crate) use self::sync::apply_synced_history_page;
pub(crate) use self::sync::page_history_records_for_upload;

/// Store for appending, deleting, rebuilding, and migrating history in `store.db`.
///
/// Live history, which the `history` view reads, is derived from the stored history records, so
/// every write to live history goes through this store.
#[derive(Debug, Clone)]
pub struct HistoryStore {
    store: SqliteStore,
    host_id: HostId,
}

/// The live entries that a delete removed.
///
/// [`HistoryStore::delete_batch`] records the rows that it deleted here.
#[derive(Debug, Default)]
pub struct DeletedLiveRows {
    ids: HashSet<HistoryId>,
    commands: HashSet<String>,
}

impl DeletedLiveRows {
    /// How many distinct live entries were deleted.
    #[must_use]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    /// Whether no live entry was deleted.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Whether the entry `id` was deleted.
    #[must_use]
    pub fn contains(&self, id: HistoryId) -> bool {
        self.ids.contains(&id)
    }

    /// The distinct commands of the deleted entries.
    #[cfg(test)]
    #[must_use]
    pub const fn commands(&self) -> &HashSet<String> {
        &self.commands
    }

    /// Take the distinct commands of the deleted entries.
    #[must_use]
    pub fn into_commands(self) -> HashSet<String> {
        self.commands
    }

    /// Merge the result of another chunk of a delete into this one.
    pub fn extend(&mut self, other: Self) {
        self.ids.extend(other.ids);
        self.commands.extend(other.commands);
    }

    fn add(&mut self, id: HistoryId, command: String) {
        self.ids.insert(id);
        self.commands.insert(command);
    }
}

/// A [`HistoryStore::delete_batch`] that failed, possibly after some of its transactions
/// committed.
#[derive(Debug, thiserror::Error)]
#[error("deleting history failed after {committed_ids} ids were deleted: {error:#}")]
pub struct DeleteBatchError {
    /// How many of the leading ids that the caller passed were deleted durably.
    pub committed_ids: usize,
    /// The live rows that the committed transactions removed.
    pub committed: DeletedLiveRows,
    /// The error that rolled back the failed transaction.
    pub error: eyre::Report,
}

/// What [`HistoryStore::cancel_pending`] found for an id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingCancel {
    /// The pending row was removed.
    Cancelled,
    /// The id has no pending row. For example, the entry was already finished.
    NothingPending,
}

/// Identifiers assigned to a history record appended by [`HistoryStore::push`] or
/// [`HistoryStore::push_batch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PushedHistoryRecord {
    pub record_id: RecordId,
    pub idx: RecordIdx,
}

/// One transaction of a [`HistoryStore::delete_batch`] that committed.
#[derive(Debug, Default)]
struct CommittedDeleteBatch {
    /// How many ids the transaction deleted.
    ids: usize,
    removed: DeletedLiveRows,
}

/// The record version of the history records that this build writes.
static LATEST_RECORD_VERSION: RecordVersion = Version::LATEST.record_version();

impl HistoryStore {
    /// How many entries [`Self::delete_batch`] deletes per transaction.
    #[cfg(any(test, feature = "test-support"))]
    pub const BATCH_SIZE: usize = APPEND_BATCH_SIZE;

    /// Creates a history store backed by `store` for local writes attributed to `host_id`.
    #[must_use]
    pub const fn new(store: SqliteStore, host_id: HostId) -> Self {
        Self { store, host_id }
    }

    /// Starts a transaction that appends history records to this host's series.
    async fn begin_append(&self) -> Result<LocalAppend<'static>> {
        self.store
            .begin_local_append(self.host_id, &RecordTag::History, &LATEST_RECORD_VERSION)
            .await
    }

    /// Every history record of this store in log order, as the daemon's tests compare them.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn history_records(&self) -> Result<Vec<HistoryRecord>> {
        rows::load_history_records(self.store.sqlite().pool()).await
    }

    /// Clears live history so that a rebuild must restore it.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn forget_live_history(&self) -> Result<()> {
        let pool = self.store.sqlite().pool();
        db::query("delete from history_entries where record_id is null").execute(pool).await?;
        db::query("update history_entries set live = 0 where live = 1").execute(pool).await?;
        Ok(())
    }

    /// Packs this host's history records for upload if `cap` allows packfiles.
    pub async fn try_pack(&self, cap: Option<PackfileCap>) -> Result<(), PackingError> {
        let series = RecordSeriesKey::new(self.host_id, RecordTag::History);
        packfile::try_pack(&self.store, &series, cap).await
    }

    /// Writes `history` as a pending live entry without a record.
    ///
    /// A pending entry holds a command that has started and hasn't finished yet. `history start`
    /// writes this entry when the daemon can't take the command. [`Self::push`] finishes the entry,
    /// and [`Self::cancel_pending`] removes the entry.
    #[instrument(level = "trace", skip_all, fields(id = ?history.id), err)]
    pub async fn start_pending(store: &SqliteStore, history: &History) -> Result<()> {
        let mut tx = store.sqlite().pool().begin().await?;
        let _ = insert_unrecorded_live_entry_in_tx(&mut tx, history).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Takes the pending live entry of `id` out of live history.
    ///
    /// For example, [`Self::start_pending`] writes a pending entry.
    #[instrument(level = "trace", skip_all, fields(id = ?id), err)]
    pub async fn cancel_pending(store: &SqliteStore, id: HistoryId) -> Result<PendingCancel> {
        let mut hid_buf = [0u8; uuid::fmt::Simple::LENGTH];
        let hid = &*id.0.as_simple().encode_lower(&mut hid_buf);
        let pool = store.sqlite().pool();
        // An id has at most one live entry, so the two statements don't need a shared transaction.
        let deleted = db::query(
            "delete from history_entries
             where history_id = ?1 and live = 1 and record_id is null and duration <= 0",
        )
        .bind(hid)
        .execute(pool)
        .await?;
        if deleted.rows_affected() > 0 {
            return Ok(PendingCancel::Cancelled);
        }
        let cleared = db::query(
            "update history_entries set live = 0
             where history_id = ?1 and live = 1 and record_id is not null and duration <= 0",
        )
        .bind(hid)
        .execute(pool)
        .await?;

        Ok(if cleared.rows_affected() == 0 {
            PendingCancel::NothingPending
        } else {
            PendingCancel::Cancelled
        })
    }

    /// Appends `history` to the local history stream and updates live history atomically.
    ///
    /// Finalizes any pending local row with the same id. When `history.id` has already been
    /// deleted, sensitive payload fields are stored blanked and the entry stays out of live
    /// history.
    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id, id = ?history.id), err)]
    pub async fn push(&self, history: &History) -> Result<PushedHistoryRecord> {
        let mut append = self.begin_append().await?;
        let pushed = append_create(&mut append, history).await?;
        append.commit().await?;
        Ok(pushed)
    }

    /// Appends every entry in `histories` in atomic batches and returns the assigned record
    /// identifiers in order.
    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id), err)]
    pub async fn push_batch<H: Borrow<History>>(
        &self,
        histories: impl IntoIterator<Item = H>,
    ) -> Result<Vec<PushedHistoryRecord>> {
        let mut iter = histories.into_iter().peekable();
        let (lower, _) = iter.size_hint();
        let mut pushed = Vec::with_capacity(lower);

        while iter.peek().is_some() {
            let mut append = self.begin_append().await?;
            for history in iter.by_ref().take(APPEND_BATCH_SIZE) {
                pushed.push(append_create(&mut append, history.borrow()).await?);
            }
            append.commit().await?;
        }

        Ok(pushed)
    }

    /// Imports every entry in `histories` in atomic batches, recording each entry together with
    /// its live row.
    ///
    /// Skips an entry when live history already has a row with the same id or the same
    /// `(timestamp, cwd, command)`, so importing the same file again doesn't record duplicates.
    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id), err)]
    pub async fn import_batch<H: Borrow<History>>(
        &self,
        histories: impl IntoIterator<Item = H>,
    ) -> Result<()> {
        let mut iter = histories.into_iter().peekable();

        while iter.peek().is_some() {
            let mut append = self.begin_append().await?;
            for history in iter.by_ref().take(APPEND_BATCH_SIZE) {
                append_import(&mut append, history.borrow()).await?;
            }
            append.commit().await?;
        }

        Ok(())
    }

    /// Refreshes the statistics that SQLite uses to plan history searches.
    ///
    /// The refresh reads every index of history, so callers should run it once after a bulk
    /// change. For example, an import, a rebuild and the migration of legacy history each change
    /// history in bulk. A failure is logged, because the caller's bulk change is already committed.
    #[instrument(level = "trace", skip_all)]
    pub async fn analyze(&self) {
        let analyze = db::query("ANALYZE history_entries").execute(self.store.sqlite().pool());
        if let Err(err) = analyze.await {
            warn!(%err, "failed to refresh SQLite statistics for history");
        }
    }

    /// Deletes the history entry identified by `id` atomically and returns the live rows that were
    /// removed.
    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id, id = ?id), err)]
    pub async fn delete(&self, id: HistoryId) -> Result<DeletedLiveRows> {
        Ok(self.delete_batch([id]).await?)
    }

    /// Deletes every history entry in `ids` in atomic batches and returns the live rows that were
    /// removed.
    ///
    /// On failure, the error reports the ids and live rows that the batches before the failed one
    /// deleted durably.
    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id), err)]
    pub async fn delete_batch(
        &self,
        ids: impl IntoIterator<Item = HistoryId>,
    ) -> Result<DeletedLiveRows, DeleteBatchError> {
        let mut iter = ids.into_iter().peekable();
        let mut deleted = DeletedLiveRows::default();
        let mut committed_ids = 0;

        while iter.peek().is_some() {
            let batch = iter.by_ref().take(APPEND_BATCH_SIZE);
            match self.delete_one_batch(batch).await {
                Ok(batch) => {
                    committed_ids += batch.ids;
                    deleted.extend(batch.removed);
                }
                Err(error) => {
                    return Err(DeleteBatchError {
                        committed_ids,
                        committed: deleted,
                        error,
                    });
                }
            }
        }

        Ok(deleted)
    }

    /// Deletes every history entry in `ids` in one transaction.
    async fn delete_one_batch(
        &self,
        ids: impl Iterator<Item = HistoryId>,
    ) -> Result<CommittedDeleteBatch> {
        let mut append = self.begin_append().await?;
        let mut batch = CommittedDeleteBatch::default();
        for history_id in ids {
            batch.ids += 1;
            if let Some(removed) = append_delete(&mut append, history_id).await?
                && removed.undeleted
            {
                batch.removed.add(removed.id, removed.command);
            }
        }
        append.commit().await?;
        Ok(batch)
    }

    /// Deletes every entry in `entries` in atomic batches and returns the live rows that were
    /// removed.
    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id), err)]
    pub async fn delete_entries<'a>(
        &self,
        entries: impl IntoIterator<Item = &'a History>,
    ) -> Result<DeletedLiveRows> {
        Ok(self.delete_batch(entries.into_iter().map(|entry| entry.id)).await?)
    }
}

#[cfg(test)]
mod tests;
