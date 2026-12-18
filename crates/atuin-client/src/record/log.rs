//! Writing log rows to the `store` table of `store.db`.
//!
//! Records that this machine creates are logged through a [`LocalAppend`], and records that sync
//! downloads or that a legacy migration decodes are logged through a [`LogTx`]. The thread store
//! writes on its own `rusqlite` connection, and it runs the same statements from [`sql`].

use atuin_common::db;
use atuin_domain::record::{HostId, RecordId, RecordIdx, RecordTag, RecordVersion};
use easy_cast::Conv;
use eyre::{Result, eyre};
use sqlx::sqlite::SqlitePool;
use uuid::Uuid;

use super::classify::{SkipReason, SkippedRecord};
use super::sqlite_store::RecordMeta;

/// The statements that write the `store` log, shared by every connection that writes it.
pub mod sql {
    use crate::record::sqlite_store::{host_id_sql, series_sql, tag_id_sql};

    /// Adds the host whose UUID bytes `?1` holds to `record_hosts`, unless `record_hosts` holds
    /// the host already.
    pub const INTERN_HOST: &str = "insert or ignore into record_hosts (host) values (?1)";

    /// Adds the tag `?1` to `record_tags`, unless `record_tags` holds the tag already.
    pub const INTERN_TAG: &str = "insert or ignore into record_tags (tag) values (?1)";

