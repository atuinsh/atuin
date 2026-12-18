//! Applying synced history pages, and paging history records for upload.

use std::collections::HashMap;
use std::ops::RangeInclusive;

use atuin_domain::record::{RecordId, RecordIdx, RecordSeriesKey};
use eyre::{Result, eyre};
use tracing::instrument;

use super::codec::{
    HistoryRecord, StoredHistoryRecord, SyncedHistoryEntry, SyncedHistoryEntryKind,
};
use super::rows::{
    apply_create_payload_in_tx, apply_delete_payload_in_tx, load_deletes_by_ids,
    load_entries_by_ids,
};
use crate::history::live_changes::LiveHistoryChanges;
use crate::record::log::LogRowInsert;
use crate::record::sqlite_store::{SqliteStore, encode_record_ids_json};
use crate::record::stored;

/// Summary of newly stored records and live history changes made by a synced history page.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SyncedHistoryOutcome {
    pub stored_ids: Vec<RecordId>,
    pub live_changes: LiveHistoryChanges,
}

/// Commits a page of classified history sync entries in one `BEGIN IMMEDIATE` transaction.
///
/// Returns the newly stored decoded record ids and the changes to live history.
#[cfg_attr(not(feature = "sync"), allow(dead_code))]
#[instrument(level = "trace", skip_all, err)]
pub async fn apply_synced_history_page(
    store: &SqliteStore,
    entries: impl IntoIterator<Item = SyncedHistoryEntry>,
) -> Result<SyncedHistoryOutcome> {
    let mut entries = entries.into_iter().peekable();
    if entries.peek().is_none() {
        return Ok(SyncedHistoryOutcome::default());
    }

    let mut tx = store.begin_log_tx().await?;
    let mut outcome = SyncedHistoryOutcome::default();

    for entry in entries {
        match entry.0 {
            SyncedHistoryEntryKind::Create { meta, history } => {
                if tx.insert(&meta).await? == LogRowInsert::Inserted {
                    let write =
                        apply_create_payload_in_tx(tx.payloads(), meta.id, &history).await?;
                    if write.inserted {
                        outcome.live_changes.record_created(history.id);
                    }
                    if let Some(command) = write.removed_pending_command {
                        outcome.live_changes.record_changed_command(command);
                    }
                    outcome.stored_ids.push(meta.id);
                }
            }
            SyncedHistoryEntryKind::Delete { meta, history_id } => {
                if tx.insert(&meta).await? == LogRowInsert::Inserted {
                    if let Some(removed) =
                        apply_delete_payload_in_tx(tx.payloads(), meta.id, history_id).await?
                        && removed.undeleted
                    {
                        outcome.live_changes.record_changed_command(removed.command);
                    }
                    outcome.stored_ids.push(meta.id);
                }
            }
            SyncedHistoryEntryKind::Skipped(skipped) => {
                tx.insert_skipped(&skipped).await?;
            }
        }
    }

    tx.commit().await?;
    Ok(outcome)
}

/// Loads up to `limit` stored history records in `series` whose index falls within `range`,
/// ordered by ascending index.
#[instrument(level = "trace", skip_all, fields(host = ?series.host_id, tag = ?series.tag, limit), err)]
pub async fn page_history_records_for_upload(
    store: &SqliteStore,
    series: &RecordSeriesKey,
    range: RangeInclusive<RecordIdx>,
    limit: u64,
) -> Result<Vec<StoredHistoryRecord>> {
    let store_rows = store.page_raw_store_rows(series, range, limit).await?;
    if store_rows.is_empty() {
        return Ok(Vec::new());
    }

    let (mut entries, mut deletes) = match encode_record_ids_json(stored::decoded_ids(&store_rows))
    {
        Some(encoded) => {
            let pool = store.sqlite().pool();
            let entries = load_entries_by_ids(pool, &encoded.json, encoded.count).await?;
            let deletes = load_deletes_by_ids(pool, &encoded.json).await?;
            (entries, deletes)
        }
        None => (HashMap::new(), HashMap::new()),
    };

    store_rows
        .into_iter()
        .map(|row| {
            row.hydrate(|meta| {
                if let Some(history) = entries.remove(&meta.id) {
                    Ok(HistoryRecord::Create(history))
                } else if let Some(history_id) = deletes.remove(&meta.id) {
                    Ok(HistoryRecord::Delete(history_id))
                } else {
                    Err(eyre!("missing decoded history payload for record {}", meta.id.0))
                }
            })
        })
        .collect()
}

/// The sync steps of loose history records.
#[cfg(feature = "sync")]
mod sync_tag {
    use std::ops::RangeInclusive;

    use atuin_domain::record::{EncryptedData, Record, RecordIdx, RecordSeriesKey};
    use eyre::Result;

    use super::{
        StoredHistoryRecord, SyncedHistoryEntry, apply_synced_history_page,
        page_history_records_for_upload,
    };
    use crate::history::store::codec::decode_synced_history_record;
    use crate::record::sync::{
        SyncError, SyncOutcome, TagContext, TagDownload, TagUpload, decode_in_parallel,
        encrypt_in_parallel,
    };

    /// Loose history records.
    pub struct LooseHistory;

    impl TagUpload for LooseHistory {
        type Stored = StoredHistoryRecord;

        async fn page(
            &self,
            ctx: &TagContext<'_>,
            series: &RecordSeriesKey,
            range: RangeInclusive<RecordIdx>,
            limit: u64,
        ) -> Result<Vec<Self::Stored>, SyncError> {
            page_history_records_for_upload(ctx.store(), series, range, limit).await.map_err(|e| {
                error!("failed to read history upload page: {e:?}");
                SyncError::local(e)
            })
        }

        fn idx(stored: &Self::Stored) -> RecordIdx {
            stored.idx()
        }

        async fn prepare_upload(
            &self,
            ctx: &TagContext<'_>,
            page: Vec<Self::Stored>,
        ) -> Result<Vec<Record<EncryptedData>>, SyncError> {
            encrypt_in_parallel(ctx, page, |stored, key| stored.into_encrypted_record(key)).await
        }
    }

    impl TagDownload for LooseHistory {
        type Entry = SyncedHistoryEntry;

        async fn decode_page(
            &self,
            ctx: &TagContext<'_>,
            page: Vec<Record<EncryptedData>>,
            _outcome: &mut SyncOutcome,
        ) -> Result<Vec<Self::Entry>, SyncError> {
            Ok(decode_in_parallel(ctx, page, decode_synced_history_record).await)
        }

        async fn apply(
            &self,
            ctx: &TagContext<'_>,
            entries: Vec<Self::Entry>,
            outcome: &mut SyncOutcome,
        ) -> Result<(), SyncError> {
            let page_outcome =
                apply_synced_history_page(ctx.store(), entries).await.map_err(SyncError::local)?;
            outcome.downloaded.extend(page_outcome.stored_ids);
            outcome.history_changes.extend(page_outcome.live_changes);
            Ok(())
        }
    }
}

#[cfg(feature = "sync")]
pub use self::sync_tag::LooseHistory;
