//! Reads of the record log: metadata, indexes, lengths, gaps, and status.

use std::ops::{Range, RangeInclusive};

use atuin_common::db;
use atuin_domain::record::{HostId, RecordId, RecordIdx, RecordSeriesKey, RecordStatus, RecordTag};
use easy_cast::Conv;
use eyre::{Result, eyre};
use futures::TryStreamExt as _;
use tracing::instrument;
use uuid::Uuid;

use super::{RecordMeta, SqliteStore};
use crate::record::stored;
use crate::record::stored::RawStoreRow;

/// Counts the records with the tag `?1` that aren't skipped.
///
/// Subtracting the partial-index count of skipped rows from the covering-index count keeps SQLite
/// on `idx_store_tag_timestamp` and `idx_store_skipped` instead of scanning `store`.
pub(super) const LEN_TAG_SQL: &str = concat!(
    "select (select count(*) from store where tag = ",
    tag_id_sql!("?1"),
    ") - (select count(*) from store where skipped is not null and +tag = ",
    tag_id_sql!("?1"),
    ")"
);

/// The highest index that a series holds.
#[derive(sqlx::FromRow)]
struct SeriesLastIdxRow {
    host: Uuid,
    tag: String,
    last_idx: i64,
}

impl SqliteStore {
    /// Loads up to `limit` raw log rows in `series` whose index falls within `range`, ordered by
    /// ascending index.
    pub(crate) async fn page_raw_store_rows(
        &self,
        series: &RecordSeriesKey,
        range: RangeInclusive<RecordIdx>,
        limit: u64,
    ) -> Result<Vec<RawStoreRow>> {
        Ok(stored::page_rows(self.sqlite.pool(), series, range, limit).await?)
    }

    /// Loads a single raw log row by `id` from `store` and `legacy_store_payloads`, if present.
    #[cfg(test)]
    pub(crate) async fn get_raw_store_row(&self, id: RecordId) -> Result<Option<RawStoreRow>> {
        Ok(stored::get_row(self.sqlite.pool(), id).await?)
    }

    /// Returns metadata for the non-skipped record with `id`, if one exists.
    #[instrument(level = "trace", skip_all, fields(id = ?id), err)]
    pub async fn meta(&self, id: RecordId) -> Result<Option<RecordMeta>> {
        let meta = db::query_as::<_, RecordMeta>(concat!(
            "select ",
            store_meta_columns!(),
            " from store s where s.id = ?1 and s.skipped is null"
        ))
        .bind(id.0.as_bytes().as_slice())
        .fetch_optional(self.sqlite.pool())
        .await?;

        Ok(meta)
    }

    /// Returns metadata for the non-skipped record at `idx` in `series`, if one exists.
    #[cfg(test)]
    #[instrument(level = "trace", skip_all, fields(host = ?series.host_id, tag = ?series.tag, idx), err)]
    pub async fn idx_meta(
        &self,
        series: &RecordSeriesKey,
        idx: RecordIdx,
    ) -> Result<Option<RecordMeta>> {
        let meta = db::query_as::<_, RecordMeta>(concat!(
            "select ",
            store_meta_columns!(),
            " from store s where s.idx = ?1 and ",
            series_sql!("s", "?2", "?3"),
            " and s.skipped is null"
        ))
        .bind(i64::conv(idx))
        .bind(series.host_id.0.as_bytes().as_slice())
        .bind(series.tag.as_str())
        .fetch_optional(self.sqlite.pool())
        .await?;

        Ok(meta)
    }

    /// Returns metadata for the earliest non-skipped record in `series`, if one exists.
    #[instrument(level = "trace", skip_all, fields(host = ?series.host_id, tag = ?series.tag), err)]
    pub async fn first_meta(&self, series: &RecordSeriesKey) -> Result<Option<RecordMeta>> {
        let meta = db::query_as::<_, RecordMeta>(concat!(
            "select ",
            store_meta_columns!(),
            " from store s where ",
            series_sql!("s", "?1", "?2"),
            " and s.skipped is null order by s.idx asc limit 1"
        ))
        .bind(series.host_id.as_bytes().as_slice())
        .bind(series.tag.as_str())
        .fetch_optional(self.sqlite.pool())
        .await?;

        Ok(meta)
    }