    /// Selects the next index of the series of host `?1` and tag `?2`.
    ///
    /// The index is above every index that the series holds and every index that a retry deleted
    /// from the series, because the server may already hold a record at a deleted index.
    pub const NEXT_IDX: &str = concat!(
        "select max(
             coalesce((select max(s.idx) + 1 from store s where ",
        series_sql!("s", "?1", "?2"),
        "), 0),
             coalesce((select w.next_idx from series_high_water w where ",
        series_sql!("w", "?1", "?2"),
        "), 0)
         )"
    );

    /// Inserts the log row with id `?1`, index `?2`, host `?3`, tag `?4`, timestamp `?5`, version
    /// `?6` and skip reason `?7`, unless a row with the same id or series index exists.
    ///
    /// Run [`INTERN_HOST`] and [`INTERN_TAG`] for the row's host and tag first, in the same
    /// transaction. The statement fails if `record_hosts` lacks the host or `record_tags` lacks
    /// the tag.
    pub const INSERT: &str = concat!(
        "insert into store (id, idx, host, tag, timestamp, version, skipped)
         values (?1, ?2, ",
        host_id_sql!("?3"),
        ", ",
        tag_id_sql!("?4"),
        ", ?5, ?6, ?7)
         on conflict do nothing"
    );

    /// Deletes the legacy payload of the record `?1` if the record isn't skipped.
    pub const CLEAR_LEGACY_PAYLOAD: &str = "delete from legacy_store_payloads
         where record_id = ?1
           and exists (select 1 from store where id = ?1 and skipped is null)";

    /// Marks the record `?1` skipped for reason `?2` if the record is unskipped and still holds a
    /// legacy payload.
    ///
    /// Run [`DELETE_SKIPPED_LEGACY_PAYLOAD`] after this statement in the same transaction, because
    /// a skipped record doesn't keep a legacy payload.
    pub const SKIP_LEGACY_PAYLOAD: &str = "update store set skipped = ?2
         where id = ?1
           and skipped is null
           and exists (select 1 from legacy_store_payloads where record_id = ?1)";

    /// Deletes the legacy payload of the record `?1` if the record is skipped.
    pub const DELETE_SKIPPED_LEGACY_PAYLOAD: &str = "delete from legacy_store_payloads
         where record_id = ?1
           and exists (select 1 from store where id = ?1 and skipped is not null)";
}

/// The columns of one log row.
pub struct LogRow<'a> {
    pub id: RecordId,
    pub idx: RecordIdx,
    pub host: HostId,
    pub tag: &'a RecordTag,
    pub timestamp: u64,
    pub version: &'a RecordVersion,
    pub skipped: Option<SkipReason>,
}

impl<'a> LogRow<'a> {
    /// The row that logs the decoded record that `meta` describes.
    pub const fn decoded(meta: &'a RecordMeta) -> Self {
        Self {
            id: meta.id,
            idx: meta.idx,
            host: meta.host,
            tag: &meta.tag,
            timestamp: meta.timestamp,
            version: &meta.version,
            skipped: None,
        }
    }

    /// The row that logs `skipped`.
    pub const fn skipped(skipped: &'a SkippedRecord) -> Self {
        Self {
            id: skipped.id,
            idx: skipped.idx,
            host: skipped.host,
            tag: &skipped.tag,
            timestamp: skipped.timestamp,
            version: &skipped.version,
            skipped: Some(skipped.reason),
        }
    }
}

/// Outcome of inserting a payloadless log row into `store`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogRowInsert {
    Inserted,
    AlreadyPresent,
}

impl LogRowInsert {
    const fn from_rows_affected(rows: u64) -> Self {
        if rows == 1 {
            Self::Inserted
        } else {
            Self::AlreadyPresent
        }
    }
}

/// Outcome of migrating one legacy row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyRowMigration {
    Migrated,
    /// Another migration pass already decoded or skipped the row.
    AlreadyMigrated,
}

impl LegacyRowMigration {
    const fn from_rows_affected(rows: u64) -> Self {
        if rows == 1 {
            Self::Migrated
        } else {
            Self::AlreadyMigrated
        }
    }
}

type Transaction = sqlx::Transaction<'static, sqlx::Sqlite>;

/// Adds `host` to `record_hosts` and `tag` to `record_tags` inside `tx`, so that log rows of the
/// series can refer to them.
async fn intern_series(tx: &mut Transaction, host: HostId, tag: &RecordTag) -> Result<()> {
    db::query(sql::INTERN_HOST).bind(host.0.as_bytes().as_slice()).execute(&mut **tx).await?;
    db::query(sql::INTERN_TAG).bind(tag.as_str()).execute(&mut **tx).await?;
    Ok(())
}

/// Inserts `row` into `store` inside `tx`, after [`intern_series`] interned the row's series.
async fn insert_interned_row(tx: &mut Transaction, row: &LogRow<'_>) -> Result<LogRowInsert> {
    let res = db::query(sql::INSERT)
        .bind(row.id.0.as_bytes().as_slice())
        .bind(i64::conv(row.idx))
        .bind(row.host.0.as_bytes().as_slice())
        .bind(row.tag.as_str())
        .bind(i64::conv(row.timestamp))
        .bind(row.version.as_str())
        .bind(row.skipped.map(<&'static str>::from))
        .execute(&mut **tx)
        .await?;

    Ok(LogRowInsert::from_rows_affected(res.rows_affected()))
}

/// Inserts `row` into `store` inside `tx`.
pub(super) async fn insert_row(tx: &mut Transaction, row: &LogRow<'_>) -> Result<LogRowInsert> {
    intern_series(tx, row.host, row.tag).await?;
    insert_interned_row(tx, row).await
}

/// A transaction that appends local records to one `(host, tag)` series.
///
/// Dropping a `LocalAppend` without calling [`LocalAppend::commit`] rolls back every record that it
/// appended.
pub struct LocalAppend<'a> {
    tx: Transaction,
    host: HostId,
    tag: &'a RecordTag,
    version: &'a RecordVersion,
    /// The index of the next record, once the first append has interned the series and read the
    /// index. The transaction holds the write lock, so no other writer moves it.
    next_idx: Option<RecordIdx>,
}

/// A record that [`LocalAppend::append`] logged, whose payload still needs to be inserted.
pub struct AppendedRecord<'t> {
    pub id: RecordId,
    pub idx: RecordIdx,
    /// The transaction in which to insert the payload.
    pub tx: &'t mut Transaction,
}

impl<'a> LocalAppend<'a> {
    pub(super) async fn begin(
        pool: &SqlitePool,
        host: HostId,
        tag: &'a RecordTag,
        version: &'a RecordVersion,
    ) -> Result<Self> {
        Ok(Self {
            tx: pool.begin_with("BEGIN IMMEDIATE").await?,
            host,
            tag,
            version,
            next_idx: None,
        })
    }

    /// The transaction, for reading and writing payload rows outside of [`Self::append`].
    pub const fn tx(&mut self) -> &mut Transaction {
        &mut self.tx
    }

    /// Logs a new record at the next index of the series.
    ///
    /// Returns an error if the index is taken, so that a caller never inserts a payload row
    /// without its log row.
    pub async fn append(&mut self) -> Result<AppendedRecord<'_>> {
        let idx = match self.next_idx {
            Some(idx) => idx,
            None => self.start_series().await?,
        };
        let id = RecordId(Uuid::now_v7());
        let inserted = insert_interned_row(&mut self.tx, &LogRow {
            id,
            idx,
            host: self.host,
            tag: self.tag,
            timestamp: u64::conv(jiff::Timestamp::now().as_nanosecond()),
            version: self.version,
            skipped: None,
        })
        .await?;
        if inserted == LogRowInsert::AlreadyPresent {
            return Err(eyre!(
                "index {idx} of the {} series of host {} is already taken",
                self.tag,
                self.host.0
            ));
        }
        self.next_idx = Some(idx + 1);

        Ok(AppendedRecord {
            id,
            idx,
            tx: &mut self.tx,
        })
    }

