//! How far the sidecar has been reprojected from the record store, per record series.
//!
//! Reprojection replays a series in idx order and only moves its watermark once the appends
//! below it have committed. Those appends and the watermark live in the same WAL database, so a
//! watermark that survives a crash implies every append it covers does too; a crash in between
//! merely replays some records, which `append`'s `ON CONFLICT` keying makes harmless.
//!
//! Anything that clears watermarks or deletes projected rows is an invalidation, and bumps the
//! [`Generation`] in the same transaction. A reprojection moves a watermark only while the
//! generation is the one it read before replaying, so it never records as projected what an
//! invalidation removed or asked to be replayed meanwhile (see `projection_state` in the schema).

use std::collections::HashMap;
use std::path::Path;
use std::str::FromStr;

use atuin_common::db::sqlite::Sqlite;
use atuin_common::db::{self};
use atuin_domain::record::{HostId, RecordId, RecordIdx, RecordSeriesKey, RecordTag};
use sqlx::SqliteConnection;
use tracing::warn;
use uuid::Uuid;

use super::damage::CheckDamage as _;
use super::{AiSessionDatabase, ContentFormat, DbError};

/// Record an invalidation: the statement [`AiSessionDatabase::bump_generation`] runs, for the
/// writer to run too.
pub(super) const BUMP_GENERATION: &str =
    "UPDATE projection_state SET generation = generation + 1 WHERE id = 0";

/// This query returns whether smolqlite packs the database's messages and so keeps idleness
/// checkpoints.
pub(super) const HAS_CHECKPOINTS: &str = "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = \
                                          'table' AND name = '_smolqlite_1_checkpoints')";

/// Lower smolqlite's idleness checkpoints to the largest `seq` left, for a transaction that
/// deleted messages to run before it commits.
///
/// smolqlite counts a message as idle since a checkpoint whose `seq` reaches the message's. SQLite
/// hands out the `seq` of deleted messages again, so without this, the messages written after the
/// newest were deleted would count as idle since long before they were written. smolqlite would
/// then pack each of them at once into a small chunk of its coldest tier.
// TODO: Remove this, and its uses, once Atuin depends on a smolqlite release with
// https://github.com/atuinsh/smolqlite/pull/125, which lowers the checkpoints at each pass.
pub(super) const CLAMP_CHECKPOINTS: &str = "UPDATE _smolqlite_1_checkpoints SET counter = (SELECT \
                                            coalesce(max(seq), 0) FROM messages) WHERE counter > \
                                            (SELECT coalesce(max(seq), 0) FROM messages)";

/// The last record of a series the sidecar has projected, and every one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Watermark {
    pub idx: RecordIdx,
    pub record_id: RecordId,
}

/// How many invalidations the sidecar has seen. Read one before replaying records, and pass it
/// to [`AiSessionDatabase::advance_reproject_watermark`]: the watermark moves only if no
/// invalidation happened in between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Generation(pub(super) i64);

impl AiSessionDatabase {
    /// Every series' watermark. A series without one must be replayed from its first record.
    pub async fn reproject_watermarks(
        &self,
    ) -> Result<HashMap<RecordSeriesKey, Watermark>, DbError> {
        // An `idx` that is not an integer (SQLite keeps what it cannot convert) reads as NULL
        // rather than failing every row.
        let rows: Vec<(i64, String, String, Option<i64>, String)> = db::query_as(
            "SELECT rowid, host, tag, CASE WHEN typeof(idx) = 'integer' THEN idx END, record_id \
             FROM reproject_watermark",
        )
        .fetch_all(self.db.pool())
        .await
        .checked(&self.damage)?;

        let mut marks = HashMap::with_capacity(rows.len());
        for (rowid, host, tag, idx, record_id) in rows {
            let parsed_idx = idx.map(u64::try_from);
            let (Ok(host_id), Ok(record_uuid), Some(Ok(mark_idx))) =
                (Uuid::from_str(&host), Uuid::from_str(&record_id), parsed_idx)
            else {
                // An unreadable row is as good as none: the series is replayed from its start.
                // Delete it, or it would stand in the way of the watermark that replay writes
                // (which only ever inserts where there is none). Nothing it named is lost, so this
                // is no invalidation; exactly this row goes, not one written meanwhile.
                warn!(host, tag, idx, record_id, "deleting malformed reprojection watermark");
                db::query(
                    "DELETE FROM reproject_watermark WHERE rowid = ? AND host = ? AND tag = ? AND \
                     record_id = ?",
                )
                .bind(rowid)
                .bind(&host)
                .bind(&tag)
                .bind(&record_id)
                .execute(self.db.pool())
                .await
                .checked(&self.damage)?;
                continue;
            };
            let (host, record_id, idx) = (host_id, record_uuid, mark_idx);
            marks.insert(RecordSeriesKey::new(HostId(host), RecordTag::from(tag)), Watermark {
                idx,
                record_id: RecordId(record_id),
            });
        }

        Ok(marks)
    }

