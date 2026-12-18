//! Bookkeeping for skipped records and the retries that download them again.

use atuin_common::db;
use atuin_domain::record::{HostId, RecordSeriesKey, RecordStatus, RecordTag, RecordVersion};
use easy_cast::Conv;
use eyre::Result;
use futures::TryStreamExt as _;
use tracing::instrument;
use uuid::Uuid;

use super::SqliteStore;
use crate::record::classify::{
    SkipReason, SkippedRecord, decode_fingerprint, is_supported_tag_version,
};

/// Counts of skipped rows in the local record store, grouped by skip reason.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SkippedCounts {
    pub wrong_key: u64,
    pub corrupt: u64,
    pub unknown_version: u64,
}

impl SkippedCounts {
    /// Returns `true` when all skipped counts are zero.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.wrong_key == 0 && self.corrupt == 0 && self.unknown_version == 0
    }

    /// Returns the total number of skipped rows across all reasons.
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.wrong_key + self.corrupt + self.unknown_version
    }
}

/// The generation of a download retry that is queued for a series.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryGeneration(i64);

/// Skipped rows that a retry deletes, so that sync downloads their records again.
#[derive(Debug, Clone, Copy)]
pub(super) enum RetryRows<'a> {
    /// Every row that was skipped for this reason.
    Reason(SkipReason),
    /// Every `unknown_version` row with this tag and version.
    UnknownVersion {
        tag: &'a str,
        version: &'a str,
    },
    /// Every `wrong_key` and `corrupt` row.
    Unreadable,
}

impl RetryRows<'_> {
    /// Pushes the SQL condition that selects these rows from `store`.
    fn push_condition(self, builder: &mut sqlx::QueryBuilder<sqlx::Sqlite>) {
        match self {
            Self::Reason(reason) => {
                builder.push("skipped = ").push_bind(<&'static str>::from(reason));
            }
            Self::UnknownVersion { tag, version } => {
                builder.push("skipped = 'unknown_version' and tag = ");
                builder.push("(select id from record_tags where tag = ").push_bind(tag).push(")");
                builder.push(" and version = ").push_bind(version);
            }
            Self::Unreadable => {
                builder.push("skipped in ('wrong_key', 'corrupt')");
            }
        }
        // A condition on `skipped` that also says `skipped is not null` lets SQLite use
        // `idx_store_skipped`.
        builder.push(" and skipped is not null");
    }
}

#[derive(sqlx::FromRow)]
struct SkippedCountRow {
    skipped: String,
    count: i64,
}

#[derive(sqlx::FromRow)]
struct HostTagCountRow {
    host: Uuid,
    tag: String,
    count: i64,
}

#[derive(sqlx::FromRow)]
struct HostTagRow {
    host: Uuid,
    tag: String,
}

#[derive(sqlx::FromRow)]
struct TagVersionRow {
    tag: String,
    version: String,
}

impl SqliteStore {
    /// Returns the number of skipped rows in `store` for `tag`.
    pub(crate) async fn skipped_count_for_tag(&self, tag: &RecordTag) -> Result<u64> {
        let count: i64 = db::query_scalar(concat!(
            "select count(*) from store where skipped is not null and +tag = ",
            tag_id_sql!("?1")
        ))
        .bind(tag.as_str())
        .fetch_one(self.sqlite.pool())
        .await?;

        Ok(u64::conv(count))
    }