    /// Interns the series and reads the index of the series' next record.
    async fn start_series(&mut self) -> Result<RecordIdx> {
        intern_series(&mut self.tx, self.host, self.tag).await?;
        let next_idx: i64 = db::query_scalar(sql::NEXT_IDX)
            .bind(self.host.0.as_bytes().as_slice())
            .bind(self.tag.as_str())
            .fetch_one(&mut *self.tx)
            .await?;
        Ok(u64::conv(next_idx))
    }

    /// Commits every record that this transaction appended.
    pub async fn commit(self) -> Result<()> {
        self.tx.commit().await?;
        Ok(())
    }
}

/// A transaction that logs records that sync downloaded or that a legacy migration decoded,
/// together with their payload rows.
///
/// Dropping a `LogTx` without calling [`LogTx::commit`] rolls back every row that it wrote.
pub struct LogTx {
    tx: Transaction,
    interned: InternedSeries,
}

/// The series that a transaction interned last, so that the log rows of the same series skip the
/// statements that intern the series' host and tag.
///
/// A memo must live only as long as its transaction, so that a rollback discards the memo with
/// the host and tag rows that the transaction interned.
#[derive(Debug, Default)]
pub struct InternedSeries {
    last: Option<SeriesKey>,
}

/// The host and the tag of a series.
#[derive(Debug)]
struct SeriesKey {
    host: HostId,
    tag: RecordTag,
}

impl InternedSeries {
    /// Whether the series of `host` and `tag` is the one that the transaction interned last.
    #[must_use]
    pub fn is_last(&self, host: HostId, tag: &RecordTag) -> bool {
        self.last.as_ref().is_some_and(|last| last.host == host && last.tag == *tag)
    }

    /// Remembers the series of `host` and `tag` as the one that the transaction interned last.
    pub fn remember(&mut self, host: HostId, tag: &RecordTag) {
        self.last = Some(SeriesKey {
            host,
            tag: tag.clone(),
        });
    }
}

impl LogTx {
    pub(super) async fn begin(pool: &SqlitePool) -> Result<Self> {
        Ok(Self {
            tx: pool.begin_with("BEGIN IMMEDIATE").await?,
            interned: InternedSeries::default(),
        })
    }

    /// Inserts `row`, interning the row's series unless the last row was of the same series.
    async fn insert_row(&mut self, row: &LogRow<'_>) -> Result<LogRowInsert> {
        if !self.interned.is_last(row.host, row.tag) {
            intern_series(&mut self.tx, row.host, row.tag).await?;
            self.interned.remember(row.host, row.tag);
        }
        insert_interned_row(&mut self.tx, row).await
    }

    /// The transaction, for writing the payload rows of the logged records.
    pub const fn payloads(&mut self) -> &mut Transaction {
        &mut self.tx
    }

    /// Logs the decoded record that `meta` describes.
    ///
    /// Returns [`LogRowInsert::AlreadyPresent`] if a row with the same id or series index exists.
    pub async fn insert(&mut self, meta: &RecordMeta) -> Result<LogRowInsert> {
        self.insert_row(&LogRow::decoded(meta)).await
    }

    /// Logs `skipped` as a payloadless skipped row.
    pub async fn insert_skipped(&mut self, skipped: &SkippedRecord) -> Result<()> {
        let _ = self.insert_row(&LogRow::skipped(skipped)).await?;
        Ok(())
    }

    /// Deletes the legacy payload of the unskipped record `id`, after the record was decoded into
    /// its typed table.
    pub async fn clear_legacy_payload(&mut self, id: RecordId) -> Result<LegacyRowMigration> {
        let res = db::query(sql::CLEAR_LEGACY_PAYLOAD)
            .bind(id.0.as_bytes().as_slice())
            .execute(&mut *self.tx)
            .await?;
        Ok(LegacyRowMigration::from_rows_affected(res.rows_affected()))
    }

    /// Marks the unmigrated legacy record `id` skipped for `reason`, and deletes the record's
    /// legacy payload.
    ///
    /// A retry deletes the skipped row, and sync then downloads the record again.
    pub async fn skip_legacy_payload(
        &mut self,
        id: RecordId,
        reason: SkipReason,
    ) -> Result<LegacyRowMigration> {
        let id = id.0.as_bytes().as_slice();
        let res = db::query(sql::SKIP_LEGACY_PAYLOAD)
            .bind(id)
            .bind(reason.as_ref())
            .execute(&mut *self.tx)
            .await?;
        db::query(sql::DELETE_SKIPPED_LEGACY_PAYLOAD).bind(id).execute(&mut *self.tx).await?;
        Ok(LegacyRowMigration::from_rows_affected(res.rows_affected()))
    }

    /// Commits every row that this transaction wrote.
    pub async fn commit(self) -> Result<()> {
        self.tx.commit().await?;
        Ok(())
    }
}