    /// The current invalidation [`Generation`].
    pub async fn projection_generation(&self) -> Result<Generation, DbError> {
        let generation: i64 =
            db::query_scalar("SELECT generation FROM projection_state WHERE id = 0")
                .fetch_one(self.db.pool())
                .await
                .checked(&self.damage)?;
        Ok(Generation(generation))
    }

    /// Move `series`' watermark from `from` to `to`, only if it still is `from` and no
    /// invalidation happened since `generation` was read. Returns false otherwise, leaving it
    /// alone: the caller must start that series over rather than skip what the invalidation
    /// asked for.
    ///
    /// Call only once the appends of every record up to `to` have committed.
    pub async fn advance_reproject_watermark(
        &self,
        series: &RecordSeriesKey,
        generation: Generation,
        from: Option<Watermark>,
        to: Watermark,
    ) -> Result<bool, DbError> {
        let host = series.host_id.as_hyphenated().to_string();
        let idx = i64::try_from(to.idx).unwrap_or(i64::MAX);
        let record_id = to.record_id.as_hyphenated().to_string();

        // Each statement tests the generation as it writes, so an invalidation lands either
        // before it (and the write does nothing) or after it (and clears what it wrote).
        let done = match from {
            Some(from) => db::query(
                "UPDATE reproject_watermark SET idx = ?, record_id = ? WHERE host = ? AND tag = ? \
                 AND idx = ? AND record_id = ? AND (SELECT generation FROM projection_state WHERE \
                 id = 0) = ?",
            )
            .bind(idx)
            .bind(record_id)
            .bind(host)
            .bind(series.tag.as_str())
            .bind(i64::try_from(from.idx).unwrap_or(i64::MAX))
            .bind(from.record_id.as_hyphenated().to_string())
            .bind(generation.0)
            .execute(self.db.pool())
            .await
            .checked(&self.damage)?,
            None => {
                // The `WHERE` also settles the upsert's parsing ambiguity after a `SELECT`.
                db::query(
                    "INSERT INTO reproject_watermark (host, tag, idx, record_id) SELECT ?, ?, ?, \
                     ? WHERE (SELECT generation FROM projection_state WHERE id = 0) = ? ON \
                     CONFLICT(host, tag) DO NOTHING",
                )
                .bind(host)
                .bind(series.tag.as_str())
                .bind(idx)
                .bind(record_id)
                .bind(generation.0)
                .execute(self.db.pool())
                .await
                .checked(&self.damage)?
            }
        };

        Ok(done.rows_affected() == 1)
    }

    /// Forget every watermark: the next reprojection replays the whole record store.
    pub async fn clear_reproject_watermarks(&self) -> Result<(), DbError> {
        let mut tx = self.db.pool().begin_with("BEGIN IMMEDIATE").await?;
        db::query("DELETE FROM reproject_watermark").execute(&mut *tx).await?;
        Self::bump_generation(&mut tx).await?;
        tx.commit().await?;
        self.wake_index();
        Ok(())
    }

