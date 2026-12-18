//! Legacy encrypted payloads and their migration, including small and unsupported tags.

use atuin_common::db;
use atuin_common::encryption::paseto_v4;
use atuin_domain::record::{HostId, Record, RecordId, RecordIdx, RecordTag};
use easy_cast::Conv;
use eyre::Result;
use sqlx::sqlite::{SqlitePool, SqliteRow};
use sqlx::{Row, Type, ValueRef};
use tracing::instrument;

use super::small_tags::{
    SyncedSmallTagEntry, SyncedSmallTagEntryKind, decode_synced_small_tag_record,
};
use super::{RecordMeta, SqliteStore};
use crate::legacy_migration::LegacyMigrationProgress;
use crate::record::classify::{
    DecryptionKey, SkipReason, SkippedRecord, classify_unsupported_record,
};
use crate::record::decode::map_parallel;
use crate::record::log;
use crate::record::log::{LegacyRowMigration, LogRow, LogRowInsert};

const MIGRATE_LEGACY_PAGE: i64 = 1000;

/// Which legacy rows a migration page reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyPageScope {
    HistoryOrPackfile,
    SmallTags,
    UnsupportedTags,
    #[cfg_attr(not(feature = "ai"), allow(dead_code))]
    AiSession,
}

macro_rules! legacy_page_sql {
    ($tag_filter:expr) => {
        // `indexed by` and `cross join` make SQLite walk `record_uniq` from the cursor in page
        // order. Each page then reads only the rows after the cursor, instead of reading and
        // sorting every row of the scope's tags. A null host and tag in the cursor become the id
        // 0, which sorts before every row, because every host and tag id is positive.
        concat!(
            "select ",
            store_meta_columns!(),
            ", p.data, p.cek
             from store s indexed by record_uniq
             cross join legacy_store_payloads p on p.record_id = s.id
             where ",
            $tag_filter,
            " and s.skipped is null
               and (s.host, s.tag, s.idx) > (coalesce(",
            host_id_sql!("?1"),
            ", 0), coalesce(",
            tag_id_sql!("?2"),
            ", 0), ?3)
             order by s.host asc, s.tag asc, s.idx asc
             limit ?4"
        )
    };
}

impl LegacyPageScope {
    pub(super) const fn page_sql(self) -> &'static str {
        match self {
            Self::HistoryOrPackfile => {
                legacy_page_sql!(concat!("s.tag in ", tag_ids_sql!("('history', 'packfile')")))
            }
            Self::SmallTags => {
                legacy_page_sql!(concat!("s.tag in ", tag_ids_sql!(small_tags_sql!())))
            }
            Self::UnsupportedTags => {
                legacy_page_sql!(concat!("s.tag not in ", tag_ids_sql!(known_tags_sql!())))
            }
            // The unary `+` keeps SQLite from treating `tag` as a constant and then sorting each
            // page by `idx`.
            Self::AiSession => legacy_page_sql!(concat!("+s.tag = ", tag_id_sql!("'ai-session'"))),
        }
    }
}

/// Builds a statement that starts with `$select` and reads the remaining legacy payloads `p` whose
/// log rows `s` match `$condition`.
///
/// `cross join` makes SQLite read `legacy_store_payloads` first and look up each payload's log row
/// by primary key. The legacy migration empties `legacy_store_payloads`, so afterwards the
/// statement reads no rows, regardless of how many log rows `store` holds. Each condition on
/// `s.tag` takes a unary `+`, which keeps SQLite from searching `store` by tag for each payload.
macro_rules! remaining_payloads_sql {
    ($select:literal, $condition:expr) => {
        concat!(
            $select,
            " from legacy_store_payloads p
             cross join store s on s.id = p.record_id
             where s.skipped is null ",
            $condition
        )
    };
}

/// Selects a row if a legacy payload remains for the tag `?1`.
const HAS_PAYLOAD_IN_TAG_SQL: &str =
    remaining_payloads_sql!("select 1", concat!("and +s.tag = ", tag_id_sql!("?1"), " limit 1"));

/// Selects a row if a legacy payload remains for a key-value, script, or dotfiles tag.
const HAS_SMALL_TAG_PAYLOAD_SQL: &str = remaining_payloads_sql!(
    "select 1",
    concat!("and +s.tag in ", tag_ids_sql!(small_tags_sql!()), " limit 1")
);

/// Selects a row if a legacy payload remains for a tag that this build doesn't recognize.
const HAS_UNSUPPORTED_TAG_PAYLOAD_SQL: &str = remaining_payloads_sql!(
    "select 1",
    concat!("and +s.tag not in ", tag_ids_sql!(known_tags_sql!()), " limit 1")
);

/// The statements that check for the legacy payloads of the tags that a build handles.
#[derive(Debug, Clone, Copy)]
struct HandledPayloadSql {
    /// Selects a row if any legacy payload remains.
    any: &'static str,
    /// Counts the legacy payloads that remain.
    count: &'static str,
}

impl HandledPayloadSql {
    /// The statements of a build with the `ai` feature, which handles every tag.
    const EVERY_TAG: Self = Self {
        any: remaining_payloads_sql!("select 1", "limit 1"),
        count: remaining_payloads_sql!("select count(*)", ""),
    };
    /// The statements of a build without the `ai` feature.
    ///
    /// The build leaves `ai-session` payloads alone so that local threads remain preserved for an
    /// `ai`-enabled build.
    const WITHOUT_AI_SESSION: Self = Self {
        any: remaining_payloads_sql!(
            "select 1",
            concat!("and +s.tag is not ", tag_id_sql!("'ai-session'"), " limit 1")
        ),
        count: remaining_payloads_sql!(
            "select count(*)",
            concat!("and +s.tag is not ", tag_id_sql!("'ai-session'"))
        ),
    };
    /// The statements of this build.
    const THIS_BUILD: Self = if cfg!(feature = "ai") {
        Self::EVERY_TAG
    } else {
        Self::WITHOUT_AI_SESSION
    };
}

/// The `(host, tag, idx)` position of the last row of a legacy migration page.
///
/// The next page starts after this position. A page that started from the first row would walk
/// past every row that the earlier pages of the migration pass migrated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyPageCursor {
    host: HostId,
    tag: RecordTag,
    idx: RecordIdx,
}

