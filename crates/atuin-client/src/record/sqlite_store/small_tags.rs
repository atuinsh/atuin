//! Decoded payloads of the small record tags: key-value, script, and dotfiles records.

use std::ops::RangeInclusive;

use atuin_common::encryption::paseto_v4;
use atuin_domain::record::{
    DecryptedData, Record, RecordId, RecordIdx, RecordSeriesKey, RecordTag, RecordVersion,
};
use eyre::{Result, eyre};
use tracing::instrument;

use super::{RecordMeta, SqliteStore};
use crate::dotfiles::{AliasRecord, VarRecord};
use crate::kv::KvRecord;
use crate::record::classify::{DecryptionKey, SkipReason, SkippedRecord, decrypt_or_skip};
use crate::record::log::LogRowInsert;
use crate::record::stored;
use crate::record::stored::StoredRecord;
use crate::scripts::ScriptRecord;

/// A decoded payload for one of the small record tags stored in `*_ops` tables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SmallTagPayload {
    Kv(KvRecord),
    Script(ScriptRecord),
    Alias(AliasRecord),
    Var(VarRecord),
}

impl SmallTagPayload {
    fn deserialize(tag: &RecordTag, data: &DecryptedData, version: &RecordVersion) -> Result<Self> {
        match tag {
            RecordTag::Kv => KvRecord::deserialize(data, version).map(Self::Kv),
            RecordTag::Script => ScriptRecord::deserialize(data, version).map(Self::Script),
            RecordTag::ConfigShellAlias => AliasRecord::deserialize(data, version).map(Self::Alias),
            RecordTag::DotfilesVar => VarRecord::deserialize(data, version).map(Self::Var),
            other => Err(eyre!("unsupported small record tag {other:?}")),
        }
    }

    #[cfg_attr(not(feature = "sync"), allow(dead_code))]
    fn serialize_for_version(&self, version: &RecordVersion) -> Result<DecryptedData> {
        match self {
            Self::Kv(record) => record.serialize_for_version(version),
            Self::Script(record) => record.serialize_for_version(version),
            Self::Alias(record) => record.serialize_for_version(version),
            Self::Var(record) => record.serialize_for_version(version),
        }
    }