    /// Returns metadata for the latest non-skipped record in `series`, if one exists.
    #[instrument(level = "trace", skip_all, fields(host = ?series.host_id, tag = ?series.tag), err)]
    pub async fn last_meta(&self, series: &RecordSeriesKey) -> Result<Option<RecordMeta>> {
        let meta = db::query_as::<_, RecordMeta>(concat!(
            "select ",
            store_meta_columns!(),
            " from store s where ",
            series_sql!("s", "?1", "?2"),
            " and s.skipped is null order by s.idx desc limit 1"
        ))
        .bind(series.host_id.as_bytes().as_slice())
        .bind(series.tag.as_str())
        .fetch_optional(self.sqlite.pool())
        .await?;

        Ok(meta)
    }

    /// Returns up to `limit` non-skipped metadata rows in `series` starting at `idx`, ordered by
    /// ascending index.
    #[instrument(level = "trace", skip_all, fields(host = ?series.host_id, tag = ?series.tag, idx, limit), err)]
    pub async fn next_meta(
        &self,
        series: &RecordSeriesKey,
        idx: RecordIdx,
        limit: u64,
    ) -> Result<Vec<RecordMeta>> {
        let rows = db::query_as::<_, RecordMeta>(concat!(
            "select ",
            store_meta_columns!(),
            " from store s where s.idx >= ?1 and ",
            series_sql!("s", "?2", "?3"),
            " and s.skipped is null order by s.idx asc limit ?4"
        ))
        .bind(i64::conv(idx))
        .bind(series.host_id.as_bytes().as_slice())
        .bind(series.tag.as_str())
        .bind(i64::conv(limit))
        .fetch_all(self.sqlite.pool())
        .await?;

        Ok(rows)
    }

    /// Returns metadata for every non-skipped record with `tag`, ordered by ascending timestamp.
    #[cfg(test)]
    #[instrument(level = "trace", skip_all, fields(tag = ?tag), err)]
    pub async fn all_meta_tagged(&self, tag: &RecordTag) -> Result<Vec<RecordMeta>> {
        let rows = db::query_as::<_, RecordMeta>(concat!(
            "select ",
            store_meta_columns!(),
            " from store s where s.tag = ",
            tag_id_sql!("?1"),
            " and s.skipped is null order by s.timestamp asc"
        ))
        .bind(tag.as_str())
        .fetch_all(self.sqlite.pool())
        .await?;

        Ok(rows)
    }

    /// Returns the highest index stored for `series`, including skipped rows.
    #[instrument(level = "trace", skip_all, fields(host = ?series.host_id, tag = ?series.tag), err)]
    pub async fn last_idx(&self, series: &RecordSeriesKey) -> Result<Option<RecordIdx>> {
        let max_idx: Option<i64> = db::query_scalar(concat!(
            "select max(s.idx) from store s where ",
            series_sql!("s", "?1", "?2")
        ))
        .bind(series.host_id.as_bytes().as_slice())
        .bind(series.tag.as_str())
        .fetch_one(self.sqlite.pool())
        .await?;

        Ok(max_idx.map(u64::conv))
    }

    #[instrument(level = "trace", skip_all, err)]
    pub async fn len_all(&self) -> Result<u64> {
        let res: Result<(i64,), sqlx::Error> =
            db::query_as("select count(*) from store").fetch_one(self.sqlite.pool()).await;
        match res {
            Err(e) => Err(eyre!("failed to fetch local store len: {}", e)),
            Ok(v) => Ok(u64::conv(v.0)),
        }
    }

    #[instrument(level = "trace", skip_all, fields(tag = ?tag), err)]
    pub async fn len_tag(&self, tag: &RecordTag) -> Result<u64> {
        let count: i64 = db::query_scalar(LEN_TAG_SQL)
            .bind(tag.as_str())
            .fetch_one(self.sqlite.pool())
            .await
            .map_err(|e| eyre!("failed to fetch local store len: {}", e))?;

        Ok(u64::conv(count))
    }