    /// Inserts payloadless skipped log rows in a single transaction.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn push_skipped<'a>(
        &self,
        entries: impl IntoIterator<Item = &'a SkippedRecord, IntoIter: Send>,
    ) -> Result<()> {
        let mut entries = entries.into_iter().peekable();
        if entries.peek().is_none() {
            return Ok(());
        }

        let mut tx = self.begin_log_tx().await?;
        for skipped in entries {
            tx.insert_skipped(skipped).await?;
        }
        tx.commit().await
    }

    /// Returns the number of skipped rows in the store for each [`SkipReason`].
    #[instrument(level = "trace", skip_all, err)]
    pub async fn skipped_counts(&self) -> Result<SkippedCounts> {
        let rows: Vec<SkippedCountRow> = db::query_as(
            "select skipped, count(*) as count from store where skipped is not null group by \
             skipped",
        )
        .fetch_all(self.sqlite.pool())
        .await?;

        let mut counts = SkippedCounts::default();
        for row in rows {
            let count = u64::conv(row.count);
            match row.skipped.parse::<SkipReason>() {
                Ok(SkipReason::WrongKey) => counts.wrong_key += count,
                Ok(SkipReason::Corrupt) => counts.corrupt += count,
                Ok(SkipReason::UnknownVersion) => counts.unknown_version += count,
                Err(_) => {
                    warn!(reason = %row.skipped, count, "ignoring unrecognized skip reason");
                }
            }
        }

        Ok(counts)
    }

    /// Returns the number of `wrong_key` rows in the series that `remote` holds.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn wrong_key_count_in(&self, remote: &RecordStatus) -> Result<u64> {
        if remote.hosts.is_empty() {
            return Ok(0);
        }

        let mut rows = db::query_as::<_, HostTagCountRow>(
            "select (select host from record_hosts where id = s.host) as host,
                    (select tag from record_tags where id = s.tag) as tag,
                    count(*) as count
             from store s
             where s.skipped = 'wrong_key'
             group by s.host, s.tag",
        )
        .fetch(self.sqlite.pool());

        let mut count = 0u64;
        while let Some(row) = rows.try_next().await? {
            let host = HostId(row.host);
            let tag = RecordTag::from(row.tag);
            if remote.hosts.get(&host).is_some_and(|tags| tags.contains_key(&tag)) {
                count += u64::conv(row.count);
            }
        }

        Ok(count)
    }

    /// Returns the series that need a download pass after skipped or undecryptable rows were
    /// deleted.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn retry_series(&self) -> Result<Vec<RecordSeriesKey>> {
        Ok(db::query_as::<_, HostTagRow>(
            "select h.host, t.tag
             from retry_series r
             join record_hosts h on h.id = r.host
             join record_tags t on t.id = r.tag
             order by h.host, t.tag",
        )
        .fetch(self.sqlite.pool())
        .map_ok(|row| RecordSeriesKey::new(HostId(row.host), RecordTag::from(row.tag)))
        .try_collect()
        .await?)
    }

    /// Returns the generation of the download retry that is queued for `series`, if one is queued.
    #[instrument(level = "trace", skip_all, fields(host = ?series.host_id, tag = ?series.tag), err)]
    pub async fn queued_retry(&self, series: &RecordSeriesKey) -> Result<Option<RetryGeneration>> {
        let generation: Option<i64> = db::query_scalar(concat!(
            "select r.generation from retry_series r where ",
            series_sql!("r", "?1", "?2")
        ))
        .bind(series.host_id.as_bytes().as_slice())
        .bind(series.tag.as_str())
        .fetch_optional(self.sqlite.pool())
        .await?;

        Ok(generation.map(RetryGeneration))
    }

    /// Removes the download retry for `series` after a download pass finishes, if the retry still
    /// has `generation`.
    ///
    /// A retry that another process queued for `series` after `generation` was read stays queued
    /// for the next sync.
    #[instrument(level = "trace", skip_all, fields(host = ?series.host_id, tag = ?series.tag), err)]
    pub async fn clear_retry_series(
        &self,
        series: &RecordSeriesKey,
        generation: RetryGeneration,
    ) -> Result<()> {
        db::query(concat!(
            "delete from retry_series as r where ",
            series_sql!("r", "?1", "?2"),
            " and r.generation = ?3"
        ))
        .bind(series.host_id.as_bytes().as_slice())
        .bind(series.tag.as_str())
        .bind(generation.0)
        .execute(self.sqlite.pool())
        .await?;

        Ok(())
    }

    /// Retries the skipped rows that `rows` selects.
    ///
    /// The rows are deleted, so that sync downloads their records again. The series of the deleted
    /// rows are queued for a download retry under a new generation. Each series also keeps a
    /// high-water mark above the indexes that the deleted rows held, so that
    /// [`log::sql::NEXT_IDX`](crate::record::log::sql::NEXT_IDX) never hands out an index that the
    /// server already holds. Returns the number of rows deleted.
    pub(super) async fn retry_rows_in_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        rows: RetryRows<'_>,
    ) -> Result<u64> {
        let generation: i64 = db::query_scalar(
            "update store_meta set retry_generation = retry_generation + 1 where id = 0
             returning retry_generation",
        )
        .fetch_one(&mut **tx)
        .await?;

        let mut queue = sqlx::QueryBuilder::new(
            "insert into retry_series(host, tag, generation) select distinct host, tag, ",
        );
        queue.push_bind(generation).push(" from store where ");
        rows.push_condition(&mut queue);
        queue.push(" on conflict(host, tag) do update set generation = excluded.generation");
        queue.build().execute(&mut **tx).await?;

        db::query(
            "insert into series_high_water(host, tag, next_idx)
             select s.host, s.tag, max(s.idx) + 1
             from store s join retry_series r on r.host = s.host and r.tag = s.tag
             where r.generation = ?1
             group by s.host, s.tag
             on conflict(host, tag) do update set next_idx = max(next_idx, excluded.next_idx)",
        )
        .bind(generation)
        .execute(&mut **tx)
        .await?;

        let mut delete = sqlx::QueryBuilder::new("delete from store where ");
        rows.push_condition(&mut delete);
        let res = delete.build().execute(&mut **tx).await?;

        Ok(res.rows_affected())
    }

    /// Deletes all skipped rows matching `reason`, so that the next sync downloads their records
    /// again, and returns the number of rows deleted.
    #[cfg(test)]
    #[instrument(level = "trace", skip_all, fields(?reason), err)]
    pub async fn clear_skipped(&self, reason: SkipReason) -> Result<u64> {
        let mut tx = self.sqlite.pool().begin_with("BEGIN IMMEDIATE").await?;
        let deleted = Self::retry_rows_in_tx(&mut tx, RetryRows::Reason(reason)).await?;
        tx.commit().await?;

        Ok(deleted)
    }

    async fn has_unknown_version_rows(&self) -> Result<bool> {
        Ok(db::query("select 1 from store where skipped = 'unknown_version' limit 1")
            .fetch_optional(self.sqlite.pool())
            .await?
            .is_some())
    }

    async fn delete_supported_unknown_versions_in_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    ) -> Result<u64> {
        let pairs: Vec<TagVersionRow> = db::query_as(
            "select distinct t.tag, s.version
             from store s join record_tags t on t.id = s.tag
             where s.skipped = 'unknown_version'",
        )
        .fetch_all(&mut **tx)
        .await?;

        let mut deleted = 0u64;
        for pair in pairs {
            let tag = RecordTag::from(pair.tag.as_str());
            let version = RecordVersion::from(pair.version.as_str());
            if is_supported_tag_version(&tag, &version) {
                deleted += Self::retry_rows_in_tx(tx, RetryRows::UnknownVersion {
                    tag: &pair.tag,
                    version: &pair.version,
                })
                .await?;
            }
        }

        Ok(deleted)
    }

    /// Deletes every `unknown_version` row whose `(tag, version)` pair is supported by this build.
    #[cfg(test)]
    #[instrument(level = "trace", skip_all, err)]
    pub async fn retry_supported_unknown_versions(&self) -> Result<u64> {
        if !self.has_unknown_version_rows().await? {
            return Ok(0);
        }

        let mut tx = self.sqlite.pool().begin_with("BEGIN IMMEDIATE").await?;
        let deleted = Self::delete_supported_unknown_versions_in_tx(&mut tx).await?;
        tx.commit().await?;

        Ok(deleted)
    }

    /// Retries the supported `unknown_version` rows once for each [`decode_fingerprint`].
    ///
    /// A build that can decode more than the build that ran before it deletes those rows, so that
    /// the next sync downloads their records again. Returns the number of rows deleted. Returns
    /// `Ok(0)` without writing if the store holds no `unknown_version` rows or if this build's
    /// fingerprint was already processed.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn retry_unknown_versions_if_decoder_changed(&self) -> Result<u64> {
        self.retry_unknown_versions_for_fingerprint(&decode_fingerprint()).await
    }

    pub(super) async fn retry_unknown_versions_for_fingerprint(
        &self,
        fingerprint: &str,
    ) -> Result<u64> {
        if !self.has_unknown_version_rows().await? {
            return Ok(0);
        }

        let stored: Option<String> =
            db::query_scalar("select last_decode_fingerprint from store_meta where id = 0")
                .fetch_optional(self.sqlite.pool())
                .await?
                .flatten();
        if stored.as_deref() == Some(fingerprint) {
            return Ok(0);
        }

        let mut tx = self.sqlite.pool().begin_with("BEGIN IMMEDIATE").await?;
        let current: Option<String> =
            db::query_scalar("select last_decode_fingerprint from store_meta where id = 0")
                .fetch_optional(&mut *tx)
                .await?
                .flatten();
        if current.as_deref() == Some(fingerprint) {
            tx.rollback().await?;
            return Ok(0);
        }

        let deleted = Self::delete_supported_unknown_versions_in_tx(&mut tx).await?;
        db::query(
            "insert into store_meta (id, last_decode_fingerprint) values (0, ?1) on conflict(id) \
             do update set last_decode_fingerprint = excluded.last_decode_fingerprint",
        )
        .bind(fingerprint)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        Ok(deleted)
    }
}
