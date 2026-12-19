// Here we are using sqlite as a pretty dumb store, and will not be running any complex queries.
// Multiple stores of multiple types are all stored in one chonky table (for now), and we just index
// by tag/host

use std::ffi::OsStr;
use std::str::FromStr;
use std::time::Duration;

use atuin_common::db;
use atuin_common::db::sqlite::{Access, Sqlite, SqliteBuilder};
use atuin_domain::record::{Host, HostId, Record, RecordId, RecordIdx, RecordTag, RecordVersion};
use easy_cast::Conv;
use eyre::Result;
use sqlx::Row;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqliteRow};
use tracing::instrument;
use uuid::Uuid;

use crate::record::log::{LocalAppend, LogTx};

/// The schema version of the thread tables stored in `store.db`.
pub const THREADS_SCHEMA_VERSION: i64 = 3;

/// Selects the `record_hosts` id of the host whose UUID bytes the parameter `$host` holds.
macro_rules! host_id_sql {
    ($host:literal) => {
        concat!("(select id from record_hosts where host = ", $host, ")")
    };
}

/// Selects the `record_tags` id of the tag that the parameter `$tag` holds.
macro_rules! tag_id_sql {
    ($tag:literal) => {
        concat!("(select id from record_tags where tag = ", $tag, ")")
    };
}

/// Selects the `record_tags` ids of the tags in the SQL list `$tags`.
macro_rules! tag_ids_sql {
    ($tags:expr) => {
        concat!("(select id from record_tags where tag in ", $tags, ")")
    };
}

/// The condition that the row `$row` belongs to the series of the host in the parameter `$host` and
/// the tag in the parameter `$tag`.
///
/// `$row` is a row of `store`, `retry_series` or `series_high_water`.
macro_rules! series_sql {
    ($row:literal, $host:literal, $tag:literal) => {
        concat!(
            $row,
            ".host = ",
            $crate::record::sqlite_store::host_id_sql!($host),
            " and ",
            $row,
            ".tag = ",
            $crate::record::sqlite_store::tag_id_sql!($tag)
        )
    };
}

/// The columns of a [`RecordMeta`] that the `store` row `s` describes.
macro_rules! store_meta_columns {
    () => {
        "s.id, s.idx, (select host from record_hosts where id = s.host) as host, (select tag from \
         record_tags where id = s.tag) as tag, s.timestamp, s.version"
    };
}

/// Selects the record ids that [`encode_record_ids_json`] encoded into the parameter `$json`.
macro_rules! record_ids_json_sql {
    ($json:literal) => {
        concat!("(select unhex(value) from json_each(", $json, "))")
    };
}

pub(crate) use host_id_sql;
pub(crate) use record_ids_json_sql;
pub(crate) use series_sql;
pub(in crate::record) use store_meta_columns;
pub(crate) use tag_id_sql;

macro_rules! known_tags_sql {
    () => {
        "('ai-session', 'kv', 'script', 'config-shell-alias', 'dotfiles-var', 'history', \
         'packfile')"
    };
}

macro_rules! small_tags_sql {
    () => {
        "('kv', 'script', 'config-shell-alias', 'dotfiles-var')"
    };
}

mod import;
mod keys;
mod legacy;
mod maintenance;
mod queries;
mod skipped;
mod small_tags;

pub use self::legacy::{LegacyDatabase, SmallTagsMigrationStats};
pub(crate) use self::legacy::{LegacyPageCursor, LegacyStoreRecord};
#[cfg_attr(not(feature = "ai"), allow(unused_imports))]
pub(crate) use self::legacy::{LegacyPageScope, fetch_legacy_page};
pub use self::skipped::{RetryGeneration, SkippedCounts};
#[cfg(feature = "sync")]
pub(super) use self::small_tags::SmallTags;

/// Log-table metadata for a stored record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordMeta {
    pub id: RecordId,
    pub idx: RecordIdx,
    pub host: HostId,
    pub tag: RecordTag,
    pub timestamp: u64,
    pub version: RecordVersion,
}

impl RecordMeta {
    /// Extracts log-table metadata by moving fields out of `record`.
    #[must_use]
    pub(crate) fn from_owned_record<T>(record: Record<T>) -> Self {
        Self {
            id: record.id,
            idx: record.idx,
            host: record.host.id,
            tag: record.tag,
            timestamp: record.timestamp,
            version: record.version,
        }
    }