    /// Make sure the watermarks were made with the key whose PASERK id is `key_id`, clearing
    /// them all when they were not (or when that is unknown, as in a new sidecar). Returns whether
    /// it cleared them.
    ///
    /// A record the key cannot decrypt holds its series' watermark below it, so a stale key
    /// never moves a watermark past what the right one could project. This covers the rest: once
    /// the key changes, everything is replayed with the new one.
    pub async fn check_projection_key(&self, key_id: &str) -> Result<bool, DbError> {
        let mut tx = self.db.pool().begin_with("BEGIN IMMEDIATE").await?;
        let stored: Option<String> =
            db::query_scalar("SELECT key_id FROM projection_state WHERE id = 0")
                .fetch_one(&mut *tx)
                .await?;
        if stored.as_deref() == Some(key_id) {
            return Ok(false);
        }

        db::query("DELETE FROM reproject_watermark").execute(&mut *tx).await?;
        db::query("UPDATE projection_state SET key_id = ? WHERE id = 0")
            .bind(key_id)
            .execute(&mut *tx)
            .await?;
        Self::bump_generation(&mut tx).await?;
        tx.commit().await?;
        self.wake_index();
        Ok(true)
    }

    /// Record an invalidation, inside the transaction making it.
    pub(super) async fn bump_generation(conn: &mut SqliteConnection) -> Result<(), DbError> {
        db::query(BUMP_GENERATION).execute(conn).await?;
        Ok(())
    }

    /// Make the next reprojection into the sidecar at `path` a full one, without migrating or
    /// otherwise opening it for use. For the maintenance commands that rewrite the record store
    /// while the daemon (which owns the sidecar) may be running: a reprojection the daemon has in
    /// flight notices, and starts over. A missing sidecar is replayed in full anyway.
    pub async fn invalidate_projection(path: impl AsRef<Path>) -> Result<(), DbError> {
        let path = path.as_ref();
        if !path.exists() {
            return Ok(());
        }

        ContentFormat::of(path)?.load()?;
        let sqlite = Sqlite::builder(path.as_os_str()).restrict_permissions().open().await?;
        let result = Self::invalidate_tables(&sqlite).await;
        sqlite.pool().close().await;
        result
    }

    /// Delete everything projected into the sidecar from the record store (sessions, messages,
    /// their search index, model call attribution and groups) and every watermark, so the next
    /// reprojection rebuilds it from the records alone. For the maintenance commands that delete
    /// records (`atuin store purge`, `atuin store pull --force`) or ask for a rebuild (`atuin store
    /// rebuild ai-session`), which have the daemon do it (see its `rebuild`):
    /// [`Self::invalidate_projection`] only replays, and a replay only adds, so what the deleted
    /// records projected would stay.
    ///
    /// One invalidation, bumping the [`Generation`], so a reprojection in flight starts over rather
    /// than record as projected what this deleted. Capture's checkpoints stay: they say how far
    /// each native transcript was read into the record store, which this does not change. Callers
    /// hold [`Self::lock_local_projection`] so no capture is midway.
    pub async fn reset(&self) -> Result<(), DbError> {
        // First, and durably: the database from before smolqlite still holds what this deletes,
        // and going back to it would bring that back.
        if let Some(fallback) = &self.fallback {
            fallback.remove()?;
        }
        let mut tx = self.db.pool().begin_with("BEGIN IMMEDIATE").await?;
        // Messages first: they reference their sessions.
        for sql in [
            "DELETE FROM search_removals",
            "DELETE FROM deleted_messages",
            "DELETE FROM deleted_tool_calls",
            "DELETE FROM deleted_threads",
            "DELETE FROM harness_replay",
            "DELETE FROM session_terms",
            "DELETE FROM msg_meta",
            "DELETE FROM messages",
            "DELETE FROM calls",
            "DELETE FROM sessions",
            "DELETE FROM reproject_watermark",
        ] {
            db::query(sql).execute(&mut *tx).await?;
        }
        let packed: bool = db::query_scalar(HAS_CHECKPOINTS).fetch_one(&mut *tx).await?;
        if packed {
            db::query(CLAMP_CHECKPOINTS).execute(&mut *tx).await?;
        }
        db::query(
            "UPDATE projection_state SET search_index_ready = 1, last_removal = 0 WHERE id = 0",
        )
        .execute(&mut *tx)
        .await?;
        Self::bump_generation(&mut tx).await?;
        tx.commit().await?;
        self.wake_index();
        Ok(())
    }

    /// [`Self::invalidate_projection`] over an open sidecar.
    async fn invalidate_tables(sqlite: &Sqlite) -> Result<(), DbError> {
        let mut tx = sqlite.pool().begin_with("BEGIN IMMEDIATE").await?;
        db::query("DELETE FROM reproject_watermark").execute(&mut *tx).await?;
        Self::bump_generation(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }
}