impl LegacyPageCursor {
    /// Returns the cursor after the last row of `page`, or `None` when `page` is empty.
    pub(crate) fn after_page(page: &[LegacyStoreRecord]) -> Option<Self> {
        let cursor = match page.last()? {
            LegacyStoreRecord::Encrypted(record) => Self {
                host: record.host.id,
                tag: record.tag.clone(),
                idx: record.idx,
            },
            LegacyStoreRecord::Malformed(meta) => Self {
                host: meta.host,
                tag: meta.tag.clone(),
                idx: meta.idx,
            },
        };
        Some(cursor)
    }
}

/// Reads up to `limit` unmigrated legacy rows in `scope` that sort after `after`, ordered by series
/// and by index within each series.
///
/// Reads from the first row when `after` is `None`.
pub async fn fetch_legacy_page(
    pool: &SqlitePool,
    scope: LegacyPageScope,
    after: Option<&LegacyPageCursor>,
    limit: i64,
) -> sqlx::Result<Vec<LegacyStoreRecord>> {
    let query = db::query_as(scope.page_sql());
    let query = match after {
        Some(cursor) => query
            .bind(cursor.host.0.as_bytes().as_slice())
            .bind(cursor.tag.as_str())
            .bind(i64::conv(cursor.idx)),
        None => query.bind(None::<&[u8]>).bind(None::<&str>).bind(-1i64),
    };

    query.bind(limit).fetch_all(pool).await
}

/// Classification outcome for a legacy unsupported-tag row during migration.
#[derive(Debug, Clone, Copy)]
struct LegacyUnsupportedOutcome {
    id: RecordId,
    reason: SkipReason,
}

/// A database of an earlier version, which a legacy migration imports once and then moves into a
/// `legacy/` folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyDatabase {
    /// `history.db`.
    History,
    /// The threads databases, `threads-smolqlite.db`, `threads.db` and `ai_session_sidecar.db`.
    Threads,
}

impl LegacyDatabase {
    const fn imported_sql(self) -> &'static str {
        match self {
            Self::History => "select history_db_imported from store_meta where id = 0",
            Self::Threads => "select threads_dbs_imported from store_meta where id = 0",
        }
    }

    const fn mark_imported_sql(self) -> &'static str {
        match self {
            Self::History => "update store_meta set history_db_imported = 1 where id = 0",
            Self::Threads => "update store_meta set threads_dbs_imported = 1 where id = 0",
        }
    }
}

