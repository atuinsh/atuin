//! The thread store's write path on one synchronous SQLite connection.
//!
//! Each write executes multiple SQL statements inside one `BEGIN IMMEDIATE` transaction on a
//! blocking thread against a `rusqlite` connection opened on the same `store.db` database as the
//! `sqlx` read pool.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use atuin_common::db::sqlite::SqliteBuilder;
use atuin_common::harnesstools::session::{Content, Role, Usage};
use atuin_domain::record::{HostId, RecordId, RecordTag};
use easy_cast::Conv;
use jiff::Timestamp;
use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags, Row, TransactionBehavior};
use tracing::{debug, warn};

use super::query::{Done, FromRow, query, query_as, query_scalar};
use super::snapshot::SessionSnapshot;
use super::{
    AiSessionDatabase, Appended, AppendedRecord, CallRow, Claimant, DbError, IdKey,
    LegacyMigrationPageStats, MAX_ROW_TOKENS, SessionKey, SyncedThreadEntry, Tokens, turn_ids,
};
use crate::ai_session::{AiSessionRecord, AtuinSessionId, ContentBlocks, Message, SourceId};
use crate::record::SkipReason;
use crate::record::log::{InternedSeries, LogRow, sql as log_sql};
use crate::sqlite_errors::{is_corrupt_sqlite_error, is_missing_file_error};

/// The content block kinds that can contribute text to
/// [`AiSessionDatabase::has_searchable_body`]. A message whose blocks are all of other kinds has an
/// empty body. For example, a message that holds only tool results.
const SEARCHABLE_BLOCKS: i64 = ContentBlocks::TEXT
    | ContentBlocks::REASONING
    | ContentBlocks::TOOL_USE
    | ContentBlocks::PATCH
    | ContentBlocks::SUMMARY
    | ContentBlocks::ERROR
    | ContentBlocks::OTHER;

/// Waits out another connection's write transaction, matching `sqlx`'s default timeout.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Prepared statement cache size per connection, sized above the number of distinct write queries.
const STATEMENT_CACHE: usize = 64;

/// Sets the session columns that the newest or the earliest canonical row of the session decides.
///
/// The newest row decides `title` and `title_source`, and the newest row that has a value decides
/// `cwd`, `git_branch` and `model`. The earliest row that has a host decides `host_id`. Rows with
/// equal timestamps are ordered by record id, so the result depends only on the stored rows.
macro_rules! refresh_session_columns {
    () => {
        "UPDATE sessions SET cwd = (SELECT value FROM interned WHERE id = (SELECT m.cwd FROM \
         thread_messages m WHERE m.session = sessions.id AND m.canonical = 1 AND m.cwd IS NOT NULL \
         ORDER BY m.timestamp DESC, m.record_id DESC LIMIT 1)), git_branch = (SELECT value FROM \
         interned WHERE id = (SELECT m.git_branch FROM thread_messages m WHERE m.session = \
         sessions.id AND m.canonical = 1 AND m.git_branch IS NOT NULL ORDER BY m.timestamp DESC, \
         m.record_id DESC LIMIT 1)), model = (SELECT value FROM interned WHERE id = (SELECT \
         m.model FROM thread_messages m WHERE m.session = sessions.id AND m.canonical = 1 AND \
         m.model IS NOT NULL ORDER BY m.timestamp DESC, m.record_id DESC LIMIT 1)), (title, \
         title_source) = (SELECT ss.title, ss.title_source FROM thread_messages m LEFT JOIN \
         session_snapshots ss ON ss.id = m.snapshot WHERE m.session = sessions.id AND m.canonical \
         = 1 ORDER BY m.timestamp DESC, m.record_id DESC LIMIT 1), host_id = COALESCE((SELECT \
         value FROM interned WHERE id = (SELECT m.host FROM thread_messages m WHERE m.session = \
         sessions.id AND m.canonical = 1 AND m.host IS NOT NULL ORDER BY m.timestamp, m.record_id \
         LIMIT 1)), host_id)"
    };
}

/// [`ContentBlocks::TEXT`] as SQL text.
macro_rules! content_text_bit {
    () => {
        "1"
    };
}

const _: () = assert!(ContentBlocks::TEXT == 1, "content_text_bit! must match ContentBlocks::TEXT");

/// Increments the thread-tables revision counter in `store_meta`.
const BUMP_THREADS_REVISION: &str =
    "UPDATE store_meta SET threads_revision = threads_revision + 1 WHERE id = 0";

/// The thread store's writing connection, shared by clones. Writes serialize on its mutex.
#[derive(Debug, Clone)]
pub(super) struct Writer {
    conn: Arc<Mutex<Connection>>,
    interned: Arc<Mutex<Interned>>,
    /// The file of the database. `None` for an in-memory database.
    path: Option<Arc<Path>>,
}

/// Cached `interned` row ids that this writer has looked up or inserted.
///
/// Only ids that a committed transaction wrote remain in `committed`, so rolled-back transactions
/// do not poison subsequent writes.
#[derive(Debug, Default)]
pub(super) struct Interned {
    committed: HashMap<String, i64>,
    pending: HashMap<String, i64>,
}

impl Interned {
    /// Returns the `interned` row id for `value`, inserting a new row when `value` is unseen.
    fn id(&mut self, conn: &Connection, value: Option<&str>) -> Result<Option<i64>, DbError> {
        let Some(value) = value else {
            return Ok(None);
        };
        if let Some(id) = self.committed.get(value).or_else(|| self.pending.get(value)) {
            return Ok(Some(*id));
        }
        let id = match query_scalar("SELECT id FROM interned WHERE value = ?")
            .bind(value)
            .fetch_optional(conn)?
        {
            Some(id) => id,
            None => query("INSERT INTO interned (value) VALUES (?)")
                .bind(value)
                .execute(conn)?
                .last_insert_rowid(),
        };
        self.pending.insert(value.to_owned(), id);
        Ok(Some(id))
    }

    /// Runs `write` in a transaction that commits on `Ok`, promoting pending ids only on commit.
    fn transaction<T>(
        &mut self,
        write: impl FnOnce(&mut Self) -> Result<T, DbError>,
    ) -> Result<T, DbError> {
        self.pending.clear();
        match write(self) {
            Ok(result) => {
                let pending = std::mem::take(&mut self.pending);
                self.committed.extend(pending);
                Ok(result)
            }
            Err(err) => {
                self.pending.clear();
                Err(err)
            }
        }
    }
}

impl Writer {
    /// Opens `location`, which may be a filesystem path or a shared-cache `file:` URI, configured
    /// to match the `sqlx` read pool.
    pub(super) fn open(location: &str) -> Result<Self, DbError> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_URI;
        let conn = Connection::open_with_flags(location, flags)?;
        Self::configure(&conn)?;
        conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE);
        // SQLite names an in-memory database with an empty path.
        let path =
            conn.path().filter(|path| !path.is_empty()).map(|path| Arc::from(Path::new(path)));
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            interned: Arc::default(),
            path,
        })
    }

    /// Sets `conn` up to write as the writer does, so that the WAL stays as small for the writes of
    /// the search index as for the writes of threads.
    pub(super) fn configure(conn: &Connection) -> rusqlite::Result<()> {
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        // A commit that starts the WAL over truncates the WAL only if its connection has a limit.
        // This connection makes most of those commits when threads are being written, so without
        // a limit, a WAL that a long read grew would keep its size.
        conn.pragma_update(
            None,
            "journal_size_limit",
            i64::conv(SqliteBuilder::DEFAULT_MAX_WAL_SIZE),
        )?;
        Ok(())
    }

    /// The file of the database, or `None` for an in-memory database.
    pub(super) fn file_path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Runs `write` on the blocking writer thread with access to this writer's [`Interned`] cache.
    pub(super) async fn run_interning<T, F>(&self, write: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection, &mut Interned) -> Result<T, DbError> + Send + 'static,
    {
        let interned = Arc::clone(&self.interned);
        self.run(move |conn| write(conn, &mut interned.lock())).await
    }

    /// Runs `write` on the connection on a blocking thread, propagating any panic to the caller.
    pub(super) async fn run<T, F>(&self, write: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, DbError> + Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        let task = tokio::task::spawn_blocking(move || {
            // A write that panicked rolled its transaction back during unwinding, leaving the
            // connection clean for later writes.
            let mut conn = conn.lock();
            write(&mut conn)
        });
        match task.await {
            Ok(result) => result,
            Err(err) => match err.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                Err(_) => Err(DbError::WriterCancelled),
            },
        }
    }
}

impl FromRow for SessionKey {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            started_at: row.get("started_at")?,
            parent_harness: row.get("parent_harness")?,
            parent_session_id: row.get("parent_session_id")?,
            title: row.get("title")?,
            cwd: row.get("cwd")?,
            git_branch: row.get("git_branch")?,
            model: row.get("model")?,
        })
    }
}

impl FromRow for Claimant {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            session_id: row.get("session_id")?,
            scope: row.get("scope")?,
            started_at: row.get("started_at")?,
            parent_harness: row.get("parent_harness")?,
            parent_session_id: row.get("parent_session_id")?,
            usage_input: row.get("usage_input")?,
            usage_output: row.get("usage_output")?,
            usage_cache_read: row.get("usage_cache_read")?,
            usage_cache_write: row.get("usage_cache_write")?,
            usage_reasoning: row.get("usage_reasoning")?,
        })
    }
}

