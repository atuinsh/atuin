//! The sync steps of thread records.

use std::ops::RangeInclusive;

use atuin_domain::record::{DecryptedData, EncryptedData, Record, RecordIdx, RecordSeriesKey};
use eyre::Result;

use super::{
    AiSessionDatabase, AiSessionRecord, StoredThreadRecord, SyncedThreadEntry, ThreadPayload,
};
use crate::record::sqlite_store::SqliteStore;
use crate::record::sync::{
    SyncError, SyncOutcome, TagContext, TagDownload, TagUpload, decode_in_parallel,
    encrypt_in_parallel,
};

/// Thread records.
pub struct Threads {
    db: AiSessionDatabase,
}

impl Threads {
    /// Returns the thread records of `store`, for uploading them.
    #[must_use]
    pub fn for_upload(store: &SqliteStore) -> Self {
        Self {
            db: AiSessionDatabase::from_store_read_only(store),
        }
    }

    /// Returns the thread records of `store`, for storing downloaded records in it.
    pub fn for_download(store: &SqliteStore) -> Result<Self, SyncError> {
        AiSessionDatabase::from_store(store).map(|db| Self { db }).map_err(SyncError::local)
    }
}

impl TagUpload for Threads {
    type Stored = StoredThreadRecord;

    async fn page(
        &self,
        _ctx: &TagContext<'_>,
        series: &RecordSeriesKey,
        range: RangeInclusive<RecordIdx>,
        limit: u64,
    ) -> Result<Vec<Self::Stored>, SyncError> {
        self.db.page_records(series, *range.start()..*range.end() + 1, limit).await.map_err(|e| {
            error!("failed to read ai-session upload page: {e:?}");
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
        encrypt_in_parallel(ctx, page, |stored, key| {
            stored.into_upload(|meta, payload| {
                Ok(match payload {
                    ThreadPayload::Message(msg) => {
                        let payload =
                            AiSessionRecord::Message(*msg).serialize_for_version(&meta.version);
                        Some(meta.into_record(DecryptedData(payload)).encrypt(key))
                    }
                    ThreadPayload::LogOnly => None,
                })
            })
        })
        .await
    }
}

impl TagDownload for Threads {
    type Entry = SyncedThreadEntry;

    async fn decode_page(
        &self,
        ctx: &TagContext<'_>,
        page: Vec<Record<EncryptedData>>,
        _outcome: &mut SyncOutcome,
    ) -> Result<Vec<Self::Entry>, SyncError> {
        decode_in_parallel(ctx, page, AiSessionRecord::decode_synced_record)
            .await
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .map_err(SyncError::local)
    }

    async fn apply(
        &self,
        _ctx: &TagContext<'_>,
        entries: Vec<Self::Entry>,
        outcome: &mut SyncOutcome,
    ) -> Result<(), SyncError> {
        let stored_ids = self.db.apply_synced_page(entries).await.map_err(SyncError::local)?;
        outcome.downloaded.extend(stored_ids);
        Ok(())
    }
}
