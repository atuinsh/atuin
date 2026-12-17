//! The full-text search index over the text of desktop capture contents.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;

use atuin_common::db::sqlite::fts::FtsQueryExt as _;
use atuin_common::db::sqlite::{Sqlite, SqliteBuilder, SqliteOpenOrCreateError};
use atuin_common::db::{self};
use atuin_common::string::StrExt as _;
use atuin_common::time::SystemTimeExt as _;
use atuin_desktop_capture::ContentHash;
use futures::TryStreamExt as _;
use sqlx::Row as _;
use uuid::Uuid;

use super::store::{ContentKey, IndexItem, SegmentFilter, SegmentKey, SegmentKind};

/// The version of the index's schema, which the index keeps in SQLite's `user_version`.
const VERSION: i64 = 3;

#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    #[error("the desktop capture search index could not be opened: {0}")]
    Open(#[source] SqliteOpenOrCreateError),
    #[error("the desktop capture search index failed: {0}")]
    Storage(#[from] sqlx::Error),
    #[error("the desktop capture search index holds a malformed key")]
    MalformedKey,
    #[error("a reader of the desktop capture search index kept its journal from being emptied")]
    CheckpointBusy,
}

/// The most items that one bulk statement looks up or deletes, keeping bound parameters well under
/// SQLite's limit.
const LOOKUPS_PER_STATEMENT: usize = 256;

/// A full-text index over the text, application, and title of each distinct content.
///
/// The store can rebuild everything that the index holds. The index's full-text table is
/// contentless, so a search names the matching contents and the store reads their text.
///
/// Each connection zeroes the content that a deletion frees, so that [`Self::scrub`] can leave
/// the index's files without any copy of a removed content's text. A [`Self::remove`] notes in
/// its own transaction that the index owes a scrub, so that a failed scrub, or a daemon that
/// stopped before the scrub, still leads to one.
#[derive(Debug, Clone)]
pub struct DesktopIndex {
    db: Sqlite,
    /// Held by each change of the store that the index then follows, until the index has
    /// followed the change.
    following: Arc<tokio::sync::Mutex<()>>,
    /// Serializes full-index scrubs so concurrent callers don't contend on FTS5 optimize merges or
    /// WAL checkpoints.
    scrubbing: Arc<tokio::sync::Mutex<()>>,
}

impl DesktopIndex {
    /// Opens the index at `path`, creating it or rebuilding it empty when its schema version
    /// differs.
    pub async fn open(path: &Path) -> Result<Self, IndexError> {
        Self::open_with(Sqlite::builder(path.as_os_str()).restrict_permissions().secure_delete())
            .await
    }

    async fn open_with(builder: SqliteBuilder<'_>) -> Result<Self, IndexError> {
        let db = builder.open().await.map_err(IndexError::Open)?;
        let index = Self {
            db,
            following: Arc::default(),
            scrubbing: Arc::default(),
        };
        index.migrate().await?;
        Ok(index)
    }

    async fn migrate(&self) -> Result<(), IndexError> {
        let pool = self.db.pool();
        let version: i64 = db::query_scalar("PRAGMA user_version").fetch_one(pool).await?;
        if version == VERSION {
            return Ok(());
        }

        // `auto_vacuum` lets a scrub give the freed pages back to the file system. The setting
        // takes effect in a new file when its first table is created, and in an existing file at
        // the `VACUUM`, and it holds only for the connection that set it until then.
        let mut connection = pool.acquire().await?;
        for statement in [
            "PRAGMA auto_vacuum = INCREMENTAL",
            "DROP TABLE IF EXISTS scrub_owed",
            // The permanent row of `scrub_owed` tracks monotonic counters of removals and
            // completed scrubs so a scrub can never clear a removal that arrived after it began.
            "CREATE TABLE scrub_owed(id INTEGER PRIMARY KEY CHECK (id = 1), removals INTEGER NOT \
             NULL, scrubbed INTEGER NOT NULL)",
            "INSERT INTO scrub_owed(id, removals, scrubbed) VALUES (1, 0, 0)",
            "DROP TABLE IF EXISTS text",
            "DROP TABLE IF EXISTS indexed",
            "CREATE TABLE indexed(rowid INTEGER PRIMARY KEY, segment BLOB NOT NULL, hash BLOB NOT \
             NULL, kind INTEGER NOT NULL, app_lowercase TEXT NOT NULL, started_ms INTEGER NOT \
             NULL, UNIQUE(segment, hash))",
            "DROP TABLE IF EXISTS reconciled",
            "CREATE TABLE reconciled(id INTEGER PRIMARY KEY CHECK (id = 1), record BLOB NOT NULL)",
            "CREATE VIRTUAL TABLE text USING fts5(body, app, title, content='', \
             contentless_delete=1)",
            "VACUUM",
        ] {
            db::query(statement).execute(&mut *connection).await?;
        }
        drop(connection);
        // A new file doesn't hold any text. When rebuilding an existing file, checkpoint the
        // zeroed pages into the main file before advancing `user_version`, so a failed checkpoint
        // or crash retries the rebuild on the next open.
        if version != 0 {
            self.empty_journal().await?;
        }
        db::query(sqlx::AssertSqlSafe(format!("PRAGMA user_version = {VERSION}")))
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Waits until no other caller is between a change of the store and the index's update for
    /// that change, and keeps other callers out until the guard drops.
    ///
    /// Hold the guard from a read or a removal in the store until the index has followed that
    /// change.
    /// For example, an eviction removes segments from the store and then from the index, and a
    /// reconciliation reads contents from the store and then indexes them. Without the guard, a
    /// reconciliation could index a segment after an eviction had removed the segment from the
    /// index.
    pub async fn follow_store(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.following.lock().await
    }

    /// Indexes `items`, skipping each content that the index already holds.
    pub async fn add<I: IntoIterator<Item = IndexItem>>(&self, items: I) -> Result<(), IndexError> {
        let mut items = items.into_iter().peekable();
        if items.peek().is_none() {
            return Ok(());
        }
        let mut tx = self.db.pool().begin_with("BEGIN IMMEDIATE").await?;
        Self::insert(&mut tx, items).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Indexes `items`, and then moves the reconciliation watermark to `through`, the last
    /// `Observed` record that the items cover, in one transaction.
    ///
    /// Only reconciliation moves the watermark, so that a failed [`Self::add`] of a live content
    /// cannot hide the content from later reconciliation.
    pub async fn add_reconciled<I: IntoIterator<Item = IndexItem>>(
        &self,
        items: I,
        through: Uuid,
    ) -> Result<(), IndexError> {
        let mut tx = self.db.pool().begin_with("BEGIN IMMEDIATE").await?;
        Self::insert(&mut tx, items).await?;
        db::query(
            "INSERT INTO reconciled(id, record) VALUES (1, ?) ON CONFLICT(id) DO UPDATE SET \
             record = excluded.record",
        )
        .bind(&through.as_bytes()[..])
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Inserts the items that are new.
    async fn insert<I: IntoIterator<Item = IndexItem>>(
        tx: &mut sqlx::SqliteConnection,
        items: I,
    ) -> Result<(), IndexError> {
        let mut app_lower = String::new();
        for item in items {
            write_lowercase(&item.app, &mut app_lower);
            let rowid: Option<i64> = db::query_scalar(
                "INSERT INTO indexed(segment, hash, kind, app_lowercase, started_ms) VALUES (?, \
                 ?, ?, ?, ?) ON CONFLICT DO NOTHING RETURNING rowid",
            )
            .bind(&item.key.segment.0.as_bytes()[..])
            .bind(&item.key.hash.0[..])
            .bind(kind_bit(item.kind))
            .bind(app_lower.as_str())
            .bind(item.started.saturating_unix_millis())
            .fetch_optional(&mut *tx)
            .await?;
            let Some(rowid) = rowid else {
                continue;
            };
            db::query("INSERT INTO text(rowid, body, app, title) VALUES (?, ?, ?, ?)")
                .bind(rowid)
                .bind(item.text)
                .bind(&*item.app)
                .bind(&*item.title)
                .execute(&mut *tx)
                .await?;
        }
        Ok(())
    }

    /// The contents of `keys` that the index lacks, in the order of `keys`.
    pub async fn missing(&self, keys: &[ContentKey]) -> Result<Vec<ContentKey>, IndexError> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let mut held = HashSet::with_capacity(keys.len());
        let prefix = "SELECT segment, hash FROM indexed WHERE (segment, hash) IN (VALUES ";
        let mut statement =
            String::with_capacity(prefix.len() + LOOKUPS_PER_STATEMENT.min(keys.len()) * 8 + 1);
        let mut built_len = 0;
        for chunk in keys.chunks(LOOKUPS_PER_STATEMENT) {
            if chunk.len() != built_len {
                build_pair_values_sql(&mut statement, prefix, chunk.len(), ")");
                built_len = chunk.len();
            }
            let mut query = db::query(sqlx::AssertSqlSafe(statement.as_str()))
                .persistent(chunk.len() == LOOKUPS_PER_STATEMENT);
            for key in chunk {
                query = query.bind(&key.segment.0.as_bytes()[..]).bind(&key.hash.0[..]);
            }
            let mut rows = query.fetch(self.db.pool());
            while let Some(row) = rows.try_next().await? {
                held.insert(key_from_row(&row)?);
            }
        }
        Ok(keys.iter().filter(|key| !held.contains(key)).copied().collect())
    }

    /// Removes the rows of the contents `keys`.
    pub async fn remove_contents(&self, keys: &[ContentKey]) -> Result<(), IndexError> {
        if keys.is_empty() {
            return Ok(());
        }
        let mut tx = self.db.pool().begin_with("BEGIN IMMEDIATE").await?;
        let text_prefix = "DELETE FROM text WHERE rowid IN (SELECT rowid FROM indexed WHERE \
                           (segment, hash) IN (VALUES ";
        let indexed_prefix = "DELETE FROM indexed WHERE (segment, hash) IN (VALUES ";
        let chunk_cap = LOOKUPS_PER_STATEMENT.min(keys.len()) * 8 + 2;
        let mut text_sql = String::with_capacity(text_prefix.len() + chunk_cap);
        let mut indexed_sql = String::with_capacity(indexed_prefix.len() + chunk_cap);
        let mut built_len = 0;
        for chunk in keys.chunks(LOOKUPS_PER_STATEMENT) {
            if chunk.len() != built_len {
                build_pair_values_sql(&mut text_sql, text_prefix, chunk.len(), "))");
                build_pair_values_sql(&mut indexed_sql, indexed_prefix, chunk.len(), ")");
                built_len = chunk.len();
            }
            let persistent = chunk.len() == LOOKUPS_PER_STATEMENT;
            let mut text_query =
                db::query(sqlx::AssertSqlSafe(text_sql.as_str())).persistent(persistent);
            let mut indexed_query =
                db::query(sqlx::AssertSqlSafe(indexed_sql.as_str())).persistent(persistent);
            for key in chunk {
                let segment = &key.segment.0.as_bytes()[..];
                let hash = &key.hash.0[..];
                text_query = text_query.bind(segment).bind(hash);
                indexed_query = indexed_query.bind(segment).bind(hash);
            }
            text_query.execute(&mut *tx).await?;
            indexed_query.execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Removes every content of `segments`, and notes that the index owes a
    /// [scrub](Self::scrub).
    pub async fn remove(&self, segments: &[SegmentKey]) -> Result<(), IndexError> {
        if segments.is_empty() {
            return Ok(());
        }
        let mut tx = self.db.pool().begin_with("BEGIN IMMEDIATE").await?;
        db::query(
            "INSERT INTO scrub_owed(id, removals, scrubbed) VALUES (1, 1, 0) ON CONFLICT(id) DO \
             UPDATE SET removals = removals + 1",
        )
        .execute(&mut *tx)
        .await?;
        Self::delete_segments(&mut tx, segments).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Removes every content of the evicted `segments`.
    ///
    /// The removal doesn't note a scrub, because the scrub after the store's next rewrite takes
    /// the text of evicted segments out of the index's files.
    pub async fn remove_evicted(&self, segments: &[SegmentKey]) -> Result<(), IndexError> {
        if segments.is_empty() {
            return Ok(());
        }
        let mut tx = self.db.pool().begin_with("BEGIN IMMEDIATE").await?;
        Self::delete_segments(&mut tx, segments).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn delete_segments(
        tx: &mut sqlx::SqliteConnection,
        segments: &[SegmentKey],
    ) -> Result<(), IndexError> {
        let text_prefix =
            "DELETE FROM text WHERE rowid IN (SELECT rowid FROM indexed WHERE segment IN (";
        let indexed_prefix = "DELETE FROM indexed WHERE segment IN (";
        let chunk_cap = LOOKUPS_PER_STATEMENT.min(segments.len()) * 3 + 2;
        let mut text_sql = String::with_capacity(text_prefix.len() + chunk_cap);
        let mut indexed_sql = String::with_capacity(indexed_prefix.len() + chunk_cap);
        let mut built_len = 0;
        for chunk in segments.chunks(LOOKUPS_PER_STATEMENT) {
            if chunk.len() != built_len {
                build_in_list_sql(&mut text_sql, text_prefix, chunk.len(), "))");
                build_in_list_sql(&mut indexed_sql, indexed_prefix, chunk.len(), ")");
                built_len = chunk.len();
            }
            let persistent = chunk.len() == LOOKUPS_PER_STATEMENT;
            let mut text_query =
                db::query(sqlx::AssertSqlSafe(text_sql.as_str())).persistent(persistent);
            let mut indexed_query =
                db::query(sqlx::AssertSqlSafe(indexed_sql.as_str())).persistent(persistent);
            for segment in chunk {
                let bytes = &segment.0.as_bytes()[..];
                text_query = text_query.bind(bytes);
                indexed_query = indexed_query.bind(bytes);
            }
            text_query.execute(&mut *tx).await?;
            indexed_query.execute(&mut *tx).await?;
        }
        Ok(())
    }

    /// Removes every trace of the removed contents from the index's files, and shrinks the index's
    /// files to the space that the index still uses.
    ///
    /// The call merges the full-text index and then empties the index's journal, so it takes
    /// time in proportion to the size of the index. When a write to the index fails because the
    /// merge holds the database, the reconciler's next pass indexes the write's contents. A scrub
    /// that succeeds settles the scrubs that the index owed before the scrub began.
    pub async fn scrub(&self) -> Result<(), IndexError> {
        let _scrubbing = self.scrubbing.lock().await;
        let removals = self.removal_counter().await?;
        // A removal from a contentless table leaves the row's tokens in the full-text segments
        // until a merge drops them.
        db::query("INSERT INTO text(text) VALUES('optimize')").execute(self.db.pool()).await?;
        db::query("PRAGMA incremental_vacuum").execute(self.db.pool()).await?;
        // The journal keeps the pages that held the text, from before the merge zeroed them.
        self.empty_journal().await?;
        // A removal that arrived during the scrub incremented `removals`, so advancing `scrubbed`
        // only to the count read before the merge leaves `removals > scrubbed`.
        self.settle_scrub(removals).await
    }

    /// The bytes that the index's main file takes. The count leaves out the journal, which
    /// checkpoints keep small.
    pub async fn disk_space(&self) -> Result<u64, IndexError> {
        let pages: i64 = db::query_scalar("PRAGMA page_count").fetch_one(self.db.pool()).await?;
        let page_size: i64 = db::query_scalar("PRAGMA page_size").fetch_one(self.db.pool()).await?;
        Ok(u64::try_from(pages.saturating_mul(page_size)).unwrap_or(0))
    }

    /// Whether a removal is waiting for a [scrub](Self::scrub).
    pub async fn owes_scrub(&self) -> Result<bool, IndexError> {
        let owed: bool =
            db::query_scalar("SELECT removals > scrubbed FROM scrub_owed WHERE id = 1")
                .fetch_one(self.db.pool())
                .await?;
        Ok(owed)
    }

    /// The current monotonic count of removals recorded in `scrub_owed`.
    async fn removal_counter(&self) -> Result<i64, IndexError> {
        Ok(db::query_scalar("SELECT removals FROM scrub_owed WHERE id = 1")
            .fetch_one(self.db.pool())
            .await?)
    }

    /// Advances the settled scrub counter up to `removals` without ever moving it backward.
    async fn settle_scrub(&self, removals: i64) -> Result<(), IndexError> {
        db::query("UPDATE scrub_owed SET scrubbed = max(scrubbed, ?) WHERE id = 1")
            .bind(removals)
            .execute(self.db.pool())
            .await?;
        Ok(())
    }

    /// Every segment that the index holds a content of.
    pub async fn indexed_segments(&self) -> Result<Vec<SegmentKey>, IndexError> {
        let mut rows = db::query("SELECT DISTINCT segment FROM indexed").fetch(self.db.pool());
        let mut segments = Vec::new();
        while let Some(row) = rows.try_next().await? {
            let bytes: &[u8] = row.try_get(0)?;
            let segment = Uuid::from_slice(bytes).map_err(|_| IndexError::MalformedKey)?;
            segments.push(SegmentKey(segment));
        }
        Ok(segments)
    }

    /// Moves the journal's pages into the main file and truncates the journal to nothing.
    async fn empty_journal(&self) -> Result<(), IndexError> {
        let busy: i64 =
            db::query_scalar("PRAGMA wal_checkpoint(TRUNCATE)").fetch_one(self.db.pool()).await?;
        if busy != 0 {
            return Err(IndexError::CheckpointBusy);
        }
        Ok(())
    }

    /// The best content of each of the best `limit` segments whose contents hold every word of
    /// `query` in their text, application, or title.
    ///
    /// The search applies the application and the kinds of `filter`, and leaves out the segments
    /// that started after the filter's range. Of the segments that started before the range,
    /// the search keeps the ones that `start` names.
    pub async fn search(
        &self,
        query: &str,
        filter: &SegmentFilter,
        start: RangeStart<'_>,
        limit: u32,
    ) -> Result<Vec<ContentKey>, IndexError> {
        if limit == 0 || filter.matches_nothing() {
            return Ok(Vec::new());
        }
        // The newest of two contents that rank the same comes first.
        let statement = db::query(
            "SELECT segment, hash FROM (SELECT segment, hash, rank, rowid, row_number() OVER \
             (PARTITION BY segment ORDER BY rank, rowid DESC) AS nth FROM (SELECT \
             indexed.segment, indexed.hash, bm25(text) AS rank, indexed.rowid AS rowid FROM text \
             JOIN indexed ON indexed.rowid = text.rowid WHERE text MATCH ? AND (? & indexed.kind) \
             != 0 AND (? IS NULL OR indexed.app_lowercase = ?) AND indexed.started_ms < ? AND \
             (indexed.started_ms >= ? OR indexed.segment IN (SELECT unhex(value) FROM \
             json_each(?))))) WHERE nth = 1 ORDER BY rank, rowid DESC LIMIT ?",
        );
        let Some(statement) = statement.bind_match_query(query.split_whitespace()) else {
            return Ok(Vec::new());
        };
        let app = filter.app.as_deref().map(lowercase);
        let started_from = match start {
            RangeStart::Kept => i64::MIN,
            RangeStart::Straddling(_) => filter.from.saturating_unix_millis(),
        };
        let straddling = match start {
            RangeStart::Kept => "[]",
            RangeStart::Straddling(segments) => &segments.json,
        };
        let mut rows = statement
            .bind(i64::from(filter.kinds.bits()))
            .bind(app.as_deref())
            .bind(app.as_deref())
            .bind(filter.to.saturating_unix_millis())
            .bind(started_from)
            .bind(straddling)
            .bind(i64::from(limit))
            .fetch(self.db.pool());
        let mut results = Vec::new();
        while let Some(row) = rows.try_next().await? {
            results.push(key_from_row(&row)?);
        }
        Ok(results)
    }

    /// The last `Observed` record that a reconciliation indexed.
    pub async fn reconciled_through(&self) -> Result<Option<Uuid>, IndexError> {
        let Some(row) = db::query("SELECT record FROM reconciled WHERE id = 1")
            .fetch_optional(self.db.pool())
            .await?
        else {
            return Ok(None);
        };
        let bytes: &[u8] = row.try_get(0)?;
        let record = Uuid::from_slice(bytes).map_err(|_| IndexError::MalformedKey)?;
        Ok(Some(record))
    }
}

/// What an index search keeps of the segments that started before a filter's range.
///
/// The index can't tell when a segment ended, so it can't tell by itself which of those segments
/// overlap the range.
#[derive(Debug, Clone, Copy)]
pub enum RangeStart<'a> {
    /// Keeps them all, so the hits can include segments that ended before the range.
    Kept,
    /// Keeps the segments listed, which started before the range and overlap it.
    Straddling(&'a StraddlingSegments),
}

/// The segments that started before a filter's range and overlap it, as an index search takes
/// them.
#[derive(Debug, Clone)]
pub struct StraddlingSegments {
    /// A JSON array of the hexadecimal bytes of each segment, for SQLite's `json_each` and
    /// `unhex`.
    json: String,
}

impl StraddlingSegments {
    pub fn new(segments: impl IntoIterator<Item = SegmentKey>) -> Self {
        let mut json = String::from("[");
        for (n, segment) in segments.into_iter().enumerate() {
            if n > 0 {
                json.push(',');
            }
            let _ = write!(json, "\"{}\"", segment.0.simple());
        }
        json.push(']');
        Self { json }
    }
}

/// Writes `prefix` followed by `count` `(?, ?)` placeholders and `suffix` into `out`.
fn build_pair_values_sql(out: &mut String, prefix: &str, count: usize, suffix: &str) {
    out.clear();
    out.push_str(prefix);
    for n in 0..count {
        out.push_str(if n == 0 {
            "(?, ?)"
        } else {
            ", (?, ?)"
        });
    }
    out.push_str(suffix);
}

/// Writes `prefix` followed by `count` `?` placeholders and `suffix` into `out`.
fn build_in_list_sql(out: &mut String, prefix: &str, count: usize, suffix: &str) {
    out.clear();
    out.push_str(prefix);
    for n in 0..count {
        out.push_str(if n == 0 {
            "?"
        } else {
            ", ?"
        });
    }
    out.push_str(suffix);
}

/// Writes the lowercase comparison form of `app` into `out`, matching [`SegmentFilter::matches_app`].
fn write_lowercase(app: &str, out: &mut String) {
    out.clear();
    out.reserve(app.len());
    out.extend(app.lowercase_chars());
}

/// The form of an application's name that the index compares, which matches names as
/// [`SegmentFilter::matches_app`] does.
fn lowercase(app: &str) -> String {
    let mut out = String::with_capacity(app.len());
    out.extend(app.lowercase_chars());
    out
}

/// The bit of a segment kind in a mask of kinds.
const fn kind_bit(kind: SegmentKind) -> i64 {
    kind.bit() as i64
}

fn key_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<ContentKey, IndexError> {
    let segment: &[u8] = row.try_get("segment")?;
    let hash: &[u8] = row.try_get("hash")?;
    Ok(ContentKey {
        segment: SegmentKey(Uuid::from_slice(segment).map_err(|_| IndexError::MalformedKey)?),
        hash: ContentHash(hash.try_into().map_err(|_| IndexError::MalformedKey)?),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};

    use rstest::rstest;
    use tempfile::TempDir;

    use super::*;
    use crate::desktop_capture::store::Kinds;
    use crate::desktop_capture::testing::records::everything;
    use crate::desktop_capture::testing::{
        OpenedIndex, dir, files_holding, indexed_keys as found, opened_index,
    };

    fn item(n: u8, app: &str, title: &str, text: &str) -> IndexItem {
        item_u32(u32::from(n), app, title, text)
    }

    fn item_u32(n: u32, app: &str, title: &str, text: &str) -> IndexItem {
        let mut hash = [0_u8; 32];
        hash[..4].copy_from_slice(&n.to_be_bytes());
        IndexItem {
            key: ContentKey {
                segment: SegmentKey(Uuid::from_u128(n.into())),
                hash: ContentHash(hash),
            },
            kind: SegmentKind::Active,
            app: Arc::from(app),
            title: Arc::from(title),
            started: SystemTime::UNIX_EPOCH + Duration::from_secs(n.into()),
            text: text.to_owned(),
        }
    }

    fn record(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    /// The index lacks the contents that it never held and the contents that it removed, and
    /// lists them in the order that it was asked.
    #[rstest]
    #[tokio::test]
    async fn missing_lists_the_contents_that_the_index_lacks(
        #[future(awt)] opened_index: OpenedIndex,
    ) {
        let index = &opened_index.index;
        let held: Vec<_> = (0..20).map(|n| item(n, "kate", "a", "word")).collect();
        index.add(held.iter().cloned()).await.expect("add");
        let removed = held[3].key;
        index.remove_contents(&[removed]).await.expect("remove");
        let absent = |n| item(n, "kate", "a", "word").key;
        // More keys than one statement looks up.
        let asked: Vec<_> = (100..=255)
            .map(absent)
            .chain(held.iter().map(|item| item.key))
            .chain((0..200).map(|n| ContentKey {
                segment: absent(n).segment,
                hash: ContentHash([n.wrapping_add(1); 32]),
            }))
            .collect();

        let missing = index.missing(&asked).await.expect("missing");

        let expected: Vec<_> = asked
            .iter()
            .filter(|key| *key == &removed || !held.iter().any(|item| item.key == **key))
            .copied()
            .collect();
        assert_eq!(missing, expected);
        assert!(missing.contains(&removed));
        assert_eq!(index.missing(&[]).await.expect("missing"), []);
    }

    /// Removing a content keeps the other contents of its segment.
    #[rstest]
    #[tokio::test]
    async fn removing_a_content_keeps_the_rest_of_its_segment(
        #[future(awt)] opened_index: OpenedIndex,
    ) {
        let index = &opened_index.index;
        let gone = item(1, "kate", "a", "needle one");
        let kept = IndexItem {
            key: ContentKey {
                segment: gone.key.segment,
                hash: ContentHash([9; 32]),
            },
            ..item(1, "kate", "a", "needle two")
        };
        index.add([gone.clone(), kept.clone()]).await.expect("add");

        index.remove_contents(&[gone.key]).await.expect("remove");

        assert_eq!(found(index, "needle").await, [kept.key]);
        let rows: i64 = db::query_scalar("SELECT count(*) FROM text")
            .fetch_one(index.db.pool())
            .await
            .expect("count");
        assert_eq!(rows, 1);
    }

    /// Bulk segment and content removals work across the 256-item statement chunk boundary.
    #[rstest]
    #[tokio::test]
    async fn bulk_removals_cross_chunk_boundaries(#[future(awt)] opened_index: OpenedIndex) {
        let index = &opened_index.index;
        let total = u32::try_from(LOOKUPS_PER_STATEMENT).expect("small") + 50;
        let items: Vec<_> = (1..=total).map(|n| item_u32(n, "kate", "t", "needle")).collect();
        index.add(items.clone()).await.expect("add");

        let half = LOOKUPS_PER_STATEMENT + 10;
        let content_keys: Vec<_> = items[..half].iter().map(|i| i.key).collect();
        index.remove_contents(&content_keys).await.expect("remove_contents");
        assert_eq!(index.indexed_segments().await.expect("segments").len(), items.len() - half);

        let rest_segments: Vec<_> = items[half..].iter().map(|i| i.key.segment).collect();
        index.remove(&rest_segments).await.expect("remove segments");
        assert!(index.indexed_segments().await.expect("segments").is_empty());
        assert!(found(index, "needle").await.is_empty());
    }

    /// Empty input slices short-circuit without marking `scrub_owed`.
    #[rstest]
    #[tokio::test]
    async fn empty_mutations_do_not_mark_scrub_owed(#[future(awt)] opened_index: OpenedIndex) {
        let index = &opened_index.index;
        index.add([]).await.expect("add empty");
        index.remove(&[]).await.expect("remove empty");
        index.remove_evicted(&[]).await.expect("remove_evicted empty");
        index.remove_contents(&[]).await.expect("remove_contents empty");
        assert!(!index.owes_scrub().await.expect("owes_scrub"));
    }

    #[rstest]
    #[tokio::test]
    async fn search_finds_text_app_and_title(#[future(awt)] opened_index: OpenedIndex) {
        let index = &opened_index.index;
        let one = item(1, "firefox", "Release notes", "the quarterly forecast");
        index.add([one.clone()]).await.expect("add");

        assert_eq!(found(index, "forecast").await, [one.key]);
        assert_eq!(found(index, "firefox").await, [one.key]);
        assert_eq!(found(index, "release").await, [one.key]);
        assert_eq!(found(index, "quarterly forecast").await, [one.key]);
        assert!(found(index, "absent").await.is_empty());
        assert!(found(index, "   ").await.is_empty());
        for query in ["\"unbalanced", "a OR", "path:", "(", "*", "-x"] {
            index
                .search(query, &everything(), RangeStart::Kept, 10)
                .await
                .unwrap_or_else(|err| panic!("{query:?}: {err}"));
        }
    }

    /// A search names each segment once, by its best content, and keeps the order of the
    /// segments' best contents.
    #[rstest]
    #[tokio::test]
    async fn search_names_each_segment_once(#[future(awt)] opened_index: OpenedIndex) {
        let index = &opened_index.index;
        let in_segment = |segment: u8, n: u8, text: &str| IndexItem {
            key: ContentKey {
                segment: SegmentKey(Uuid::from_u128(segment.into())),
                hash: ContentHash([n; 32]),
            },
            ..item(n, "app", "title", text)
        };
        let weak = in_segment(1, 1, "needle in a long haystack of many other words here");
        let strong = in_segment(1, 2, "needle needle");
        let other = in_segment(2, 3, "a needle among words");
        index.add([weak, strong.clone(), other.clone()]).await.expect("add");

        assert_eq!(found(index, "needle").await, [strong.key, other.key]);
        let one = index.search("needle", &everything(), RangeStart::Kept, 1).await.expect("search");
        assert_eq!(one, [strong.key]);
    }

    /// A search keeps the segments of the filter's application and kinds, and leaves out the
    /// segments that started at the end of the filter's range or later.
    #[rstest]
    #[case::everything(None, Kinds::ALL, 100, &[1, 2, 3, 4])]
    #[case::app(Some("kate"), Kinds::ALL, 100, &[2, 3])]
    #[case::app_in_any_case(Some("KaTe"), Kinds::ALL, 100, &[2, 3])]
    #[case::non_ascii_app_in_any_case(Some("éCRIRE"), Kinds::ALL, 100, &[4])]
    #[case::kind(None, Kinds::only(SegmentKind::Dialog), 100, &[3])]
    #[case::kinds(None, Kinds::from_slice(&[SegmentKind::Active, SegmentKind::Dialog]), 100, &[1, 3, 4])]
    #[case::started_before(None, Kinds::ALL, 2, &[1])]
    #[case::none(Some("gedit"), Kinds::only(SegmentKind::Background), 100, &[])]
    #[tokio::test]
    async fn search_applies_the_filter(
        #[future(awt)] opened_index: OpenedIndex,
        #[case] app: Option<&str>,
        #[case] kinds: Kinds,
        #[case] to_secs: u64,
        #[case] expected: &[u8],
    ) {
        let index = &opened_index.index;
        let with_kind = |n, app, kind| IndexItem {
            kind,
            ..item(n, app, "title", "needle")
        };
        let items = [
            with_kind(1, "gedit", SegmentKind::Active),
            with_kind(2, "kate", SegmentKind::Background),
            with_kind(3, "kate", SegmentKind::Dialog),
            with_kind(4, "Écrire", SegmentKind::Active),
        ];
        index.add(items.clone()).await.expect("add");
        let filter = SegmentFilter {
            from: SystemTime::UNIX_EPOCH,
            to: SystemTime::UNIX_EPOCH + Duration::from_secs(to_secs),
            app: app.map(str::to_owned),
            kinds,
        };

        let hits = index.search("needle", &filter, RangeStart::Kept, 10).await.expect("search");

        let mut found = hits;
        found.sort_by_key(|key| key.segment);
        let wanted: Vec<_> = expected.iter().map(|&n| items[usize::from(n) - 1].key).collect();
        assert_eq!(found, wanted);
    }

    /// A search keeps every segment that started before the filter's range, or only the
    /// straddling segments that the range start names.
    #[rstest]
    #[case::kept(None, &[1, 2, 3, 4])]
    #[case::straddling(Some(&[1][..]), &[1, 3, 4])]
    #[case::several_straddling(Some(&[1, 2][..]), &[1, 2, 3, 4])]
    #[case::none_straddling(Some(&[][..]), &[3, 4])]
    #[tokio::test]
    async fn search_applies_the_range_start(
        #[future(awt)] opened_index: OpenedIndex,
        #[case] straddling: Option<&[u8]>,
        #[case] expected: &[u8],
    ) {
        let index = &opened_index.index;
        let items = [1, 2, 3, 4].map(|n| item(n, "gedit", "title", "needle"));
        index.add(items.clone()).await.expect("add");
        let filter = SegmentFilter {
            from: SystemTime::UNIX_EPOCH + Duration::from_secs(3),
            to: SystemTime::UNIX_EPOCH + Duration::from_secs(100),
            ..everything()
        };
        let segment = |n: &u8| items[usize::from(*n) - 1].key.segment;
        let straddling = straddling.map(|ns| StraddlingSegments::new(ns.iter().map(segment)));
        let start = straddling.as_ref().map_or(RangeStart::Kept, RangeStart::Straddling);

        let mut hits = index.search("needle", &filter, start, 10).await.expect("search");

        hits.sort_by_key(|key| key.segment);
        let wanted: Vec<_> = expected.iter().map(|n| items[usize::from(*n) - 1].key).collect();
        assert_eq!(hits, wanted);
    }

    #[rstest]
    #[tokio::test]
    async fn adding_a_content_twice_keeps_one_row(#[future(awt)] opened_index: OpenedIndex) {
        let index = &opened_index.index;
        let one = item(1, "kate", "a", "needle");
        index.add([one.clone(), one.clone()]).await.expect("add");
        index.add([one.clone()]).await.expect("add again");

        assert_eq!(found(index, "needle").await, [one.key]);
    }

    /// A removed segment doesn't leave any row behind, so that its contents can be indexed
    /// again.
    #[rstest]
    #[tokio::test]
    async fn removing_a_segment_removes_its_contents(#[future(awt)] opened_index: OpenedIndex) {
        let index = &opened_index.index;
        let gone = item(1, "kate", "a", "needle one");
        let also_gone = IndexItem {
            key: ContentKey {
                segment: gone.key.segment,
                hash: ContentHash([9; 32]),
            },
            ..item(1, "kate", "a", "needle two")
        };
        let kept = item(2, "kate", "b", "needle three");
        index.add([gone.clone(), also_gone, kept.clone()]).await.expect("add");

        index.remove(&[gone.key.segment]).await.expect("remove");
        assert_eq!(found(index, "needle").await, [kept.key]);
        let rows: i64 = db::query_scalar("SELECT count(*) FROM text")
            .fetch_one(index.db.pool())
            .await
            .expect("count");
        assert_eq!(rows, 1);

        index.add([gone.clone()]).await.expect("add again");
        assert_eq!(found(index, "one").await, [gone.key]);
    }

    /// A removal owes a scrub until a scrub succeeds, across multiple rounds and reopens. The
    /// removal of evicted segments leaves the scrub to the store's next rewrite.
    #[rstest]
    #[tokio::test]
    async fn a_removal_owes_a_scrub_until_a_scrub_succeeds(dir: TempDir) {
        let path = dir.path().join("index.sqlite");
        for round in 0_u8..2 {
            let index = DesktopIndex::open(&path).await.expect("open");
            let evicted = item(round * 2 + 1, "kate", "a", "first");
            let deleted = item(round * 2 + 2, "kate", "b", "second");
            index.add([evicted.clone(), deleted.clone()]).await.expect("add");
            assert!(!index.owes_scrub().await.expect("read"));

            index.remove_evicted(&[evicted.key.segment]).await.expect("remove");
            assert!(!index.owes_scrub().await.expect("read"));
            index.remove(&[deleted.key.segment]).await.expect("remove");
            assert!(index.owes_scrub().await.expect("read"));
            index.db.close().await;

            let index = DesktopIndex::open(&path).await.expect("open again");
            assert!(index.owes_scrub().await.expect("read"));

            index.scrub().await.expect("scrub");
            assert!(!index.owes_scrub().await.expect("read"));
            index.db.close().await;
        }
    }

    /// An earlier scrub that finishes after a newer removal cannot clear the newer removal's
    /// owed-scrub state, across multiple rounds.
    #[rstest]
    #[tokio::test]
    async fn an_earlier_scrub_does_not_clear_a_newer_removal(dir: TempDir) {
        let path = dir.path().join("index.sqlite");
        for round in 0_u8..2 {
            let index = DesktopIndex::open(&path).await.expect("open");
            let first = item(round * 2 + 1, "kate", "a", "first");
            let second = item(round * 2 + 2, "kate", "b", "second");
            index.add([first.clone(), second.clone()]).await.expect("add");

            // First removal bumps the counter; scrub snapshots that counter before running.
            index.remove(&[first.key.segment]).await.expect("first remove");
            let started_at = index.removal_counter().await.expect("read counter");

            // A second removal arrives before the earlier scrub settles.
            index.remove(&[second.key.segment]).await.expect("second remove");
            index.settle_scrub(started_at).await.expect("settle earlier scrub");
            assert!(
                index.owes_scrub().await.expect("owes_scrub"),
                "round {round}: second removal must still owe a scrub"
            );

            // Even settling an older counter again never moves `scrubbed` backward or hides the
            // owed scrub across a reopen.
            index.db.close().await;
            let index = DesktopIndex::open(&path).await.expect("reopen");
            assert!(index.owes_scrub().await.expect("owes_scrub after reopen"));

            // A full scrub now settles both removals.
            index.scrub().await.expect("full scrub");
            assert!(!index.owes_scrub().await.expect("cleared after full scrub"));
            index.db.close().await;
        }
    }

    #[rstest]
    #[tokio::test]
    async fn a_scrub_after_a_removal_keeps_the_rest_searchable(
        #[future(awt)] opened_index: OpenedIndex,
    ) {
        let index = &opened_index.index;
        let first = item(1, "kate", "a", "zebra");
        let second = item(2, "kate", "b", "yak");
        index.add([first.clone(), second.clone()]).await.expect("add");

        index.remove(&[first.key.segment]).await.expect("remove");
        index.scrub().await.expect("scrub");

        assert_eq!(found(index, "zebra").await, []);
        assert_eq!(found(index, "yak").await, [second.key]);
        assert_eq!(index.indexed_segments().await.expect("indexed segments"), [second.key.segment]);
    }

    /// The words of a secret that the index's files must lose. The full-text segments hold
    /// each word on its own.
    const SECRET_WORDS: [&str; 3] = ["zanzibar", "quokka", "rhythmbox"];

    /// A word of [`SECRET_WORDS`], and the files that hold the word.
    #[derive(Debug, PartialEq, Eq)]
    struct Trace {
        word: &'static str,
        files: Vec<std::path::PathBuf>,
    }

    fn files_holding_secret_words(dir: &Path) -> Vec<Trace> {
        SECRET_WORDS
            .into_iter()
            .map(|word| Trace {
                word,
                files: files_holding(dir, word),
            })
            .filter(|trace| !trace.files.is_empty())
            .collect()
    }

    /// What a test removes from the index.
    #[derive(Debug, Clone, Copy)]
    enum Removal {
        Segment,
        Content,
    }

    /// A scrub after a removal doesn't leave any word of the removed content in the index's main
    /// file, journal, or shared memory file, also among many other contents and across multiple
    /// rounds.
    #[rstest]
    #[tokio::test]
    async fn a_scrub_leaves_no_trace_in_the_index_files(
        #[future(awt)] opened_index: OpenedIndex,
        #[values(Removal::Segment, Removal::Content)] removal: Removal,
    ) {
        let index = &opened_index.index;
        let filler = (10..200).map(|n| {
            let text: Vec<_> =
                (0..200).map(|word| format!("w{}", u32::from(n) * 200 + word)).collect();
            item(n, "kate", "notes", &text.join(" "))
        });
        index.add(filler).await.expect("add");
        let dir = opened_index.dir.path();

        for round in 1_u8..=2 {
            let secret = item(round, "rhythmbox", "zanzibar", "quokka zanzibar");
            index.add([secret.clone()]).await.expect("add");
            assert_eq!(files_holding_secret_words(dir).len(), SECRET_WORDS.len());

            match removal {
                Removal::Segment => index.remove(&[secret.key.segment]).await,
                Removal::Content => index.remove_contents(&[secret.key]).await,
            }
            .expect("remove");
            index.scrub().await.expect("scrub");

            assert_eq!(files_holding_secret_words(dir), []);
            assert_eq!(found(index, "w10000").await.len(), 1);
        }
    }

    /// A rebuild for a different schema version doesn't leave any of the old index's text in
    /// the index's files.
    #[rstest]
    #[tokio::test]
    async fn a_rebuild_leaves_no_text_of_the_old_index(#[future(awt)] opened_index: OpenedIndex) {
        let OpenedIndex { dir, index } = opened_index;
        let secret = item(1, "rhythmbox", "zanzibar", "quokka zanzibar");
        index.add([secret]).await.expect("add");
        db::query(sqlx::AssertSqlSafe(format!("PRAGMA user_version = {}", VERSION + 1)))
            .execute(index.db.pool())
            .await
            .expect("set the version");
        index.db.close().await;
        drop(index);
        assert_eq!(files_holding_secret_words(dir.path()).len(), SECRET_WORDS.len());

        let _reopened = DesktopIndex::open(&dir.path().join("index.sqlite")).await.expect("open");

        assert_eq!(files_holding_secret_words(dir.path()), []);
    }

    /// Whether an index file exists before the index opens.
    #[derive(Debug, Clone, Copy)]
    enum Existing {
        None,
        /// A file of an older schema version, which doesn't vacuum incrementally.
        WithoutAutoVacuum,
    }

    /// A scrub after a removal gives the removed contents' space back to the file system.
    #[rstest]
    #[tokio::test]
    async fn a_scrub_shrinks_the_index_files(
        dir: TempDir,
        #[values(Existing::None, Existing::WithoutAutoVacuum)] existing: Existing,
    ) {
        let path = dir.path().join("index.sqlite");
        if let Existing::WithoutAutoVacuum = existing {
            let old = DesktopIndex::open(&path).await.expect("open");
            let mut connection = old.db.pool().acquire().await.expect("connection");
            for statement in ["PRAGMA auto_vacuum = NONE", "VACUUM", "PRAGMA user_version = 2"] {
                db::query(statement).execute(&mut *connection).await.expect(statement);
            }
            drop(connection);
            old.db.close().await;
        }
        let index = DesktopIndex::open(&path).await.expect("open");
        let items: Vec<_> = (0..100_u8)
            .map(|n| {
                let text: Vec<_> =
                    (0..200).map(|word| format!("w{}", u32::from(n) * 200 + word)).collect();
                item(n, "kate", "notes", &text.join(" "))
            })
            .collect();
        let removed: Vec<_> = items[1..].iter().map(|item| item.key.segment).collect();
        index.add(items).await.expect("add");
        index.scrub().await.expect("scrub");
        let full = index.disk_space().await.expect("measure");
        assert_eq!(std::fs::metadata(&path).expect("metadata").len(), full);

        index.remove(&removed).await.expect("remove");
        index.scrub().await.expect("scrub");

        let left = index.disk_space().await.expect("measure");
        assert!(left < full / 4, "{left} bytes left of {full}");
        assert_eq!(std::fs::metadata(&path).expect("metadata").len(), left);
        assert_eq!(found(&index, "w0").await.len(), 1);
    }

    #[rstest]
    #[tokio::test]
    async fn only_reconciliation_moves_the_watermark(#[future(awt)] opened_index: OpenedIndex) {
        let index = &opened_index.index;
        assert_eq!(index.reconciled_through().await.expect("watermark"), None);
        index.add([item(1, "a", "a", "one")]).await.expect("add");
        assert_eq!(index.reconciled_through().await.expect("watermark"), None);

        let added = [item(2, "a", "a", "two"), item(3, "a", "a", "three")];
        index.add_reconciled(added, record(3)).await.expect("add");
        assert_eq!(index.reconciled_through().await.expect("watermark"), Some(record(3)));

        index.add([item(9, "a", "a", "nine")]).await.expect("add");
        assert_eq!(index.reconciled_through().await.expect("watermark"), Some(record(3)));
        index.add_reconciled([], record(4)).await.expect("add nothing");
        assert_eq!(index.reconciled_through().await.expect("watermark"), Some(record(4)));
    }

    #[rstest]
    #[tokio::test]
    async fn a_new_schema_version_rebuilds(#[future(awt)] opened_index: OpenedIndex) {
        let path = opened_index.dir.path().join("index.sqlite");
        opened_index
            .index
            .add_reconciled([item(1, "a", "b", "kept")], record(1))
            .await
            .expect("add");
        db::query("PRAGMA user_version = 0")
            .execute(opened_index.index.db.pool())
            .await
            .expect("set the version");

        let reopened = DesktopIndex::open(&path).await.expect("reopen");
        assert!(found(&reopened, "kept").await.is_empty());
        assert_eq!(reopened.reconciled_through().await.expect("watermark"), None);
        let version: i64 =
            db::query_scalar("PRAGMA user_version").fetch_one(reopened.db.pool()).await.unwrap();
        assert_eq!(version, VERSION);

        reopened.add([item(2, "a", "b", "fresh")]).await.expect("add");
        let again = DesktopIndex::open(&path).await.expect("open at the same version");
        assert_eq!(found(&again, "fresh").await.len(), 1);
    }

    /// A `CheckpointBusy` failure during a rebuild leaves `user_version` un-advanced so the next
    /// open retries the rebuild and empties the journal once the reader finishes.
    #[rstest]
    #[tokio::test]
    async fn migrate_checkpoint_busy_leaves_user_version_for_retry(
        #[future(awt)] opened_index: OpenedIndex,
    ) {
        use sqlx::Connection as _;

        let OpenedIndex { dir, index } = opened_index;
        let path = dir.path().join("index.sqlite");
        let secret = item(1, "rhythmbox", "zanzibar", "quokka zanzibar");
        index.add([secret]).await.expect("add");
        let stale_version = VERSION + 1;
        db::query(sqlx::AssertSqlSafe(format!("PRAGMA user_version = {stale_version}")))
            .execute(index.db.pool())
            .await
            .expect("set stale version");
        index.db.close().await;
        drop(index);

        // Hold a WAL read snapshot on a second connection so the rebuild's checkpoint fails.
        let mut reader =
            sqlx::SqliteConnection::connect(&path.to_string_lossy()).await.expect("connect reader");
        db::query("BEGIN DEFERRED").execute(&mut reader).await.expect("begin read");
        let rows: i64 = db::query_scalar("SELECT count(*) FROM indexed")
            .fetch_one(&mut reader)
            .await
            .expect("read");
        assert_eq!(rows, 1);

        let blocked = DesktopIndex::open_with(
            Sqlite::builder(path.as_os_str())
                .restrict_permissions()
                .secure_delete()
                .busy_timeout(Duration::from_millis(50)),
        )
        .await;
        assert!(matches!(blocked, Err(IndexError::CheckpointBusy)), "{blocked:?}");

        db::query("ROLLBACK").execute(&mut reader).await.expect("end read");
        let version_after_failure: i64 =
            db::query_scalar("PRAGMA user_version").fetch_one(&mut reader).await.expect("version");
        assert_eq!(version_after_failure, stale_version);
        reader.close().await.expect("close reader");

        // With the reader gone, the next open retries the rebuild, advances `user_version`, and
        // scrubs the old text from disk.
        let reopened = DesktopIndex::open(&path).await.expect("retry open");
        let version: i64 = db::query_scalar("PRAGMA user_version")
            .fetch_one(reopened.db.pool())
            .await
            .expect("version");
        assert_eq!(version, VERSION);
        assert!(found(&reopened, "zanzibar").await.is_empty());
        assert_eq!(files_holding_secret_words(dir.path()), []);
    }
}