impl FromRow for CallRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            scope: row.get("scope")?,
            session_id: row.get("session_id")?,
            usage_input: row.get("usage_input")?,
            usage_output: row.get("usage_output")?,
            usage_cache_read: row.get("usage_cache_read")?,
            usage_cache_write: row.get("usage_cache_write")?,
            usage_reasoning: row.get("usage_reasoning")?,
        })
    }
}

struct AppendContext {
    record_id: RecordId,
    host: Option<HostId>,
}

struct AppendOutcome {
    appended: Appended,
    started: bool,
}

impl AppendOutcome {
    const DUPLICATE: Self = Self {
        appended: Appended::Duplicate,
        started: false,
    };
}

/// The session row that an appended message belongs to, with the row's state before the append.
struct SessionTarget {
    id: i64,
    before: Option<SessionKey>,
}

/// Where a copy of a message is stored, and the values that every copy stores.
struct Placement<'a> {
    context: &'a AppendContext,
    session: i64,
    prepared: &'a PreparedMessage,
    cwd: Option<&'a str>,
    host: Option<&'a str>,
}

/// A canonical row that the current append inserted.
struct AppendedRow<'a> {
    seq: i64,
    prepared: &'a PreparedMessage,
}

/// What one canonical row adds to its session's order-independent aggregates.
struct SessionContribution<'a> {
    atuin_id: Option<&'a [u8]>,
    parent_harness: Option<i64>,
    parent_session_id: Option<&'a str>,
    parent_kind: Option<i64>,
    timestamp: i64,
    counted: i64,
}

/// A session summary that one canonical row decides.
#[derive(Clone, Copy)]
enum SummaryField {
    /// The text of the earliest user prompt.
    Preview,
    /// The text of the newest assistant reply.
    LastReply,
}

impl SummaryField {
    const ALL: [Self; 2] = [Self::Preview, Self::LastReply];

    /// Selects the canonical rows of a session that can yield this summary, in the order that
    /// decides between them.
    const fn candidates(self) -> &'static str {
        match self {
            Self::Preview => concat!(
                "SELECT seq, content, content_z, timestamp FROM thread_messages WHERE session = \
                 ?1 AND canonical = 1 AND role = (SELECT id FROM interned WHERE value = \
                 '\"User\"') AND blocks & ",
                content_text_bit!(),
                " <> 0 ORDER BY timestamp, record_id"
            ),
            Self::LastReply => concat!(
                "SELECT seq, content, content_z, timestamp FROM thread_messages WHERE session = \
                 ?1 AND canonical = 1 AND role = (SELECT id FROM interned WHERE value = \
                 '\"Assistant\"') AND blocks & ",
                content_text_bit!(),
                " <> 0 ORDER BY timestamp DESC, record_id DESC"
            ),
        }
    }

    fn prepared(self, prepared: &PreparedMessage) -> Option<&str> {
        match self {
            Self::Preview => prepared.preview.as_deref(),
            Self::LastReply => prepared.last_reply.as_deref(),
        }
    }

    fn text(self, content: &[Content]) -> Option<String> {
        match self {
            Self::Preview => AiSessionDatabase::preview_text_parts(&Role::User, content),
            Self::LastReply => AiSessionDatabase::reply_text_parts(&Role::Assistant, content),
        }
    }
}

/// The text of a session summary and the timestamp of the row that the text came from.
struct SummaryHit<'a> {
    text: Cow<'a, str>,
    timestamp: i64,
}

#[derive(Clone, Copy)]
enum RowCanonicality {
    Canonical,
    Duplicate,
}

impl RowCanonicality {
    const fn as_i64(self) -> i64 {
        match self {
            Self::Canonical => 1,
            Self::Duplicate => 0,
        }
    }
}

#[derive(Clone, Copy)]
struct StoredContent<'a> {
    content_ref: Option<i64>,
    content: &'a str,
}

impl<'a> StoredContent<'a> {
    /// The content of `prepared`, stored in the row itself.
    fn inline(prepared: &'a PreparedMessage) -> Self {
        Self {
            content_ref: None,
            content: &prepared.content,
        }
    }
}

/// The canonical row of a message, and its content.
///
/// `content` is empty if the row still holds the per-row zstd content of an earlier build. The
/// content of a new message is never empty, so a copy of such a row stores its own content.
struct ExistingCanonicalRow {
    seq: i64,
    content: String,
}

impl FromRow for ExistingCanonicalRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            seq: row.get("seq")?,
            content: row.get("content")?,
        })
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct HarnessTurn {
    harness: i64,
    turn_id: String,
}

impl FromRow for HarnessTurn {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            harness: row.get("harness")?,
            turn_id: row.get("turn_id")?,
        })
    }
}

struct RelinkState {
    copy_of: Option<String>,
    parent: Option<String>,
}

impl FromRow for RelinkState {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            copy_of: row.get("copy_of_session_id")?,
            parent: row.get("parent_session_id")?,
        })
    }
}

struct ParentLinks {
    parent_harness: Option<i64>,
    parent_session_id: Option<String>,
    copy_of: Option<String>,
}

impl FromRow for ParentLinks {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            parent_harness: row.get("parent_harness")?,
            parent_session_id: row.get("parent_session_id")?,
            copy_of: row.get("copy_of_session_id")?,
        })
    }
}

struct RootSession {
    harness: i64,
    session_id: String,
}

impl FromRow for RootSession {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            harness: row.get("root_harness")?,
            session_id: row.get("root_session_id")?,
        })
    }
}

struct SessionIdentity {
    harness: i64,
    session_id: String,
}

impl FromRow for SessionIdentity {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            harness: row.get("harness")?,
            session_id: row.get("session_id")?,
        })
    }
}

struct ThreadMessageInsert<'a> {
    placement: &'a Placement<'a>,
    canonicality: RowCanonicality,
    stored: StoredContent<'a>,
}

struct RebuildMessageRow {
    session: i64,
    parent_harness: Option<i64>,
    parent_session_id: Option<String>,
    parent_kind: Option<i64>,
    timestamp: i64,
    content: String,
    content_z: Option<Vec<u8>>,
    usage_input: Option<i64>,
    usage_output: Option<i64>,
    usage_cache_read: Option<i64>,
    usage_cache_write: Option<i64>,
    usage_reasoning: Option<i64>,
    usage_present: i64,
    turn_id: Option<String>,
}

impl RebuildMessageRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            session: row.get("session")?,
            parent_harness: row.get("parent_harness")?,
            parent_session_id: row.get("parent_session_id")?,
            parent_kind: row.get("parent_kind")?,
            timestamp: row.get("timestamp")?,
            content: row.get("content")?,
            content_z: row.get("content_z")?,
            usage_input: row.get("usage_input")?,
            usage_output: row.get("usage_output")?,
            usage_cache_read: row.get("usage_cache_read")?,
            usage_cache_write: row.get("usage_cache_write")?,
            usage_reasoning: row.get("usage_reasoning")?,
            usage_present: row.get("usage_present")?,
            turn_id: row.get("turn_id")?,
        })
    }
}

struct SearchRebuildRow {
    seq: i64,
    content: String,
    content_z: Option<Vec<u8>>,
}

impl SearchRebuildRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            seq: row.get("seq")?,
            content: row.get("content")?,
            content_z: row.get("content_z")?,
        })
    }
}

/// A message prepared for storage with its derived encodings and search eligibility computed ahead
/// of the writer lock.
#[derive(Debug, Clone)]
pub struct PreparedMessage {
    msg: Message,
    role: String,
    content: String,
    blocks: ContentBlocks,
    usage_overflow: Option<String>,
    stop_reason: Option<String>,
    title_change: Option<String>,
    has_body: bool,
    preview: Option<String>,
    last_reply: Option<String>,
}

impl PreparedMessage {
    /// Returns the message that this prepared message stores.
    #[must_use]
    pub fn into_message(self) -> Message {
        self.msg
    }

    pub fn new(msg: Message) -> Result<Self, DbError> {
        let usage_overflow = encode_usage_overflow(msg.usage.as_ref())?;
        Ok(Self {
            role: serde_json::to_string(&msg.role)?,
            content: serde_json::to_string(&msg.content)?,
            blocks: ContentBlocks::of(&msg.content),
            usage_overflow,
            stop_reason: msg.stop_reason.as_ref().map(serde_json::to_string).transpose()?,
            title_change: msg.title_change.as_ref().map(serde_json::to_string).transpose()?,
            has_body: AiSessionDatabase::has_searchable_body(&msg),
            preview: AiSessionDatabase::preview_text(&msg),
            last_reply: AiSessionDatabase::reply_text(&msg),
            msg,
        })
    }
}

fn encode_usage_overflow(usage: Option<&Usage>) -> Result<Option<String>, DbError> {
    let Some(usage) = usage else {
        return Ok(None);
    };
    let exceeds = [usage.input, usage.output, usage.cache_read, usage.cache_write, usage.reasoning]
        .into_iter()
        .flatten()
        .any(|count| count > MAX_ROW_TOKENS);
    if exceeds {
        Ok(Some(serde_json::to_string(usage)?))
    } else {
        Ok(None)
    }
}