/// Counts of legacy encrypted key-value, script, and dotfiles rows processed by
/// [`SqliteStore::migrate_legacy_small_tags`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SmallTagsMigrationStats {
    pub migrated: u64,
    pub skipped: u64,
}

/// A legacy payload-carrying row read from `legacy_store_payloads` during migration.
pub enum LegacyStoreRecord {
    Encrypted(Record<paseto_v4::EncryptedData>),
    Malformed(RecordMeta),
}

impl<'r> ::sqlx::FromRow<'r, SqliteRow> for LegacyStoreRecord {
    fn from_row(row: &'r SqliteRow) -> ::sqlx::Result<Self> {
        let meta = RecordMeta::from_row(row)?;
        match stored_data(row, &meta.tag) {
            Ok(data) => Ok(Self::Encrypted(meta.into_record(data))),
            Err(err) => {
                warn!(
                    ?err,
                    id = %meta.id.0,
                    tag = meta.tag.as_str(),
                    "failed to decode legacy store row; marking as corrupt"
                );
                Ok(Self::Malformed(meta))
            }
        }
    }
}

/// Decodes legacy `data` and `cek` columns from a `legacy_store_payloads` row.
///
/// Legacy rows from before blob packing store the wire form as SQLite `TEXT` and are returned
/// verbatim. Packed binary rows store `BLOB` values that unpack back into [`paseto_v4::EncryptedData`].
fn stored_data(row: &SqliteRow, tag: &RecordTag) -> ::sqlx::Result<paseto_v4::EncryptedData> {
    if *row.try_get_raw("data")?.type_info() != <&[u8] as Type<sqlx::Sqlite>>::type_info() {
        return Ok(paseto_v4::EncryptedData {
            raw: row.try_get("data")?,
            cek: row.try_get("cek")?,
        });
    }

    let decode = |column: &'static str, source: Box<dyn std::error::Error + Send + Sync>| {
        ::sqlx::Error::ColumnDecode {
            index: column.to_owned(),
            source,
        }
    };
    let (data, cek): (Vec<u8>, Vec<u8>) = (row.try_get("data")?, row.try_get("cek")?);

    if tag.is_plaintext() {
        return Ok(paseto_v4::EncryptedData {
            raw: String::from_utf8(data).map_err(|e| decode("data", e.into()))?,
            cek: String::from_utf8(cek).map_err(|e| decode("cek", e.into()))?,
        });
    }

    let cek = cek.try_into().map_err(|_| decode("cek", "wrong length".into()))?;

    Ok((&paseto_v4::EncryptedBytes { data, cek }).into())
}

impl SqliteStore {
    /// Returns whether a legacy migration imported `database`.
    pub async fn legacy_database_imported(&self, database: LegacyDatabase) -> sqlx::Result<bool> {
        db::query_scalar(database.imported_sql()).fetch_one(self.sqlite.pool()).await
    }

    /// Records that a legacy migration imported `database`, so that later migrations skip it.
    pub(crate) async fn mark_legacy_database_imported(
        &self,
        database: LegacyDatabase,
    ) -> sqlx::Result<()> {
        db::query(database.mark_imported_sql()).execute(self.sqlite.pool()).await?;
        Ok(())
    }

    /// Returns whether `legacy_store_payloads` contains any non-skipped rows for `tag`.
    pub(crate) async fn has_legacy_payload_in_tag(&self, tag: &RecordTag) -> Result<bool> {
        let found = db::query(HAS_PAYLOAD_IN_TAG_SQL)
            .bind(tag.as_str())
            .fetch_optional(self.sqlite.pool())
            .await?
            .is_some();

        Ok(found)
    }

    /// Fetches up to `limit` unmigrated legacy `history` and `packfile` rows that sort after
    /// `after`, ordered by series and by index within each series.
    pub(crate) async fn fetch_legacy_history_or_packfile_page(
        &self,
        after: Option<&LegacyPageCursor>,
        limit: i64,
    ) -> Result<Vec<LegacyStoreRecord>> {
        Ok(fetch_legacy_page(self.sqlite.pool(), LegacyPageScope::HistoryOrPackfile, after, limit)
            .await?)
    }