    /// Builds the record that carries this metadata and `data`.
    #[must_use]
    pub(crate) fn into_record<T>(self, data: T) -> Record<T> {
        Record {
            id: self.id,
            idx: self.idx,
            host: Host::new(self.host),
            timestamp: self.timestamp,
            version: self.version,
            tag: self.tag,
            data,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SqliteStore {
    sqlite: Sqlite,
    location: Option<String>,
}

/// A JSON-encoded array of record ids paired with the number of ids encoded.
pub(crate) struct EncodedRecordIds {
    pub(crate) json: String,
    pub(crate) count: usize,
}

/// Encodes `ids` as a JSON array of the hexadecimal bytes of each id, which
/// [`record_ids_json_sql!`] selects.
///
/// Returns `None` when `ids` yields zero elements.
pub(crate) fn encode_record_ids_json(
    ids: impl IntoIterator<Item = RecordId>,
) -> Option<EncodedRecordIds> {
    let mut iter = ids.into_iter().peekable();
    iter.peek()?;

    let (lower, _) = iter.size_hint();
    let mut json = String::with_capacity(lower.saturating_mul(uuid::fmt::Simple::LENGTH + 3) + 2);
    json.push('[');
    let mut id_buf = [0u8; uuid::fmt::Simple::LENGTH];
    let mut count = 0usize;
    for id in iter {
        if count > 0 {
            json.push(',');
        }
        json.push('"');
        json.push_str(id.0.as_simple().encode_lower(&mut id_buf));
        json.push('"');
        count += 1;
    }
    json.push(']');
    Some(EncodedRecordIds { json, count })
}

impl<'r> ::sqlx::FromRow<'r, SqliteRow> for RecordMeta {
    fn from_row(row: &'r SqliteRow) -> ::sqlx::Result<Self> {
        let idx: i64 = row.try_get("idx")?;
        let timestamp: i64 = row.try_get("timestamp")?;

        Ok(Self {
            id: RecordId(row.try_get("id")?),
            idx: u64::conv(idx),
            host: HostId(row.try_get("host")?),
            tag: RecordTag::from(row.try_get::<&str, _>("tag")?),
            timestamp: u64::conv(timestamp),
            version: RecordVersion::from(row.try_get::<&str, _>("version")?),
        })
    }
}

fn shared_memory_uri() -> String {
    format!("file:records-{}?mode=memory&cache=shared", Uuid::now_v7())
}

fn is_unnamed_memory_target(raw: &str) -> bool {
    matches!(raw, ":memory:" | "sqlite::memory:" | "sqlite://:memory:")
}

fn resolve_location(raw: &str) -> Option<String> {
    if raw.starts_with("file:") {
        return Some(raw.to_owned());
    }
    if raw.starts_with("sqlite:") {
        let opts = SqliteConnectOptions::from_str(raw).ok()?;
        return opts.get_filename().to_str().map(str::to_owned);
    }
    Some(raw.to_owned())
}

impl SqliteStore {
    #[instrument(level = "trace", skip_all, fields(timeout = ?timeout), err)]
    pub async fn new(path: impl AsRef<OsStr>, timeout: Duration) -> Result<Self> {
        let path = path.as_ref();

        debug!("opening sqlite database at {path:?}");

        if path.to_str().is_some_and(is_unnamed_memory_target) {
            return Self::in_memory(timeout).await;
        }

        let location = path.to_str().and_then(resolve_location);
        Self::from_builder(
            Sqlite::builder(path).access(Access::PreferReadWrite).restrict_permissions(),
            timeout,
            location,
        )
        .await
    }

    pub async fn in_memory(timeout: Duration) -> Result<Self> {
        let uri = shared_memory_uri();
        Self::from_builder(Sqlite::builder(OsStr::new(&uri)), timeout, Some(uri.clone())).await
    }

    async fn from_builder(
        builder: SqliteBuilder<'_>,
        timeout: Duration,
        location: Option<String>,
    ) -> Result<Self> {
        // `thread_messages` keeps its content with smolqlite, so every connection to the store
        // needs the extension. Registering the extension loads it into each connection that
        // opens from now on.
        smolqlite::register()?;
        let sqlite = builder.timeout(timeout).regexp().open().await?;

        Self::setup_db(sqlite.pool()).await?;

        Ok(Self { sqlite, location })
    }

    /// Returns the underlying SQLite handle owned by this store.
    #[must_use]
    pub(crate) const fn sqlite(&self) -> &Sqlite {
        &self.sqlite
    }

    /// Returns whether this store was opened in read-only mode.
    #[must_use]
    pub const fn is_read_only(&self) -> bool {
        self.sqlite.is_read_only()
    }

    /// Starts a transaction that appends local records to the `(host, tag)` series.
    ///
    /// Every record that the returned [`LocalAppend`] appends uses `version`.
    pub(crate) async fn begin_local_append<'a>(
        &self,
        host: HostId,
        tag: &'a RecordTag,
        version: &'a RecordVersion,
    ) -> Result<LocalAppend<'a>> {
        LocalAppend::begin(self.sqlite.pool(), host, tag, version).await
    }

    /// Starts a transaction that logs downloaded or migrated records with their payload rows.
    pub(crate) async fn begin_log_tx(&self) -> Result<LogTx> {
        LogTx::begin(self.sqlite.pool()).await
    }

    /// Returns the SQLite path or URI for a synchronous writer connection when this store is
    /// writable, or `None` when this store was opened read-only.
    #[cfg_attr(not(feature = "ai"), allow(dead_code))]
    #[must_use]
    pub(crate) fn writer_location(&self) -> Option<&str> {
        if self.sqlite.is_read_only() {
            None
        } else {
            self.location()
        }
    }

    /// Returns the SQLite path or URI that synchronous connections open to read this store, or
    /// `None` when the path isn't UTF-8.
    #[cfg_attr(not(feature = "ai"), allow(dead_code))]
    #[must_use]
    pub(crate) fn location(&self) -> Option<&str> {
        self.location.as_deref()
    }

    #[instrument(level = "trace", skip_all, err)]
    async fn setup_db(pool: &SqlitePool) -> Result<()> {
        debug!("running sqlite database setup");

        db::migrate!(pool, "./store-migrations").await?;

        Ok(())
    }

    /// Whether a record with this id is stored.
    pub async fn contains(&self, id: RecordId) -> Result<bool> {
        let found = db::query("select 1 from store where id = ?1 limit 1")
            .bind(id.0.as_bytes().as_slice())
            .fetch_optional(self.sqlite.pool())
            .await?;

        Ok(found.is_some())
    }

    /// Deletes the log row and the legacy payload of `id`, and leaves its typed payload rows in
    /// place.
    #[cfg(test)]
    #[instrument(level = "trace", skip_all, fields(id = ?id), err)]
    pub async fn delete(&self, id: RecordId) -> Result<()> {
        let id = id.0.as_bytes().as_slice();
        let mut tx = self.sqlite.pool().begin_with("BEGIN IMMEDIATE").await?;
        db::query("delete from legacy_store_payloads where record_id = ?1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        db::query("delete from store where id = ?1").bind(id).execute(&mut *tx).await?;
        tx.commit().await?;

        Ok(())
    }

    #[instrument(level = "trace", skip_all, err)]
    pub async fn delete_all(&self) -> Result<()> {
        let mut tx = self.sqlite.pool().begin_with("BEGIN IMMEDIATE").await?;
        db::query("delete from session_terms").execute(&mut *tx).await?;
        db::query("delete from msg_meta").execute(&mut *tx).await?;
        db::query("delete from thread_messages").execute(&mut *tx).await?;
        // smolqlite counts a message as idle since a checkpoint whose counter reaches the
        // message's `seq`, and SQLite hands out the `seq` of deleted messages again. Without
        // this, the messages that are written next would count as idle since before the delete,
        // and smolqlite would pack each of them at once into a small chunk of its coldest tier.
        // TODO: Remove this once Atuin depends on a smolqlite release with
        // https://github.com/atuinsh/smolqlite/pull/125, which lowers the checkpoints at each pass.
        db::query("update _smolqlite_1_checkpoints set counter = 0").execute(&mut *tx).await?;
        db::query("delete from calls").execute(&mut *tx).await?;
        db::query("delete from regrouped").execute(&mut *tx).await?;
        db::query("delete from sessions").execute(&mut *tx).await?;
        db::query("delete from kv_ops").execute(&mut *tx).await?;
        db::query("delete from script_ops").execute(&mut *tx).await?;
        db::query("delete from dotfiles_alias_ops").execute(&mut *tx).await?;
        db::query("delete from dotfiles_var_ops").execute(&mut *tx).await?;
        db::query("delete from history_entries").execute(&mut *tx).await?;
        db::query("delete from history_deletes").execute(&mut *tx).await?;
        db::query("delete from packfile_manifests").execute(&mut *tx).await?;
        db::query("delete from legacy_store_payloads").execute(&mut *tx).await?;
        db::query("delete from store").execute(&mut *tx).await?;
        db::query("delete from retry_series").execute(&mut *tx).await?;
        db::query("delete from series_high_water").execute(&mut *tx).await?;
        db::query("delete from record_hosts").execute(&mut *tx).await?;
        db::query("delete from record_tags").execute(&mut *tx).await?;
        // The next messages get the `seq` values of the deleted ones, so the search index of the
        // deleted messages has to go.
        db::query(
            "update store_meta set threads_revision = threads_revision + 1, \
             threads_search_generation = threads_search_generation + 1 where id = 0",
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        Ok(())
    }
}

#[cfg(test)]
mod tests;