    pub(super) async fn insert_in_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        record_id: RecordId,
    ) -> Result<()> {
        match self {
            Self::Kv(record) => crate::kv::insert_record_in_tx(tx, record_id, record).await,
            Self::Script(record) => {
                crate::scripts::insert_record_in_tx(tx, record_id, record).await
            }
            Self::Alias(record) => {
                crate::dotfiles::insert_alias_record_in_tx(tx, record_id, record).await
            }
            Self::Var(record) => {
                crate::dotfiles::insert_var_record_in_tx(tx, record_id, record).await
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SyncedSmallTagEntryKind {
    Decoded {
        meta: RecordMeta,
        payload: SmallTagPayload,
    },
    Skipped(SkippedRecord),
}

/// A classified small-tag record ready for transactional storage or legacy migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedSmallTagEntry(pub(super) SyncedSmallTagEntryKind);

/// Decrypts, classifies, and decodes an encrypted small-tag record.
///
/// The record skips as [`decrypt_or_skip`] classifies it, or as [`SkipReason::Corrupt`] if its
/// payload doesn't deserialize.
#[must_use]
pub(super) fn decode_synced_small_tag_record(
    record: Record<paseto_v4::EncryptedData>,
    key: &DecryptionKey,
) -> SyncedSmallTagEntry {
    let record = match decrypt_or_skip(record, key) {
        Ok(record) => record,
        Err(skipped) => return SyncedSmallTagEntry(SyncedSmallTagEntryKind::Skipped(skipped)),
    };

    match SmallTagPayload::deserialize(&record.tag, &record.data, &record.version) {
        Ok(payload) => SyncedSmallTagEntry(SyncedSmallTagEntryKind::Decoded {
            meta: RecordMeta::from_owned_record(record),
            payload,
        }),
        Err(err) => {
            warn!(
                ?err,
                id = %record.id.0,
                tag = record.tag.as_str(),
                "failed to deserialize small-tag record; skipping as corrupt"
            );
            SyncedSmallTagEntry(SyncedSmallTagEntryKind::Skipped(SkippedRecord::from_owned_record(
                record,
                SkipReason::Corrupt,
            )))
        }
    }
}

/// A stored small-tag record paged from `store.db` for upload.
pub type StoredSmallTagRecord = StoredRecord<SmallTagPayload>;

impl StoredSmallTagRecord {
    /// Encrypts this stored record for upload.
    ///
    /// Returns `Ok(None)` for a skipped record, which has nothing to upload, and an error for a
    /// record that isn't migrated yet.
    #[cfg_attr(not(feature = "sync"), allow(dead_code))]
    fn into_encrypted_record(
        self,
        key: &paseto_v4::Key,
    ) -> Result<Option<Record<paseto_v4::EncryptedData>>> {
        self.into_upload(|meta, payload| {
            let data = payload.serialize_for_version(&meta.version)?;
            Ok(Some(meta.into_record(data).encrypt(key)))
        })
    }
}

impl SqliteStore {
    /// Stores `record` as if sync had downloaded it from another host.
    ///
    /// Tests use this to give records an explicit host, index and timestamp.
    #[cfg(test)]
    pub(crate) async fn push_synced_small_tag_record(
        &self,
        record: Record<DecryptedData>,
    ) -> Result<()> {
        let key = DecryptionKey::new(paseto_v4::Key::generate());
        let entry = decode_synced_small_tag_record(record.encrypt(key.key()), &key);
        eyre::ensure!(
            matches!(entry.0, SyncedSmallTagEntryKind::Decoded { .. }),
            "test record didn't decode: {entry:?}"
        );
        self.apply_synced_small_tag_page(&[entry]).await?;

        Ok(())
    }

    /// Commits a page of classified small-tag sync entries in one `BEGIN IMMEDIATE` transaction
    /// and returns the record ids of newly stored decoded rows.
    #[cfg_attr(not(feature = "sync"), allow(dead_code))]
    #[instrument(level = "trace", skip_all, err)]
    async fn apply_synced_small_tag_page(
        &self,
        entries: &[SyncedSmallTagEntry],
    ) -> Result<Vec<RecordId>> {
        if entries.is_empty() {
            return Ok(Vec::new());
        }

        let mut tx = self.begin_log_tx().await?;
        let mut new_ids = Vec::new();

        for entry in entries {
            match &entry.0 {
                SyncedSmallTagEntryKind::Decoded { meta, payload } => {
                    if tx.insert(meta).await? == LogRowInsert::Inserted {
                        payload.insert_in_tx(tx.payloads(), meta.id).await?;
                        new_ids.push(meta.id);
                    }
                }
                SyncedSmallTagEntryKind::Skipped(skipped) => {
                    tx.insert_skipped(skipped).await?;
                }
            }
        }

        tx.commit().await?;
        Ok(new_ids)
    }

    /// Loads up to `limit` stored small-tag records in `series` whose index falls within `range`,
    /// ordered by ascending index.
    #[cfg_attr(not(feature = "sync"), allow(dead_code))]
    #[instrument(level = "trace", skip_all, fields(host = ?series.host_id, tag = ?series.tag, limit), err)]
    async fn page_small_tag_records(
        &self,
        series: &RecordSeriesKey,
        range: RangeInclusive<RecordIdx>,
        limit: u64,
    ) -> Result<Vec<StoredSmallTagRecord>> {
        let store_rows = self.page_raw_store_rows(series, range, limit).await?;
        if store_rows.is_empty() {
            return Ok(Vec::new());
        }

        let decoded_ids = stored::decoded_ids(&store_rows);
        let pool = self.sqlite.pool();
        match &series.tag {
            RecordTag::Kv => {
                let decoded = crate::kv::load_records_by_ids(pool, decoded_ids).await?;
                stored::hydrate_page(store_rows, decoded, SmallTagPayload::Kv)
            }
            RecordTag::Script => {
                let decoded = crate::scripts::load_records_by_ids(pool, decoded_ids).await?;
                stored::hydrate_page(store_rows, decoded, SmallTagPayload::Script)
            }
            RecordTag::ConfigShellAlias => {
                let decoded = crate::dotfiles::load_alias_records_by_ids(pool, decoded_ids).await?;
                stored::hydrate_page(store_rows, decoded, SmallTagPayload::Alias)
            }
            RecordTag::DotfilesVar => {
                let decoded = crate::dotfiles::load_var_records_by_ids(pool, decoded_ids).await?;
                stored::hydrate_page(store_rows, decoded, SmallTagPayload::Var)
            }
            other => Err(eyre!("unsupported small record tag {other:?}")),
        }
    }
}

/// The sync steps of the small tags.
#[cfg(feature = "sync")]
mod sync_tag {
    use std::ops::RangeInclusive;

    use atuin_domain::record::{EncryptedData, Record, RecordIdx, RecordSeriesKey};
    use eyre::Result;

    use super::{StoredSmallTagRecord, SyncedSmallTagEntry, decode_synced_small_tag_record};
    use crate::record::sync::{
        SyncError, SyncOutcome, TagContext, TagDownload, TagUpload, decode_in_parallel,
        encrypt_in_parallel,
    };

    /// Key-value, script, and dotfiles records.
    pub struct SmallTags;

    impl TagUpload for SmallTags {
        type Stored = StoredSmallTagRecord;

        async fn page(
            &self,
            ctx: &TagContext<'_>,
            series: &RecordSeriesKey,
            range: RangeInclusive<RecordIdx>,
            limit: u64,
        ) -> Result<Vec<Self::Stored>, SyncError> {
            ctx.store().page_small_tag_records(series, range, limit).await.map_err(|e| {
                error!("failed to read small-tag upload page: {e:?}");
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

    impl TagDownload for SmallTags {
        type Entry = SyncedSmallTagEntry;

        async fn decode_page(
            &self,
            ctx: &TagContext<'_>,
            page: Vec<Record<EncryptedData>>,
            _outcome: &mut SyncOutcome,
        ) -> Result<Vec<Self::Entry>, SyncError> {
            Ok(decode_in_parallel(ctx, page, decode_synced_small_tag_record).await)
        }

        async fn apply(
            &self,
            ctx: &TagContext<'_>,
            entries: Vec<Self::Entry>,
            outcome: &mut SyncOutcome,
        ) -> Result<(), SyncError> {
            let stored_ids = ctx
                .store()
                .apply_synced_small_tag_page(&entries)
                .await
                .map_err(SyncError::local)?;
            outcome.downloaded.extend(stored_ids);
            Ok(())
        }
    }
}

#[cfg(feature = "sync")]
pub use self::sync_tag::SmallTags;