    /// Inserts a legacy encrypted or plaintext record into `store` and `legacy_store_payloads` in
    /// one transaction.
    ///
    /// Intended for migration tests across the workspace.
    #[doc(hidden)]
    #[instrument(level = "trace", skip_all, fields(id = ?record.id, idx = record.idx, host = ?record.host.id, tag = ?record.tag), err)]
    pub async fn push_legacy_record(
        &self,
        record: &Record<paseto_v4::EncryptedData>,
    ) -> Result<()> {
        let encrypted_bytes = (!record.tag.is_plaintext())
            .then(|| paseto_v4::EncryptedBytes::try_from(&record.data))
            .transpose()?;
        let (data, cek): (&[u8], &[u8]) = match &encrypted_bytes {
            Some(bytes) => (&bytes.data, &bytes.cek),
            None => (record.data.raw.as_bytes(), record.data.cek.as_bytes()),
        };

        let mut tx = self.sqlite.pool().begin_with("BEGIN IMMEDIATE").await?;

        let inserted = log::insert_row(&mut tx, &LogRow {
            id: record.id,
            idx: record.idx,
            host: record.host.id,
            tag: &record.tag,
            timestamp: record.timestamp,
            version: &record.version,
            skipped: None,
        })
        .await?;
        if inserted == LogRowInsert::Inserted {
            db::query(
                "insert or ignore into legacy_store_payloads(record_id, data, cek)
                 values (?1, ?2, ?3)",
            )
            .bind(record.id.0.as_bytes().as_slice())
            .bind(data)
            .bind(cek)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;

        Ok(())
    }

    /// Returns whether any legacy payloads remain in this store for tags that this build handles.
    ///
    /// Builds without the `ai` feature exclude `ai-session` rows so that local threads remain
    /// preserved for an `ai`-enabled build.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn has_any_legacy_payloads(&self) -> Result<bool> {
        let found = db::query(HandledPayloadSql::THIS_BUILD.any)
            .fetch_optional(self.sqlite.pool())
            .await?
            .is_some();
        Ok(found)
    }