    #[instrument(level = "trace", skip_all, fields(host = ?series.host_id, tag = ?series.tag), err)]
    pub async fn len(&self, series: &RecordSeriesKey) -> Result<u64> {
        Ok(self.last_idx(series).await?.map_or(0, |idx| idx + 1))
    }

    /// Returns the smallest `idx >= from` that lacks a record for `(host, tag)`.
    ///
    /// Unlike `last_idx() + 1`, this points at an interior hole when one exists.
    #[instrument(level = "trace", skip_all, fields(host = ?series.host_id, tag = ?series.tag, from = from), err)]
    pub async fn first_gap(&self, series: &RecordSeriesKey, from: RecordIdx) -> Result<RecordIdx> {
        let gap: Option<i64> = db::query_scalar(concat!(
            "select min(idx) from (
                 select s.idx + 1 as idx from store s where ",
            series_sql!("s", "?1", "?2"),
            " and s.idx >= ?3
                 union
                 select ?3
             ) as candidates
             where idx not in (select s.idx from store s where ",
            series_sql!("s", "?1", "?2"),
            " and s.idx >= ?3)"
        ))
        .bind(series.host_id.as_bytes().as_slice())
        .bind(series.tag.as_str())
        .bind(i64::conv(from))
        .fetch_one(self.sqlite.pool())
        .await?;

        Ok(gap.map_or(from, u64::conv))
    }

    /// Returns the smallest index above `idx` that `series` holds, including skipped rows.
    #[instrument(level = "trace", skip_all, fields(host = ?series.host_id, tag = ?series.tag, idx), err)]
    pub async fn next_present_idx(
        &self,
        series: &RecordSeriesKey,
        idx: RecordIdx,
    ) -> Result<Option<RecordIdx>> {
        let next: Option<i64> = db::query_scalar(concat!(
            "select min(s.idx) from store s where ",
            series_sql!("s", "?1", "?2"),
            " and s.idx > ?3"
        ))
        .bind(series.host_id.as_bytes().as_slice())
        .bind(series.tag.as_str())
        .bind(i64::conv(idx))
        .fetch_one(self.sqlite.pool())
        .await?;

        Ok(next.map(u64::conv))
    }

    /// Get the total number of records in the given range.
    #[instrument(level = "trace", skip_all, fields(host = ?series.host_id, tag = ?series.tag, ?range), err)]
    pub async fn count_in(
        &self,
        series: &RecordSeriesKey,
        range: &Range<RecordIdx>,
    ) -> Result<u64> {
        let count: i64 = db::query_scalar(concat!(
            "select count(*) from store s where ",
            series_sql!("s", "?1", "?2"),
            " and s.idx >= ?3 and s.idx < ?4"
        ))
        .bind(series.host_id.as_bytes().as_slice())
        .bind(series.tag.as_str())
        .bind(i64::conv(range.start))
        .bind(i64::conv(range.end))
        .fetch_one(self.sqlite.pool())
        .await?;

        Ok(u64::conv(count))
    }

    #[instrument(level = "trace", skip_all, err)]
    pub async fn status(&self) -> Result<RecordStatus> {
        let mut status = RecordStatus::new();

        let mut rows = db::query_as::<_, SeriesLastIdxRow>(
            "select (select host from record_hosts where id = s.host) as host,
                    (select tag from record_tags where id = s.tag) as tag,
                    max(s.idx) as last_idx
             from store s
             group by s.host, s.tag",
        )
        .fetch(self.sqlite.pool());

        while let Some(row) =
            rows.try_next().await.map_err(|e| eyre!("failed to fetch local store status: {}", e))?
        {
            status.set_raw(
                RecordSeriesKey::new(HostId(row.host), RecordTag::from(row.tag)),
                u64::conv(row.last_idx),
            );
        }

        Ok(status)
    }
}