/// Inserts `row` into `store`, after adding the row's host and tag to `record_hosts` and
/// `record_tags` unless `series` says that the transaction of `conn` added them last.
fn insert_store_log_row(
    conn: &Connection,
    series: &mut InternedSeries,
    row: &LogRow<'_>,
) -> Result<Done, DbError> {
    let host = row.host.0.as_bytes().as_slice();
    if !series.is_last(row.host, row.tag) {
        let _ = query(log_sql::INTERN_HOST).bind(host).execute(conn)?;
        let _ = query(log_sql::INTERN_TAG).bind(row.tag.as_str()).execute(conn)?;
        series.remember(row.host, row.tag);
    }
    Ok(query(log_sql::INSERT)
        .bind(row.id.0.as_bytes().as_slice())
        .bind(i64::conv(row.idx))
        .bind(host)
        .bind(row.tag.as_str())
        .bind(i64::conv(row.timestamp))
        .bind(row.version.as_str())
        .bind(row.skipped.map(<&'static str>::from))
        .execute(conn)?)
}

/// Deletes the legacy payload of the unskipped record `id` after the record was decoded.
fn clear_legacy_store_payload(conn: &Connection, id: RecordId) -> Result<Done, DbError> {
    Ok(query(log_sql::CLEAR_LEGACY_PAYLOAD).bind(id.0.as_bytes().as_slice()).execute(conn)?)
}

/// Marks the unmigrated legacy record `id` skipped for `reason`, and deletes the record's legacy
/// payload.
fn skip_legacy_store_payload(
    conn: &Connection,
    id: RecordId,
    reason: SkipReason,
) -> Result<Done, DbError> {
    let id = id.0.as_bytes().as_slice();
    let skipped =
        query(log_sql::SKIP_LEGACY_PAYLOAD).bind(id).bind(reason.as_ref()).execute(conn)?;
    let _ = query(log_sql::DELETE_SKIPPED_LEGACY_PAYLOAD).bind(id).execute(conn)?;
    Ok(skipped)
}

enum CopyCheckpointsError {
    Legacy(rusqlite::Error),
    Target(DbError),
}

impl AiSessionDatabase {
    /// Applies one page of classified legacy `ai-session` rows in one `BEGIN IMMEDIATE`
    /// transaction.
    pub(super) fn apply_legacy_migration_page_in(
        conn: &mut Connection,
        interned: &mut Interned,
        entries: &[SyncedThreadEntry],
    ) -> Result<LegacyMigrationPageStats, DbError> {
        interned.transaction(|interned| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut stats = LegacyMigrationPageStats::default();

            for entry in entries {
                match entry {
                    SyncedThreadEntry::Message { meta, prepared } => {
                        if clear_legacy_store_payload(&tx, meta.id)?.rows_affected() == 1 {
                            let context = AppendContext {
                                record_id: meta.id,
                                host: Some(meta.host),
                            };
                            let _ = Self::append_in(&tx, interned, &context, prepared)?;
                            stats.migrated += 1;
                        }
                    }
                    SyncedThreadEntry::LogOnly(meta) => {
                        if clear_legacy_store_payload(&tx, meta.id)?.rows_affected() == 1 {
                            stats.log_only += 1;
                        }
                    }
                    SyncedThreadEntry::Skipped(skipped) => {
                        if skip_legacy_store_payload(&tx, skipped.id, skipped.reason)?
                            .rows_affected()
                            == 1
                        {
                            stats.skipped += 1;
                        }
                    }
                }
            }

            if stats.migrated > 0 {
                query(BUMP_THREADS_REVISION).execute(&tx)?;
                // The import packs every message and compacts the store once its last page is in.
                // The flag keeps that compaction pending if the import stops before then.
                query("UPDATE store_meta SET threads_compaction_pending = 1 WHERE id = 0")
                    .execute(&tx)?;
            }
            tx.commit()?;
            Ok(stats)
        })
    }

    /// Copies checkpoint rows from the legacy sidecar at `legacy_path` into `checkpoints` via
    /// `INSERT OR IGNORE` and returns the number of inserted rows.
    ///
    /// Returns `Ok(0)` when `legacy_path` doesn't exist. Logs a warning and returns `Ok(0)` when
    /// SQLite reports that `legacy_path` is not a database or is corrupt. Transient lock, busy,
    /// and I/O errors propagate to the caller.
    pub(super) fn copy_checkpoints_from_in(
        conn: &mut Connection,
        legacy_path: &Path,
    ) -> Result<u64, DbError> {
        match Self::copy_checkpoints_streaming(conn, legacy_path) {
            Ok(copied) => Ok(copied),
            Err(CopyCheckpointsError::Legacy(err)) if is_missing_file_error(&err, legacy_path) => {
                debug!(
                    path = %legacy_path.display(),
                    "legacy threads sidecar is gone, so there are no checkpoints to migrate"
                );
                Ok(0)
            }
            Err(CopyCheckpointsError::Legacy(err)) if is_corrupt_sqlite_error(&err) => {
                warn!(
                    ?err,
                    path = %legacy_path.display(),
                    "skipping corrupt legacy threads sidecar during checkpoint migration"
                );
                Ok(0)
            }
            Err(CopyCheckpointsError::Legacy(err)) => Err(err.into()),
            Err(CopyCheckpointsError::Target(err)) => Err(err),
        }
    }

    fn copy_checkpoints_streaming(
        conn: &mut Connection,
        legacy_path: &Path,
    ) -> Result<u64, CopyCheckpointsError> {
        let legacy =
            Self::open_legacy_sidecar(legacy_path).map_err(CopyCheckpointsError::Legacy)?;

        let has_table: bool = query_scalar(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = \
             'checkpoints')",
        )
        .fetch_one(&legacy)
        .map_err(CopyCheckpointsError::Legacy)?;
        if !has_table {
            return Ok(0);
        }

        let mut select = legacy
            .prepare("SELECT harness, session_id, \"offset\", digest FROM checkpoints")
            .map_err(CopyCheckpointsError::Legacy)?;
        let mut rows = select.query([]).map_err(CopyCheckpointsError::Legacy)?;

        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|err| CopyCheckpointsError::Target(err.into()))?;
        let mut insert = tx
            .prepare(
                "INSERT OR IGNORE INTO checkpoints (harness, session_id, \"offset\", digest) \
                 VALUES (?1, ?2, ?3, ?4)",
            )
            .map_err(|err| CopyCheckpointsError::Target(err.into()))?;

        let mut copied = 0u64;
        while let Some(row) = rows.next().map_err(CopyCheckpointsError::Legacy)? {
            let harness: i64 = row.get(0).map_err(CopyCheckpointsError::Legacy)?;
            let session_id = row
                .get_ref(1)
                .map_err(CopyCheckpointsError::Legacy)?
                .as_str()
                .map_err(|err| CopyCheckpointsError::Legacy(rusqlite::Error::from(err)))?;
            let offset: i64 = row.get(2).map_err(CopyCheckpointsError::Legacy)?;
            let digest: i64 = row.get(3).map_err(CopyCheckpointsError::Legacy)?;
            let inserted = insert
                .execute(rusqlite::params![harness, session_id, offset, digest])
                .map_err(|err| CopyCheckpointsError::Target(err.into()))?;
            copied += u64::try_from(inserted).unwrap_or(0);
        }
        drop(insert);
        tx.commit().map_err(|err| CopyCheckpointsError::Target(err.into()))?;
        Ok(copied)
    }

    /// Opens a legacy sidecar read-only, falling back to read-write only when SQLite reports that
    /// an unrecovered WAL file blocks read-only access.
    fn open_legacy_sidecar(legacy_path: &Path) -> Result<Connection, rusqlite::Error> {
        let read_only = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(legacy_path, read_only)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        match conn.query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |_| Ok(())) {
            Ok(()) | Err(rusqlite::Error::QueryReturnedNoRows) => Ok(conn),
            Err(err) if err.sqlite_error_code() == Some(rusqlite::ErrorCode::ReadOnly) => {
                drop(conn);
                let read_write =
                    OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
                let recovered = Connection::open_with_flags(legacy_path, read_write)?;
                recovered.busy_timeout(BUSY_TIMEOUT)?;
                Ok(recovered)
            }
            Err(err) => Err(err),
        }
    }

    /// Appends `msg` directly to the thread tables in one transaction.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn append_one(
        conn: &mut Connection,
        interned: &mut Interned,
        msg: &PreparedMessage,
    ) -> Result<Appended, DbError> {
        interned.transaction(|interned| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let context = AppendContext {
                record_id: msg.msg.id,
                host: msg.msg.host,
            };
            let outcome = Self::append_in(&tx, interned, &context, msg)?;
            query(BUMP_THREADS_REVISION).execute(&tx)?;
            tx.commit()?;
            Ok(outcome.appended)
        })
    }

    /// Appends `msgs` for `host` to `store`, `thread_messages`, and derived tables in one
    /// `BEGIN IMMEDIATE` transaction.
    pub(super) fn append_records_in(
        conn: &mut Connection,
        interned: &mut Interned,
        host: HostId,
        msgs: &[PreparedMessage],
    ) -> Result<Vec<AppendedRecord>, DbError> {
        interned.transaction(|interned| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let next_idx: i64 = query_scalar(log_sql::NEXT_IDX)
                .bind(host.0.as_bytes().as_slice())
                .bind(RecordTag::AiSession.as_str())
                .fetch_one(&tx)?;
            let mut next_idx = u64::conv(next_idx);

            let mut series = InternedSeries::default();
            let mut results = Vec::with_capacity(msgs.len());
            for prepared in msgs {
                let record_id = prepared.msg.id;
                let timestamp = u64::try_from(Timestamp::now().as_nanosecond()).unwrap_or(0);
                let version = AiSessionRecord::version_for(&prepared.msg);
                let log_row = LogRow {
                    id: record_id,
                    idx: next_idx,
                    host,
                    tag: &RecordTag::AiSession,
                    timestamp,
                    version: &version,
                    skipped: None,
                };
                let inserted = insert_store_log_row(&tx, &mut series, &log_row)?;
                let idx = if inserted.rows_affected() == 1 {
                    let claimed = next_idx;
                    next_idx += 1;
                    claimed
                } else {
                    let existing_idx: i64 = query_scalar("SELECT idx FROM store WHERE id = ?1")
                        .bind(record_id.0.as_bytes().as_slice())
                        .fetch_one(&tx)?;
                    u64::conv(existing_idx)
                };

                let context = AppendContext {
                    record_id,
                    host: Some(host),
                };
                let outcome = Self::append_in(&tx, interned, &context, prepared)?;
                results.push(AppendedRecord {
                    appended: outcome.appended,
                    started: outcome.started,
                    idx,
                    record_id,
                });
            }

            query(BUMP_THREADS_REVISION).execute(&tx)?;
            tx.commit()?;
            Ok(results)
        })
    }

    /// Commits a page of classified synced `ai-session` entries in one `BEGIN IMMEDIATE`
    /// transaction and returns the record ids of newly stored messages.
    pub(super) fn apply_synced_page_in(
        conn: &mut Connection,
        interned: &mut Interned,
        entries: &[SyncedThreadEntry],
    ) -> Result<Vec<RecordId>, DbError> {
        interned.transaction(|interned| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut series = InternedSeries::default();
            let mut new_message_ids = Vec::new();

            for entry in entries {
                match entry {
                    SyncedThreadEntry::Message { meta, prepared } => {
                        let inserted =
                            insert_store_log_row(&tx, &mut series, &LogRow::decoded(meta))?;
                        if inserted.rows_affected() == 1 {
                            let context = AppendContext {
                                record_id: meta.id,
                                host: Some(meta.host),
                            };
                            let _ = Self::append_in(&tx, interned, &context, prepared)?;
                            new_message_ids.push(meta.id);
                        }
                    }
                    SyncedThreadEntry::LogOnly(meta) => {
                        let _ = insert_store_log_row(&tx, &mut series, &LogRow::decoded(meta))?;
                    }
                    SyncedThreadEntry::Skipped(skipped) => {
                        let _ = insert_store_log_row(&tx, &mut series, &LogRow::skipped(skipped))?;
                    }
                }
            }

            if !new_message_ids.is_empty() {
                query(BUMP_THREADS_REVISION).execute(&tx)?;
            }
            tx.commit()?;
            Ok(new_message_ids)
        })
    }

    /// Rebuilds `sessions`, `calls`, `regrouped`, and the search tables from canonical
    /// `thread_messages` rows inside one `BEGIN IMMEDIATE` transaction.
    pub(super) fn rebuild_derived_in(conn: &mut Connection) -> Result<(), DbError> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let identities = Self::load_session_identities(&tx)?;
        let mut session_atuin_ids = Self::load_min_atuin_ids(&tx)?;

        Self::clear_derived_tables(&tx)?;
        Self::rebuild_sessions(&tx, &identities, &mut session_atuin_ids)?;
        Self::rebuild_groups_and_calls(&tx)?;
        Self::rebuild_search_tables(&tx)?;
        query("UPDATE store_meta SET threads_search_index_ready = 1 WHERE id = 0").execute(&tx)?;
        // The search index holds sessions as the tables held them before the rebuild.
        query(
            "UPDATE store_meta SET threads_search_generation = threads_search_generation + 1 \
             WHERE id = 0",
        )
        .execute(&tx)?;

        query(BUMP_THREADS_REVISION).execute(&tx)?;
        tx.commit()?;
        Ok(())
    }

    fn load_session_identities(
        conn: &Connection,
    ) -> Result<HashMap<i64, SessionIdentity>, DbError> {
        let mut stmt = conn.prepare("SELECT id, harness, session_id FROM sessions")?;
        let mut rows = stmt.query([])?;
        let mut identities = HashMap::new();
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            identities.insert(id, SessionIdentity {
                harness: row.get(1)?,
                session_id: row.get(2)?,
            });
        }
        Ok(identities)
    }

    fn load_min_atuin_ids(conn: &Connection) -> Result<HashMap<i64, Vec<u8>>, DbError> {
        let mut stmt = conn.prepare(
            "SELECT m.session, MIN(ss.atuin_id) FROM thread_messages m JOIN session_snapshots ss \
             ON ss.id = m.snapshot WHERE ss.atuin_id IS NOT NULL GROUP BY m.session",
        )?;
        let mut rows = stmt.query([])?;
        let mut atuin_ids = HashMap::new();
        while let Some(row) = rows.next()? {
            atuin_ids.insert(row.get(0)?, row.get(1)?);
        }
        Ok(atuin_ids)
    }

    fn clear_derived_tables(conn: &Connection) -> Result<(), DbError> {
        query("DELETE FROM session_terms").execute(conn)?;
        query("DELETE FROM msg_meta").execute(conn)?;
        query("DELETE FROM calls").execute(conn)?;
        query("DELETE FROM regrouped").execute(conn)?;
        query("DELETE FROM sessions").execute(conn)?;
        Ok(())
    }

    fn rebuild_sessions(
        conn: &Connection,
        identities: &HashMap<i64, SessionIdentity>,
        session_atuin_ids: &mut HashMap<i64, Vec<u8>>,
    ) -> Result<(), DbError> {
        let mut stmt = conn.prepare(
            "SELECT m.session, ss.parent_harness, ss.parent_session_id, ss.parent_kind, \
             m.timestamp, m.content, m.content_z, m.usage_input, m.usage_output, \
             m.usage_cache_read, m.usage_cache_write, m.usage_reasoning, m.usage_present, (SELECT \
             value FROM turn_ids WHERE id = m.turn) AS turn_id FROM thread_messages m LEFT JOIN \
             session_snapshots ss ON ss.id = m.snapshot WHERE m.canonical = 1 ORDER BY \
             m.timestamp, m.record_id",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(raw_row) = rows.next()? {
            let row = RebuildMessageRow::from_row(raw_row)?;
            let Some(identity) = identities.get(&row.session) else {
                warn!(
                    session = row.session,
                    "skipping canonical thread_messages row with missing session identity"
                );
                continue;
            };

            Self::fold_rebuild_row(conn, identity, row, session_atuin_ids)?;
        }

        query(refresh_session_columns!()).execute(conn)?;
        let sessions: Vec<i64> = query_scalar("SELECT id FROM sessions").fetch_all(conn)?;
        for session in sessions {
            for field in SummaryField::ALL {
                Self::refresh_session_summary(conn, session, field, None)?;
            }
        }
        Ok(())
    }

    fn fold_rebuild_row(
        conn: &Connection,
        identity: &SessionIdentity,
        row: RebuildMessageRow,
        session_atuin_ids: &mut HashMap<i64, Vec<u8>>,
    ) -> Result<(), DbError> {
        let content = Self::read_content(row.content, row.content_z)?;
        let atuin_id = session_atuin_ids.entry(row.session).or_insert_with(|| {
            AtuinSessionId::mint(Self::time_from_millis(row.timestamp)).as_bytes().to_vec()
        });
        query(
            "INSERT INTO sessions (id, harness, session_id, started_at, updated_at, root_harness, \
             root_session_id, atuin_id) VALUES (?1, ?2, ?3, ?4, ?4, ?2, ?3, ?5) ON CONFLICT(id) \
             DO NOTHING",
        )
        .bind(row.session)
        .bind(identity.harness)
        .bind(identity.session_id.as_str())
        .bind(row.timestamp)
        .bind(atuin_id.as_slice())
        .execute(conn)?;

        let parent = row.parent_harness.zip(row.parent_session_id.as_deref());
        Self::fold_session_aggregates(conn, row.session, &SessionContribution {
            atuin_id: Some(atuin_id.as_slice()),
            parent_harness: parent.map(|(harness, _)| harness),
            parent_session_id: parent.map(|(_, session_id)| session_id),
            parent_kind: parent.and(row.parent_kind),
            timestamp: row.timestamp,
            counted: i64::from(!content.is_empty()),
        })?;

        if row.usage_present != 0 && row.turn_id.is_none() {
            let tokens = [
                row.usage_input.unwrap_or(0),
                row.usage_output.unwrap_or(0),
                row.usage_cache_read.unwrap_or(0),
                row.usage_cache_write.unwrap_or(0),
                row.usage_reasoning.unwrap_or(0),
            ];
            Self::add_usage(conn, identity.harness, &identity.session_id, tokens, 1)?;
        }
        Ok(())
    }

    fn rebuild_groups_and_calls(conn: &Connection) -> Result<(), DbError> {
        let parentless: Vec<SessionIdentity> = query_as(
            "SELECT harness, session_id FROM sessions WHERE parent_session_id IS NULL ORDER BY \
             harness, session_id",
        )
        .fetch_all(conn)?;
        for session in &parentless {
            let _ = Self::relink(conn, session.harness, &session.session_id)?;
        }

        Self::regroup_all(conn)?;
        query("DELETE FROM regrouped").execute(conn)?;

        let mut stmt = conn.prepare(
            "SELECT DISTINCT m.harness, t.value FROM thread_messages m JOIN turn_ids t ON t.id = \
             m.turn WHERE m.canonical = 1 AND m.usage_present = 1 ORDER BY m.harness, t.value",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(raw_row) = rows.next()? {
            let harness: i64 = raw_row.get(0)?;
            let turn_id = raw_row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
            Self::attribute_call(conn, harness, turn_id)?;
        }
        Ok(())
    }

    fn rebuild_search_tables(conn: &Connection) -> Result<(), DbError> {
        // A message whose blocks hold no searchable kind has an empty body, so the rebuild skips
        // reading its content.
        let mut stmt = conn.prepare(
            "SELECT seq, content, content_z FROM thread_messages WHERE canonical = 1 AND ((blocks \
             & ?1) != 0 OR blocks = 0) ORDER BY seq",
        )?;
        let mut rows = stmt.query([SEARCHABLE_BLOCKS])?;
        while let Some(raw_row) = rows.next()? {
            let row = SearchRebuildRow::from_row(raw_row)?;
            let body = Self::body_from_parts(row.content, row.content_z)?;
            if body.trim().is_empty() {
                continue;
            }
            query(
                "INSERT INTO msg_meta (seq, session, role, blocks) SELECT seq, session, role, \
                 blocks FROM thread_messages WHERE seq = ?",
            )
            .bind(row.seq)
            .execute(conn)?;
        }

        // Every session counts as changed by the newest message, so that a search reads the title
        // and values of every session from the tables until the search index holds them again.
        let changed: i64 =
            query_scalar("SELECT coalesce(max(seq), 0) FROM thread_messages").fetch_one(conn)?;
        let sessions: Vec<i64> = query_scalar("SELECT id FROM sessions").fetch_all(conn)?;
        for session in sessions {
            Self::index_session(conn, session, changed)?;
        }
        Ok(())
    }

    fn insert_thread_message(
        conn: &Connection,
        interned: &mut Interned,
        row: &ThreadMessageInsert<'_>,
    ) -> Result<Done, DbError> {
        let placement = row.placement;
        let prepared = placement.prepared;
        let msg = &prepared.msg;
        let harness = msg.session.harness as i64;
        let record_id = placement.context.record_id.0.as_bytes().as_slice();
        let msg_id =
            (msg.id != placement.context.record_id).then_some(msg.id.0.as_bytes().as_slice());
        let timestamp = Self::millis(msg.timestamp);
        let timestamp_sec = msg.timestamp.as_second();
        let timestamp_nsec = i64::from(msg.timestamp.subsec_nanosecond());
        let usage_input = msg.usage.and_then(|u| u.input).map(Self::row_tokens);
        let usage_output = msg.usage.and_then(|u| u.output).map(Self::row_tokens);
        let usage_cache_read = msg.usage.and_then(|u| u.cache_read).map(Self::row_tokens);
        let usage_cache_write = msg.usage.and_then(|u| u.cache_write).map(Self::row_tokens);
        let usage_reasoning = msg.usage.and_then(|u| u.reasoning).map(Self::row_tokens);

        Ok(query(
            "INSERT INTO thread_messages (
                record_id, msg_id, canonical, content_ref, harness, session, source_key,
                snapshot, parent_source_key,
                timestamp, timestamp_sec, timestamp_nsec, role, content_inline,
                cwd, git_branch, model, provider,
                usage_input, usage_output, usage_cache_read, usage_cache_write, usage_reasoning,
                usage_overflow, usage_present, stop_reason,
                turn, title_change, host, blocks
            ) VALUES (
                ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
                ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?
            )
            ON CONFLICT(record_id) DO NOTHING",
        )
        .bind(record_id)
        .bind(msg_id)
        .bind(row.canonicality.as_i64())
        .bind(row.stored.content_ref)
        .bind(harness)
        .bind(placement.session)
        .bind(IdKey::from(&msg.source_id))
        .bind(SessionSnapshot::of(msg).id(conn)?)
        .bind(msg.parent_source_id.as_ref().map(IdKey::from))
        .bind(timestamp)
        .bind(timestamp_sec)
        .bind(timestamp_nsec)
        .bind(interned.id(conn, Some(&prepared.role))?)
        .bind(row.stored.content)
        .bind(interned.id(conn, placement.cwd)?)
        .bind(interned.id(conn, msg.git_branch.as_deref())?)
        .bind(interned.id(conn, msg.model.as_deref())?)
        .bind(interned.id(conn, msg.provider.as_deref())?)
        .bind(usage_input)
        .bind(usage_output)
        .bind(usage_cache_read)
        .bind(usage_cache_write)
        .bind(usage_reasoning)
        .bind(prepared.usage_overflow.as_deref())
        .bind(i64::from(msg.usage.is_some()))
        .bind(prepared.stop_reason.as_deref())
        .bind(turn_ids::id(conn, msg.turn_id.as_deref())?)
        .bind(prepared.title_change.as_deref())
        .bind(interned.id(conn, placement.host)?)
        .bind(prepared.blocks.0)
        .execute(conn)?)
    }

    fn append_in(
        conn: &Connection,
        interned: &mut Interned,
        context: &AppendContext,
        prepared: &PreparedMessage,
    ) -> Result<AppendOutcome, DbError> {
        let msg = &prepared.msg;
        let target = Self::ensure_session_row(conn, msg)?;
        let cwd = msg.cwd.as_ref().map(|path| path.to_string_lossy());
        let mut host_buf = [0u8; uuid::fmt::Hyphenated::LENGTH];
        let host = context.host.map(|h| &*h.0.as_hyphenated().encode_lower(&mut host_buf));
        let placement = Placement {
            context,
            session: target.id,
            prepared,
            cwd: cwd.as_deref(),
            host,
        };

        let canonical: Option<ExistingCanonicalRow> = query_as(
            "SELECT seq, content FROM thread_messages WHERE session = ?1 AND source_key = ?2 AND \
             canonical = 1",
        )
        .bind(target.id)
        .bind(IdKey::from(&msg.source_id))
        .fetch_optional(conn)?;
        if let Some(canonical) = canonical {
            Self::insert_duplicate_copy(conn, interned, &placement, &canonical)?;
            return Ok(AppendOutcome::DUPLICATE);
        }

        let inserted = Self::insert_thread_message(conn, interned, &ThreadMessageInsert {
            placement: &placement,
            canonicality: RowCanonicality::Canonical,
            stored: StoredContent::inline(prepared),
        })?;
        if inserted.rows_affected() == 0 {
            if target.before.is_none() {
                query("DELETE FROM sessions WHERE id = ?").bind(target.id).execute(conn)?;
            }
            return Ok(AppendOutcome::DUPLICATE);
        }
        let appended = AppendedRow {
            seq: inserted.last_insert_rowid(),
            prepared,
        };

        Self::fold_session_aggregates(conn, target.id, &SessionContribution {
            atuin_id: msg.atuin_id.as_ref().map(|id| id.as_bytes().as_slice()),
            parent_harness: msg.parent.as_ref().map(|parent| parent.harness as i64),
            parent_session_id: msg.parent.as_ref().map(|parent| parent.session.as_ref()),
            parent_kind: msg.parent.as_ref().and(msg.parent_kind).map(Self::parent_kind_repr),
            timestamp: Self::millis(msg.timestamp),
            counted: i64::from(!msg.content.is_empty()),
        })?;
        if msg.turn_id.is_none() && msg.usage.is_some() {
            let tokens = Self::fold_usage(msg.usage.as_ref());
            Self::add_usage(
                conn,
                msg.session.harness as i64,
                msg.session.session.as_ref(),
                tokens,
                1,
            )?;
        }
        Self::refresh_session_columns(conn, target.id)?;
        if prepared.preview.is_some() {
            Self::refresh_session_summary(conn, target.id, SummaryField::Preview, Some(&appended))?;
        }
        if prepared.last_reply.is_some() {
            Self::refresh_session_summary(
                conn,
                target.id,
                SummaryField::LastReply,
                Some(&appended),
            )?;
        }

        let after =
            Self::session_key(conn, msg.session.harness as i64, msg.session.session.as_ref())?
                .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        Self::regroup_after_append(conn, msg, &target, &after)?;
        Self::index_appended_message(conn, &appended)?;
        if Self::session_search_changed(msg, target.before.as_ref(), &after) {
            Self::index_session(conn, target.id, appended.seq)?;
        }

        Ok(AppendOutcome {
            appended: Appended::New,
            started: target.before.is_none(),
        })
    }

    /// Returns the session row of `msg`, inserting a new one that starts as its own root.
    ///
    /// Messages reference their session by `sessions.id`, so the row must exist before the
    /// message is stored. [`Self::regroup_after_append`] places a new session in its group.
    fn ensure_session_row(conn: &Connection, msg: &Message) -> Result<SessionTarget, DbError> {
        let harness = msg.session.harness as i64;
        let session_id = msg.session.session.as_ref();
        let before = Self::session_key(conn, harness, session_id)?;
        let id = match &before {
            Some(before) => before.id,
            None => {
                // Capture assigns every message an `AtuinSessionId`. A row that a test appends
                // directly without one gets a freshly minted id.
                let atuin_id = msg.atuin_id.unwrap_or_else(|| AtuinSessionId::mint(msg.timestamp));
                query(
                    "INSERT INTO sessions (harness, session_id, started_at, updated_at, \
                     root_harness, root_session_id, atuin_id) VALUES (?1, ?2, ?3, ?3, ?1, ?2, ?4)",
                )
                .bind(harness)
                .bind(session_id)
                .bind(Self::millis(msg.timestamp))
                .bind(atuin_id.as_bytes().as_slice())
                .execute(conn)?
                .last_insert_rowid()
            }
        };
        Ok(SessionTarget { id, before })
    }

    /// Stores another copy of a message whose canonical row `canonical` already exists.
    ///
    /// The copy refers to the canonical row's content when the two contents are equal. The copy's
    /// host fills in the canonical row's host when that host is unknown.
    fn insert_duplicate_copy(
        conn: &Connection,
        interned: &mut Interned,
        placement: &Placement<'_>,
        canonical: &ExistingCanonicalRow,
    ) -> Result<(), DbError> {
        let prepared = placement.prepared;
        let stored = if canonical.content == prepared.content {
            StoredContent {
                content_ref: Some(canonical.seq),
                content: "",
            }
        } else {
            StoredContent::inline(prepared)
        };
        let _ = Self::insert_thread_message(conn, interned, &ThreadMessageInsert {
            placement,
            canonicality: RowCanonicality::Duplicate,
            stored,
        })?;

        if let Some(host) = placement.host {
            let host_id = interned.id(conn, Some(host))?;
            Self::backfill_host(conn, placement.session, &prepared.msg.source_id, host_id)?;
        }
        if let Some(atuin_id) = prepared.msg.atuin_id {
            query("UPDATE sessions SET atuin_id = MIN(atuin_id, ?) WHERE id = ?")
                .bind(atuin_id.as_bytes().as_slice())
                .bind(placement.session)
                .execute(conn)?;
        }
        Ok(())
    }

    /// Folds one canonical row into the session aggregates that don't depend on the order that
    /// rows arrive in.
    fn fold_session_aggregates(
        conn: &Connection,
        session: i64,
        row: &SessionContribution<'_>,
    ) -> Result<(), DbError> {
        query(
            "UPDATE sessions SET atuin_id = MIN(atuin_id, COALESCE(?2, atuin_id)), parent_harness \
             = COALESCE(?3, parent_harness), parent_session_id = COALESCE(?4, parent_session_id), \
             parent_kind = COALESCE(?5, parent_kind), started_at = MIN(started_at, ?6), \
             updated_at = MAX(updated_at, ?6), message_count = message_count + ?7 WHERE id = ?1",
        )
        .bind(session)
        .bind(row.atuin_id)
        .bind(row.parent_harness)
        .bind(row.parent_session_id)
        .bind(row.parent_kind)
        .bind(row.timestamp)
        .bind(row.counted)
        .execute(conn)?;
        Ok(())
    }

    /// Sets the columns of `session` that its newest or earliest canonical row decides.
    fn refresh_session_columns(conn: &Connection, session: i64) -> Result<(), DbError> {
        query(concat!(refresh_session_columns!(), " WHERE id = ?1")).bind(session).execute(conn)?;
        Ok(())
    }

    /// Sets `field` of `session` from the first canonical row that yields its text.
    ///
    /// The text of `appended` comes from its prepared message, and other rows are decoded.
    fn refresh_session_summary(
        conn: &Connection,
        session: i64,
        field: SummaryField,
        appended: Option<&AppendedRow<'_>>,
    ) -> Result<(), DbError> {
        let mut stmt = conn.prepare_cached(field.candidates())?;
        let mut rows = stmt.query([session])?;
        let mut found = None;
        while let Some(row) = rows.next()? {
            let seq: i64 = row.get("seq")?;
            let text = match appended.filter(|appended| appended.seq == seq) {
                Some(appended) => field.prepared(appended.prepared).map(Cow::Borrowed),
                None => match Self::read_content(row.get("content")?, row.get("content_z")?) {
                    Ok(content) => field.text(&content).map(Cow::Owned),
                    Err(err) => {
                        warn!(?err, seq, "failed to decode ai-session message for its session");
                        None
                    }
                },
            };
            if let Some(text) = text {
                found = Some(SummaryHit {
                    text,
                    timestamp: row.get("timestamp")?,
                });
                break;
            }
        }
        drop(rows);
        drop(stmt);

        let text = found.as_ref().map(|hit| hit.text.as_ref());
        match field {
            SummaryField::Preview => query("UPDATE sessions SET preview = ?2 WHERE id = ?1")
                .bind(session)
                .bind(text)
                .execute(conn)?,
            SummaryField::LastReply => {
                query("UPDATE sessions SET last_reply = ?2, last_reply_at = ?3 WHERE id = ?1")
                    .bind(session)
                    .bind(text)
                    .bind(found.as_ref().map(|hit| hit.timestamp))
                    .execute(conn)?
            }
        };
        Ok(())
    }

    /// Moves the appended message's session into its group and re-attributes the model calls
    /// that the move or the message affects.
    fn regroup_after_append(
        conn: &Connection,
        msg: &Message,
        target: &SessionTarget,
        after: &SessionKey,
    ) -> Result<(), DbError> {
        let harness = msg.session.harness as i64;
        let session_id = msg.session.session.as_ref();
        let before = target.before.as_ref();
        let start_moved = before.is_some_and(|before| before.started_at != after.started_at);
        let gained_parent =
            before.is_some_and(|before| before.parent_session_id.is_none() && msg.parent.is_some());
        if before.is_none() || gained_parent {
            Self::regroup(conn, harness, session_id)?;
        }

        let mut relinked = false;
        if gained_parent {
            relinked |= Self::unlink(conn, harness, session_id)?;
        }
        if start_moved {
            relinked |= Self::relink_sharers(conn, harness, session_id)?;
        }
        if let Some(turn) = &msg.turn_id {
            relinked |= Self::link_copies(conn, harness, session_id, turn)?;
        }
        if relinked {
            Self::regroup_all(conn)?;
        }
        if gained_parent {
            Self::mark_descendants(conn, target.id)?;
        }

        let regrouped = before.is_none() || gained_parent || msg.turn_id.is_some() || start_moved;
        let mut recount: BTreeSet<HarnessTurn> = if regrouped {
            Self::take_regrouped_calls(conn)?.into_iter().collect()
        } else {
            BTreeSet::new()
        };
        if let Some(turn) = msg.turn_id.as_ref().filter(|_| msg.usage.is_some()) {
            recount.insert(HarnessTurn {
                harness,
                turn_id: turn.clone(),
            });
        }
        if before.is_some_and(|before| before.rank() != after.rank()) {
            let turns: Vec<String> = query_scalar(
                "SELECT DISTINCT t.value FROM thread_messages m JOIN turn_ids t ON t.id = m.turn \
                 WHERE m.session = ? AND m.canonical = 1 AND m.usage_present = 1",
            )
            .bind(target.id)
            .fetch_all(conn)?;
            recount.extend(turns.into_iter().map(|turn_id| HarnessTurn { harness, turn_id }));
        }
        for turn in &recount {
            Self::attribute_call(conn, turn.harness, &turn.turn_id)?;
        }
        Ok(())
    }

    /// Adds the appended message to `msg_meta` if its body has any text, so that the search index
    /// picks the message up.
    fn index_appended_message(
        conn: &Connection,
        appended: &AppendedRow<'_>,
    ) -> Result<(), DbError> {
        if !appended.prepared.has_body {
            return Ok(());
        }
        query(
            "INSERT INTO msg_meta (seq, session, role, blocks) SELECT seq, session, role, blocks \
             FROM thread_messages WHERE seq = ?",
        )
        .bind(appended.seq)
        .execute(conn)?;
        Ok(())
    }

    /// Whether appending `msg` changed the title of its session, or the values that the
    /// `session_terms` row of the session holds.
    ///
    /// The row holds every directory, branch and model that the session's messages recorded, so
    /// a message that records a value other than the session's current one may add a value.
    fn session_search_changed(
        msg: &Message,
        before: Option<&SessionKey>,
        after: &SessionKey,
    ) -> bool {
        let Some(before) = before else {
            return true;
        };
        let introduces = |recorded: Option<&str>, current: Option<&str>| {
            recorded.is_some_and(|recorded| Some(recorded) != current)
        };
        let cwd = msg.cwd.as_ref().map(|cwd| cwd.to_string_lossy());
        before.title != after.title
            || before.cwd != after.cwd
            || before.git_branch != after.git_branch
            || before.model != after.model
            || introduces(cwd.as_deref(), before.cwd.as_deref())
            || introduces(msg.git_branch.as_deref(), before.git_branch.as_deref())
            || introduces(msg.model.as_deref(), before.model.as_deref())
    }

    /// Writes the `session_terms` row of `session`, which holds every directory, branch and model
    /// that the session's canonical messages recorded.
    ///
    /// `changed` is the `seq` of the message that changed what search finds for the session. A
    /// search uses the current title and values of a session that changed after the last message
    /// that the search index covers.
    fn index_session(conn: &Connection, session: i64, changed: i64) -> Result<(), DbError> {
        query(
            "INSERT OR REPLACE INTO session_terms (session, changed, meta) SELECT ?1, ?2, \
             coalesce(group_concat(value, char(10) ORDER BY value), '') FROM interned WHERE id IN \
             (SELECT cwd FROM thread_messages WHERE session = ?1 AND canonical = 1 UNION SELECT \
             git_branch FROM thread_messages WHERE session = ?1 AND canonical = 1 UNION SELECT \
             model FROM thread_messages WHERE session = ?1 AND canonical = 1) AND value != ''",
        )
        .bind(session)
        .bind(changed)
        .execute(conn)?;
        Ok(())
    }

    fn session_key(
        conn: &Connection,
        harness: i64,
        session_id: &str,
    ) -> Result<Option<SessionKey>, DbError> {
        Ok(query_as(
            "SELECT id, started_at, parent_harness, parent_session_id, title, cwd, git_branch, \
             model FROM sessions WHERE harness = ? AND session_id = ?",
        )
        .bind(harness)
        .bind(session_id)
        .fetch_optional(conn)?)
    }

    fn take_regrouped_calls(conn: &Connection) -> Result<Vec<HarnessTurn>, DbError> {
        // `CROSS JOIN` keeps `regrouped` as the outer loop so SQLite avoids scanning every message
        // by its turn index on every append.
        let turns = query_as(concat!(
            "SELECT DISTINCT m.harness, t.value AS turn_id FROM regrouped r CROSS JOIN \
             thread_messages m ON m.session = r.session CROSS JOIN turn_ids t ON t.id = m.turn \
             WHERE m.canonical = 1 AND m.usage_present = 1 AND NOT ",
            linkable_turn!()
        ))
        .fetch_all(conn)?;
        query("DELETE FROM regrouped").execute(conn)?;
        Ok(turns)
    }

    fn mark_descendants(conn: &Connection, session: i64) -> Result<(), DbError> {
        query(
            "WITH RECURSIVE down (id, harness, session_id) AS (SELECT id, harness, session_id \
             FROM sessions WHERE id = ? UNION SELECT s.id, s.harness, s.session_id FROM down d \
             JOIN sessions s ON s.parent_harness = d.harness AND s.parent_session_id = \
             d.session_id) INSERT OR IGNORE INTO regrouped (session) SELECT id FROM down",
        )
        .bind(session)
        .execute(conn)?;
        Ok(())
    }

    /// Groups every session under its top-most stored ancestor, following parent links before copy
    /// links and breaking cycles at their least member.
    pub(super) fn regroup_all(conn: &Connection) -> Result<(), DbError> {
        query(
            "WITH RECURSIVE up (harness, session_id, up_harness, up_session_id) AS (SELECT \
             a.harness, a.session_id, p.harness, p.session_id FROM sessions a JOIN sessions p ON \
             p.harness = CASE WHEN a.parent_session_id IS NULL THEN a.harness ELSE \
             a.parent_harness END AND p.session_id = COALESCE(a.parent_session_id, \
             a.copy_of_session_id)), chain (harness, session_id, anc_harness, anc_session_id, \
             depth, path) AS (SELECT harness, session_id, harness, session_id, 0, \
             json_array(harness || ':' || session_id) FROM sessions UNION ALL SELECT c.harness, \
             c.session_id, u.up_harness, u.up_session_id, c.depth + 1, json_insert(c.path, \
             '$[#]', u.up_harness || ':' || u.up_session_id) FROM chain c JOIN up u ON u.harness \
             = c.anc_harness AND u.session_id = c.anc_session_id WHERE NOT EXISTS (SELECT 1 FROM \
             json_each(c.path) v WHERE v.value = u.up_harness || ':' || u.up_session_id)), ends \
             AS (SELECT harness, session_id, anc_harness, anc_session_id, max(depth) AS depth \
             FROM chain GROUP BY harness, session_id), loops AS (SELECT e.harness, e.session_id, \
             c.depth AS entered FROM ends e JOIN up u ON u.harness = e.anc_harness AND \
             u.session_id = e.anc_session_id JOIN chain c ON c.harness = e.harness AND \
             c.session_id = e.session_id AND c.anc_harness = u.up_harness AND c.anc_session_id = \
             u.up_session_id), heads AS (SELECT l.harness, l.session_id, c.anc_harness, \
             c.anc_session_id, row_number() OVER (PARTITION BY l.harness, l.session_id ORDER BY \
             c.anc_harness, c.anc_session_id) AS n FROM loops l JOIN chain c ON c.harness = \
             l.harness AND c.session_id = l.session_id AND c.depth >= l.entered), roots AS \
             (SELECT e.harness, e.session_id, COALESCE(h.anc_harness, e.anc_harness) AS \
             anc_harness, COALESCE(h.anc_session_id, e.anc_session_id) AS anc_session_id FROM \
             ends e LEFT JOIN heads h ON h.harness = e.harness AND h.session_id = e.session_id \
             AND h.n = 1) UPDATE sessions SET root_harness = roots.anc_harness, root_session_id = \
             roots.anc_session_id FROM roots WHERE roots.harness = sessions.harness AND \
             roots.session_id = sessions.session_id",
        )
        .execute(conn)?;
        Ok(())
    }

    fn link_copies(
        conn: &Connection,
        harness: i64,
        session_id: &str,
        turn: &str,
    ) -> Result<bool, DbError> {
        let others: Vec<String> = query_scalar(concat!(
            "SELECT DISTINCT s.session_id FROM thread_messages m JOIN sessions s ON s.id = \
             m.session WHERE m.harness = ? AND m.turn = (SELECT id FROM turn_ids WHERE value = ?) \
             AND m.canonical = 1 AND s.session_id <> ? AND ",
            linkable_turn!()
        ))
        .bind(harness)
        .bind(turn)
        .bind(session_id)
        .fetch_all(conn)?;

        let mut moved = false;
        for other in &others {
            for (copy, original) in [(session_id, other.as_str()), (other.as_str(), session_id)] {
                let previous: Option<String> = query_scalar(
                    "SELECT copy_of_session_id FROM sessions WHERE harness = ? AND session_id = ?",
                )
                .bind(harness)
                .bind(copy)
                .fetch_one(conn)?;
                let linked = query(
                    "UPDATE sessions SET copy_of_session_id = ?3 WHERE harness = ?1 AND \
                     session_id = ?2 AND parent_session_id IS NULL AND EXISTS (SELECT 1 FROM \
                     sessions o WHERE o.harness = ?1 AND o.session_id = ?3 AND \
                     o.parent_session_id IS NULL AND (o.started_at, o.session_id) < \
                     (sessions.started_at, sessions.session_id) AND NOT EXISTS (SELECT 1 FROM \
                     sessions c WHERE c.harness = ?1 AND c.session_id = \
                     sessions.copy_of_session_id AND (c.started_at, c.session_id) <= \
                     (o.started_at, o.session_id)))",
                )
                .bind(harness)
                .bind(copy)
                .bind(original)
                .execute(conn)?;
                if linked.rows_affected() == 0 {
                    continue;
                }
                match previous {
                    None => Self::regroup(conn, harness, copy)?,
                    Some(_) => moved = true,
                }
            }
        }
        Ok(moved)
    }

    fn relink(conn: &Connection, harness: i64, session_id: &str) -> Result<bool, DbError> {
        let state: RelinkState = query_as(
            "SELECT copy_of_session_id, parent_session_id FROM sessions WHERE harness = ? AND \
             session_id = ?",
        )
        .bind(harness)
        .bind(session_id)
        .fetch_one(conn)?;
        let original: Option<String> = match state.parent {
            Some(_) => None,
            // `CROSS JOIN` keeps the session's own rows as the outer loop.
            None => query_scalar(concat!(
                "SELECT t.session_id FROM sessions s CROSS JOIN thread_messages m ON m.session = \
                 s.id AND m.canonical = 1 CROSS JOIN thread_messages o ON o.harness = m.harness \
                 AND o.turn = m.turn AND o.canonical = 1 AND o.session <> m.session CROSS JOIN \
                 sessions t ON t.id = o.session WHERE s.harness = ? AND s.session_id = ? AND ",
                linkable_turn!(),
                " AND t.parent_session_id IS NULL AND (t.started_at, t.session_id) < \
                 (s.started_at, s.session_id) ORDER BY t.started_at, t.session_id LIMIT 1"
            ))
            .bind(harness)
            .bind(session_id)
            .fetch_optional(conn)?,
        };
        if original == state.copy_of {
            return Ok(false);
        }
        query("UPDATE sessions SET copy_of_session_id = ? WHERE harness = ? AND session_id = ?")
            .bind(original)
            .bind(harness)
            .bind(session_id)
            .execute(conn)?;
        Ok(true)
    }

    fn relink_sharers(conn: &Connection, harness: i64, session_id: &str) -> Result<bool, DbError> {
        let sharers: Vec<String> = query_scalar(concat!(
            "SELECT DISTINCT t.session_id FROM thread_messages m CROSS JOIN thread_messages o ON \
             o.harness = m.harness AND o.turn = m.turn AND o.canonical = 1 AND o.session <> \
             m.session CROSS JOIN sessions t ON t.id = o.session WHERE m.session = (SELECT id \
             FROM sessions WHERE harness = ? AND session_id = ?) AND m.canonical = 1 AND ",
            linkable_turn!()
        ))
        .bind(harness)
        .bind(session_id)
        .fetch_all(conn)?;
        if sharers.is_empty() {
            return Ok(false);
        }

        let mut changed = Self::relink(conn, harness, session_id)?;
        for sharer in &sharers {
            changed |= Self::relink(conn, harness, sharer)?;
        }
        Ok(changed)
    }

    fn unlink(conn: &Connection, harness: i64, session_id: &str) -> Result<bool, DbError> {
        let mut changed = Self::relink(conn, harness, session_id)?;
        let copies: Vec<String> = query_scalar(
            "SELECT session_id FROM sessions WHERE harness = ? AND copy_of_session_id = ?",
        )
        .bind(harness)
        .bind(session_id)
        .fetch_all(conn)?;
        for copy in &copies {
            changed |= Self::relink(conn, harness, copy)?;
        }
        Ok(changed)
    }

    fn backfill_host(
        conn: &Connection,
        session: i64,
        source_id: &SourceId,
        host: Option<i64>,
    ) -> Result<(), DbError> {
        let filled = query(
            "UPDATE thread_messages SET host = ? WHERE session = ? AND source_key = ? AND \
             canonical = 1 AND host IS NULL",
        )
        .bind(host)
        .bind(session)
        .bind(IdKey::from(source_id))
        .execute(conn)?
        .rows_affected()
            > 0;
        if filled {
            Self::refresh_session_columns(conn, session)?;
        }
        Ok(())
    }

    fn regroup(conn: &Connection, harness: i64, session_id: &str) -> Result<(), DbError> {
        let links: ParentLinks = query_as(
            "SELECT parent_harness, parent_session_id, copy_of_session_id FROM sessions WHERE \
             harness = ? AND session_id = ?",
        )
        .bind(harness)
        .bind(session_id)
        .fetch_one(conn)?;
        let (parent_harness, parent_session_id) = match (links.parent_session_id, links.copy_of) {
            (None, Some(original)) => (Some(harness), Some(original)),
            (parent, _) => (links.parent_harness, parent),
        };

        let parent_root: Option<RootSession> = match (parent_harness, parent_session_id) {
            (Some(parent_harness), Some(parent_session_id)) => query_as(
                "SELECT root_harness, root_session_id FROM sessions WHERE harness = ? AND \
                 session_id = ? AND root_harness IS NOT NULL",
            )
            .bind(parent_harness)
            .bind(parent_session_id)
            .fetch_optional(conn)?,
            _ => None,
        };
        if let Some(root) = &parent_root {
            let closes_cycle = (root.harness, root.session_id.as_str()) == (harness, session_id)
                || query_scalar::<i64>(
                    "SELECT 1 FROM sessions WHERE harness = ?1 AND session_id = ?2 AND \
                     ((parent_harness = ?3 AND parent_session_id = ?4) OR (parent_session_id IS \
                     NULL AND harness = ?3 AND copy_of_session_id = ?4))",
                )
                .bind(root.harness)
                .bind(&root.session_id)
                .bind(harness)
                .bind(session_id)
                .fetch_optional(conn)?
                .is_some();
            if closes_cycle {
                return Self::regroup_all(conn);
            }
        }
        let root = parent_root.unwrap_or_else(|| RootSession {
            harness,
            session_id: session_id.to_owned(),
        });

        if (root.harness, root.session_id.as_str()) != (harness, session_id) {
            query(
                "UPDATE sessions SET root_harness = ?, root_session_id = ? WHERE root_harness = ? \
                 AND root_session_id = ?",
            )
            .bind(root.harness)
            .bind(&root.session_id)
            .bind(harness)
            .bind(session_id)
            .execute(conn)?;
        }

        query(
            "UPDATE sessions SET root_harness = ?1, root_session_id = ?2 WHERE (root_harness, \
             root_session_id) IN (SELECT harness, session_id FROM sessions WHERE parent_harness = \
             ?3 AND parent_session_id = ?4 AND root_harness = harness AND root_session_id = \
             session_id AND NOT (harness = ?1 AND session_id = ?2))",
        )
        .bind(root.harness)
        .bind(&root.session_id)
        .bind(harness)
        .bind(session_id)
        .execute(conn)?;
        Ok(())
    }

    fn add_usage(
        conn: &Connection,
        harness: i64,
        session_id: &str,
        tokens: Tokens,
        sign: i64,
    ) -> Result<(), DbError> {
        let [input, output, cache_read, cache_write, reasoning] =
            tokens.map(|n| n.saturating_mul(sign));
        query(
            "UPDATE sessions SET usage_input = usage_input + ?, usage_output = usage_output + ?, \
             usage_cache_read = usage_cache_read + ?, usage_cache_write = usage_cache_write + ?, \
             usage_reasoning = usage_reasoning + ? WHERE harness = ? AND session_id = ?",
        )
        .bind(input)
        .bind(output)
        .bind(cache_read)
        .bind(cache_write)
        .bind(reasoning)
        .bind(harness)
        .bind(session_id)
        .execute(conn)?;
        Ok(())
    }

    fn attribute_call(conn: &Connection, harness: i64, turn: &str) -> Result<(), DbError> {
        let claimants: Vec<Claimant> = query_as(
            "SELECT s.session_id AS session_id, COALESCE(s.root_harness || ':' || \
             s.root_session_id, s.harness || ':' || s.session_id) AS scope, s.started_at AS \
             started_at, s.parent_harness AS parent_harness, s.parent_session_id AS \
             parent_session_id, COALESCE(MAX(m.usage_input), 0) AS usage_input, \
             COALESCE(MAX(m.usage_output), 0) AS usage_output, COALESCE(MAX(m.usage_cache_read), \
             0) AS usage_cache_read, COALESCE(MAX(m.usage_cache_write), 0) AS usage_cache_write, \
             COALESCE(MAX(m.usage_reasoning), 0) AS usage_reasoning FROM thread_messages m JOIN \
             sessions s ON s.id = m.session WHERE m.harness = ? AND m.turn = (SELECT id FROM \
             turn_ids WHERE value = ?) AND m.canonical = 1 AND m.usage_present = 1 GROUP BY \
             m.session",
        )
        .bind(harness)
        .bind(turn)
        .fetch_all(conn)?;

        let mut scopes: BTreeMap<&str, Vec<&Claimant>> = BTreeMap::new();
        let linkable = Self::is_linkable_turn(conn, harness, turn)?;
        for claimant in &claimants {
            let scope = if linkable {
                ""
            } else {
                claimant.scope.as_str()
            };
            scopes.entry(scope).or_default().push(claimant);
        }

        let mut calls = Vec::with_capacity(scopes.len());
        for (scope, members) in scopes {
            let tokens = members.iter().fold([0; 5], |acc: Tokens, c| {
                let row = c.tokens();
                std::array::from_fn(|i| acc[i].max(row[i]))
            });
            let ids: HashSet<&str> = members.iter().map(|c| c.session_id.as_str()).collect();
            let mut eligible = Vec::with_capacity(members.len());
            for claimant in &members {
                if members.len() == 1 || !Self::descends_from(conn, harness, claimant, &ids)? {
                    eligible.push(*claimant);
                }
            }
            if eligible.is_empty() {
                eligible.extend(&members);
            }
            let Some(owner) = eligible
                .into_iter()
                .min_by(|a, b| (a.started_at, &a.session_id).cmp(&(b.started_at, &b.session_id)))
            else {
                continue;
            };
            calls.push(CallRow {
                scope: scope.to_owned(),
                session_id: owner.session_id.clone(),
                usage_input: tokens[0],
                usage_output: tokens[1],
                usage_cache_read: tokens[2],
                usage_cache_write: tokens[3],
                usage_reasoning: tokens[4],
            });
        }

        let previous: Vec<CallRow> = query_as(
            "SELECT scope, session_id, usage_input, usage_output, usage_cache_read, \
             usage_cache_write, usage_reasoning FROM calls WHERE harness = ? AND turn_id = ? \
             ORDER BY scope",
        )
        .bind(harness)
        .bind(turn)
        .fetch_all(conn)?;
        if previous == calls {
            return Ok(());
        }
        for call in &previous {
            Self::add_usage(conn, harness, &call.session_id, call.tokens(), -1)?;
        }
        query("DELETE FROM calls WHERE harness = ? AND turn_id = ?")
            .bind(harness)
            .bind(turn)
            .execute(conn)?;
        for call in &calls {
            Self::add_usage(conn, harness, &call.session_id, call.tokens(), 1)?;
            query(
                "INSERT INTO calls (harness, turn_id, scope, session_id, usage_input, \
                 usage_output, usage_cache_read, usage_cache_write, usage_reasoning) VALUES (?, \
                 ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(harness)
            .bind(turn)
            .bind(&call.scope)
            .bind(&call.session_id)
            .bind(call.usage_input)
            .bind(call.usage_output)
            .bind(call.usage_cache_read)
            .bind(call.usage_cache_write)
            .bind(call.usage_reasoning)
            .execute(conn)?;
        }
        Ok(())
    }

    fn is_linkable_turn(conn: &Connection, harness: i64, turn: &str) -> Result<bool, DbError> {
        Ok(query_scalar(concat!("SELECT NOT ", content_derived_turn!("?1", "?2")))
            .bind(harness)
            .bind(turn)
            .fetch_one(conn)?)
    }

    fn descends_from(
        conn: &Connection,
        harness: i64,
        claimant: &Claimant,
        claimants: &HashSet<&str>,
    ) -> Result<bool, DbError> {
        let mut seen = HashSet::from([claimant.session_id.clone()]);
        let mut next = claimant.parent_of(harness);
        while let Some(parent) = next {
            if claimants.contains(parent.as_str()) {
                return Ok(true);
            }
            if !seen.insert(parent.clone()) {
                return Ok(false);
            }
            next = Self::session_key(conn, harness, &parent)?.and_then(|key| {
                key.parent_session_id.filter(|_| key.parent_harness == Some(harness))
            });
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests;