    /// Returns the number of legacy payload rows remaining for tags that this build handles.
    ///
    /// Builds without the `ai` feature exclude `ai-session` rows so that local threads remain
    /// preserved for an `ai`-enabled build.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn legacy_payload_count(&self) -> Result<u64> {
        self.count_legacy_payloads(HandledPayloadSql::THIS_BUILD).await
    }

    /// Returns whether any legacy payloads remain in this store, for any tag.
    ///
    /// The check includes the `ai-session` payloads that a build without the `ai` feature leaves
    /// pending for an `ai`-enabled build.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn has_legacy_payloads_for_any_build(&self) -> Result<bool> {
        let found = db::query(HandledPayloadSql::EVERY_TAG.any)
            .fetch_optional(self.sqlite.pool())
            .await?
            .is_some();
        Ok(found)
    }

    /// Returns the number of legacy payload rows remaining, for any tag.
    ///
    /// The count includes the `ai-session` payloads that a build without the `ai` feature leaves
    /// pending for an `ai`-enabled build.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn legacy_payload_count_for_any_build(&self) -> Result<u64> {
        self.count_legacy_payloads(HandledPayloadSql::EVERY_TAG).await
    }

    async fn count_legacy_payloads(&self, sql: HandledPayloadSql) -> Result<u64> {
        let count: i64 = db::query_scalar(sql.count).fetch_one(self.sqlite.pool()).await?;
        Ok(u64::conv(count))
    }

    /// Classifies legacy payload rows with unrecognized tags and marks them skipped.
    ///
    /// When `key` is `Some`, each row is classified with [`classify_unsupported_record`]. When
    /// `key` is `None`, readable rows are marked [`SkipReason::UnknownVersion`] and malformed
    /// stored blobs are marked [`SkipReason::Corrupt`]. First-party tags, including `ai-session`,
    /// are left untouched. Returns the number of rows migrated. Each page of rows advances
    /// `progress`.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn migrate_legacy_unsupported_tags(
        &self,
        key: Option<&paseto_v4::Key>,
        progress: Option<&LegacyMigrationProgress>,
    ) -> Result<u64> {
        self.migrate_legacy_unsupported_tags_paged(key, MIGRATE_LEGACY_PAGE, progress).await
    }

    async fn apply_legacy_unsupported_page(
        &self,
        outcomes: impl IntoIterator<Item = LegacyUnsupportedOutcome>,
    ) -> Result<u64> {
        let mut tx = self.begin_log_tx().await?;
        let mut migrated = 0u64;
        for outcome in outcomes {
            if tx.skip_legacy_payload(outcome.id, outcome.reason).await?
                == LegacyRowMigration::Migrated
            {
                migrated += 1;
            }
        }
        tx.commit().await?;
        Ok(migrated)
    }

    pub(super) async fn migrate_legacy_unsupported_tags_paged(
        &self,
        key: Option<&paseto_v4::Key>,
        page_size: i64,
        progress: Option<&LegacyMigrationProgress>,
    ) -> Result<u64> {
        if !self.has_legacy_unsupported_tags().await? {
            return Ok(0);
        }

        let key = key.cloned().map(DecryptionKey::new);
        let mut migrated = 0u64;
        let mut cursor = None;
        loop {
            let page = fetch_legacy_page(
                self.sqlite.pool(),
                LegacyPageScope::UnsupportedTags,
                cursor.as_ref(),
                page_size,
            )
            .await?;
            let Some(next_cursor) = LegacyPageCursor::after_page(&page) else {
                break;
            };
            cursor = Some(next_cursor);
            let page_len = page.len() as u64;

            migrated += match &key {
                Some(active_key) => {
                    let active_key = active_key.clone();
                    let outcomes = map_parallel(page, move |legacy_row| match legacy_row {
                        LegacyStoreRecord::Encrypted(record) => {
                            let skipped = classify_unsupported_record(record, &active_key);
                            LegacyUnsupportedOutcome {
                                id: skipped.id,
                                reason: skipped.reason,
                            }
                        }
                        LegacyStoreRecord::Malformed(meta) => LegacyUnsupportedOutcome {
                            id: meta.id,
                            reason: SkipReason::Corrupt,
                        },
                    })
                    .await;
                    self.apply_legacy_unsupported_page(outcomes).await?
                }
                None => {
                    let outcomes = page.into_iter().map(|legacy_row| match legacy_row {
                        LegacyStoreRecord::Encrypted(record) => LegacyUnsupportedOutcome {
                            id: record.id,
                            reason: SkipReason::UnknownVersion,
                        },
                        LegacyStoreRecord::Malformed(meta) => LegacyUnsupportedOutcome {
                            id: meta.id,
                            reason: SkipReason::Corrupt,
                        },
                    });
                    self.apply_legacy_unsupported_page(outcomes).await?
                }
            };
            if let Some(progress) = progress {
                progress.advance(page_len);
            }
        }

        if migrated > 0 {
            self.compact_after_legacy_migration().await;
        }

        Ok(migrated)
    }

    /// Returns whether `legacy_store_payloads` contains any unmigrated rows with tags that this
    /// build doesn't recognize.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn has_legacy_unsupported_tags(&self) -> Result<bool> {
        let found = db::query(HAS_UNSUPPORTED_TAG_PAYLOAD_SQL)
            .fetch_optional(self.sqlite.pool())
            .await?
            .is_some();

        Ok(found)
    }

    /// Returns whether `legacy_store_payloads` contains any legacy encrypted key-value, script, or
    /// dotfiles rows.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn has_legacy_encrypted_small_tags(&self) -> Result<bool> {
        let found = db::query(HAS_SMALL_TAG_PAYLOAD_SQL)
            .fetch_optional(self.sqlite.pool())
            .await?
            .is_some();

        Ok(found)
    }

    /// Migrates legacy encrypted key-value, script, and dotfiles rows into their decoded tables.
    ///
    /// Returns [`SmallTagsMigrationStats::default`] without writing if there are zero legacy
    /// encrypted rows. Valid rows are decoded for direct local reads, and invalid rows are marked
    /// with the matching skip reason. Either way, the row's legacy payload is deleted. Each page of
    /// rows advances `progress`.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn migrate_legacy_small_tags(
        &self,
        key: &paseto_v4::Key,
        progress: Option<&LegacyMigrationProgress>,
    ) -> Result<SmallTagsMigrationStats> {
        self.migrate_legacy_small_tags_paged(key, MIGRATE_LEGACY_PAGE, progress).await
    }

    pub(super) async fn migrate_legacy_small_tags_paged(
        &self,
        key: &paseto_v4::Key,
        page_size: i64,
        progress: Option<&LegacyMigrationProgress>,
    ) -> Result<SmallTagsMigrationStats> {
        if !self.has_legacy_encrypted_small_tags().await? {
            return Ok(SmallTagsMigrationStats::default());
        }

        let key = DecryptionKey::new(key.clone());
        let mut stats = SmallTagsMigrationStats::default();
        let mut cursor = None;
        loop {
            let page = fetch_legacy_page(
                self.sqlite.pool(),
                LegacyPageScope::SmallTags,
                cursor.as_ref(),
                page_size,
            )
            .await?;
            let Some(next_cursor) = LegacyPageCursor::after_page(&page) else {
                break;
            };
            cursor = Some(next_cursor);

            let key = key.clone();
            let decoded = map_parallel(page, move |legacy_row| match legacy_row {
                LegacyStoreRecord::Encrypted(record) => {
                    decode_synced_small_tag_record(record, &key)
                }
                LegacyStoreRecord::Malformed(meta) => {
                    SyncedSmallTagEntry(SyncedSmallTagEntryKind::Skipped(SkippedRecord::from_meta(
                        meta,
                        SkipReason::Corrupt,
                    )))
                }
            })
            .await;

            let page_stats = self.apply_legacy_small_tags_page(&decoded).await?;
            stats.migrated += page_stats.migrated;
            stats.skipped += page_stats.skipped;
            if let Some(progress) = progress {
                progress.advance(decoded.len() as u64);
            }
        }

        if stats.migrated > 0 || stats.skipped > 0 {
            self.compact_after_legacy_migration().await;
        }

        Ok(stats)
    }

    async fn apply_legacy_small_tags_page(
        &self,
        entries: &[SyncedSmallTagEntry],
    ) -> Result<SmallTagsMigrationStats> {
        let mut tx = self.begin_log_tx().await?;
        let mut stats = SmallTagsMigrationStats::default();

        for entry in entries {
            match &entry.0 {
                SyncedSmallTagEntryKind::Decoded { meta, payload } => {
                    if tx.clear_legacy_payload(meta.id).await? == LegacyRowMigration::Migrated {
                        payload.insert_in_tx(tx.payloads(), meta.id).await?;
                        stats.migrated += 1;
                    }
                }
                SyncedSmallTagEntryKind::Skipped(skipped) => {
                    if tx.skip_legacy_payload(skipped.id, skipped.reason).await?
                        == LegacyRowMigration::Migrated
                    {
                        stats.skipped += 1;
                    }
                }
            }
        }

        tx.commit().await?;
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::{
        HAS_PAYLOAD_IN_TAG_SQL, HAS_SMALL_TAG_PAYLOAD_SQL, HAS_UNSUPPORTED_TAG_PAYLOAD_SQL,
        HandledPayloadSql, SqliteStore,
    };
    use crate::legacy_migration::test_support::assert_reads_legacy_payloads_first;
    use crate::settings::test_local_timeout;

    /// The checks for remaining legacy payloads read `legacy_store_payloads` first, so that the
    /// checks stay cheap on a large store after the legacy migration.
    #[rstest]
    #[case::in_tag(HAS_PAYLOAD_IN_TAG_SQL)]
    #[case::small_tags(HAS_SMALL_TAG_PAYLOAD_SQL)]
    #[case::unsupported_tags(HAS_UNSUPPORTED_TAG_PAYLOAD_SQL)]
    #[case::any_of_every_tag(HandledPayloadSql::EVERY_TAG.any)]
    #[case::count_of_every_tag(HandledPayloadSql::EVERY_TAG.count)]
    #[case::any_without_ai_session(HandledPayloadSql::WITHOUT_AI_SESSION.any)]
    #[case::count_without_ai_session(HandledPayloadSql::WITHOUT_AI_SESSION.count)]
    #[tokio::test]
    async fn legacy_payload_checks_read_the_payloads_first(#[case] sql: &str) {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        assert_reads_legacy_payloads_first(&store, sql).await;
    }
}
