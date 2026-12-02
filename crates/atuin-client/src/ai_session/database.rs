use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use atuin_common::db::sqlite::fts::{
    TextHighlighter, match_any_expression, match_expression, prefix_match_expression,
};
use atuin_common::db::sqlite::{Access, Sqlite, SqliteOpenOrCreateError};
use atuin_common::db::{self};
use atuin_common::harnesstools::continuation;
use atuin_common::harnesstools::rehydrate::RehydrateSession;
use atuin_common::harnesstools::session::{
    Checkpoint, Content, ParentKind, Role, TitleChange, TitleSource, Usage,
};
use atuin_common::string::StrExt as _;
use atuin_common::string::highlighted::HighlightedString;
use atuin_domain::record::{HostId, RecordId};
use futures::{Stream, TryStreamExt};
use jiff::Timestamp;
use sqlx::migrate::MigrateError;
use tracing::warn;
use uuid::Uuid;

use super::{
    AtuinSessionId, ContentBlocks, HarnessKind, HarnessSession, MatchedSession, Message,
    MessageRole, NativeSessionId, PreviewParts, SearchTerms, Session, SessionFilter, SessionMatch,
    SourceId,
};

mod cjk;
mod heads;
mod watermark;

pub use cjk::{contains_cjk, is_cjk};
pub use heads::{Analysis, FastForward, Head};
pub use watermark::{Generation, Watermark};
use write::{Interned, Writer};
pub use write::{NewRow, PreparedMessage};

const COMPRESS_THRESHOLD: usize = 256;
const ZSTD_LEVEL: i32 = 3;
const SNIPPET_TOKENS: usize = 32;

/// The newest migration this build knows: [`AiSessionDatabase::open_read_only`] reads only a
/// sidecar at exactly this version.
const SCHEMA_VERSION: i64 = 8;

/// How much more a title match weighs than a body match in bm25.
const TITLE_WEIGHT: f64 = 5.0;

/// A search hit's relevance is divided by `1 + age / RECENCY_DAYS`: one this many days older than
/// another ranks as if half as relevant.
const RECENCY_DAYS: f64 = 30.0;

const DAY_MILLIS: f64 = 86_400_000.0;

/// The most a row stores of each usage count: far past any model call, and small enough that a
/// session's totals, adding up millions of calls, never overflow.
pub const MAX_ROW_TOKENS: u64 = 1 << 40;

/// [`Message::EARLIEST`] and [`Message::LATEST`] in milliseconds: the range of a stored timestamp.
const EARLIEST_MILLIS: i64 = Message::EARLIEST_SECOND * 1000;
const LATEST_MILLIS: i64 = Message::LATEST_SECOND * 1000;

/// The shortest last term that matches as a prefix. A one-character prefix matches most of the
/// index (every row with a word starting `e`), which costs hundreds of milliseconds to rank for
/// nothing useful, so a lone character matches only as a whole token until the next keystroke.
const MIN_PREFIX_CHARS: usize = 2;

/// The `sessions` columns [`SessionRow`] reads, from a table aliased `s`. Every query also selects
/// `child_count` and `group_updated_at`.
///
/// Links are stored as the harness gave them, (harness, native id): the atuin ids of the parent,
/// root and children are looked up here, at read time, from whichever of them are stored.
/// `child_uuids` is comma-separated.
macro_rules! session_columns {
    () => {
        "s.harness, s.session_id, s.parent_harness, s.parent_session_id, s.cwd, s.git_branch, \
         s.model, s.started_at, s.updated_at, s.message_count, s.usage_input, s.usage_output, \
         s.usage_cache_read, s.usage_cache_write, s.usage_reasoning, s.title, s.title_source, \
         s.preview, s.last_reply, s.parent_kind, s.host_id, s.root_harness, s.root_session_id, \
         s.copy_of_session_id, s.atuin_id, (SELECT lp.atuin_id FROM sessions lp WHERE lp.harness = \
         s.parent_harness AND lp.session_id = s.parent_session_id) AS parent_atuin_id, (SELECT \
         lr.atuin_id FROM sessions lr WHERE lr.harness = s.root_harness AND lr.session_id = \
         s.root_session_id) AS root_atuin_id, (SELECT group_concat(hex(lc.atuin_id)) FROM sessions \
         lc WHERE lc.parent_harness = s.harness AND lc.parent_session_id = s.session_id) AS \
         child_atuin_ids"
    };
}

/// A session's conversation, as [`AiSessionDatabase::conversation`] reads it.
#[derive(Debug, Clone, Default)]
pub struct Conversation {
    /// Each message read: its place among the session's messages, its role and its content.
    pub messages: Vec<(u64, Role, Vec<Content>)>,
    /// How many messages the session had, as [`Session::message_count`] counts them.
    pub message_count: u64,
}

/// The `messages` columns [`MessageRow`] reads, from a table aliased `m`. A row's parent kind is
/// its session's: rows do not store one.
macro_rules! message_columns {
    () => {
        "m.id, m.harness, (SELECT session_id FROM sessions WHERE id = m.session) AS session_id, \
         (SELECT parent_kind FROM sessions WHERE id = m.session) AS parent_kind, m.source_id, \
         m.parent_harness, m.parent_session_id, m.parent_source_id, m.timestamp, (SELECT value \
         FROM interned WHERE id = m.role) AS role, m.content, m.content_z, (SELECT value FROM \
         interned WHERE id = m.cwd) AS cwd, (SELECT value FROM interned WHERE id = m.git_branch) \
         AS git_branch, (SELECT value FROM interned WHERE id = m.model) AS model, m.usage_input, \
         m.usage_output, m.usage_cache_read, m.usage_cache_write, m.usage_reasoning, \
         m.stop_reason, m.usage_present, m.turn_id, m.title_change, (SELECT value FROM interned \
         WHERE id = m.host) AS host_id, (SELECT value FROM interned WHERE id = m.provider) AS \
         provider"
    };
}

/// Whether the session `c` is a subagent, or a child of unknown kind, as
/// [`Session::inferred_parent_kind`] tells from its parent kind (`ParentKind` as
/// [`parent_kind_repr`] stores it), in SQL. Such a session is grouped under its root but not
/// counted in its size.
///
/// [`parent_kind_repr`]: AiSessionDatabase::parent_kind_repr
macro_rules! subagent_like {
    () => {
        "(c.parent_session_id IS NOT NULL AND (c.parent_kind IS 0 OR c.parent_kind IS NULL))"
    };
}

/// The group size and newest activity of a root `s`, for roots-only queries. The size counts the
/// sessions a person carried on: the forks and continuations (copies included), not the subagents
/// or children of unknown kind (see [`subagent_like`]), whose activity still counts toward the
/// group's.
macro_rules! group_columns {
    () => {
        concat!(
            "(SELECT count(*) FROM sessions c WHERE c.root_harness = s.harness AND \
             c.root_session_id = s.session_id AND NOT (c.harness = s.harness AND c.session_id = \
             s.session_id) AND NOT ",
            subagent_like!(),
            ") AS child_count, (SELECT max(c.updated_at) FROM sessions c WHERE c.root_harness = \
             s.harness AND c.root_session_id = s.session_id) AS group_updated_at"
        )
    };
}

/// Whether the row `m`'s `turn_id` is an id its harness gave the model call, which a copy of the
/// row keeps and nothing else holds: only such an id links a copy to its original (see
/// [`AiSessionDatabase::link_copies`]). Not one capture derived from the line's content, because
/// unrelated sessions can share that:
///
/// - Codex lines with no `response_id` are keyed by their token counts (`token_count:<total>`,
///   `token_count:<time>:<last>` and `thread:<total>`, harnesstools `codex::session`
///   `usage_turn`), which two fresh sessions sent the same first prompt report alike.
/// - Pi lines with no entry id are keyed by their kind, timestamps and token counts
///   (`line:...`, harnesstools `pi::session` `turn_id`).
/// - opencode assistant messages are keyed by their creation time and model (`<millis>:...`,
///   harnesstools `opencode::session` `turn_of` and `v2` `turn`). opencode records a fork's
///   original as its parent anyway.
///
/// The same rule decides how far a call's usage is deduplicated (see
/// [`AiSessionDatabase::attribute_call`]): across every session holding a harness-given id, but
/// only within one group of sessions (those sharing a root) for an id derived from content.
macro_rules! linkable_turn {
    () => {
        "(m.turn_id IS NOT NULL AND NOT ((m.harness = 2 AND (m.turn_id GLOB 'token_count:*' OR \
         m.turn_id GLOB 'thread:*')) OR (m.harness = 5 AND m.turn_id GLOB 'line:*') OR (m.harness \
         = 4 AND m.turn_id GLOB '[0-9]*')))"
    };
}

/// [`group_columns`] for queries that do not group.
macro_rules! no_group_columns {
    () => {
        "0 AS child_count, NULL AS group_updated_at"
    };
}

// After the macros, which they use.
mod query;
mod write;

#[derive(Debug, Clone)]
pub struct AiSessionDatabase {
    db: Sqlite,
    /// See [`Self::lock_local_projection`]. Shared by clones, so by everything in the one process
    /// (the daemon) that writes the sidecar.
    local_projection: Arc<tokio::sync::Mutex<()>>,
    /// See [`Self::lock_reprojection`]. Shared by clones, like `local_projection`.
    reprojection: Arc<tokio::sync::Mutex<()>>,
    /// Every write that projects rows goes through this connection (see [`mod@write`]). None when
    /// opened read-only.
    writer: Option<Writer>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appended {
    New,
    Duplicate,
}

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("failed to open the threads sqlite database: {0}")]
    Open(#[from] SqliteOpenOrCreateError),
    #[error("failed to run threads sqlite migrations: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("threads sqlite query failed: {0}")]
    Query(#[from] sqlx::Error),
    #[error("threads sqlite write failed: {0}")]
    Write(#[from] rusqlite::Error),
    #[error("the threads sqlite write was cancelled")]
    WriterCancelled,
    #[error("the threads sqlite database is open read-only")]
    ReadOnly,
    #[error("failed to serialize thread message: {0}")]
    Json(#[from] serde_json::Error),
    #[error("failed to compress thread message content: {0}")]
    Compress(std::io::Error),
    #[error("unknown thread harness discriminant {0}")]
    UnknownHarness(i64),
    #[error("failed to decompress thread message content: {0}")]
    Decompress(std::io::Error),
    #[error("stored thread content is not valid utf-8")]
    InvalidContentEncoding,
    #[error("stored thread record id is not a valid uuid")]
    InvalidRecordId,
    #[error("stored thread atuin id is missing or not a valid uuid")]
    InvalidAtuinId,
    /// No daemon has created the sidecar yet.
    #[error(
        "the threads database has not been created yet: start the atuin daemon (`atuin daemon \
         start`) and try again"
    )]
    Uninitialized {
        expected: i64,
    },
    /// The sidecar is at an older schema than this build reads: the daemon that owns it is an
    /// older atuin still running since an upgrade, or is migrating it right now.
    #[error(
        "the threads database is at schema version {found}, older than the version {expected} \
         this atuin reads: the atuin daemon upgrades it when it starts. If atuin was just \
         updated, restart the daemon (`atuin daemon restart`); if the daemon is starting, try \
         again in a moment"
    )]
    OutdatedSchema {
        found: i64,
        expected: i64,
    },
    /// The sidecar's migration history is not one this build can bring up to date: a migration
    /// this build knows with other contents, one it does not know (a newer build's), or one that
    /// failed part way. The sidecar is a projection of the record store, so deleting it is safe:
    /// the daemon rebuilds it from the records when it next starts.
    #[error(
        "the threads database at {} cannot be migrated ({source}). It is rebuilt from the \
         record store, so to start it over, stop the daemon (`atuin daemon stop`), delete that \
         file with its -wal and -shm files, and start the daemon again",
        path.display()
    )]
    IncompatibleSchema {
        path: PathBuf,
        source: sqlx::migrate::MigrateError,
    },
    /// The sidecar is at a newer schema than this build reads: a newer atuin's daemon owns it.
    #[error(
        "the threads database is at schema version {found}, newer than the version {expected} \
         this atuin reads: the atuin daemon is newer than this atuin. Update atuin, or check that \
         the shell and the daemon run the same atuin binary"
    )]
    UnknownSchema {
        found: i64,
        expected: i64,
    },
}

#[derive(sqlx::FromRow)]
struct SessionRow {
    harness: i64,
    session_id: String,
    parent_harness: Option<i64>,
    parent_session_id: Option<String>,
    cwd: Option<String>,
    git_branch: Option<String>,
    model: Option<String>,
    started_at: i64,
    updated_at: i64,
    message_count: i64,
    usage_input: i64,
    usage_output: i64,
    usage_cache_read: i64,
    usage_cache_write: i64,
    usage_reasoning: i64,
    title: Option<String>,
    title_source: Option<i64>,
    preview: Option<String>,
    last_reply: Option<String>,
    parent_kind: Option<i64>,
    host_id: Option<String>,
    root_harness: Option<i64>,
    root_session_id: Option<String>,
    copy_of_session_id: Option<String>,
    atuin_id: Vec<u8>,
    parent_atuin_id: Option<Vec<u8>>,
    root_atuin_id: Option<Vec<u8>>,
    child_atuin_ids: Option<String>,
    child_count: i64,
    group_updated_at: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct MessageRow {
    id: Vec<u8>,
    harness: i64,
    session_id: String,
    source_id: String,
    parent_harness: Option<i64>,
    parent_session_id: Option<String>,
    parent_kind: Option<i64>,
    parent_source_id: Option<String>,
    timestamp: i64,
    role: String,
    content: String,
    content_z: Option<Vec<u8>>,
    cwd: Option<String>,
    git_branch: Option<String>,
    model: Option<String>,
    usage_input: i64,
    usage_output: i64,
    usage_cache_read: i64,
    usage_cache_write: i64,
    usage_reasoning: Option<i64>,
    stop_reason: Option<String>,
    usage_present: i64,
    turn_id: Option<String>,
    title_change: Option<String>,
    host_id: Option<String>,
    provider: Option<String>,
}

/// Input, output, cache read, cache write, reasoning: the `usage_*` columns in order.
type Tokens = [i64; 5];

struct SessionKey {
    id: i64,
    started_at: i64,
    parent_harness: Option<i64>,
    parent_session_id: Option<String>,
    title: Option<String>,
}

impl SessionKey {
    /// What ranks the session's claim on a shared model call.
    fn rank(&self) -> (i64, Option<i64>, Option<&str>) {
        (self.started_at, self.parent_harness, self.parent_session_id.as_deref())
    }
}

/// A session holding rows of one model call, with the most usage any of them reported.
struct Claimant {
    session_id: String,
    /// The group the session is in, as a content-derived call's scope (see
    /// [`AiSessionDatabase::attribute_call`]).
    scope: String,
    started_at: i64,
    parent_harness: Option<i64>,
    parent_session_id: Option<String>,
    usage_input: i64,
    usage_output: i64,
    usage_cache_read: i64,
    usage_cache_write: i64,
    usage_reasoning: i64,
}

impl Claimant {
    fn tokens(&self) -> Tokens {
        [
            self.usage_input,
            self.usage_output,
            self.usage_cache_read,
            self.usage_cache_write,
            self.usage_reasoning,
        ]
    }

    fn parent_of(&self, harness: i64) -> Option<String> {
        self.parent_session_id.clone().filter(|_| self.parent_harness == Some(harness))
    }
}

/// A `calls` row: one count of a model call, in `scope`, owned by `session_id`.
#[derive(PartialEq, Eq)]
struct CallRow {
    scope: String,
    session_id: String,
    usage_input: i64,
    usage_output: i64,
    usage_cache_read: i64,
    usage_cache_write: i64,
    usage_reasoning: i64,
}

impl CallRow {
    fn tokens(&self) -> Tokens {
        [
            self.usage_input,
            self.usage_output,
            self.usage_cache_read,
            self.usage_cache_write,
            self.usage_reasoning,
        ]
    }
}

#[derive(sqlx::FromRow)]
struct SearchRow {
    #[sqlx(flatten)]
    session: SessionRow,
    match_content: String,
    match_content_z: Option<Vec<u8>>,
    match_index: i64,
    /// The session holding the best-matching message.
    match_harness: i64,
    match_session_id: String,
    match_title: Option<String>,
    score: f64,
}

impl AiSessionDatabase {
    /// Open the sidecar at `path` to write, creating and migrating it as needed.
    ///
    /// Fails with [`DbError::IncompatibleSchema`], leaving the file as it is, when its migration
    /// history is not one this build can bring up to date.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self, DbError> {
        let path = path.as_ref();
        let db = Sqlite::builder(path.as_os_str()).restrict_permissions().open().await?;
        // The pool opening it checked the path is UTF-8, and created the file.
        let writer = Writer::open(&path.to_string_lossy())?;
        let db = Self::from_sqlite(db, Some(writer));
        db.migrate().await.map_err(|err| match err {
            DbError::Migrate(
                source @ (MigrateError::VersionMismatch(_)
                | MigrateError::VersionMissing(_)
                | MigrateError::Dirty(_)),
            ) => DbError::IncompatibleSchema {
                path: path.to_owned(),
                source,
            },
            err => err,
        })?;
        if let Err(err) = db.backfill_cjk().await {
            warn!(?err, "failed to backfill CJK FTS index");
        }
        Ok(db)
    }

    /// Open the sidecar to read beside the daemon that writes it (WAL keeps the two apart): no
    /// migration, and no writes. Fails when the file is missing, and with
    /// [`DbError::Uninitialized`], [`DbError::OutdatedSchema`] or [`DbError::UnknownSchema`]
    /// unless it is at exactly the schema this build reads.
    pub async fn open_read_only(path: impl AsRef<Path>) -> Result<Self, DbError> {
        let db = Sqlite::builder(path.as_ref().as_os_str()).access(Access::ReadOnly).open().await?;
        let db = Self::from_sqlite(db, None);
        db.check_schema().await?;
        Ok(db)
    }

    pub async fn in_memory() -> Result<Self, DbError> {
        let (db, writer) = Self::memory().await?;
        let db = Self::from_sqlite(db, Some(writer));
        db.migrate().await?;
        if let Err(err) = db.backfill_cjk().await {
            warn!(?err, "failed to backfill CJK FTS index");
        }
        Ok(db)
    }

    /// A fresh in-memory database, unmigrated, and a writer on it: named and shared-cache, so
    /// the writer opens the same database as the pool.
    async fn memory() -> Result<(Sqlite, Writer), DbError> {
        let location = format!("file:ai-session-{}?mode=memory&cache=shared", Uuid::now_v7());
        let db = Sqlite::builder(OsStr::new(&location)).open().await?;
        let writer = Writer::open(&location)?;
        Ok((db, writer))
    }

    fn from_sqlite(db: Sqlite, writer: Option<Writer>) -> Self {
        Self {
            db,
            writer,
            local_projection: Arc::default(),
            reprojection: Arc::default(),
        }
    }

    /// Serialize projecting this host's records: live capture holds it from its dedup check
    /// until the message it pushed to the record store is appended here, and a reprojection
    /// holds it while replaying this host's record series. Without it, a reprojection could
    /// append a record capture has just pushed, before capture does, and capture would report
    /// its own message as a duplicate.
    pub async fn lock_local_projection(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.local_projection.clone().lock_owned().await
    }

    /// Serialize reprojections in this process (startup recovery, the sync worker's, a rebuild):
    /// two at once would each see the other's watermark moves as invalidations and start over,
    /// until one gave up with the sidecar short of the store.
    pub async fn lock_reprojection(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.reprojection.clone().lock_owned().await
    }

    /// [`Self::lock_reprojection`], unless a reprojection holds it.
    #[must_use]
    pub fn try_lock_reprojection(&self) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        self.reprojection.clone().try_lock_owned().ok()
    }

    /// Whether the sidecar is at exactly the schema this build reads, by the newest migration
    /// applied to it.
    async fn check_schema(&self) -> Result<(), DbError> {
        let expected = SCHEMA_VERSION;
        let pool = self.db.pool();
        let tracked: Option<i64> = db::query_scalar(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
        )
        .fetch_optional(pool)
        .await?;
        let found: Option<i64> = match tracked {
            Some(_) => {
                db::query_scalar("SELECT max(version) FROM _sqlx_migrations")
                    .fetch_one(pool)
                    .await?
            }
            None => None,
        };
        match found {
            None => Err(DbError::Uninitialized { expected }),
            Some(found) if found > expected => Err(DbError::UnknownSchema { found, expected }),
            Some(found) if found < expected => Err(DbError::OutdatedSchema { found, expected }),
            Some(_) => Ok(()),
        }
    }

    async fn migrate(&self) -> Result<(), DbError> {
        let pool = self.db.pool();
        db::migrate!(pool, "./src/ai_session/migrations").await?;
        Ok(())
    }

    /// Run `write` on the writer (see [`Writer::run`]).
    async fn write<T, F>(&self, write: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&mut rusqlite::Connection) -> Result<T, DbError> + Send + 'static,
    {
        self.writer.as_ref().ok_or(DbError::ReadOnly)?.run(write).await
    }

    /// Run `write` on the writer with its interned ids (see [`Writer::run_interning`]).
    async fn write_interning<T, F>(&self, write: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&mut rusqlite::Connection, &mut Interned) -> Result<T, DbError> + Send + 'static,
    {
        self.writer.as_ref().ok_or(DbError::ReadOnly)?.run_interning(write).await
    }

    pub async fn append(&self, msg: &Message) -> Result<Appended, DbError> {
        let msg = PreparedMessage::new(msg.clone())?;
        self.write_interning(move |conn, interned| Self::append_one(conn, interned, &msg)).await
    }

    pub async fn backfill_cjk(&self) -> Result<(), DbError> {
        self.write(Self::backfill_cjk_sync).await
    }

    /// [`Self::append`] each of `msgs` in order, in one transaction: all of them or, on an error,
    /// none. A reprojection replays a page of records at a time this way, as committing each row
    /// on its own (and flushing the full-text index with it) is most of what replaying costs.
    ///
    /// Returns the rows not projected before, in order. Appends nothing, and returns None, if
    /// the sidecar was invalidated since `generation` (see
    /// [`Self::advance_reproject_watermark`]): a wipe may have deleted what the page builds on,
    /// and a write that outlives the replay waiting on it lands after whatever came next.
    pub async fn append_all(
        &self,
        msgs: Vec<PreparedMessage>,
        generation: Generation,
    ) -> Result<Option<Vec<NewRow>>, DbError> {
        if msgs.is_empty() {
            return Ok(Some(Vec::new()));
        }
        self.write_interning(move |conn, interned| {
            Self::append_page(conn, interned, msgs, generation)
        })
        .await
    }

    /// Whether the database holds any session.
    pub async fn has_sessions(&self) -> Result<bool, DbError> {
        let found: bool = db::query_scalar("SELECT EXISTS (SELECT 1 FROM sessions)")
            .fetch_one(self.db.pool())
            .await?;
        Ok(found)
    }

    pub async fn contains_message(
        &self,
        session: &HarnessSession,
        source_id: &SourceId,
    ) -> Result<bool, DbError> {
        let found: Option<(i64,)> = db::query_as(
            "SELECT 1 FROM messages WHERE session = (SELECT id FROM sessions WHERE harness = ? \
             AND session_id = ?) AND source_id = ? LIMIT 1",
        )
        .bind(session.harness as i64)
        .bind(session.session.as_ref())
        .bind(source_id.as_ref())
        .fetch_optional(self.db.pool())
        .await?;

        Ok(found.is_some())
    }

    /// Which of `source_ids` the session holds: [`Self::contains_message`] for many at once.
    pub async fn stored_source_ids(
        &self,
        session: &HarnessSession,
        source_ids: &[&SourceId],
    ) -> Result<HashSet<SourceId>, DbError> {
        let ids: Vec<String> = db::query_scalar(
            "SELECT source_id FROM messages WHERE session = (SELECT id FROM sessions WHERE \
             harness = ? AND session_id = ?) AND source_id IN (SELECT value FROM json_each(?))",
        )
        .bind(session.harness as i64)
        .bind(session.session.as_ref())
        .bind(serde_json::to_string(source_ids)?)
        .fetch_all(self.db.pool())
        .await?;
        Ok(ids.into_iter().map(SourceId::from).collect())
    }

    /// Each directory the session's rows name, once, the one named first first.
    pub async fn directories(&self, session: &HarnessSession) -> Result<Vec<PathBuf>, DbError> {
        let dirs: Vec<String> = db::query_scalar(
            "SELECT (SELECT value FROM interned WHERE id = cwd) FROM messages WHERE session = \
             (SELECT id FROM sessions WHERE harness = ? AND session_id = ?) AND cwd IS NOT NULL \
             GROUP BY cwd ORDER BY MIN(timestamp), MIN(rowid)",
        )
        .bind(session.harness as i64)
        .bind(session.session.as_ref())
        .fetch_all(self.db.pool())
        .await?;
        Ok(dirs.into_iter().map(PathBuf::from).collect())
    }

    /// The first directory the session's rows name, as [`Self::directories`] orders them, and when
    /// the first row naming it was written, to the millisecond.
    pub async fn start(
        &self,
        session: &HarnessSession,
    ) -> Result<Option<(PathBuf, Timestamp)>, DbError> {
        let row: Option<(String, i64)> = db::query_as(
            "SELECT (SELECT value FROM interned WHERE id = cwd), timestamp FROM messages WHERE \
             session = (SELECT id FROM sessions WHERE harness = ? AND session_id = ?) AND cwd IS \
             NOT NULL ORDER BY timestamp, rowid LIMIT 1",
        )
        .bind(session.harness as i64)
        .bind(session.session.as_ref())
        .fetch_optional(self.db.pool())
        .await?;
        Ok(row.map(|(dir, at)| (PathBuf::from(dir), Self::time_from_millis(at))))
    }

    /// Every title the session's lines set or cleared, oldest first: replayed, they give each
    /// source's current title again.
    pub async fn title_changes(
        &self,
        session: &HarnessSession,
    ) -> Result<Vec<TitleChange>, DbError> {
        let rows: Vec<String> = db::query_scalar(
            "SELECT title_change FROM messages WHERE session = (SELECT id FROM sessions WHERE \
             harness = ? AND session_id = ?) AND title_change IS NOT NULL ORDER BY timestamp, \
             rowid",
        )
        .bind(session.harness as i64)
        .bind(session.session.as_ref())
        .fetch_all(self.db.pool())
        .await?;
        Ok(rows.iter().filter_map(|json| serde_json::from_str(json).ok()).collect())
    }

    pub async fn source_ids_with_prefix(
        &self,
        session: &HarnessSession,
        prefix: &str,
    ) -> Result<Vec<SourceId>, DbError> {
        let ids: Vec<String> = db::query_scalar(
            "SELECT source_id FROM messages WHERE session = (SELECT id FROM sessions WHERE \
             harness = ? AND session_id = ?) AND substr(source_id, 1, length(?)) = ?",
        )
        .bind(session.harness as i64)
        .bind(session.session.as_ref())
        .bind(prefix)
        .bind(prefix)
        .fetch_all(self.db.pool())
        .await?;
        Ok(ids.into_iter().map(SourceId::from).collect())
    }

    /// Where capture resumes a session, if it checkpointed one.
    pub async fn checkpoint(
        &self,
        session: &HarnessSession,
    ) -> Result<Option<Checkpoint>, DbError> {
        let row: Option<(i64, i64)> = db::query_as(
            "SELECT \"offset\", digest FROM checkpoints WHERE harness = ? AND session_id = ?",
        )
        .bind(session.harness as i64)
        .bind(session.session.as_ref())
        .fetch_optional(self.db.pool())
        .await?;

        Ok(row.map(|(at, digest)| Checkpoint {
            at: at.cast_unsigned(),
            digest: digest.cast_unsigned(),
            generation: 0,
        }))
    }

    pub async fn set_checkpoint(
        &self,
        session: &HarnessSession,
        checkpoint: Checkpoint,
    ) -> Result<(), DbError> {
        db::query(
            "INSERT OR REPLACE INTO checkpoints (harness, session_id, \"offset\", digest) VALUES \
             (?, ?, ?, ?)",
        )
        .bind(session.harness as i64)
        .bind(session.session.as_ref())
        // Both are kept bit for bit: a checkpoint may use every bit of either (opencode's packs
        // two places into `at`, its top bit set).
        .bind(checkpoint.at.cast_signed())
        .bind(checkpoint.digest.cast_signed())
        .execute(self.db.pool())
        .await?;

        Ok(())
    }

    /// The newest stored message of a session, by timestamp then record id.
    pub async fn last_message(&self, session: &HarnessSession) -> Result<Option<Message>, DbError> {
        let row: Option<MessageRow> = db::query_as(concat!(
            "SELECT ",
            message_columns!(),
            " FROM messages m WHERE m.session = (SELECT id FROM sessions WHERE harness = ? AND \
             session_id = ?) ORDER BY m.timestamp DESC, m.id DESC LIMIT 1"
        ))
        .bind(session.harness as i64)
        .bind(session.session.as_ref())
        .fetch_optional(self.db.pool())
        .await?;

        row.map(Self::message_from_row).transpose()
    }

    pub async fn get_session(&self, session: &HarnessSession) -> Result<Option<Session>, DbError> {
        let row: Option<SessionRow> = db::query_as(concat!(
            "SELECT ",
            session_columns!(),
            ", ",
            no_group_columns!(),
            " FROM sessions s WHERE s.harness = ? AND s.session_id = ?"
        ))
        .bind(session.harness as i64)
        .bind(session.session.as_ref())
        .fetch_optional(self.db.pool())
        .await?;

        row.map(Self::session_from_row).transpose()
    }

    /// Every session passing `filter`, newest first. With [`SessionFilter::roots_only`], the
    /// roots of the groups with a session passing it, newest activity in the group first.
    pub async fn list_sessions(&self, filter: &SessionFilter) -> Result<Vec<Session>, DbError> {
        self.recent_sessions(filter, 0).await
    }

    /// Every session whose id or [atuin id](AtuinSessionId) starts with `prefix`, or whose atuin
    /// id ends with it (see [`AtuinSessionId::has_suffix`]), across harnesses, newest first (to
    /// find a session by an abbreviated id). Wildcards mean nothing here: the prefix is a byte
    /// range, and the suffix is only hex.
    pub async fn sessions_with_id_prefix(&self, prefix: &str) -> Result<Vec<Session>, DbError> {
        // Text compares by its UTF-8 bytes, which order as the code points do: the ids starting
        // with `prefix` are those at or past it and before its successor.
        let upper = prefix_successor(prefix);
        let upper_clause = if upper.is_some() {
            " AND s.session_id < ?"
        } else {
            ""
        };
        let atuin_ids = AtuinSessionId::prefix_range(prefix);
        let atuin_clause = if atuin_ids.is_some() {
            " OR s.atuin_id BETWEEN ? AND ?"
        } else {
            ""
        };

        // Hex has no LIKE wildcards, and LIKE ignores ASCII case, as hex() is upper.
        let suffix = AtuinSessionId::is_suffix(prefix).then(|| format!("%{prefix}"));
        let suffix_clause = if suffix.is_some() {
            " OR hex(s.atuin_id) LIKE ?"
        } else {
            ""
        };

        let sql = format!(
            "SELECT {}, {} FROM sessions s WHERE (s.session_id >= \
             ?{upper_clause}){atuin_clause}{suffix_clause} ORDER BY s.updated_at DESC, \
             s.session_id",
            session_columns!(),
            no_group_columns!(),
        );
        let mut query = db::query_as::<_, SessionRow>(sqlx::AssertSqlSafe(sql)).bind(prefix);
        if let Some(upper) = upper {
            query = query.bind(upper);
        }
        if let Some((low, high)) = &atuin_ids {
            query = query.bind(low.as_bytes().as_slice()).bind(high.as_bytes().as_slice());
        }
        if let Some(suffix) = suffix {
            query = query.bind(suffix);
        }
        let rows: Vec<SessionRow> = query.fetch_all(self.db.pool()).await?;
        rows.into_iter().map(Self::session_from_row).collect()
    }

    /// The sessions grouped under the root `root` (not the root itself), newest first.
    pub async fn children(&self, root: &HarnessSession) -> Result<Vec<Session>, DbError> {
        let rows: Vec<SessionRow> = db::query_as(concat!(
            "SELECT ",
            session_columns!(),
            ", ",
            no_group_columns!(),
            " FROM sessions s WHERE s.root_harness = ? AND s.root_session_id = ? AND NOT \
             (s.harness = ? AND s.session_id = ?) ORDER BY s.updated_at DESC, s.session_id"
        ))
        .bind(root.harness as i64)
        .bind(root.session.as_ref())
        .bind(root.harness as i64)
        .bind(root.session.as_ref())
        .fetch_all(self.db.pool())
        .await?;
        rows.into_iter().map(Self::session_from_row).collect()
    }

    /// Session `session` with every message it holds, in transcript order, as its harness can
    /// write it back out to be resumed in `cwd`; `None` for a session not stored. Only reads, so
    /// a read-only database will do.
    pub async fn rehydrate_session(
        &self,
        session: &HarnessSession,
        cwd: PathBuf,
    ) -> Result<Option<RehydrateSession>, DbError> {
        let Some(stored) = self.get_session(session).await? else {
            return Ok(None);
        };
        let messages: Vec<Message> = self.messages(session).try_collect().await?;
        Ok(Some(stored.rehydrate(messages, cwd)))
    }

    /// What a session's preview shows: the content of only the first user message and the last
    /// assistant message with conversation text. The rest of the content is never read, so a
    /// long session previews as fast as a short one.
    pub async fn preview_parts(&self, session: &HarnessSession) -> Result<PreviewParts, DbError> {
        let mut parts = PreviewParts::default();
        let id: Option<i64> =
            db::query_scalar("SELECT id FROM sessions WHERE harness = ? AND session_id = ?")
                .bind(session.harness as i64)
                .bind(session.session.as_ref())
                .fetch_optional(self.db.pool())
                .await?;
        let Some(id) = id else {
            return Ok(parts);
        };
        // Roles are stored as their JSON's `interned` id, so a role is matched by that: SQLite walks
        // the session's messages in time order (`messages_session_timestamp`) and stops at the
        // first match, without the roles of the rest ever reaching here.
        let user = serde_json::to_string(&Role::User)?;
        let assistant = serde_json::to_string(&Role::Assistant)?;

        let first: Option<(String, Option<Vec<u8>>)> = db::query_as(
            "SELECT content, content_z FROM messages WHERE session = ? AND role = (SELECT id FROM \
             interned WHERE value = ?) ORDER BY timestamp, id LIMIT 1",
        )
        .bind(id)
        .bind(&user)
        .fetch_optional(self.db.pool())
        .await?;
        if let Some((content, content_z)) = first {
            parts.first_user = Some(Self::read_content(content, content_z)?);
        }

        // Newest first, reading each assistant message only until one has text: the tail of a
        // session is often tool calls and reasoning. Each step asks for the next older one.
        // An assistant message: its time and id (where the next step starts), and its content.
        type Reply = (i64, Vec<u8>, String, Option<Vec<u8>>);
        let mut before: Option<(i64, Vec<u8>)> = None;
        loop {
            let row: Option<Reply> = match &before {
                None => {
                    db::query_as(
                        "SELECT timestamp, id, content, content_z FROM messages WHERE session = ? \
                         AND role = (SELECT id FROM interned WHERE value = ?) ORDER BY timestamp \
                         DESC, id DESC LIMIT 1",
                    )
                    .bind(id)
                    .bind(&assistant)
                    .fetch_optional(self.db.pool())
                    .await?
                }
                Some((timestamp, message)) => {
                    db::query_as(
                        "SELECT timestamp, id, content, content_z FROM messages WHERE session = ? \
                         AND role = (SELECT id FROM interned WHERE value = ?) AND (timestamp < ? \
                         OR (timestamp = ? AND id < ?)) ORDER BY timestamp DESC, id DESC LIMIT 1",
                    )
                    .bind(id)
                    .bind(&assistant)
                    .bind(*timestamp)
                    .bind(*timestamp)
                    .bind(message.as_slice())
                    .fetch_optional(self.db.pool())
                    .await?
                }
            };
            let Some((timestamp, message, content, content_z)) = row else {
                break;
            };
            let content = Self::read_content(content, content_z)?;
            if content.iter().any(is_conversation_text) {
                parts.last_assistant = Some(content);
                break;
            }
            before = Some((timestamp, message));
        }
        Ok(parts)
    }

    /// [`Self::list_sessions`], at most `limit` of them (0 is unbounded).
    async fn recent_sessions(
        &self,
        filter: &SessionFilter,
        limit: u32,
    ) -> Result<Vec<Session>, DbError> {
        let (mut clause, mut binds) = Self::filter_clause(filter);
        if !filter.roles.is_empty() {
            let (roles, role_binds) = Self::roles_clause(&filter.roles)?;
            clause.push_str(&format!(
                " AND EXISTS (SELECT 1 FROM messages m WHERE m.session = s.id{roles})"
            ));
            binds.extend(role_binds);
        }
        let limit_clause = if limit == 0 {
            ""
        } else {
            " LIMIT ?"
        };
        let sql = if filter.roots_only {
            format!(
                "WITH hits AS (SELECT DISTINCT s.root_harness AS gh, s.root_session_id AS gs FROM \
                 sessions s WHERE 1 = 1{clause}) SELECT {}, {} FROM hits JOIN sessions s ON \
                 s.harness = hits.gh AND s.session_id = hits.gs ORDER BY group_updated_at DESC, \
                 s.session_id{limit_clause}",
                session_columns!(),
                group_columns!(),
            )
        } else {
            format!(
                "SELECT {}, {} FROM sessions s WHERE 1 = 1{clause} ORDER BY s.updated_at DESC, \
                 s.session_id{limit_clause}",
                session_columns!(),
                no_group_columns!(),
            )
        };

        let mut query = db::query_as::<_, SessionRow>(sqlx::AssertSqlSafe(sql));
        for bind in binds {
            query = bind.apply_as(query);
        }
        if limit != 0 {
            query = query.bind(i64::from(limit));
        }

        let rows: Vec<SessionRow> = query.fetch_all(self.db.pool()).await?;
        rows.into_iter().map(Self::session_from_row).collect()
    }

    /// The SQL (each part led by ` AND `) and values selecting the sessions `s` passing `filter`,
    /// ignoring [`SessionFilter::roots_only`].
    fn filter_clause(filter: &SessionFilter) -> (String, Vec<Bind>) {
        let mut sql = String::new();
        let mut binds = Vec::new();
        if let Some(host) = filter.host {
            sql.push_str(if filter.or_unrecorded {
                " AND (s.host_id = ? OR s.host_id IS NULL)"
            } else {
                " AND s.host_id = ?"
            });
            binds.push(Bind::Text(Self::host_repr(host)));
        }
        if let Some(workspace) = &filter.workspace {
            // At the path or under it, whichever separator the recording machine used (`\` on
            // Windows). A root path leaves "", under which every absolute path is. The session's
            // directory, not each message's: some harnesses (Codex) record the cwd only on
            // metadata rows, never on the prompts and replies a search matches.
            let prefix = Self::path_repr(workspace);
            sql.push_str(
                " AND (s.cwd = ? OR substr(s.cwd, 1, length(?) + 1) IN (? || '/', ? || '\\'))",
            );
            binds.extend(std::iter::repeat_n(Bind::Text(prefix), 4));
        }
        if let Some(directory) = &filter.directory {
            sql.push_str(" AND s.cwd = ?");
            binds.push(Bind::Text(Self::path_repr(directory)));
        }
        if let Some(branch) = &filter.branch {
            sql.push_str(" AND s.git_branch = ?");
            binds.push(Bind::Text(branch.clone()));
        }
        if let Some(harness) = filter.harness {
            sql.push_str(" AND s.harness = ?");
            binds.push(Bind::Int(harness as i64));
        }
        if let Some(model) = &filter.model {
            sql.push_str(" AND instr(lower(s.model), lower(?)) > 0");
            binds.push(Bind::Text(model.clone()));
        }
        if let Some(since) = filter.updated_since {
            sql.push_str(" AND s.updated_at >= ?");
            binds.push(Bind::Int(Self::millis(since)));
        }
        if filter.exclude_subagents {
            // `subagent_like!`, for `s`.
            sql.push_str(
                " AND NOT (s.parent_session_id IS NOT NULL AND (s.parent_kind IS 0 OR \
                 s.parent_kind IS NULL))",
            );
        }
        (sql, binds)
    }

    /// The SQL (`AND …`, over the message `m`) and binds keeping only messages from `roles`, as
    /// [`MessageRole::of`] tells them from the stored role and [`ContentBlocks`]. Empty for no
    /// roles.
    fn roles_clause(roles: &[MessageRole]) -> Result<(String, Vec<Bind>), DbError> {
        if roles.is_empty() {
            return Ok((String::new(), Vec::new()));
        }
        let tool_output =
            format!("(m.blocks != 0 AND (m.blocks & ~{}) = 0)", ContentBlocks::TOOL_OUTPUT);
        let role_is = "m.role IS (SELECT id FROM interned WHERE value = ?)";
        let mut binds = Vec::new();
        let mut role = |r: Role| -> Result<&str, DbError> {
            binds.push(Bind::Text(serde_json::to_string(&r)?));
            Ok(role_is)
        };
        let mut any = Vec::new();
        for kind in roles {
            any.push(match kind {
                MessageRole::User => format!("(NOT {tool_output} AND {})", role(Role::User)?),
                MessageRole::Assistant => {
                    format!("(NOT {tool_output} AND {})", role(Role::Assistant)?)
                }
                MessageRole::Tool => format!("({tool_output} OR {})", role(Role::Tool)?),
                MessageRole::Harness => format!(
                    "(NOT {tool_output} AND NOT {} AND NOT {} AND NOT {})",
                    role(Role::User)?,
                    role(Role::Assistant)?,
                    role(Role::Tool)?
                ),
            });
        }
        Ok((format!(" AND ({})", any.join(" OR ")), binds))
    }

    /// A path as stored in `cwd`, without a trailing separator (`/`, or a Windows `\`).
    fn path_repr(path: &Path) -> String {
        let path = path.to_string_lossy();
        path.trim_end_matches(['/', '\\']).to_owned()
    }

    /// A session's conversation for reading: each message's role and content, oldest first (in
    /// the order [`SessionMatch::message_index`] counts), with its place in that order, and how
    /// many messages it was as [`Session::message_count`] counts them. Only what reading needs is
    /// read. A message that can't be decoded (written by a newer atuin, or damaged) is left out
    /// with a warning rather than failing the rest; its place still counts.
    pub async fn conversation(&self, session: &HarnessSession) -> Result<Conversation, DbError> {
        let rows: Vec<(Option<String>, String, Option<Vec<u8>>)> = db::query_as(
            "SELECT (SELECT value FROM interned WHERE id = m.role), m.content, m.content_z FROM \
             messages m WHERE m.session = (SELECT id FROM sessions WHERE harness = ? AND \
             session_id = ?) ORDER BY m.timestamp, m.id",
        )
        .bind(session.harness as i64)
        .bind(session.session.as_ref())
        .fetch_all(self.db.pool())
        .await?;
        let mut out = Conversation {
            messages: Vec::with_capacity(rows.len()),
            message_count: 0,
        };
        for (index, (role, content, content_z)) in (0u64..).zip(rows) {
            let role = role.as_deref().map(serde_json::from_str::<Role>);
            let content = Self::read_content(content, content_z);
            // A message with nothing in it (a structural row) isn't counted, as on write; one
            // that can't be read had something.
            out.message_count += u64::from(!content.as_ref().is_ok_and(Vec::is_empty));
            match (role, content) {
                (Some(Ok(role)), Ok(content)) => out.messages.push((index, role, content)),
                (role, content) => warn!(
                    ?session,
                    index,
                    role_ok = matches!(role, Some(Ok(_))),
                    content_ok = content.is_ok(),
                    "failed to decode ai-session message; leaving it out of the conversation"
                ),
            }
        }
        Ok(out)
    }

    pub fn messages(
        &self,
        session: &HarnessSession,
    ) -> impl Stream<Item = Result<Message, DbError>> + Send + 'static {
        let pool = self.db.pool().clone();
        let harness = session.harness as i64;
        let session_id = session.session.as_ref().to_owned();

        async_stream::try_stream! {
            let mut rows = db::query_as::<_, MessageRow>(concat!(
                "SELECT ",
                message_columns!(),
                " FROM messages m WHERE m.session = (SELECT id FROM sessions WHERE harness = ? \
                 AND session_id = ?) ORDER BY m.timestamp, m.id"
            ))
            .bind(harness)
            .bind(session_id)
            .fetch(&pool);

            while let Some(row) = rows.try_next().await? {
                yield Self::message_from_row(row)?;
            }
        }
    }

    /// Sessions matching `terms` and passing `filter`, most relevant first, at most `limit` (0 is
    /// unbounded).
    ///
    /// Relevance is bm25 at the session's best message, a title match weighing five times a body
    /// one, divided by `1 + age_in_days / 30` so that equally relevant sessions rank newest
    /// first. With [`SessionFilter::roots_only`], a match anywhere in a group is its root's. A
    /// query with no terms returns the sessions [`Self::list_sessions`] does, newest first.
    ///
    /// Each match carries its title and a snippet of the best message, with the query's matches
    /// highlighted, and where that message is in its own session. When that session is not the
    /// one returned (a root, whose group it is in), the match names it
    /// ([`SessionMatch::matched`]), with its title highlighted instead of the root's.
    pub fn search(
        &self,
        terms: SearchTerms,
        filter: &SessionFilter,
        limit: u32,
    ) -> impl Stream<Item = Result<SessionMatch, DbError>> + Send + 'static + use<> {
        let this = self.clone();
        let pool = self.db.pool().clone();
        let filter = filter.clone();

        async_stream::try_stream! {
            let highlighter = TextHighlighter::default();
            let raw_terms: Vec<&str> = match &terms {
                SearchTerms::All(t) | SearchTerms::Any(t) => {
                    t.iter().map(String::as_str).collect()
                }
                SearchTerms::Typed(line) => line.split_whitespace().collect(),
            };

            let has_cjk = raw_terms.iter().any(|t| contains_cjk(t));

            let (cjk_select, score_calc, where_clause, cjk_binds) = if has_cjk {
                let (eng_terms, cjk_terms): (Vec<&str>, Vec<&str>) =
                    raw_terms.into_iter().partition(|t| !contains_cjk(t));

                let mut cjk_long_terms = Vec::new();
                let mut cjk_short_terms = Vec::new();
                for term in cjk_terms {
                    if term.chars().count() >= 3 {
                        cjk_long_terms.push(term);
                    } else {
                        cjk_short_terms.push(term);
                    }
                }

                let is_any = matches!(terms, SearchTerms::Any(_));
                let mut short_conds = Vec::new();
                let mut short_binds = Vec::new();
                for st in cjk_short_terms {
                    short_conds.push(
                        "(messages_cjk_fts.title LIKE ? OR messages_cjk_fts.body LIKE ?)"
                            .to_string(),
                    );
                    let pat = format!("%{st}%");
                    short_binds.push(Bind::Text(pat.clone()));
                    short_binds.push(Bind::Text(pat));
                }

                if is_any {
                    struct AnyArm {
                        sql: String,
                        binds: Vec<Bind>,
                    }
                    let mut arms = Vec::new();

                    if let Some(expr) = match_any_expression(&eng_terms) {
                        arms.push(AnyArm {
                            sql: format!(
                                "SELECT rowid, -bm25(messages_fts, {TITLE_WEIGHT:?}, 1.0) AS score \
                                 FROM messages_fts WHERE messages_fts MATCH ?"
                            ),
                            binds: vec![Bind::Text(expr)],
                        });
                    }

                    if let Some(expr) = match_any_expression(&cjk_long_terms) {
                        arms.push(AnyArm {
                            sql: format!(
                                "SELECT rowid, -bm25(messages_cjk_fts, {TITLE_WEIGHT:?}, 1.0) AS score \
                                 FROM messages_cjk_fts WHERE messages_cjk_fts MATCH ?"
                            ),
                            binds: vec![Bind::Text(expr)],
                        });
                    }

                    if !short_conds.is_empty() {
                        let short_where = short_conds.join(" OR ");
                        arms.push(AnyArm {
                            sql: format!(
                                "SELECT rowid, 1.0 AS score FROM messages_cjk_fts WHERE ({short_where})"
                            ),
                            binds: short_binds,
                        });
                    }

                    if arms.is_empty() {
                        for session in this.recent_sessions(&filter, limit).await? {
                            let title = session.title.clone().unwrap_or_default();
                            let preview = session.preview.clone().unwrap_or_default();
                            yield SessionMatch {
                                title: highlighter.as_highlighted(highlighter.sanitize(&title).into_owned()),
                                preview: highlighter
                                    .as_highlighted(highlighter.sanitize(&preview).into_owned()),
                                session,
                                message_index: 0,
                                matched: None,
                                score: 0.0,
                            };
                        }
                        return;
                    }

                    let (select, binds) = if arms.len() == 1 {
                        let arm = arms.remove(0);
                        (arm.sql, arm.binds)
                    } else {
                        let subqueries = arms
                            .iter()
                            .map(|a| a.sql.as_str())
                            .collect::<Vec<_>>()
                            .join(" UNION ALL ");
                        let all_binds = arms.into_iter().flat_map(|a| a.binds).collect();
                        (
                            format!(
                                "SELECT rowid, max(score) AS score FROM ({subqueries}) GROUP BY rowid"
                            ),
                            all_binds,
                        )
                    };

                    (Some(select), String::new(), String::new(), binds)
                } else {
                    let cjk_match_expr = if cjk_long_terms.is_empty() {
                        None
                    } else {
                        match &terms {
                            SearchTerms::All(_) => match_expression(&cjk_long_terms),
                            SearchTerms::Typed(line) if QueryTerms::prefixes_last(line) => {
                                if let Some(last) = cjk_long_terms.last() {
                                    if line.ends_with(last) {
                                        let base = match_expression(&cjk_long_terms);
                                        base.map(|b| format!("{b}*"))
                                    } else {
                                        match_expression(&cjk_long_terms)
                                    }
                                } else {
                                    match_expression(&cjk_long_terms)
                                }
                            }
                            SearchTerms::Typed(_) => match_expression(&cjk_long_terms),
                            SearchTerms::Any(_) => unreachable!(),
                        }
                    };

                    if eng_terms.is_empty() {
                        if cjk_match_expr.is_none() && short_conds.is_empty() {
                            for session in this.recent_sessions(&filter, limit).await? {
                                let title = session.title.clone().unwrap_or_default();
                                let preview = session.preview.clone().unwrap_or_default();
                                yield SessionMatch {
                                    title: highlighter.as_highlighted(highlighter.sanitize(&title).into_owned()),
                                    preview: highlighter
                                        .as_highlighted(highlighter.sanitize(&preview).into_owned()),
                                    session,
                                    message_index: 0,
                                    matched: None,
                                    score: 0.0,
                                };
                            }
                            return;
                        }

                        let (select, binds) = match (cjk_match_expr, short_conds.is_empty()) {
                            (Some(expr), false) => {
                                let mut b = vec![Bind::Text(expr)];
                                b.extend(short_binds);
                                (
                                    format!(
                                        "SELECT rowid, -bm25(messages_cjk_fts, {TITLE_WEIGHT:?}, 1.0) AS score \
                                         FROM messages_cjk_fts \
                                         WHERE messages_cjk_fts MATCH ? AND ({})",
                                        short_conds.join(" AND ")
                                    ),
                                    b,
                                )
                            }
                            (Some(expr), true) => (
                                format!(
                                    "SELECT rowid, -bm25(messages_cjk_fts, {TITLE_WEIGHT:?}, 1.0) AS score \
                                     FROM messages_cjk_fts WHERE messages_cjk_fts MATCH ?"
                                ),
                                vec![Bind::Text(expr)],
                            ),
                            (None, false) => (
                                format!(
                                    "SELECT rowid, 1.0 AS score FROM messages_cjk_fts WHERE ({})",
                                    short_conds.join(" AND ")
                                ),
                                short_binds,
                            ),
                            (None, true) => unreachable!(),
                        };

                        (Some(select), String::new(), String::new(), binds)
                    } else {
                        let eng_match_expr = match &terms {
                            SearchTerms::All(_) => match_expression(&eng_terms),
                            SearchTerms::Typed(line) if QueryTerms::prefixes_last(line) => {
                                if let Some(last) = eng_terms.last() {
                                    if line.ends_with(last) {
                                        let base = match_expression(&eng_terms);
                                        base.map(|b| format!("{b}*"))
                                    } else {
                                        match_expression(&eng_terms)
                                    }
                                } else {
                                    match_expression(&eng_terms)
                                }
                            }
                            SearchTerms::Typed(_) => match_expression(&eng_terms),
                            SearchTerms::Any(_) => unreachable!(),
                        };

                        let Some(eng_expr) = eng_match_expr else {
                            for session in this.recent_sessions(&filter, limit).await? {
                                let title = session.title.clone().unwrap_or_default();
                                let preview = session.preview.clone().unwrap_or_default();
                                yield SessionMatch {
                                    title: highlighter.as_highlighted(highlighter.sanitize(&title).into_owned()),
                                    preview: highlighter
                                        .as_highlighted(highlighter.sanitize(&preview).into_owned()),
                                    session,
                                    message_index: 0,
                                    matched: None,
                                    score: 0.0,
                                };
                            }
                            return;
                        };

                        let mut binds = vec![Bind::Text(eng_expr)];
                        let mut where_parts = vec!["messages_fts MATCH ?".to_string()];
                        let has_cjk_match = cjk_match_expr.is_some();

                        if let Some(cjk_expr) = cjk_match_expr {
                            where_parts.push("messages_cjk_fts MATCH ?".to_string());
                            binds.push(Bind::Text(cjk_expr));
                        }

                        if !short_conds.is_empty() {
                            where_parts.push(format!("({})", short_conds.join(" AND ")));
                            binds.extend(short_binds);
                        }

                        let score_expr = if has_cjk_match {
                            format!(
                                "-bm25(messages_fts, {TITLE_WEIGHT:?}, 1.0) - bm25(messages_cjk_fts, {TITLE_WEIGHT:?}, 1.0)"
                            )
                        } else {
                            format!("-bm25(messages_fts, {TITLE_WEIGHT:?}, 1.0)")
                        };

                        let where_clause = where_parts.join(" AND ");
                        let select = format!(
                            "SELECT messages_cjk_fts.rowid AS rowid, {score_expr} AS score \
                             FROM messages_cjk_fts \
                             JOIN messages_fts ON messages_fts.rowid = messages_cjk_fts.rowid \
                             WHERE {where_clause}"
                        );

                        (Some(select), String::new(), String::new(), binds)
                    }
                }
            } else {
                let expr = match &terms {
                    SearchTerms::All(terms) => match_expression(terms),
                    SearchTerms::Typed(line) if QueryTerms::prefixes_last(line) => {
                        prefix_match_expression(line)
                    }
                    SearchTerms::Typed(line) => match_expression(line.split_whitespace()),
                    SearchTerms::Any(terms) => match_any_expression(terms),
                };
                let Some(expr) = expr else {
                    for session in this.recent_sessions(&filter, limit).await? {
                        let title = session.title.clone().unwrap_or_default();
                        let preview = session.preview.clone().unwrap_or_default();
                        yield SessionMatch {
                            title: highlighter.as_highlighted(highlighter.sanitize(&title).into_owned()),
                            preview: highlighter
                                .as_highlighted(highlighter.sanitize(&preview).into_owned()),
                            session,
                            message_index: 0,
                            matched: None,
                            score: 0.0,
                        };
                    }
                    return;
                };

                (
                    None,
                    format!("-bm25(messages_fts, {TITLE_WEIGHT:?}, 1.0)"),
                    "messages_fts MATCH ?".to_string(),
                    vec![Bind::Text(expr)],
                )
            };

            let (mut filter_clause, mut binds) = Self::filter_clause(&filter);
            let (roles_clause, role_binds) = Self::roles_clause(&filter.roles)?;
            filter_clause.push_str(&roles_clause);
            binds.extend(role_binds);
            let (group_harness, group_session) = if filter.roots_only {
                ("s.root_harness", "s.root_session_id")
            } else {
                ("s.harness", "s.session_id")
            };
            let (group_select, recency) = if filter.roots_only {
                (
                    group_columns!(),
                    "(SELECT max(c.updated_at) FROM sessions c WHERE c.root_harness = g.harness \
                     AND c.root_session_id = g.session_id)",
                )
            } else {
                (no_group_columns!(), "g.updated_at")
            };
            let limit_clause = if limit == 0 { "" } else { " LIMIT ?" };

            let ranked_cte = if let Some(cjk_select) = cjk_select {
                format!(
                    "cjk_matches AS MATERIALIZED ({cjk_select}), \
                     ranked AS MATERIALIZED (\
                     SELECT cjk_matches.rowid AS rowid, {group_harness} AS gh, {group_session} AS gs, \
                     cjk_matches.score AS score \
                     FROM cjk_matches JOIN messages m ON m.rowid = cjk_matches.rowid \
                     JOIN sessions s ON s.id = m.session \
                     WHERE 1=1{filter_clause})"
                )
            } else {
                format!(
                    "ranked AS MATERIALIZED (\
                     SELECT messages_fts.rowid AS rowid, {group_harness} AS gh, {group_session} AS gs, \
                     {score_calc} AS score \
                     FROM messages_fts JOIN messages m ON m.rowid = messages_fts.rowid \
                     JOIN sessions s ON s.id = m.session \
                     WHERE {where_clause}{filter_clause})"
                )
            };

            let sql = format!(
                "WITH {ranked_cte}, \
                 best AS (SELECT rowid, gh, gs, max(score) AS score FROM ranked GROUP BY gh, gs), \
                 scored AS (SELECT best.rowid AS rowid, best.gh AS gh, best.gs AS gs, \
                 best.score / (1.0 + max(0, ? - {recency}) / {DAY_MILLIS:?} / {RECENCY_DAYS:?}) \
                 AS score FROM best JOIN sessions g ON g.harness = best.gh AND g.session_id = \
                 best.gs ORDER BY score DESC, g.updated_at DESC, g.session_id{limit_clause}) \
                 SELECT {}, {group_select}, m.content AS match_content, \
                 m.content_z AS match_content_z, \
                 (SELECT count(*) FROM messages p WHERE p.session = m.session \
                 AND (p.timestamp < m.timestamp \
                 OR (p.timestamp = m.timestamp AND p.id < m.id))) AS match_index, \
                 ms.harness AS match_harness, ms.session_id AS match_session_id, \
                 ms.title AS match_title, scored.score AS score FROM scored \
                 JOIN messages m ON m.rowid = scored.rowid \
                 JOIN sessions ms ON ms.id = m.session \
                 JOIN sessions s ON s.harness = scored.gh AND s.session_id = scored.gs \
                 ORDER BY scored.score DESC, s.updated_at DESC, s.session_id",
                session_columns!(),
            );

            let mut stmt = db::query_as::<_, SearchRow>(sqlx::AssertSqlSafe(sql));
            for bind in cjk_binds {
                stmt = bind.apply_as(stmt);
            }
            for bind in binds {
                stmt = bind.apply_as(stmt);
            }
            stmt = stmt.bind(Self::millis(Timestamp::now()));
            if limit != 0 {
                stmt = stmt.bind(i64::from(limit));
            }

            let terms = QueryTerms::parse(&terms);
            let mut rows = stmt.fetch(&pool);
            while let Some(row) = rows.try_next().await? {
                let session = Self::session_from_row(row.session)?;
                let title = session.title.clone().unwrap_or_default();
                // Index the metadata (cwd, branch, model) but leave it out of the preview: callers
                // show it separately, and appended it only reads as noise at the end of a snippet.
                let body = Self::body_from_parts(row.match_content, row.match_content_z, None, None, None)
                .unwrap_or_else(|err| {
                    warn!(?err, "failed to decode matched ai-session message; empty preview");
                    String::new()
                });
                let preview = Self::preview_snippet(&body, &terms, SNIPPET_TOKENS);

                // A match in a session grouped under the root returned: the root's title is
                // highlighted only when it matches the query itself, and the matched session's
                // title is given with what matched in it.
                let matched_handle = HarnessSession {
                    harness: Self::harness_from_repr(row.match_harness)?,
                    session: NativeSessionId::from(row.match_session_id),
                };
                let (title, matched) = if matched_handle == session.handle {
                    (terms.highlight(highlighter, &title), None)
                } else {
                    let title = if terms.matched_by(&title) {
                        terms.highlight(highlighter, &title)
                    } else {
                        highlighter.as_highlighted(highlighter.sanitize(&title).into_owned())
                    };
                    let matched_title = row.match_title.unwrap_or_default();
                    (title, Some(MatchedSession {
                        handle: matched_handle,
                        title: terms.highlight(highlighter, &matched_title),
                    }))
                };

                yield SessionMatch {
                    session,
                    title,
                    preview: terms.highlight(highlighter, &preview),
                    message_index: u64::try_from(row.match_index).unwrap_or(0),
                    matched,
                    score: row.score,
                };
            }
        }
    }

    /// The index of the first whitespace word where a query term matches the way the FTS index
    /// matched it (see [`QueryTerms`]).
    fn preview_hit(words: &[&str], terms: &QueryTerms) -> Option<usize> {
        // (word index, folded token) stream over the whole body.
        let (word_of, tokens): (Vec<usize>, Vec<String>) =
            words.iter().enumerate().flat_map(|(i, w)| fts_tokens(w).map(move |t| (i, t))).unzip();
        terms.matches(&tokens).map(|(at, _)| at).min().map(|at| word_of[at])
    }

    /// `s` cut to at most `max` bytes on a char boundary.
    fn truncate_chars(s: &str, max: usize) -> &str {
        if s.len() <= max {
            return s;
        }
        let end = s.char_indices().take_while(|(i, _)| *i <= max).last().map_or(0, |(i, _)| i);
        &s[..end]
    }

    /// A plain preview of the matched message: up to `max_tokens` whitespace-separated words,
    /// windowed around the first FTS-style term match so it is visible, with `…` marking
    /// truncation. Bounded by a char budget so whitespace-free blobs (minified output) cannot
    /// blow up the preview. The replacement for FTS5's `snippet()`, which the contentless index
    /// cannot render.
    fn preview_snippet(body: &str, terms: &QueryTerms, max_tokens: usize) -> String {
        const MAX_CHARS: usize = 400;
        const LEAD_CHARS: usize = 80;

        let words: Vec<&str> = body.split_whitespace().collect();
        if words.is_empty() || max_tokens == 0 {
            return String::new();
        }

        let hit = Self::preview_hit(&words, terms).unwrap_or(0);

        // Lead-in: a little context before the match, capped in words and chars so a giant
        // preceding blob cannot push the match itself out of the char budget.
        let mut start = hit;
        let mut lead = 0;
        while start > 0
            && hit - start < max_tokens / 8
            && lead + words[start - 1].len() < LEAD_CHARS
        {
            start -= 1;
            lead += words[start].len() + 1;
        }

        let mut out = String::new();
        if start > 0 {
            out.push('…');
        }
        let mut end = start;
        let mut clipped = false;
        for (i, word) in words.iter().enumerate().skip(start).take(max_tokens) {
            if i > start {
                if i != hit && out.len() + 1 + word.len() > MAX_CHARS {
                    clipped = true;
                    break;
                }
                out.push(' ');
            }
            // If the match-bearing word itself overflows MAX_CHARS (e.g. continuous unspaced CJK),
            // window around the match inside the word so the match is not pushed out of view.
            let (cut, tail_clipped) = if word.len() > MAX_CHARS {
                let spans = fts_token_spans(word);
                let tokens: Vec<String> = spans.iter().map(|(_, t)| t.clone()).collect();
                let match_start = terms
                    .matches(&tokens)
                    .map(|(at, _)| spans[at].0.start)
                    .min()
                    .unwrap_or(0);
                let window_start = match_start.saturating_sub(LEAD_CHARS);
                let window_start = word
                    .char_indices()
                    .map(|(ix, _)| ix)
                    .take_while(|&ix| ix <= window_start)
                    .last()
                    .unwrap_or(0);
                if window_start > 0 {
                    out.push('…');
                }
                let room = MAX_CHARS.saturating_sub(out.len());
                let tail = &word[window_start..];
                let cut = Self::truncate_chars(tail, room);
                (cut, window_start + cut.len() < word.len())
            } else {
                let room = MAX_CHARS.saturating_sub(out.len());
                let cut = Self::truncate_chars(word, room);
                (cut, cut.len() < word.len())
            };
            clipped |= tail_clipped;
            out.push_str(cut);
            end = i + 1;
            if out.len() >= MAX_CHARS {
                if end < words.len() {
                    clipped = true;
                }
                break;
            }
        }
        if clipped || end < words.len() {
            out.push('…');
        }
        out
    }

    /// The searchable body for a message stored as raw columns: decode the (possibly compressed)
    /// content and append the metadata terms, mirroring [`Self::searchable_body`].
    fn body_from_parts(
        content: String,
        content_z: Option<Vec<u8>>,
        cwd: Option<&str>,
        git_branch: Option<&str>,
        model: Option<&str>,
    ) -> Result<String, DbError> {
        let contents = Self::read_content(content, content_z)?;
        let mut out = String::new();
        for content in &contents {
            Self::push_content_text(&mut out, content);
        }
        for extra in [cwd, git_branch, model].into_iter().flatten() {
            out.push_str(extra);
            out.push('\n');
        }
        Ok(out)
    }

    fn split_content(json: String) -> Result<(String, Option<Vec<u8>>), DbError> {
        if json.len() < COMPRESS_THRESHOLD {
            return Ok((json, None));
        }

        let compressed =
            zstd::stream::encode_all(json.as_bytes(), ZSTD_LEVEL).map_err(DbError::Compress)?;
        Ok((String::new(), Some(compressed)))
    }

    /// The text of an assistant message, clipped for storage, or `None` for any other message.
    fn reply_text(msg: &Message) -> Option<String> {
        if msg.role != Role::Assistant {
            return None;
        }
        let text = msg
            .content
            .iter()
            .filter_map(|content| match content {
                Content::Text(text) => Some(text.trim()),
                _ => None,
            })
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        (!text.is_empty()).then(|| Self::clip_summary(&text))
    }

    fn preview_text(msg: &Message) -> Option<String> {
        if msg.role != Role::User {
            return None;
        }

        // pi's continuation marker opens the prompt it rides on: the prompt is what was said.
        let marker = usize::from(continuation::opens_with_marker(&msg.content));
        msg.content[marker..].iter().find_map(|content| match content {
            Content::Text(text) => Some(Self::clip_summary(text)),
            _ => None,
        })
    }

    /// A session summary field (`preview`, `last_reply`) clipped for storage: every session
    /// listing carries them, and displays show a line of each, so a pasted multi-kilobyte prompt
    /// kept whole would only weigh down every list.
    fn clip_summary(text: &str) -> String {
        const MAX_CHARS: usize = 600;
        let head = text.truncate_chars(MAX_CHARS);
        if head.len() < text.len() {
            format!("{head}…")
        } else {
            text.to_owned()
        }
    }

    fn searchable_body(msg: &Message) -> String {
        let mut out = String::new();
        for content in &msg.content {
            Self::push_content_text(&mut out, content);
        }
        if let Some(cwd) = &msg.cwd {
            out.push_str(&cwd.to_string_lossy());
            out.push('\n');
        }
        if let Some(branch) = &msg.git_branch {
            out.push_str(branch);
            out.push('\n');
        }
        if let Some(model) = &msg.model {
            out.push_str(model);
            out.push('\n');
        }
        out
    }

    fn push_content_text(out: &mut String, content: &Content) {
        match content {
            Content::Text(text)
            | Content::Reasoning(text)
            | Content::Summary(text)
            | Content::Error(text) => {
                out.push_str(text);
                out.push('\n');
            }
            Content::ToolUse(tool) => {
                out.push_str(&tool.name);
                out.push('\n');
                Self::push_json_text(out, &tool.input);
            }
            Content::Other(value) => Self::push_json_text(out, value),
            // This build can't tell text in the block from anything else, so the block isn't
            // indexed. A build that knows its kind indexes it after a migration projects the
            // message again.
            Content::Unknown(_) => {}
            // The files a call changed are what a search for them looks for; their lines are
            // tool output like any other.
            Content::Patch(patch) => {
                for file in &patch.files {
                    for path in std::iter::once(&file.path).chain(&file.moved_to) {
                        out.push_str(path);
                        out.push('\n');
                    }
                }
            }
            // Tool output (with `threads.capture_tools`) is most of a session's bytes, and would grow
            // the index as much, with files and logs rather than what was said or done. Activity
            // metadata is not conversational text and adds no useful search terms.
            Content::ToolResult(_) | Content::ReasoningSummary { .. } => {}
        }
    }

    fn push_json_text(out: &mut String, value: &serde_json::Value) {
        use std::fmt::Write as _;

        match value {
            serde_json::Value::String(text) => {
                out.push_str(text);
                out.push('\n');
            }
            serde_json::Value::Number(number) => {
                let _ = writeln!(out, "{number}");
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    Self::push_json_text(out, item);
                }
            }
            serde_json::Value::Object(entries) => {
                for (key, value) in entries {
                    out.push_str(key);
                    out.push('\n');
                    Self::push_json_text(out, value);
                }
            }
            serde_json::Value::Bool(_) | serde_json::Value::Null => {}
        }
    }

    fn fold_usage(usage: Option<&Usage>) -> Tokens {
        let Some(usage) = usage else {
            return [0; 5];
        };

        [usage.input, usage.output, usage.cache_read, usage.cache_write, usage.reasoning]
            .map(|n| Self::row_tokens(n.unwrap_or(0)))
    }

    /// A count of a row's usage as stored: at most [`MAX_ROW_TOKENS`].
    fn row_tokens(n: u64) -> i64 {
        i64::try_from(n.min(MAX_ROW_TOKENS)).expect("MAX_ROW_TOKENS fits in i64")
    }

    /// Delete every session holding a row `host` captured, whole, for a reprojection that replays
    /// that host's records from scratch because its record series was rewritten or deleted: what
    /// the old series projected may be gone from the store. Model calls the sessions claimed are
    /// attributed afresh among the claimants left, and groups they headed are regrouped.
    ///
    /// That is the sessions `host` captured (their first row's host), and the sessions other
    /// hosts captured that `host` added rows to: rows the old series projected there may be gone
    /// too, and a session's counts, usage, times, title, preview and last reply cannot be worked
    /// out again from the rows left (titles are only on the records). So they go whole, and the
    /// other hosts with rows in them are replayed: their records are still in the store, so their
    /// watermarks are forgotten along with `host`'s, and the next reprojection restores their rows
    /// exactly, without `host`'s but for what its series still holds. (A row of unknown host, from
    /// before hosts were tracked, forgets every watermark.) All of this is one invalidation: it
    /// bumps the [`Generation`].
    ///
    /// Returns whether it forgot the watermarks of hosts other than `host`, which a reprojection
    /// in progress must replay again.
    pub async fn forget_host(&self, host: HostId) -> Result<bool, DbError> {
        let forgot = self.forget_host_sparing(host, None).await?;
        Ok(forgot.expect("nothing is spared"))
    }

    /// [`Self::forget_host`], unless `host` is `spare` or that would delete a row of `spare` (or
    /// of unknown host, which may be `spare`'s): then it does nothing, and returns None. In one
    /// transaction, so a row of `spare` appended meanwhile is either seen, or appended after the
    /// deletes.
    ///
    /// For forgetting another host while this one's capture runs: capture dedups a line it
    /// captured again against the row it pushed for it, a row of this host, so deleting none of
    /// this host's rows keeps every line it pushed deduplicated.
    pub async fn forget_host_sparing(
        &self,
        host: HostId,
        spare: Option<HostId>,
    ) -> Result<Option<bool>, DbError> {
        self.write(move |conn| Self::forget_host_in(conn, host, spare)).await
    }

    fn host_repr(host: HostId) -> String {
        host.as_hyphenated().to_string()
    }

    fn host_from_repr(host: Option<String>) -> Option<HostId> {
        // A malformed id reads as unknown rather than failing the whole row.
        host.and_then(|h| uuid::Uuid::parse_str(&h).ok()).map(HostId)
    }

    /// `ts` in milliseconds, held to [`Message::EARLIEST`] and [`Message::LATEST`].
    fn millis(ts: Timestamp) -> i64 {
        ts.as_millisecond().clamp(EARLIEST_MILLIS, LATEST_MILLIS)
    }

    /// The inverse of [`Self::millis`], held to the same range, so it never fails.
    fn time_from_millis(ms: i64) -> Timestamp {
        let ms = ms.clamp(EARLIEST_MILLIS, LATEST_MILLIS);
        Timestamp::from_millisecond(ms).expect("the range is representable")
    }

    fn harness_from_repr(n: i64) -> Result<HarnessKind, DbError> {
        match n {
            0 => Ok(HarnessKind::Unknown),
            1 => Ok(HarnessKind::ClaudeCode),
            2 => Ok(HarnessKind::Codex),
            3 => Ok(HarnessKind::Copilot),
            4 => Ok(HarnessKind::Opencode),
            5 => Ok(HarnessKind::Pi),
            6 => Ok(HarnessKind::Omp),
            7 => Ok(HarnessKind::Grok),
            8 => Ok(HarnessKind::Amp),
            9 => Ok(HarnessKind::Kiro),
            10 => Ok(HarnessKind::Hermes),
            11 => Ok(HarnessKind::Vibe),
            12 => Ok(HarnessKind::Antigravity),
            other => Err(DbError::UnknownHarness(other)),
        }
    }

    fn optional_session(
        harness: Option<i64>,
        session_id: Option<String>,
    ) -> Result<Option<HarnessSession>, DbError> {
        match (harness, session_id) {
            (Some(harness), Some(session_id)) => Ok(Some(HarnessSession {
                harness: Self::harness_from_repr(harness)?,
                session: NativeSessionId::from(session_id),
            })),
            _ => Ok(None),
        }
    }

    fn read_content(content: String, content_z: Option<Vec<u8>>) -> Result<Vec<Content>, DbError> {
        let json = match content_z {
            Some(bytes) => {
                let decompressed =
                    zstd::stream::decode_all(bytes.as_slice()).map_err(DbError::Decompress)?;
                String::from_utf8(decompressed).map_err(|_| DbError::InvalidContentEncoding)?
            }
            None => content,
        };

        Ok(serde_json::from_str(&json)?)
    }

    fn message_from_row(row: MessageRow) -> Result<Message, DbError> {
        let harness = Self::harness_from_repr(row.harness)?;
        let parent = Self::optional_session(row.parent_harness, row.parent_session_id)?;
        let parent_kind =
            parent.as_ref().and(row.parent_kind).and_then(Self::parent_kind_from_repr);
        let content = Self::read_content(row.content, row.content_z)?;
        let role: Role = serde_json::from_str(&row.role)?;
        let stop_reason = row.stop_reason.map(|s| serde_json::from_str(&s)).transpose()?;
        let id = uuid::Uuid::from_slice(&row.id).map_err(|_| DbError::InvalidRecordId)?;

        Ok(Message::builder()
            .id(RecordId(id))
            .session(HarnessSession {
                harness,
                session: NativeSessionId::from(row.session_id),
            })
            .source_id(SourceId::from(row.source_id))
            .parent(parent)
            .parent_kind(parent_kind)
            .parent_source_id(row.parent_source_id.map(SourceId::from))
            .timestamp(Self::time_from_millis(row.timestamp))
            .role(role)
            .content(content)
            .cwd(row.cwd.map(PathBuf::from))
            .git_branch(row.git_branch)
            .model(row.model)
            .provider(row.provider)
            .usage((row.usage_present != 0).then(|| Usage {
                input: Some(u64::try_from(row.usage_input).unwrap_or(0)),
                output: Some(u64::try_from(row.usage_output).unwrap_or(0)),
                cache_read: Some(u64::try_from(row.usage_cache_read).unwrap_or(0)),
                cache_write: Some(u64::try_from(row.usage_cache_write).unwrap_or(0)),
                reasoning: row.usage_reasoning.map(|n| u64::try_from(n).unwrap_or(0)),
            }))
            .stop_reason(stop_reason)
            .turn_id(row.turn_id)
            .title_change(
                row.title_change.as_deref().and_then(|json| serde_json::from_str(json).ok()),
            )
            .host(Self::host_from_repr(row.host_id))
            .build())
    }

    const fn parent_kind_repr(kind: ParentKind) -> i64 {
        match kind {
            ParentKind::Subagent => 0,
            ParentKind::Fork => 1,
            ParentKind::Continuation => 2,
        }
    }

    const fn parent_kind_from_repr(n: i64) -> Option<ParentKind> {
        Some(match n {
            0 => ParentKind::Subagent,
            1 => ParentKind::Fork,
            2 => ParentKind::Continuation,
            _ => return None,
        })
    }

    const fn title_source_repr(source: TitleSource) -> i64 {
        match source {
            TitleSource::Summary => 0,
            TitleSource::Generated => 1,
            TitleSource::Named => 2,
            TitleSource::Agent => 3,
        }
    }

    const fn title_source_from_repr(n: i64) -> Option<TitleSource> {
        Some(match n {
            0 => TitleSource::Summary,
            1 => TitleSource::Generated,
            2 => TitleSource::Named,
            3 => TitleSource::Agent,
            _ => return None,
        })
    }

    fn session_from_row(row: SessionRow) -> Result<Session, DbError> {
        let harness = Self::harness_from_repr(row.harness)?;
        let parent = Self::optional_session(row.parent_harness, row.parent_session_id)?;
        let root = Self::optional_session(row.root_harness, row.root_session_id)?
            .filter(|root| root.harness != harness || root.session.as_ref() != row.session_id);
        let group_updated_at = row.group_updated_at.map(Self::time_from_millis);
        let copy_of = row.copy_of_session_id.map(|session| HarnessSession {
            harness,
            session: NativeSessionId::from(session),
        });
        let handle = HarnessSession {
            harness,
            session: NativeSessionId::from(row.session_id),
        };
        let started_at = Self::time_from_millis(row.started_at);
        let atuin_id = Uuid::from_slice(&row.atuin_id).map_err(|_| DbError::InvalidAtuinId)?.into();
        // A link whose session is not stored yet (or has no stored id) resolves to nothing.
        let linked = |bytes: Option<&[u8]>| {
            bytes.and_then(|bytes| Uuid::from_slice(bytes).ok()).map(AtuinSessionId::from)
        };
        let parent_atuin_id = parent.as_ref().and(linked(row.parent_atuin_id.as_deref()));
        let root_atuin_id = root.as_ref().and(linked(row.root_atuin_id.as_deref()));
        let mut child_atuin_ids: Vec<AtuinSessionId> = row
            .child_atuin_ids
            .as_deref()
            .map_or_else(Vec::new, |ids| ids.split(',').filter_map(|id| id.parse().ok()).collect());
        // UUIDv7s order by time: oldest first.
        child_atuin_ids.sort_unstable();

        Ok(Session::builder()
            .handle(handle)
            .parent(parent)
            .cwd(row.cwd.map(PathBuf::from))
            .git_branch(row.git_branch)
            .model(row.model)
            .started_at(started_at)
            .updated_at(Self::time_from_millis(row.updated_at))
            .message_count(u64::try_from(row.message_count).unwrap_or(0))
            .usage(Usage {
                input: Some(u64::try_from(row.usage_input).unwrap_or(0)),
                output: Some(u64::try_from(row.usage_output).unwrap_or(0)),
                cache_read: Some(u64::try_from(row.usage_cache_read).unwrap_or(0)),
                cache_write: Some(u64::try_from(row.usage_cache_write).unwrap_or(0)),
                reasoning: Some(u64::try_from(row.usage_reasoning).unwrap_or(0)),
            })
            .title(row.title)
            .title_source(row.title_source.and_then(Self::title_source_from_repr))
            .preview(row.preview)
            .last_reply(row.last_reply)
            .parent_kind(row.parent_kind.and_then(Self::parent_kind_from_repr))
            .host(Self::host_from_repr(row.host_id))
            .root(root)
            .copy_of(copy_of)
            .child_count(u64::try_from(row.child_count).unwrap_or(0))
            .group_updated_at(group_updated_at)
            .atuin_id(atuin_id)
            .parent_atuin_id(parent_atuin_id)
            .root_atuin_id(root_atuin_id)
            .child_atuin_ids(child_atuin_ids)
            .build())
    }
}

/// A value bound into a query built at runtime.
#[derive(Clone)]
enum Bind {
    Text(String),
    Int(i64),
}

type QueryAs<'q, O> =
    sqlx::query::QueryAs<'q, sqlx::Sqlite, O, <sqlx::Sqlite as sqlx::Database>::Arguments>;

impl Bind {
    fn apply_as<O>(self, query: QueryAs<'_, O>) -> QueryAs<'_, O> {
        match self {
            Self::Text(text) => query.bind(text),
            Self::Int(n) => query.bind(n),
        }
    }
}

/// Conversation text: text and summaries, not tool calls, reasoning or errors.
fn is_conversation_text(content: &Content) -> bool {
    matches!(content, Content::Text(t) | Content::Summary(t) if !t.trim().is_empty())
}

/// The smallest string greater than every string starting with `prefix`, or `None` when there is
/// none (an empty prefix, or one of only `char::MAX`).
fn prefix_successor(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        // The next code point, skipping the surrogates, which no string holds.
        let next = (u32::from(last) + 1..=u32::from(char::MAX)).find_map(char::from_u32);
        if let Some(next) = next {
            chars.push(next);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

/// Fold text the way the index's `unicode61` tokenizer does — lowercase with combining marks
/// stripped — so preview placement and highlights agree with what FTS5 actually matched (e.g. a
/// query for `cafe` matches a stored `café`).
fn fts_fold(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization as _;
    use unicode_normalization::char::is_combining_mark;
    text.nfd().filter(|c| !is_combining_mark(*c)).flat_map(char::to_lowercase).collect()
}

/// The folded `unicode61`-style tokens (alphanumeric runs for Latin, individual chars for CJK) of `text`.
fn fts_tokens(text: &str) -> impl Iterator<Item = String> + use<> {
    fts_token_spans(text).into_iter().map(|(_, t)| t)
}

/// The byte ranges of `text`'s tokens, each with its folded form.
/// CJK characters are emitted as individual single-character tokens so they can match
/// substrings and highlight precisely, while non-CJK characters form alphanumeric runs.
fn fts_token_spans(text: &str) -> Vec<(std::ops::Range<usize>, String)> {
    use unicode_normalization::char::is_combining_mark;
    let mut spans = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices().chain(std::iter::once((text.len(), ' '))) {
        if is_cjk(c) {
            if let Some(from) = start.take() {
                let folded = fts_fold(&text[from..i]);
                if !folded.is_empty() {
                    spans.push((from..i, folded));
                }
            }
            if i < text.len() {
                let len = c.len_utf8();
                let folded = fts_fold(&text[i..i + len]);
                spans.push((i..i + len, folded));
            }
        } else if c.is_alphanumeric() || is_combining_mark(c) {
            if start.is_none() {
                start = Some(i);
            }
        } else if let Some(from) = start.take() {
            let folded = fts_fold(&text[from..i]);
            if !folded.is_empty() {
                spans.push((from..i, folded));
            }
        }
    }
    spans
}

/// A search's terms as the index matches them (see [`SearchTerms`]): each term (each
/// whitespace-separated word of a [`SearchTerms::Typed`] line) is a phrase of folded tokens that
/// must appear consecutively (so `app` matches the token `app`, not the word `apple`, and
/// `foo-bar` and `foo bar` match `foo bar` across words). A phrase's last token also matches as a prefix: every phrase's for
/// [`SearchTerms::Any`], and the last term's for [`SearchTerms::Typed`] when
/// [`Self::prefixes_last`].
struct QueryTerms {
    /// Each phrase, and whether its last token is a prefix.
    phrases: Vec<(Vec<String>, bool)>,
    /// Whether a row matches holding any phrase ([`SearchTerms::Any`]), rather than every one.
    any: bool,
}

impl QueryTerms {
    fn parse(search: &SearchTerms) -> Self {
        let terms: Vec<&str> = match search {
            SearchTerms::All(terms) | SearchTerms::Any(terms) => {
                terms.iter().map(String::as_str).collect()
            }
            SearchTerms::Typed(line) => line.split_whitespace().collect(),
        };
        let prefix = |i: usize| match search {
            SearchTerms::All(_) => false,
            SearchTerms::Typed(line) => i + 1 == terms.len() && Self::prefixes_last(line),
            SearchTerms::Any(_) => true,
        };
        let phrases = terms
            .iter()
            .enumerate()
            .map(|(i, term)| (fts_tokens(term).collect::<Vec<_>>(), prefix(i)))
            .filter(|(phrase, _)| !phrase.is_empty())
            .collect();
        Self {
            phrases,
            any: matches!(search, SearchTerms::Any(_)),
        }
    }

    /// Whether the last word of a typed `line` matches as a prefix: it is still being typed (no
    /// whitespace after it), and is at least [`MIN_PREFIX_CHARS`] long.
    fn prefixes_last(line: &str) -> bool {
        !line.ends_with(char::is_whitespace)
            && line.split_whitespace().last().is_some_and(|t| t.chars().count() >= MIN_PREFIX_CHARS)
    }

    /// Where a phrase matches in `tokens`: its first token's index and its length.
    fn matches<'a>(&'a self, tokens: &'a [String]) -> impl Iterator<Item = (usize, usize)> + 'a {
        self.phrases
            .iter()
            .flat_map(move |(phrase, prefix)| Self::phrase_matches(phrase, *prefix, tokens))
    }

    /// Where `phrase` matches in `tokens`: its first token's index and its length.
    fn phrase_matches<'a>(
        phrase: &'a [String],
        prefix: bool,
        tokens: &'a [String],
    ) -> impl Iterator<Item = (usize, usize)> + 'a {
        (0..=tokens.len().saturating_sub(phrase.len()))
            .filter(move |&at| {
                tokens.len() >= phrase.len()
                    && phrase.iter().zip(&tokens[at..]).enumerate().all(|(i, (p, t))| {
                        if prefix && i + 1 == phrase.len() {
                            t.starts_with(p.as_str())
                        } else {
                            p == t
                        }
                    })
            })
            .map(move |at| (at, phrase.len()))
    }

    /// Whether `text` alone holds what a row must to match the query, as the index tells it:
    /// every phrase, or with [`SearchTerms::Any`] any of them.
    fn matched_by(&self, text: &str) -> bool {
        let tokens: Vec<String> = fts_tokens(text).collect();
        let mut found = self.phrases.iter().map(|(phrase, prefix)| {
            Self::phrase_matches(phrase, *prefix, &tokens).next().is_some()
        });
        if self.any {
            found.any(|f| f)
        } else {
            !self.phrases.is_empty() && found.all(|f| f)
        }
    }

    /// `text` with every token the query matches marked by `highlighter`.
    fn highlight(&self, highlighter: TextHighlighter, text: &str) -> HighlightedString {
        let text = highlighter.sanitize(text);
        let spans = fts_token_spans(&text);
        let tokens: Vec<String> = spans.iter().map(|(_, t)| t.clone()).collect();
        let mut marked = vec![false; tokens.len()];
        for (at, len) in self.matches(&tokens) {
            marked[at..at + len].fill(true);
        }

        let mut merged_spans: Vec<std::ops::Range<usize>> = Vec::new();
        for ((range, _), _) in spans.iter().zip(&marked).filter(|(_, m)| **m) {
            if let Some(last) = merged_spans.last_mut()
                && last.end == range.start
            {
                last.end = range.end;
                continue;
            }
            merged_spans.push(range.clone());
        }

        let [open, close] = highlighter.markers();
        let mut out = String::with_capacity(text.len());
        let mut copied = 0;
        for range in merged_spans {
            out.push_str(&text[copied..range.start]);
            out.push(open);
            out.push_str(&text[range.clone()]);
            out.push(close);
            copied = range.end;
        }
        out.push_str(&text[copied..]);
        highlighter.as_highlighted(out)
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use atuin_common::db;
    use atuin_common::db::sqlite::fts::TextHighlighter;
    use atuin_common::db::sqlite::{Access, Sqlite};
    use atuin_common::harnesstools::session::{
        Checkpoint, Content, ParentKind, Role, ToolCallId, ToolResult, ToolUse, UnknownBlock, Usage,
    };
    use atuin_domain::record::{HostId, RecordId};
    use futures::TryStreamExt;
    use jiff::Timestamp;
    use rstest::{fixture, rstest};

    use super::{
        AiSessionDatabase, Appended, AtuinSessionId, COMPRESS_THRESHOLD, DbError, QueryTerms,
        SCHEMA_VERSION, TitleSource, Uuid, prefix_successor,
    };
    use crate::ai_session::{
        ContentBlocks, HarnessKind, HarnessSession, Message, MessageRole, NativeSessionId,
        SearchTerms, Session, SessionFilter, SessionMatch, SourceId,
    };

    fn harness_filter(harness: HarnessKind) -> SessionFilter {
        SessionFilter {
            harness: Some(harness),
            ..SessionFilter::default()
        }
    }

    fn sample_message() -> Message {
        Message::builder()
            .id(RecordId(atuin_common::utils::uuid_v7()))
            .session(HarnessSession {
                harness: HarnessKind::ClaudeCode,
                session: NativeSessionId::from("native-session".to_owned()),
            })
            .source_id(SourceId::from("source-id".to_owned()))
            .timestamp(Timestamp::UNIX_EPOCH)
            .role(Role::User)
            .content(vec![Content::Text("hello".to_owned())])
            .build()
    }

    #[rstest]
    #[tokio::test]
    async fn append_is_idempotent_on_native_triple() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let mut m = sample_message();
        m.turn_id = Some("msg_01".to_owned());
        assert_eq!(db.append(&m).await.unwrap(), Appended::New);
        assert_eq!(db.append(&m).await.unwrap(), Appended::Duplicate);

        let s = db.get_session(&m.session).await.unwrap().unwrap();
        assert_eq!(s.message_count, 1);
        let got: Vec<_> = db.messages(&m.session).try_collect().await.unwrap();
        assert_eq!(got[0].turn_id.as_deref(), Some("msg_01"));
    }

    /// A row's provider is stored and read back, and a row without one has none.
    #[rstest]
    #[tokio::test]
    async fn a_rows_provider_is_kept(#[values(None, Some("openai-codex"))] provider: Option<&str>) {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let mut m = sample_message();
        m.provider = provider.map(str::to_owned);
        db.append(&m).await.unwrap();

        let got: Vec<_> = db.messages(&m.session).try_collect().await.unwrap();
        assert_eq!(got[0].provider.as_deref(), provider);
    }

    /// Migration 3 adds the provider column to a projection already there, keeping its rows.
    #[rstest]
    fn the_provider_migration_keeps_the_projection() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("migrations/0001_init.sql")).unwrap();
        conn.execute_batch(include_str!("migrations/0002_message_blocks.sql")).unwrap();
        conn.execute_batch(
            "INSERT INTO sessions (id, harness, session_id, atuin_id, started_at, updated_at)
                 VALUES (1, 1, 's', x'00', 0, 0);
             INSERT INTO messages (id, harness, session, source_id, timestamp, role, content)
                 VALUES (x'01', 1, 1, 'a', 0, 1, '[]');",
        )
        .unwrap();

        conn.execute_batch(include_str!("migrations/0003_message_provider.sql")).unwrap();

        let provider: Option<i64> =
            conn.query_row("SELECT provider FROM messages", [], |r| r.get(0)).unwrap();
        assert_eq!(provider, None);
    }

    /// Rows that carry only usage, a title or session context are stored, but are no messages.
    #[rstest]
    #[tokio::test]
    async fn structural_rows_are_not_counted_as_messages() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let spoken = sample_message();
        let mut usage_only = sample_message();
        usage_only.source_id = SourceId::from("usage".to_owned());
        usage_only.content = Vec::new();
        usage_only.usage = Some(Usage {
            input: Some(1),
            ..Usage::default()
        });
        let mut titled = sample_message();
        titled.source_id = SourceId::from("title".to_owned());
        titled.content = Vec::new();
        titled.session_title = Some("a title".to_owned());
        for m in [&spoken, &usage_only, &titled] {
            assert_eq!(db.append(m).await.unwrap(), Appended::New);
        }

        let s = db.get_session(&spoken.session).await.unwrap().unwrap();
        assert_eq!(s.message_count, 1);
        assert_eq!(s.usage.input, Some(1));
        assert_eq!(s.title.as_deref(), Some("a title"));
    }

    #[rstest]
    #[tokio::test]
    async fn checkpoint_round_trips_and_the_latest_write_wins() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        assert_eq!(db.checkpoint(&session).await.unwrap(), None);
        db.set_checkpoint(&session, Checkpoint {
            at: 42,
            digest: 1,
            generation: 0,
        })
        .await
        .unwrap();
        // An offset and a digest with their top bits set survive the signed columns.
        let latest = Checkpoint {
            at: 1 << 63 | 4096,
            digest: u64::MAX - 1,
            generation: 0,
        };
        db.set_checkpoint(&session, latest).await.unwrap();
        assert_eq!(db.checkpoint(&session).await.unwrap(), Some(latest));
    }

    #[rstest]
    #[tokio::test]
    async fn last_message_is_the_newest_by_timestamp() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        assert!(db.last_message(&session).await.unwrap().is_none());
        for index in [2, 0, 1] {
            db.append(&message_in(&session, index, "x")).await.unwrap();
        }
        let last = db.last_message(&session).await.unwrap().unwrap();
        assert_eq!(last.source_id, SourceId::from("source-2".to_owned()));
    }

    fn message_in(session: &HarnessSession, index: i64, text: &str) -> Message {
        Message::builder()
            .id(RecordId(atuin_common::utils::uuid_v7()))
            .session(session.clone())
            .source_id(SourceId::from(format!("source-{index}")))
            .timestamp(Timestamp::UNIX_EPOCH + jiff::SignedDuration::from_secs(index))
            .role(Role::User)
            .content(vec![Content::Text(text.to_owned())])
            .build()
    }

    fn sample_handle() -> HarnessSession {
        HarnessSession {
            harness: HarnessKind::ClaudeCode,
            session: NativeSessionId::from("ordered-session".to_owned()),
        }
    }

    fn three_sessions_oldest_first() -> Vec<Message> {
        (0..3)
            .map(|i| {
                let session = HarnessSession {
                    harness: HarnessKind::ClaudeCode,
                    session: NativeSessionId::from(format!("session-{i}")),
                };
                message_in(&session, i, "hello")
            })
            .collect()
    }

    fn ordered_messages(session: &HarnessSession) -> Vec<Message> {
        (0..3).map(|i| message_in(session, i, &format!("message {i}"))).collect()
    }

    #[rstest]
    #[tokio::test]
    async fn list_is_newest_first() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        for m in three_sessions_oldest_first() {
            db.append(&m).await.unwrap();
        }

        let sessions = db.list_sessions(&SessionFilter::default()).await.unwrap();
        assert_eq!(sessions.len(), 3);
        assert!(sessions.windows(2).all(|w| w[0].updated_at >= w[1].updated_at));
    }

    #[rstest]
    #[case::all(0, &["session-2", "session-1", "session-0"])]
    #[case::inclusive(1, &["session-2", "session-1"])]
    #[case::none(3, &[])]
    #[tokio::test]
    async fn list_filters_by_activity_since(#[case] since: i64, #[case] want: &[&str]) {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        for m in three_sessions_oldest_first() {
            db.append(&m).await.unwrap();
        }

        let since = Timestamp::UNIX_EPOCH + jiff::SignedDuration::from_secs(since);
        let sessions = db
            .list_sessions(&SessionFilter {
                updated_since: Some(since),
                ..SessionFilter::default()
            })
            .await
            .unwrap();
        let ids: Vec<_> = sessions.iter().map(|s| s.handle.session.as_ref()).collect();
        assert_eq!(ids, want);
    }

    #[rstest]
    #[tokio::test]
    async fn messages_come_back_in_order() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        for m in ordered_messages(&session) {
            db.append(&m).await.unwrap();
        }
        let got: Vec<_> = db.messages(&session).try_collect().await.unwrap();
        assert!(got.windows(2).all(|w| w[0].timestamp <= w[1].timestamp));
    }

    #[rstest]
    #[tokio::test]
    async fn same_timestamp_orders_by_capture_id_not_source_id() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        let ts = Timestamp::UNIX_EPOCH;

        // Two messages sharing a stored timestamp; source_ids sort opposite to capture order, so
        // ordering by source_id would reverse them. The monotonic capture id must break the tie.
        let first = Message::builder()
            .id(RecordId(atuin_common::utils::uuid_v7()))
            .session(session.clone())
            .source_id(SourceId::from("zzz-first".to_owned()))
            .timestamp(ts)
            .role(Role::User)
            .content(vec![Content::Text("first".to_owned())])
            .build();
        let second = Message::builder()
            .id(RecordId(atuin_common::utils::uuid_v7()))
            .session(session.clone())
            .source_id(SourceId::from("aaa-second".to_owned()))
            .timestamp(ts)
            .role(Role::User)
            .content(vec![Content::Text("second".to_owned())])
            .build();

        db.append(&first).await.unwrap();
        db.append(&second).await.unwrap();

        let got: Vec<_> = db.messages(&session).try_collect().await.unwrap();
        assert!(
            got.windows(2).all(|w| w[0].id.0 <= w[1].id.0),
            "same-timestamp messages must order by monotonic capture id, not source_id"
        );
    }

    #[rstest]
    #[tokio::test]
    async fn content_z_round_trips_compressed_message() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        let long_text: String =
            (0..64).map(|i| format!("segment-{i:03}-distinct ")).collect::<String>();
        assert!(long_text.len() >= COMPRESS_THRESHOLD);

        let m = message_in(&session, 0, &long_text);
        db.append(&m).await.unwrap();

        let got: Vec<_> = db.messages(&session).try_collect().await.unwrap();
        assert_eq!(got.len(), 1);

        let text = match got[0].content.first() {
            Some(Content::Text(text)) => text.clone(),
            _ => panic!("expected Content::Text"),
        };
        assert_eq!(text, long_text);
    }

    #[rstest]
    #[tokio::test]
    async fn has_sessions_once_a_message_is_stored() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        assert!(!db.has_sessions().await.unwrap());
        db.append(&sample_message()).await.unwrap();
        assert!(db.has_sessions().await.unwrap());
    }

    #[rstest]
    #[tokio::test]
    async fn contains_message_reflects_presence() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let m = sample_message();
        assert!(!db.contains_message(&m.session, &m.source_id).await.unwrap());
        db.append(&m).await.unwrap();
        assert!(db.contains_message(&m.session, &m.source_id).await.unwrap());
    }

    #[rstest]
    #[tokio::test]
    async fn started_at_tracks_earliest_message() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        // Later message arrives first, then an earlier one (out-of-order sync / replay).
        db.append(&message_in(&session, 100, "later")).await.unwrap();
        db.append(&message_in(&session, 50, "earlier")).await.unwrap();

        let s = db.get_session(&session).await.unwrap().unwrap();
        assert_eq!(s.started_at, Timestamp::UNIX_EPOCH + jiff::SignedDuration::from_secs(50));
    }

    #[rstest]
    #[tokio::test]
    async fn updated_at_tracks_last_message_not_capture_time() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        // A rediscovered old session replays its historical messages; updated_at must reflect
        // the newest message, not the wall-clock capture instant.
        db.append(&message_in(&session, 50, "old")).await.unwrap();

        let s = db.get_session(&session).await.unwrap().unwrap();
        let ts = Timestamp::UNIX_EPOCH + jiff::SignedDuration::from_secs(50);
        assert_eq!(s.updated_at, ts);
        assert_eq!(s.started_at, ts);
    }

    #[rstest]
    #[tokio::test]
    async fn usage_absence_round_trips_as_none() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();

        // A message with no usage block must not come back as Some(zeros).
        db.append(&message_in(&session, 0, "no usage")).await.unwrap();

        let with_usage = Message::builder()
            .id(RecordId(atuin_common::utils::uuid_v7()))
            .session(session.clone())
            .source_id(SourceId::from("with-usage".to_owned()))
            .timestamp(Timestamp::UNIX_EPOCH + jiff::SignedDuration::from_secs(1))
            .role(Role::Assistant)
            .content(vec![Content::Text("has usage".to_owned())])
            .usage(Some(Usage {
                input: Some(0),
                output: Some(0),
                cache_read: Some(0),
                cache_write: Some(0),
                reasoning: None,
            }))
            .build();
        db.append(&with_usage).await.unwrap();

        let got: Vec<_> = db.messages(&session).try_collect().await.unwrap();
        assert_eq!(got[0].usage, None, "absent usage must not become Some(zeros)");
        assert!(got[1].usage.is_some(), "reported usage must survive the round trip");
    }

    /// A row of model call `turn` (or none) in `session`, reporting `output` tokens.
    fn call_row(
        session: &str,
        parent: Option<&str>,
        source: &str,
        seconds: i64,
        turn: Option<&str>,
        output: u64,
    ) -> Message {
        let mut m = message_in(&handle(HarnessKind::Pi, session), seconds, "x");
        m.source_id = SourceId::from(source.to_owned());
        m.parent = parent.map(|p| handle(HarnessKind::Pi, p));
        m.turn_id = turn.map(str::to_owned);
        m.usage = Some(Usage {
            input: Some(1),
            output: Some(output),
            cache_read: Some(0),
            cache_write: Some(0),
            reasoning: None,
        });
        m
    }

    async fn output_of(db: &AiSessionDatabase, session: &str) -> u64 {
        let row = db.get_session(&handle(HarnessKind::Pi, session)).await.unwrap().unwrap();
        row.usage.output.unwrap()
    }

    /// Rows of one call count once, at the most any of them reported; rows outside any call
    /// count individually. Stored rows keep what they reported.
    #[rstest]
    #[tokio::test]
    async fn a_call_counts_once_at_its_largest_usage() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        for m in [
            call_row("s", None, "a1", 0, Some("A"), 25),
            call_row("s", None, "b1", 1, Some("B"), 5),
            call_row("s", None, "a2", 2, Some("A"), 250),
            call_row("s", None, "a3", 3, Some("A"), 250),
            call_row("s", None, "x1", 4, None, 7),
            call_row("s", None, "x2", 5, None, 7),
        ] {
            db.append(&m).await.unwrap();
        }
        assert_eq!(output_of(&db, "s").await, 250 + 5 + 7 + 7);
        let rows: Vec<_> = db.messages(&handle(HarnessKind::Pi, "s")).try_collect().await.unwrap();
        let reported: Vec<_> = rows.iter().map(|m| m.usage.unwrap().output.unwrap()).collect();
        assert_eq!(reported, vec![25, 5, 250, 250, 7, 7]);
    }

    /// The rows of a parent, a fork copying its call (with the parent's own timestamps, so
    /// start times tie), a fork of the fork, and an unrelated session that happens to share the
    /// call -- in every append order, as sync or import may deliver them.
    fn shared_call_rows() -> Vec<Message> {
        vec![
            call_row("parent", None, "p1", 10, Some("A"), 10),
            call_row("parent", None, "p2", 11, Some("A"), 40),
            call_row("fork", Some("parent"), "p1", 10, Some("A"), 10),
            call_row("fork", Some("parent"), "f1", 20, Some("B"), 3),
            call_row("forkfork", Some("fork"), "p2", 11, Some("A"), 40),
            call_row("forkfork", Some("fork"), "f1", 20, Some("B"), 3),
            call_row("forkfork", Some("fork"), "g1", 30, Some("C"), 1),
        ]
    }

    #[rstest]
    fn shared_calls_are_attributed_the_same_in_any_order() {
        let shuffled = proptest::strategy::Strategy::prop_shuffle(proptest::strategy::Just(
            shared_call_rows(),
        ));
        proptest::proptest!(|(rows in shuffled)| {
            let totals = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let db = AiSessionDatabase::in_memory().await.unwrap();
                    for m in &rows {
                        db.append(m).await.unwrap();
                    }
                    [
                        output_of(&db, "parent").await,
                        output_of(&db, "fork").await,
                        output_of(&db, "forkfork").await,
                    ]
                });
            // The fork starts at the parent's copied timestamp and "fork" < "parent", so only
            // ancestry keeps call A with the parent.
            proptest::prop_assert_eq!(totals, [40, 3, 1]);
        });
    }

    /// Without ancestry, the earliest-started claimant owns the call, then the smallest id.
    #[rstest]
    #[case::earlier_start_wins(0, 10, 0)]
    #[case::tie_goes_to_the_smaller_id(9, 0, 10)]
    #[tokio::test]
    async fn unrelated_claimants_rank_by_start_then_id(
        #[case] a_start: i64,
        #[case] a_expected: u64,
        #[case] b_expected: u64,
    ) {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        db.append(&call_row("c", None, "c", 5, Some("A"), 10)).await.unwrap();
        db.append(&call_row("b", None, "b", 5, Some("A"), 10)).await.unwrap();
        db.append(&call_row("a", None, "a", a_start + 10, Some("A"), 10)).await.unwrap();
        // A row outside the call moves "a"'s start earlier, which re-ranks its claim.
        db.append(&call_row("a", None, "a0", a_start, None, 0)).await.unwrap();
        assert_eq!(output_of(&db, "a").await, a_expected);
        assert_eq!(output_of(&db, "b").await, b_expected);
        assert_eq!(output_of(&db, "c").await, 0);
    }

    #[rstest]
    #[tokio::test]
    async fn directories_names_each_one_once_in_the_order_rows_reached_it_from_the_start() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        let other = handle(HarnessKind::ClaudeCode, "other");
        for (session, at, cwd) in [
            (&session, 3, Some("/work")),
            (&session, 1, Some("/fork")),
            (&session, 2, None),
            (&session, 4, Some("/fork")),
            (&other, 0, Some("/elsewhere")),
        ] {
            let mut m = message_in(session, at, "x");
            m.cwd = cwd.map(PathBuf::from);
            db.append(&m).await.unwrap();
        }

        let dirs = db.directories(&session).await.unwrap();
        let start = db.start(&session).await.unwrap();

        assert_eq!(dirs, [PathBuf::from("/fork"), PathBuf::from("/work")]);
        let at = Timestamp::UNIX_EPOCH + jiff::SignedDuration::from_secs(1);
        assert_eq!(start, Some((PathBuf::from("/fork"), at)));
    }

    #[rstest]
    #[tokio::test]
    async fn source_ids_with_prefix_lists_only_matching_rows() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        for (i, source) in ["syn-1", "syn-1-1", "native"].into_iter().enumerate() {
            let mut m = message_in(&session, i64::try_from(i).unwrap(), "x");
            m.source_id = SourceId::from(source.to_owned());
            db.append(&m).await.unwrap();
        }
        let mut ids = db.source_ids_with_prefix(&session, "syn-").await.unwrap();
        ids.sort_by(|a, b| a.as_ref().cmp(b.as_ref()));
        assert_eq!(ids, vec![
            SourceId::from("syn-1".to_owned()),
            SourceId::from("syn-1-1".to_owned())
        ]);
    }

    fn handle(harness: HarnessKind, id: &str) -> HarnessSession {
        HarnessSession {
            harness,
            session: NativeSessionId::from(id.to_owned()),
        }
    }

    fn message_with(
        session: &HarnessSession,
        index: i64,
        role: Role,
        content: Vec<Content>,
    ) -> Message {
        Message::builder()
            .id(RecordId(atuin_common::utils::uuid_v7()))
            .session(session.clone())
            .source_id(SourceId::from(format!("source-{index}")))
            .timestamp(Timestamp::UNIX_EPOCH + jiff::SignedDuration::from_secs(index))
            .role(role)
            .content(content)
            .build()
    }

    async fn search_with(
        db: &AiSessionDatabase,
        query: &str,
        filter: &SessionFilter,
        limit: u32,
    ) -> Vec<SessionMatch> {
        db.search(SearchTerms::Typed(query.to_owned()), filter, limit).try_collect().await.unwrap()
    }

    /// A search as the MCP tools make one: every term as whole words, or with `any_term` any
    /// term as a prefix, in the sessions at or under `cwd` when given.
    fn search_in(
        db: &AiSessionDatabase,
        terms: &[&str],
        cwd: Option<&str>,
        any_term: bool,
    ) -> impl futures::Stream<Item = Result<SessionMatch, DbError>> + use<> {
        let terms = terms.iter().map(|term| (*term).to_owned()).collect();
        let terms = if any_term {
            SearchTerms::Any(terms)
        } else {
            SearchTerms::All(terms)
        };
        let filter = SessionFilter {
            workspace: cwd.map(std::path::PathBuf::from),
            ..SessionFilter::default()
        };
        db.search(terms, &filter, 0)
    }

    /// Each whitespace-separated word of `query` as its own term.
    fn words(query: &str) -> Vec<String> {
        query.split_whitespace().map(str::to_owned).collect()
    }

    async fn search(db: &AiSessionDatabase, query: &str) -> Vec<SessionMatch> {
        db.search(SearchTerms::Typed(query.to_owned()), &SessionFilter::default(), 0)
            .try_collect()
            .await
            .unwrap()
    }

    #[rstest]
    #[tokio::test]
    async fn search_finds_a_message_by_its_text() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        db.append(&message_in(&session, 0, "the flaky nextest race")).await.unwrap();

        let hits = search(&db, "flaky race").await;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session.handle, session);
    }

    #[rstest]
    #[tokio::test]
    async fn search_matches_reasoning_tool_calls_and_metadata() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        let mut message = message_with(&session, 0, Role::Assistant, vec![
            Content::Reasoning("weighing the tradeoffs".to_owned()),
            Content::ToolUse(ToolUse {
                id: ToolCallId::from("call-1".to_owned()),
                name: "execute_shell_command".to_owned(),
                input: serde_json::json!({ "command": "cargo nextest run" }),
            }),
            Content::ToolResult(ToolResult {
                call: ToolCallId::from("call-1".to_owned()),
                output: serde_json::json!({ "stderr": "ENOSPC no space left" }),
                error: true,
            }),
            Content::Other(serde_json::json!({ "note": "peculiar" })),
        ]);
        message.cwd = Some(std::path::PathBuf::from("/home/marko/atuin"));
        message.git_branch = Some("feat/ai-session-fts".to_owned());
        message.model = Some("claude-opus".to_owned());
        message.session_title = Some("Adding full-text search".to_owned());
        db.append(&message).await.unwrap();

        for query in [
            "tradeoffs",             // reasoning
            "execute_shell_command", // tool name
            "nextest",               // tool input
            "peculiar",              // Content::Other
            "atuin",                 // cwd
            "feat",                  // git branch
            "opus",                  // model
            "full-text",             // session title
        ] {
            assert_eq!(search(&db, query).await.len(), 1, "query {query:?} should match");
        }
        assert!(search(&db, "ENOSPC").await.is_empty(), "tool output is not indexed");
    }

    /// A session is found by the files its calls changed, a moved file by both its names; not
    /// by the lines changed.
    #[rstest]
    #[tokio::test]
    async fn search_matches_the_files_a_patch_changed() {
        use atuin_common::harnesstools::session::{Change, FilePatch, Hunk, Patch};

        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        let moved = FilePatch {
            path: "src/renamed_from.rs".to_owned(),
            change: Change::Update,
            moved_to: Some("src/renamed_to.rs".to_owned()),
            hunks: vec![Hunk {
                old_start: 1,
                old_lines: 1,
                new_start: 1,
                new_lines: 1,
                lines: vec!["-quokka".to_owned(), "+wombat".to_owned()],
            }],
        };
        db.append(&message_with(&session, 0, Role::Tool, vec![Content::Patch(Patch {
            call: ToolCallId::from("call-1".to_owned()),
            files: vec![moved],
        })]))
        .await
        .unwrap();

        for query in ["renamed_from", "renamed_to"] {
            assert_eq!(search(&db, query).await.len(), 1, "query {query:?} should match");
        }
        assert!(search(&db, "wombat").await.is_empty(), "changed lines are not indexed");
    }

    #[rstest]
    #[tokio::test]
    async fn search_filters_by_harness() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let claude = handle(HarnessKind::ClaudeCode, "claude");
        let codex = handle(HarnessKind::Codex, "codex");
        db.append(&message_in(&claude, 0, "shared keyword")).await.unwrap();
        db.append(&message_in(&codex, 1, "shared keyword")).await.unwrap();

        let all: Vec<_> = db
            .search(SearchTerms::Typed("shared".into()), &SessionFilter::default(), 0)
            .try_collect()
            .await
            .unwrap();
        assert_eq!(all.len(), 2);

        let only_codex: Vec<_> = db
            .search(SearchTerms::Typed("shared".into()), &harness_filter(HarnessKind::Codex), 0)
            .try_collect()
            .await
            .unwrap();
        assert_eq!(only_codex.len(), 1);
        assert_eq!(only_codex[0].session.handle, codex);
    }

    /// One session per kind of message, each searchable by "needle", and who
    /// [`MessageRole::of`] says it is from. Tool output itself is not indexed, so a tool-output
    /// message is found by the path its patch changed.
    fn messages_by_role() -> Vec<(Message, MessageRole)> {
        let with = |id: &str, role: Role, content: Vec<Content>| {
            let mut m = message_in(&handle(HarnessKind::ClaudeCode, id), 0, "");
            m.role = role;
            m.content = content;
            m
        };
        let result = |error| {
            Content::ToolResult(ToolResult {
                call: ToolCallId::from("c".to_owned()),
                output: serde_json::json!("needle"),
                error,
            })
        };
        let patch = || {
            use atuin_common::harnesstools::session::{Change, FilePatch, Patch};
            Content::Patch(Patch {
                call: ToolCallId::from("c".to_owned()),
                files: vec![FilePatch {
                    path: "needle.rs".to_owned(),
                    change: Change::Update,
                    moved_to: None,
                    hunks: Vec::new(),
                }],
            })
        };
        let call = Content::ToolUse(ToolUse {
            id: ToolCallId::from("c".to_owned()),
            name: "Bash".to_owned(),
            input: serde_json::json!({"command": "needle"}),
        });
        let text = || Content::Text("needle".to_owned());
        vec![
            (with("prompt", Role::User, vec![text()]), MessageRole::User),
            (with("output", Role::User, vec![result(false), patch()]), MessageRole::Tool),
            (with("failed", Role::Tool, vec![result(true), patch()]), MessageRole::Tool),
            (with("mixed", Role::User, vec![text(), result(false)]), MessageRole::User),
            (with("reply", Role::Assistant, vec![text()]), MessageRole::Assistant),
            (with("call", Role::Assistant, vec![call]), MessageRole::Assistant),
            (with("system", Role::System, vec![text()]), MessageRole::Harness),
        ]
    }

    /// The stored blocks pick out the same messages [`MessageRole::of`] does from the decoded
    /// content, so a search by role agrees with a read by role.
    #[rstest]
    #[case::user(&[MessageRole::User])]
    #[case::assistant(&[MessageRole::Assistant])]
    #[case::tool(&[MessageRole::Tool])]
    #[case::harness(&[MessageRole::Harness])]
    #[case::user_or_tool(&[MessageRole::User, MessageRole::Tool])]
    #[tokio::test]
    async fn search_matches_only_messages_from_the_roles_asked_for(#[case] roles: &[MessageRole]) {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let messages = messages_by_role();
        for (m, role) in &messages {
            assert_eq!(MessageRole::of(&m.role, &m.content), *role, "{:?}", m.content);
            db.append(m).await.unwrap();
        }

        let filter = SessionFilter {
            roles: roles.to_vec(),
            ..SessionFilter::default()
        };
        let found: Vec<SessionMatch> =
            db.search(SearchTerms::All(words("needle")), &filter, 0).try_collect().await.unwrap();

        let mut found: Vec<_> = found.iter().map(|m| m.session.handle.session.as_ref()).collect();
        found.sort_unstable();
        let mut expected: Vec<_> = messages
            .iter()
            .filter(|(_, role)| roles.contains(role))
            .map(|(m, _)| m.session.session.as_ref())
            .collect();
        expected.sort_unstable();
        assert_eq!(found, expected);
    }

    /// Every kind of block has a bit of its own. A new `Content` variant fails to compile here
    /// until it is named, and then fails the test until it has a sample and a bit.
    #[rstest]
    fn every_kind_of_block_has_its_own_bit() {
        const KINDS: [&str; 11] = [
            "text",
            "reasoning",
            "tool use",
            "tool result",
            "patch",
            "summary",
            "error",
            "other",
            "reasoning summary",
            "tool error",
            "unknown",
        ];
        let kind = |c: &Content| match c {
            Content::Text(_) => "text",
            Content::Reasoning(_) => "reasoning",
            Content::ToolUse(_) => "tool use",
            Content::ToolResult(r) if r.error => "tool error",
            Content::ToolResult(_) => "tool result",
            Content::Patch(_) => "patch",
            Content::Summary(_) => "summary",
            Content::Error(_) => "error",
            Content::Other(_) => "other",
            Content::ReasoningSummary { .. } => "reasoning summary",
            Content::Unknown(_) => "unknown",
        };
        let result = |error| {
            Content::ToolResult(ToolResult {
                call: ToolCallId::from("c".to_owned()),
                output: serde_json::Value::Null,
                error,
            })
        };
        let samples = [
            Content::Text(String::new()),
            Content::Reasoning(String::new()),
            Content::ToolUse(ToolUse {
                id: ToolCallId::from("c".to_owned()),
                name: String::new(),
                input: serde_json::Value::Null,
            }),
            result(false),
            result(true),
            Content::Patch(atuin_common::harnesstools::session::Patch {
                call: ToolCallId::from("c".to_owned()),
                files: Vec::new(),
            }),
            Content::Summary(String::new()),
            Content::Error(String::new()),
            Content::Other(serde_json::Value::Null),
            Content::ReasoningSummary { tokens: None },
            Content::Unknown(UnknownBlock {
                kind: "Newer".to_owned(),
                value: None,
            }),
        ];

        let mut kinds: Vec<_> = samples.iter().map(kind).collect();
        kinds.sort_unstable();
        let mut expected = KINDS.to_vec();
        expected.sort_unstable();
        assert_eq!(kinds, expected, "one sample of every kind");

        let mut seen = 0;
        for sample in &samples {
            let ContentBlocks(bits) = ContentBlocks::of(std::slice::from_ref(sample));
            // A failed tool result is a tool result too: only its error bit is its own.
            let own = if kind(sample) == "tool error" {
                bits & !ContentBlocks::TOOL_RESULT
            } else {
                bits
            };
            assert_eq!(own.count_ones(), 1, "{} has one bit of its own", kind(sample));
            assert_eq!(seen & own, 0, "{} shares a bit", kind(sample));
            seen |= own;
        }
    }

    /// Without a query, a search (or listing) by role returns the sessions holding a message from
    /// those roles, as a search with one would.
    #[rstest]
    #[case::user(&[MessageRole::User])]
    #[case::tool(&[MessageRole::Tool])]
    #[tokio::test]
    async fn an_empty_search_by_role_returns_sessions_with_such_a_message(
        #[case] roles: &[MessageRole],
    ) {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let messages = messages_by_role();
        for (m, _) in &messages {
            db.append(m).await.unwrap();
        }
        let filter = SessionFilter {
            roles: roles.to_vec(),
            ..SessionFilter::default()
        };
        let mut expected: Vec<_> = messages
            .iter()
            .filter(|(_, role)| roles.contains(role))
            .map(|(m, _)| m.session.session.as_ref().to_owned())
            .collect();
        expected.sort_unstable();

        let searched: Vec<SessionMatch> =
            db.search(SearchTerms::All(vec![]), &filter, 0).try_collect().await.unwrap();
        let mut searched: Vec<_> =
            searched.iter().map(|m| m.session.handle.session.as_ref().to_owned()).collect();
        searched.sort_unstable();
        assert_eq!(searched, expected);

        let mut listed: Vec<_> = db
            .list_sessions(&filter)
            .await
            .unwrap()
            .iter()
            .map(|s| s.handle.session.as_ref().to_owned())
            .collect();
        listed.sort_unstable();
        assert_eq!(listed, expected);
    }

    #[rstest]
    fn content_blocks_tell_tool_output_as_the_content_does() {
        for (m, _) in messages_by_role() {
            let blocks = ContentBlocks::of(&m.content);
            assert_eq!(
                blocks.is_tool_output(),
                atuin_common::harnesstools::session::is_tool_output(&m.content),
                "{:?}",
                m.content
            );
        }
        assert!(!ContentBlocks::of(&[]).is_tool_output(), "an empty message is no tool output");
    }

    /// Migration 2 empties what migration 1 projected and clears the watermarks, so the next
    /// reprojection rebuilds every row with its blocks; checkpoints, which say how far capture
    /// read each transcript into the record store, stay.
    #[rstest]
    fn the_blocks_migration_empties_the_projection_for_a_rebuild() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("migrations/0001_init.sql")).unwrap();
        conn.execute_batch(
            "INSERT INTO sessions (id, harness, session_id, atuin_id, started_at, updated_at)
                 VALUES (1, 1, 's', x'00', 0, 0);
             INSERT INTO interned (id, value) VALUES (1, '\"User\"');
             INSERT INTO messages (id, harness, session, source_id, timestamp, role, content)
                 VALUES (x'01', 1, 1, 'a', 0, 1, '[]');
             INSERT INTO messages_fts (rowid, title, body) VALUES (1, '', 'needle');
             INSERT INTO reproject_watermark (host, tag, idx, record_id) VALUES ('h', 't', 3, 'r');",
        )
        .unwrap();
        let checkpoints: i64 =
            conn.query_row("SELECT count(*) FROM checkpoints", [], |r| r.get(0)).unwrap();

        conn.execute_batch(include_str!("migrations/0002_message_blocks.sql")).unwrap();

        let count = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(count("SELECT count(*) FROM sessions"), 0);
        assert_eq!(count("SELECT count(*) FROM messages"), 0);
        assert_eq!(count("SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'needle'"), 0);
        assert_eq!(count("SELECT count(*) FROM reproject_watermark"), 0);
        assert_eq!(count("SELECT generation FROM projection_state"), 1);
        assert_eq!(count("SELECT count(*) FROM checkpoints"), checkpoints);
        assert_eq!(
            count("SELECT count(*) FROM pragma_table_info('messages') WHERE name = 'blocks'"),
            1
        );
    }

    /// Migration 5 empties what earlier builds projected, rows they read as an unknown harness
    /// among it, and clears the watermarks, so the next reprojection names Kiro's rows.
    #[rstest]
    fn the_kiro_migration_empties_the_projection_for_a_rebuild() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        for migration in [
            include_str!("migrations/0001_init.sql"),
            include_str!("migrations/0002_message_blocks.sql"),
            include_str!("migrations/0003_message_provider.sql"),
            include_str!("migrations/0004_drop_api_request_blobs.sql"),
        ] {
            conn.execute_batch(migration).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO sessions (id, harness, session_id, atuin_id, started_at, updated_at)
                 VALUES (1, 0, 'sess_1', x'00', 0, 0);
             INSERT INTO messages (id, harness, session, source_id, timestamp, role, content)
                 VALUES (x'01', 0, 1, 'a', 0, 1, '[]');
             INSERT INTO reproject_watermark (host, tag, idx, record_id) VALUES ('h', 't', 3, 'r');",
        )
        .unwrap();
        let count = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        let generation = count("SELECT generation FROM projection_state");

        conn.execute_batch(include_str!("migrations/0005_reproject_for_kiro.sql")).unwrap();

        assert_eq!(count("SELECT count(*) FROM sessions"), 0);
        assert_eq!(count("SELECT count(*) FROM messages"), 0);
        assert_eq!(count("SELECT count(*) FROM reproject_watermark"), 0);
        assert_eq!(count("SELECT generation FROM projection_state"), generation + 1);
    }

    /// Migrations 6, 7 and 8 empty the projection again, for the rows earlier builds read as an
    /// unknown harness before they knew Hermes, Vibe and Antigravity.
    #[rstest]
    #[case::hermes(5)]
    #[case::vibe(6)]
    #[case::antigravity(7)]
    fn a_harness_migration_empties_the_projection_for_a_rebuild(#[case] before: usize) {
        let migrations = [
            include_str!("migrations/0001_init.sql"),
            include_str!("migrations/0002_message_blocks.sql"),
            include_str!("migrations/0003_message_provider.sql"),
            include_str!("migrations/0004_drop_api_request_blobs.sql"),
            include_str!("migrations/0005_reproject_for_kiro.sql"),
            include_str!("migrations/0006_reproject_for_hermes.sql"),
            include_str!("migrations/0007_reproject_for_vibe.sql"),
            include_str!("migrations/0008_reproject_for_antigravity.sql"),
        ];
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        for migration in &migrations[..before] {
            conn.execute_batch(migration).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO sessions (id, harness, session_id, atuin_id, started_at, updated_at)
                 VALUES (1, 0, 'local-1', x'00', 0, 0);
             INSERT INTO messages (id, harness, session, source_id, timestamp, role, content)
                 VALUES (x'01', 0, 1, '1', 0, 1, '[]');
             INSERT INTO reproject_watermark (host, tag, idx, record_id) VALUES ('h', 't', 3, 'r');",
        )
        .unwrap();
        let count = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        let generation = count("SELECT generation FROM projection_state");

        conn.execute_batch(migrations[before]).unwrap();

        assert_eq!(count("SELECT count(*) FROM sessions"), 0);
        assert_eq!(count("SELECT count(*) FROM messages"), 0);
        assert_eq!(count("SELECT count(*) FROM reproject_watermark"), 0);
        assert_eq!(count("SELECT generation FROM projection_state"), generation + 1);
    }

    /// Migration 8 creates messages_cjk_fts and keeps existing projection.
    #[rstest]
    fn the_cjk_fts_migration_creates_table_and_keeps_projection() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        for migration in [
            include_str!("migrations/0001_init.sql"),
            include_str!("migrations/0002_message_blocks.sql"),
            include_str!("migrations/0003_message_provider.sql"),
            include_str!("migrations/0004_drop_api_request_blobs.sql"),
            include_str!("migrations/0005_reproject_for_kiro.sql"),
            include_str!("migrations/0006_reproject_for_hermes.sql"),
            include_str!("migrations/0007_reproject_for_vibe.sql"),
        ] {
            conn.execute_batch(migration).unwrap();
        }

        conn.execute_batch(include_str!("migrations/0008_messages_cjk_fts.sql")).unwrap();

        let count: i64 = conn
            .query_row("SELECT count(*) FROM messages_cjk_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }
    fn reply_in(session: &HarnessSession, index: i64, text: &str) -> Message {
        let mut msg = message_in(session, index, text);
        msg.role = Role::Assistant;
        msg
    }

    #[rstest]
    #[tokio::test]
    async fn last_reply_is_the_newest_assistant_text_whatever_the_arrival_order() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        db.append(&reply_in(&session, 2, "all tests pass now")).await.unwrap();
        db.append(&reply_in(&session, 1, "looking into it")).await.unwrap();
        db.append(&message_in(&session, 3, "thanks")).await.unwrap();

        let s = db.get_session(&session).await.unwrap().unwrap();
        assert_eq!(s.last_reply.as_deref(), Some("all tests pass now"));
    }

    #[rstest]
    #[tokio::test]
    async fn a_session_keeps_how_it_relates_to_its_parent() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        let parent = handle(HarnessKind::ClaudeCode, "parent");
        let mut first = message_in(&session, 0, "copied from the parent");
        first.parent = Some(parent);
        first.parent_kind = Some(ParentKind::Fork);
        db.append(&first).await.unwrap();

        let s = db.get_session(&session).await.unwrap().unwrap();
        assert_eq!(s.parent_kind, Some(ParentKind::Fork));
        let listed = db.list_sessions(&SessionFilter::default()).await.unwrap();
        assert_eq!(listed[0].parent_kind, Some(ParentKind::Fork));
    }

    #[rstest]
    #[tokio::test]
    async fn session_preview_and_last_reply_are_clipped() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        db.append(&message_in(&session, 0, &"p".repeat(5_000))).await.unwrap();
        db.append(&reply_in(&session, 1, &"r".repeat(5_000))).await.unwrap();

        let s = db.get_session(&session).await.unwrap().unwrap();
        assert_eq!(s.preview.unwrap(), format!("{}…", "p".repeat(600)));
        assert_eq!(s.last_reply.unwrap(), format!("{}…", "r".repeat(600)));
    }

    #[rstest]
    #[tokio::test]
    async fn any_term_preview_windows_around_a_late_prefix_match() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let filler = "lorem ".repeat(200);
        db.append(&message_in(&sample_handle(), 0, &format!("{filler}the deployment failed")))
            .await
            .unwrap();

        let hits: Vec<_> = search_in(&db, &["deploy"], None, true).try_collect().await.unwrap();
        let preview = hits[0].preview.to_plain().text.into_owned();
        assert!(preview.contains("deployment failed"), "{preview}");
    }

    #[rstest]
    #[tokio::test]
    async fn any_term_search_matches_some_words_and_prefixes() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        db.append(&message_in(&sample_handle(), 0, "the deployment failed")).await.unwrap();

        let strict: Vec<_> =
            search_in(&db, &["deploy", "broken"], None, false).try_collect().await.unwrap();
        assert!(strict.is_empty(), "no message has both whole words");
        let loose: Vec<_> =
            search_in(&db, &["deploy", "broken"], None, true).try_collect().await.unwrap();
        assert_eq!(loose.len(), 1, "`deploy` matches `deployment` as a prefix");
    }

    #[rstest]
    #[tokio::test]
    async fn search_in_filters_by_directory_and_its_children_only() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let in_dir = |id: &str, cwd: &str| {
            let mut msg = message_in(&handle(HarnessKind::ClaudeCode, id), 0, "shared keyword");
            msg.cwd = Some(std::path::PathBuf::from(cwd));
            msg
        };
        for msg in [
            in_dir("root", "/work/atuin"),
            in_dir("child", "/work/atuin/crates"),
            in_dir("sibling", "/work/atuin.sh"),
        ] {
            db.append(&msg).await.unwrap();
        }

        let mut found: Vec<String> = search_in(&db, &["shared"], Some("/work/atuin/"), false)
            .map_ok(|m| m.session.handle.session.as_ref().to_owned())
            .try_collect()
            .await
            .unwrap();
        found.sort();
        assert_eq!(found, ["child", "root"]);
    }

    #[rstest]
    #[tokio::test]
    async fn search_in_matches_windows_subdirectories() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        for (id, cwd) in [("sub", r"C:\work\atuin\crates"), ("sibling", r"C:\work\atuin.sh")] {
            let mut msg = message_in(&handle(HarnessKind::Codex, id), 0, "shared keyword");
            msg.cwd = Some(std::path::PathBuf::from(cwd));
            db.append(&msg).await.unwrap();
        }

        let found: Vec<String> = search_in(&db, &["shared"], Some(r"C:\work\atuin\"), false)
            .map_ok(|m| m.session.handle.session.as_ref().to_owned())
            .try_collect()
            .await
            .unwrap();
        assert_eq!(found, ["sub"]);
    }

    #[rstest]
    #[tokio::test]
    async fn search_in_uses_the_session_directory_not_the_message_one() {
        // Codex records cwd on a metadata row; the prompt that matches carries none.
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = handle(HarnessKind::Codex, "codex");
        let mut meta = message_in(&session, 0, "");
        meta.cwd = Some(std::path::PathBuf::from("/work/terminal"));
        db.append(&meta).await.unwrap();
        db.append(&message_in(&session, 1, "osc hyperlink bug")).await.unwrap();

        let hits: Vec<_> = search_in(&db, &["hyperlink"], Some("/work/terminal"), false)
            .try_collect()
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
    }

    #[rstest]
    #[tokio::test]
    async fn search_reports_the_matched_message_index() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = handle(HarnessKind::ClaudeCode, "s");
        for (index, text) in (0..).zip(["first", "second", "needle here", "last"]) {
            db.append(&message_in(&session, index, text)).await.unwrap();
        }

        let hits = search(&db, "needle").await;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].message_index, 2);
    }

    #[rstest]
    #[tokio::test]
    async fn search_preview_leaves_out_message_metadata() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let mut msg = message_in(&sample_handle(), 0, "the needle");
        msg.cwd = Some(std::path::PathBuf::from("/some/project"));
        db.append(&msg).await.unwrap();

        let hit = &search(&db, "needle").await[0];
        assert!(!hit.preview.to_plain().text.contains("/some/project"));
        // The metadata is still searchable.
        assert_eq!(search(&db, "project").await.len(), 1);
    }

    #[rstest]
    #[tokio::test]
    async fn search_limit_bounds_the_number_of_sessions() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        for i in 0..5 {
            let session = handle(HarnessKind::ClaudeCode, &format!("session-{i}"));
            db.append(&message_in(&session, i, "common term")).await.unwrap();
        }

        let two: Vec<_> = db
            .search(SearchTerms::Typed("common".into()), &SessionFilter::default(), 2)
            .try_collect()
            .await
            .unwrap();
        assert_eq!(two.len(), 2);
        let all: Vec<_> = db
            .search(SearchTerms::Typed("common".into()), &SessionFilter::default(), 0)
            .try_collect()
            .await
            .unwrap();
        assert_eq!(all.len(), 5);
    }

    #[rstest]
    #[case::punctuation_only("()")]
    #[case::operator_soup("***")]
    #[tokio::test]
    async fn degenerate_queries_yield_no_results_without_error(#[case] query: &str) {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        db.append(&message_in(&sample_handle(), 0, "real content here")).await.unwrap();
        assert!(search(&db, query).await.is_empty());
    }

    #[rstest]
    #[tokio::test]
    async fn fts5_operators_in_the_query_are_matched_literally() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        db.append(&message_in(&sample_handle(), 0, "connection refused: retrying")).await.unwrap();
        // `refused:` is an FTS5 column filter raw; it must match the literal token, not error.
        assert_eq!(search(&db, "refused:").await.len(), 1);
    }

    #[rstest]
    #[tokio::test]
    async fn compressed_message_is_searchable() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        let long: String = (0..64).map(|i| format!("segment-{i:03}-needle ")).collect();
        assert!(long.len() >= COMPRESS_THRESHOLD);
        db.append(&message_in(&session, 0, &long)).await.unwrap();

        assert_eq!(search(&db, "needle").await.len(), 1);
    }

    #[rstest]
    #[tokio::test]
    async fn unicode_tokens_are_searchable() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        db.append(&message_in(&sample_handle(), 0, "café エラー logs")).await.unwrap();
        assert_eq!(search(&db, "cafe").await.len(), 1, "unicode61 folds diacritics");
        assert_eq!(search(&db, "エラー").await.len(), 1, "a whole CJK token is matchable");
    }

    #[rstest]
    #[tokio::test]
    async fn cjk_substrings_are_searchable() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        db.append(&message_in(
            &session,
            0,
            "运行 git 命令将修改暂存进索引，发布版本号 release-v2.0 并遵守仓库约定。",
        ))
        .await
        .unwrap();

        // 3+ char CJK substring matching inside a continuous sentence
        let matches = search(&db, "暂存进索引").await;
        assert_eq!(matches.len(), 1, "3+ char CJK substring matches via trigram");
        assert!(matches[0].preview.to_plain().text.contains("暂存进索引"));

        let matches = search(&db, "仓库约定").await;
        assert_eq!(matches.len(), 1, "another 4-char CJK substring matches");

        // 1-2 char CJK substring matching
        let matches = search(&db, "暂存").await;
        assert_eq!(matches.len(), 1, "2-char CJK query matches via LIKE fallback");

        // English / symbol matching in same row
        assert_eq!(search(&db, "release-v2.0").await.len(), 1);
        assert_eq!(search(&db, "git").await.len(), 1);

        // Mixed English and CJK matching
        assert_eq!(search(&db, "git 暂存进索引").await.len(), 1);
        assert_eq!(search(&db, "git 暂存").await.len(), 1);

        // Non-existent keywords
        assert_eq!(search(&db, "不存在的关键词").await.len(), 0);
    }

    #[rstest]
    #[tokio::test]
    async fn backfill_populates_cjk_fts_from_existing_messages() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        db.append(&message_in(
            &session,
            0,
            "这是一条在启动时存量存在的会话消息。",
        ))
        .await
        .unwrap();

        // Clear messages_cjk_fts and reset cjk_state to simulate a pre-migration database
        let pool = db.db.pool().clone();
        db::query("DELETE FROM messages_cjk_fts")
            .execute(&pool)
            .await
            .unwrap();
        db::query("UPDATE cjk_state SET backfilled = 0 WHERE id = 0")
            .execute(&pool)
            .await
            .unwrap();

        let count: i64 = db::query_scalar("SELECT count(*) FROM messages_cjk_fts")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);

        // Run backfill
        db.backfill_cjk().await.unwrap();

        // Verify it was populated and is searchable
        let count: i64 = db::query_scalar("SELECT count(*) FROM messages_cjk_fts")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 1);

        let backfilled: i64 = db::query_scalar("SELECT backfilled FROM cjk_state WHERE id = 0")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(backfilled, 1, "cjk_state is marked backfilled after backfill");

        let matches = search(&db, "存量存在").await;
        assert_eq!(matches.len(), 1);

        // Subsequent backfills should 0ms no-op because backfilled is already 1
        db::query("DELETE FROM messages_cjk_fts")
            .execute(&pool)
            .await
            .unwrap();
        db.backfill_cjk().await.unwrap();
        let count: i64 = db::query_scalar("SELECT count(*) FROM messages_cjk_fts")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0, "backfill skips when cjk_state.backfilled == 1");
    }

    #[rstest]
    #[tokio::test]
    async fn cjk_any_search_matches_either_long_or_short_term() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session1 = sample_handle();
        let mut session2 = sample_handle();
        session2.session = NativeSessionId::from("other-session".to_string());
        let mut session3 = sample_handle();
        session3.session = NativeSessionId::from("third-session".to_string());

        // Pure English session without any CJK characters (only indexed in messages_fts)
        db.append(&message_in(&session1, 0, "this session discusses web server architecture and routing"))
            .await
            .unwrap();
        // Session with long CJK term (indexed in messages_cjk_fts via trigram)
        db.append(&message_in(&session2, 0, "这里讨论界面布局和用户体验优化。"))
            .await
            .unwrap();
        // Session with short CJK term (indexed in messages_cjk_fts via LIKE)
        db.append(&message_in(&session3, 0, "整理项目的说明文档。"))
            .await
            .unwrap();

        // SearchTerms::Any containing English term ("server"), long CJK ("用户体验"), and short CJK ("文档")
        let terms = SearchTerms::Any(vec![
            "server".to_string(),
            "用户体验".to_string(),
            "文档".to_string(),
        ]);
        let hits = db
            .search(terms, &SessionFilter::default(), 0)
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert_eq!(hits.len(), 3, "Any search should match pure English, long CJK, and short CJK sessions");

        // SearchTerms::Any with mixed English and short CJK: pure English session must not disappear
        let terms = SearchTerms::Any(vec!["server".to_string(), "文档".to_string()]);
        let hits = db
            .search(terms, &SessionFilter::default(), 0)
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert_eq!(hits.len(), 2, "Any search with English and short CJK matches both respective sessions");
    }

    #[rstest]
    #[tokio::test]
    async fn cjk_mixed_all_requires_whole_word_english() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session1 = sample_handle();
        let mut session2 = sample_handle();
        session2.session = NativeSessionId::from("other-session-2".to_string());
        let mut session3 = sample_handle();
        session3.session = NativeSessionId::from("other-session-3".to_string());

        db.append(&message_in(&session1, 0, "app 成功部署至生产环境。"))
            .await
            .unwrap();
        db.append(&message_in(&session2, 0, "apple 成功采摘入库。"))
            .await
            .unwrap();
        db.append(&message_in(&session3, 0, "app 构建失败未能部署。"))
            .await
            .unwrap();

        // SearchTerms::All with "app" and "成功":
        // "app" must match whole-word in messages_fts, so "apple" does NOT match.
        let terms = SearchTerms::All(vec!["app".to_string(), "成功".to_string()]);
        let hits = db
            .search(terms, &SessionFilter::default(), 0)
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session.handle, session1);
    }

    #[rstest]
    #[tokio::test]
    async fn cjk_short_terms_match_subsets_accurately() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session1 = sample_handle();
        let mut session2 = sample_handle();
        session2.session = NativeSessionId::from("other-session-2".to_string());

        db.append(&message_in(&session1, 0, "模型回答成功率很高。"))
            .await
            .unwrap();
        db.append(&message_in(&session2, 0, "模型回答失败率很高。"))
            .await
            .unwrap();

        let hits = search(&db, "成功").await;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session.handle, session1);

        let hits = search(&db, "失败").await;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session.handle, session2);
    }

    #[rstest]
    #[tokio::test]
    async fn cjk_long_paragraph_preview_snippet_centers_on_match() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();

        // 1500 chars of continuous Chinese without whitespace
        let lead = "前言".repeat(150);
        let tail = "结尾".repeat(150);
        let body = format!("{lead}在提交前把修改暂存进索引继续开发{tail}");
        db.append(&message_in(&session, 0, &body)).await.unwrap();

        let hits = search(&db, "暂存进索引").await;
        assert_eq!(hits.len(), 1);
        let preview = hits[0].preview.to_plain().text.into_owned();
        assert!(
            preview.contains("暂存进索引"),
            "preview must contain the match even in unspaced Chinese paragraphs: {preview:?}"
        );
        assert!(preview.starts_with('…'), "leading context should be clipped: {preview:?}");
        assert!(preview.ends_with('…'), "trailing context should be clipped: {preview:?}");

        // Test with leading short tokens followed by long CJK paragraph
        let mut session2 = sample_handle();
        session2.session = NativeSessionId::from("session-with-lead".to_string());
        let body_with_lead = format!("intro {lead}在提交前把修改暂存进索引继续开发{tail}");
        db.append(&message_in(&session2, 0, &body_with_lead)).await.unwrap();

        let hits = search(&db, "暂存进索引").await;
        let hit_lead = hits
            .iter()
            .find(|h| h.session.handle == session2)
            .expect("session with lead word must match");
        let preview_lead = hit_lead.preview.to_plain().text.into_owned();
        assert!(
            preview_lead.contains("暂存进索引"),
            "preview must preserve match when preceded by short tokens: {preview_lead:?}"
        );
        assert!(
            preview_lead.starts_with("intro …"),
            "preview should preserve initial token followed by ellipsis: {preview_lead:?}"
        );
    }

    #[rstest]
    #[case(
        "在提交代码前把修改暂存进索引，同时遵守仓库约定。",
        "暂存进索引",
        "在提交代码前把修改[暂存进索引]，同时遵守仓库约定。"
    )]
    #[case(
        "整理提交历史并遵守仓库约定",
        "仓库",
        "整理提交历史并遵守[仓库]约定"
    )]
    fn cjk_highlights_mark_exact_substring(
        #[case] text: &str,
        #[case] query: &str,
        #[case] expected: &str,
    ) {
        let terms = SearchTerms::Typed(query.into());
        let highlighted = QueryTerms::parse(&terms).highlight(TextHighlighter::default(), text);
        assert_eq!(marked(&highlighted), expected);
    }

    #[rstest]
    #[tokio::test]
    async fn duplicate_append_does_not_double_index() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let message = message_in(&sample_handle(), 0, "idempotent needle");
        assert_eq!(db.append(&message).await.unwrap(), Appended::New);
        assert_eq!(db.append(&message).await.unwrap(), Appended::Duplicate);

        assert_eq!(search(&db, "needle").await.len(), 1);
    }

    #[rstest]
    #[tokio::test]
    async fn matches_collapse_to_one_hit_per_session() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        db.append(&message_in(&session, 0, "recurring topic here")).await.unwrap();
        db.append(&message_in(&session, 1, "recurring topic again")).await.unwrap();

        let hits = search(&db, "recurring").await;
        assert_eq!(hits.len(), 1);
    }

    #[rstest]
    #[tokio::test]
    async fn a_chatty_session_never_crowds_out_others() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let chatty = handle(HarnessKind::ClaudeCode, "chatty");
        for i in 0..40 {
            db.append(&message_in(&chatty, i, "shared keyword")).await.unwrap();
        }
        let quiet = handle(HarnessKind::ClaudeCode, "quiet");
        db.append(&message_in(&quiet, 100, "shared keyword")).await.unwrap();

        let two: Vec<_> = db
            .search(SearchTerms::Typed("keyword".into()), &SessionFilter::default(), 2)
            .try_collect()
            .await
            .unwrap();
        assert_eq!(two.len(), 2, "ranking is per session: one chatty session takes one slot");
        assert!(
            two.iter().any(|m| m.session.handle == quiet),
            "the single-message session must not be dropped"
        );
    }

    #[rstest]
    #[tokio::test]
    async fn search_preview_contains_the_matched_term() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        db.append(&message_in(&sample_handle(), 0, "the distinctive marker word")).await.unwrap();

        let hits = search(&db, "distinctive").await;
        assert_eq!(hits.len(), 1);
        assert!(hits[0].preview.to_plain().text.contains("distinctive"));
    }

    #[rstest]
    #[tokio::test]
    async fn search_preview_folds_diacritics_like_the_index() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let long: String = (0..200).map(|i| format!("filler-{i:03} ")).collect();
        db.append(&message_in(&sample_handle(), 0, &format!("{long}the café burned")))
            .await
            .unwrap();

        // unicode61 folds diacritics, so `cafe` matches the stored `café`; the preview window
        // must agree with the index and land on the match, not fall back to the leading words.
        let hits = search(&db, "cafe").await;
        assert_eq!(hits.len(), 1);
        let preview = hits[0].preview.to_plain().text.into_owned();
        assert!(preview.contains("café"), "the folded match must be in the window: {preview:?}");
        assert!(!preview.contains("filler-000"), "must not fall back to the leading window");
    }

    #[rstest]
    #[tokio::test]
    async fn search_preview_matches_whole_tokens_not_substrings() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let filler: String = (0..200).map(|i| format!("filler-{i:03} ")).collect();
        // `apple` contains `app` as a substring but is a different FTS token; the window must
        // land on the real token match at the end, not the substring false-positive up front.
        db.append(&message_in(&sample_handle(), 0, &format!("apple {filler}app end")))
            .await
            .unwrap();

        // A trailing space finishes the term, so it is not a prefix of `apple`.
        let hits = search(&db, "app ").await;
        assert_eq!(hits.len(), 1);
        let preview = hits[0].preview.to_plain().text.into_owned();
        assert!(preview.contains("app end"), "the token match must be visible: {preview:?}");
        assert!(!preview.contains("apple"), "substring look-alikes must not anchor the window");
    }

    #[rstest]
    #[tokio::test]
    async fn search_preview_finds_phrases_across_words() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let filler: String = (0..200).map(|i| format!("filler-{i:03} ")).collect();
        // FTS tokenizes `foo-bar` as the phrase [foo, bar], which matches `foo bar` across a
        // space; the preview's matcher must agree.
        db.append(&message_in(&sample_handle(), 0, &format!("{filler}foo bar tail")))
            .await
            .unwrap();

        let hits = search(&db, "foo-bar").await;
        assert_eq!(hits.len(), 1);
        let preview = hits[0].preview.to_plain().text.into_owned();
        assert!(preview.contains("foo bar"), "the phrase match must be visible: {preview:?}");
        assert!(!preview.contains("filler-000"), "must not fall back to the leading window");
    }

    #[rstest]
    #[tokio::test]
    async fn search_preview_is_char_bounded() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        // A whitespace-free blob (minified output) is one "word"; the char budget must keep the
        // preview small and the match visible instead of returning the whole line.
        let blob = "x".repeat(5_000);
        db.append(&message_in(&sample_handle(), 0, &format!("{blob} needle here"))).await.unwrap();

        let hits = search(&db, "needle").await;
        assert_eq!(hits.len(), 1);
        let preview = hits[0].preview.to_plain().text.into_owned();
        assert!(preview.contains("needle"), "the match must survive the char cap: {preview:?}");
        assert!(preview.chars().count() < 450, "preview must be bounded: {} chars", preview.len());

        // Wide windows of normal words are char-capped too.
        let wide: String = (0..32).map(|i| format!("wordy-{i:02}-{} ", "y".repeat(40))).collect();
        db.append(&message_in(&sample_handle(), 1, &format!("target {wide}"))).await.unwrap();
        let hits = search(&db, "target").await;
        let preview = hits[0].preview.to_plain().text.into_owned();
        assert!(preview.starts_with("target"), "the match must lead the window: {preview:?}");
        assert!(preview.chars().count() < 450, "preview must be bounded: {} chars", preview.len());
        assert!(preview.ends_with('…'), "char-cap truncation must be marked: {preview:?}");
    }

    #[rstest]
    #[tokio::test]
    async fn search_preview_windows_around_a_late_match() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let long: String = (0..200).map(|i| format!("filler-{i:03} ")).collect();
        db.append(&message_in(&sample_handle(), 0, &format!("{long}buried-needle here")))
            .await
            .unwrap();

        let hits = search(&db, "buried-needle").await;
        assert_eq!(hits.len(), 1);
        let preview = hits[0].preview.to_plain().text.into_owned();
        assert!(preview.contains("buried-needle"), "the match must be in the window: {preview:?}");
        assert!(preview.starts_with('…'), "leading truncation must be marked: {preview:?}");
        assert!(!preview.contains("filler-000"), "the window must not span the whole body");
    }

    /// A replayed page is appended only under the generation its replay read: one that outlives
    /// a wipe (or any invalidation) must not land in the sidecar after it.
    #[rstest]
    #[tokio::test]
    async fn a_page_appends_nothing_after_an_invalidation() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        let page = |range: std::ops::Range<i64>| {
            range
                .map(|i| super::PreparedMessage::new(message_in(&session, i, "text")).unwrap())
                .collect()
        };

        let stale = db.projection_generation().await.unwrap();
        db.reset().await.unwrap();
        assert!(db.append_all(page(0..2), stale).await.unwrap().is_none());
        let first = message_in(&session, 0, "text");
        assert!(!db.contains_message(&first.session, &first.source_id).await.unwrap());

        let current = db.projection_generation().await.unwrap();
        assert!(db.append_all(page(0..2), current).await.unwrap().is_some());
        assert!(db.contains_message(&first.session, &first.source_id).await.unwrap());
    }

    /// Text interned by a page that failed is gone with the rest of it: a later row with the
    /// same text stores it afresh rather than pointing at the id the failed page gave it.
    #[rstest]
    #[tokio::test]
    async fn text_interned_by_a_failed_page_is_stored_again() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        let in_dir = |index| {
            let mut msg = message_in(&session, index, "text");
            msg.cwd = Some(std::path::PathBuf::from("/only/here"));
            msg
        };
        db::query(
            "CREATE TRIGGER fail_second BEFORE INSERT ON messages WHEN NEW.source_id = 'source-1' \
             BEGIN SELECT RAISE(ABORT, 'fail'); END",
        )
        .execute(db.db.pool())
        .await
        .unwrap();
        let page = [0, 1].map(|i| super::PreparedMessage::new(in_dir(i)).unwrap());
        let generation = db.projection_generation().await.unwrap();
        db.append_all(page.into(), generation).await.expect_err("the trigger fails the page");

        db.append(&in_dir(2)).await.unwrap();
        let stored: Vec<Message> = db.messages(&session).try_collect().await.unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].cwd, Some(std::path::PathBuf::from("/only/here")));
    }

    #[rstest]
    #[tokio::test]
    async fn a_renamed_session_is_searchable_by_its_new_title() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        let mut message = message_in(&session, 0, "unrelated body text");
        message.session_title = Some("AlphaTitle".to_owned());
        db.append(&message).await.unwrap();
        assert_eq!(search(&db, "AlphaTitle").await.len(), 1, "the original title is searchable");

        let mut renamed = message_in(&session, 1, "more body text");
        renamed.session_title = Some("BetaTitle".to_owned());
        db.append(&renamed).await.unwrap();

        assert_eq!(search(&db, "BetaTitle").await.len(), 1, "the new title becomes searchable");
        assert!(search(&db, "AlphaTitle").await.is_empty(), "the retired title no longer matches");
    }

    /// The newest row decides the title: a cleared title clears it (and its index), while a
    /// row older than the newest one, arriving late, changes nothing.
    #[rstest]
    #[tokio::test]
    async fn the_newest_row_decides_the_title() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        let title_of = async |db: &AiSessionDatabase| {
            let s = db.get_session(&session).await.unwrap().unwrap();
            (s.title, s.title_source)
        };

        let mut named = message_in(&session, 1, "body");
        named.session_title = Some("GammaTitle".to_owned());
        named.session_title_source = Some(TitleSource::Named);
        db.append(&named).await.unwrap();
        assert_eq!(title_of(&db).await, (Some("GammaTitle".to_owned()), Some(TitleSource::Named)));

        let late = message_in(&session, 0, "an older row, captured late");
        db.append(&late).await.unwrap();
        assert_eq!(title_of(&db).await.0.as_deref(), Some("GammaTitle"), "an older row is ignored");

        let cleared = message_in(&session, 2, "after the name was cleared");
        db.append(&cleared).await.unwrap();
        assert_eq!(title_of(&db).await, (None, None));
        assert!(search(&db, "GammaTitle").await.is_empty(), "the cleared title no longer matches");
    }

    /// A title reaches the rows indexed before it arrived, and an unchanged title on later rows
    /// leaves the index as it is.
    #[rstest]
    #[tokio::test]
    async fn a_title_propagates_to_earlier_rows_only_when_it_changes() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        let indexed_with_title = |title: &'static str| {
            let pool = db.db.pool().clone();
            async move {
                atuin_common::db::query_scalar::<_, i64>(
                    "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH ?",
                )
                .bind(format!("title:{title}"))
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };

        db.append(&message_in(&session, 0, "untitled opener")).await.unwrap();
        assert_eq!(indexed_with_title("GammaTitle").await, 0);

        let mut titled = message_in(&session, 1, "first titled row");
        titled.session_title = Some("GammaTitle".to_owned());
        db.append(&titled).await.unwrap();
        assert_eq!(indexed_with_title("GammaTitle").await, 2, "the opener is re-indexed");

        let mut again = message_in(&session, 2, "same title again");
        again.session_title = Some("GammaTitle".to_owned());
        db.append(&again).await.unwrap();
        assert_eq!(indexed_with_title("GammaTitle").await, 3);
        assert_eq!(search(&db, "GammaTitle").await.len(), 1);
    }

    // --- search as you type, highlights, ranking -----------------------------------------------

    /// A query without terms lists sessions, newest first.
    #[rstest]
    #[case::empty("")]
    #[case::whitespace("   \t\n ")]
    #[tokio::test]
    async fn an_empty_query_lists_sessions_newest_first(#[case] query: &str) {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        for m in three_sessions_oldest_first() {
            db.append(&m).await.unwrap();
        }
        let hits = search(&db, query).await;
        let ids: Vec<_> = hits.iter().map(|m| m.session.handle.session.to_string()).collect();
        assert_eq!(ids, ["session-2", "session-1", "session-0"]);
        assert!(hits.iter().all(|m| !m.title.has_match() && !m.preview.has_match()));
        assert_eq!(search_with(&db, query, &SessionFilter::default(), 2).await.len(), 2);
    }

    /// The last term matches as a prefix while it is being typed, and whole once finished.
    #[rstest]
    #[case::partial_last_term("refac", 1)]
    #[case::partial_after_a_whole_term("cargo tes", 1)]
    #[case::finished_term("refac ", 0)]
    #[case::only_the_last_term_is_a_prefix("carg test", 0)]
    #[case::partial_phrase("foo-ba", 1)]
    #[case::a_lone_character_is_a_whole_token("r", 0)]
    #[case::two_characters_are_a_prefix("re", 1)]
    #[tokio::test]
    async fn the_last_term_matches_as_a_prefix(#[case] query: &str, #[case] hits: usize) {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        db.append(&message_in(&sample_handle(), 0, "refactor the cargo testsuite foo-bar"))
            .await
            .unwrap();
        assert_eq!(search(&db, query).await.len(), hits, "query {query:?}");
    }

    /// The highlighted text of `h`, with matches in brackets.
    fn marked(h: &atuin_common::string::highlighted::HighlightedString) -> String {
        h.display_subs(['[', ']']).to_string()
    }

    /// The byte ranges of `h`'s matches in its plain text, as the gRPC API and CLI JSON give them.
    fn spans(h: &atuin_common::string::highlighted::HighlightedString) -> Vec<(usize, usize)> {
        h.to_plain().ranges.iter().map(|r| (r.start, r.end)).collect()
    }

    #[rstest]
    #[case::whole_token(
        SearchTerms::All(words("error")),
        "An Error and an error.",
        "An [Error] and an [error]."
    )]
    #[case::no_substring_matches(SearchTerms::All(words("app")), "apple app", "apple [app]")]
    #[case::folded_like_the_index(
        SearchTerms::All(words("cafe")),
        "the café opens",
        "the [café] opens"
    )]
    #[case::phrase_across_words(
        SearchTerms::All(words("foo-bar")),
        "foo bar foo baz",
        "[foo] [bar] foo baz"
    )]
    #[case::every_term(
        SearchTerms::All(words("build failed")),
        "the build failed",
        "the [build] [failed]"
    )]
    #[case::stray_markers_are_stripped(SearchTerms::All(words("x")), "a\u{E000}b x", "ab [x]")]
    #[case::typed_prefix_marks_the_whole_token(
        SearchTerms::Typed("refac".into()),
        "Refactoring it",
        "[Refactoring] it"
    )]
    #[case::typed_only_the_last_term_a_prefix(
        SearchTerms::Typed("build fail".into()),
        "the build failed",
        "the [build] [failed]"
    )]
    #[case::typed_finished_term_is_whole(SearchTerms::Typed("app ".into()), "apple app", "apple [app]")]
    #[case::any_prefix_marks_the_whole_token(
        SearchTerms::Any(words("refac")),
        "Refactoring it",
        "[Refactoring] it"
    )]
    #[case::any_term(
        SearchTerms::Any(words("build nothing")),
        "the build failed",
        "the [build] failed"
    )]
    #[case::any_every_term_a_prefix(
        SearchTerms::Any(words("build fail")),
        "the builder failed",
        "the [builder] [failed]"
    )]
    #[case::any_phrase_last_token_a_prefix(
        SearchTerms::Any(words("foo-ba")),
        "foo bar fob",
        "[foo] [bar] fob"
    )]
    #[case::words_of_a_term_are_a_phrase(
        SearchTerms::All(vec!["build failed".into()]),
        "failed to build, the build failed",
        "failed to build, the [build] [failed]"
    )]
    fn highlights_mark_what_the_index_matched(
        #[case] terms: SearchTerms,
        #[case] text: &str,
        #[case] expected: &str,
    ) {
        let highlighted = QueryTerms::parse(&terms).highlight(TextHighlighter::default(), text);
        assert_eq!(marked(&highlighted), expected);
    }

    /// A search's title and snippet carry the spans of what the query matched, which the gRPC
    /// API and `atuin threads search --format json` pass on.
    #[rstest]
    #[case::all(
        SearchTerms::All(words("parser")),
        "[Parser] refactor",
        (0, 6),
        "we refactored the [parser]",
        "parser"
    )]
    #[case::any(
        SearchTerms::Any(words("refac nothing")),
        "Parser [refactor]",
        (7, 15),
        "we [refactored] the parser",
        "refactored"
    )]
    #[case::typed(
        SearchTerms::Typed("refac".into()),
        "Parser [refactor]",
        (7, 15),
        "we [refactored] the parser",
        "refactored"
    )]
    #[tokio::test]
    async fn search_highlights_the_title_and_snippet(
        #[case] terms: SearchTerms,
        #[case] title: &str,
        #[case] title_span: (usize, usize),
        #[case] snippet: &str,
        #[case] snippet_match: &str,
    ) {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let filler: String = (0..200).map(|i| format!("filler-{i:03} ")).collect();
        let mut m = message_in(&sample_handle(), 0, &format!("{filler}we refactored the parser"));
        m.session_title = Some("Parser refactor".to_owned());
        db.append(&m).await.unwrap();

        let hits: Vec<SessionMatch> =
            db.search(terms, &SessionFilter::default(), 0).try_collect().await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(marked(&hits[0].title), title);
        assert_eq!(spans(&hits[0].title), [title_span]);
        let preview = marked(&hits[0].preview);
        assert!(preview.contains(snippet), "{preview:?}");
        assert!(!preview.contains("filler-000"), "{preview:?}");
        let plain = hits[0].preview.to_plain();
        let [span] = plain.ranges.as_slice() else {
            panic!("one match in the snippet: {plain:?}");
        };
        assert_eq!(&plain.text[span.clone()], snippet_match);
    }

    #[rstest]
    #[tokio::test]
    async fn a_title_match_outranks_a_body_match() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let body = handle(HarnessKind::ClaudeCode, "body");
        let titled = handle(HarnessKind::ClaudeCode, "titled");
        db.append(&message_in(&body, 0, "we talked about the tokenizer at length")).await.unwrap();
        let mut m = message_in(&titled, 0, "unrelated words entirely here");
        m.session_title = Some("tokenizer".to_owned());
        db.append(&m).await.unwrap();

        let hits = search(&db, "tokenizer").await;
        assert_eq!(hits[0].session.handle, titled);
    }

    /// Equally relevant sessions rank newest first.
    #[rstest]
    #[tokio::test]
    async fn recency_breaks_equal_relevance() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let now = Timestamp::now().as_second();
        for (id, age_days) in [("old", 90), ("new", 1), ("mid", 30)] {
            let mut m = message_in(&handle(HarnessKind::Pi, id), 0, "same words here");
            m.timestamp = Timestamp::from_second(now - age_days * 86_400).unwrap();
            db.append(&m).await.unwrap();
        }
        let ids: Vec<_> = search(&db, "words")
            .await
            .iter()
            .map(|m| m.session.handle.session.to_string())
            .collect();
        assert_eq!(ids, ["new", "mid", "old"]);
    }

    // --- hosts ----------------------------------------------------------------------------------

    fn host(n: u128) -> HostId {
        HostId(uuid::Uuid::from_u128(n))
    }

    #[rstest]
    #[tokio::test]
    async fn the_capturing_host_is_kept_on_rows_and_sessions() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let mut m = sample_message();
        m.host = Some(host(1));
        db.append(&m).await.unwrap();

        let session = db.get_session(&m.session).await.unwrap().unwrap();
        assert_eq!(session.host, Some(host(1)));
        let rows: Vec<_> = db.messages(&m.session).try_collect().await.unwrap();
        assert_eq!(rows[0].host, Some(host(1)));
    }

    /// A row stored before hosts were tracked learns its host when its record is replayed, and
    /// a known host is never overwritten.
    #[rstest]
    #[tokio::test]
    async fn a_replayed_row_fills_in_a_missing_host() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let m = sample_message();
        db.append(&m).await.unwrap();
        assert_eq!(db.get_session(&m.session).await.unwrap().unwrap().host, None);

        let mut replayed = m.clone();
        replayed.host = Some(host(1));
        assert_eq!(db.append(&replayed).await.unwrap(), Appended::Duplicate);
        replayed.host = Some(host(2));
        db.append(&replayed).await.unwrap();

        assert_eq!(db.get_session(&m.session).await.unwrap().unwrap().host, Some(host(1)));
        let rows: Vec<_> = db.messages(&m.session).try_collect().await.unwrap();
        assert_eq!(rows[0].host, Some(host(1)));
    }

    /// Forgetting a host removes its sessions, index rows and usage claims, and nothing else:
    /// a call it shared goes to the claimant left, and a group it headed regroups.
    #[rstest]
    #[tokio::test]
    async fn forgetting_a_host_removes_only_its_sessions() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let on = |mut m: Message, n| {
            m.host = Some(host(n));
            m
        };
        // `gone` (host 1) heads a group holding `kept-child` (host 2); both claim call A.
        db.append(&on(call_row("gone", None, "g1", 0, Some("A"), 10), 1)).await.unwrap();
        db.append(&on(call_row("kept-child", Some("gone"), "k1", 1, Some("A"), 10), 2))
            .await
            .unwrap();
        db.append(&on(call_row("kept", None, "k2", 2, None, 5), 2)).await.unwrap();
        let pi = |id: &str| handle(HarnessKind::Pi, id);
        assert_eq!(output_of(&db, "kept-child").await, 0, "the parent owns the shared call");
        assert_eq!(
            db.get_session(&pi("kept-child")).await.unwrap().unwrap().root,
            Some(pi("gone"))
        );

        db.forget_host(host(1)).await.unwrap();

        assert!(db.get_session(&pi("gone")).await.unwrap().is_none());
        let rows: Vec<_> = db.messages(&pi("gone")).try_collect().await.unwrap();
        assert!(rows.is_empty());
        assert_eq!(output_of(&db, "kept-child").await, 10, "the call moves to the claimant left");
        assert_eq!(output_of(&db, "kept").await, 5);
        let child = db.get_session(&pi("kept-child")).await.unwrap().unwrap();
        assert!(child.is_root(), "a group whose root went regroups");
        assert_eq!(search(&db, "x").await.len(), 2, "only the forgotten rows leave the index");

        // Replaying the host's records restores it.
        db.append(&on(call_row("gone", None, "g1", 0, Some("A"), 10), 1)).await.unwrap();
        assert_eq!(output_of(&db, "gone").await, 10);
        assert_eq!(output_of(&db, "kept-child").await, 0);
        let child = db.get_session(&pi("kept-child")).await.unwrap().unwrap();
        assert_eq!(child.root, Some(pi("gone")));
    }

    // --- grouping -------------------------------------------------------------------------------

    /// A row of session `id` with parent `parent`, at `seconds`, saying `text`. Like Claude
    /// Code's, an `agent-*` child is a subagent and any other a fork.
    fn tree_row(id: &str, parent: Option<&str>, seconds: i64, text: &str) -> Message {
        let mut m = message_in(&handle(HarnessKind::ClaudeCode, id), seconds, text);
        m.source_id = SourceId::from(format!("{id}-{seconds}"));
        m.parent = parent.map(|p| handle(HarnessKind::ClaudeCode, p));
        m.parent_kind = m.parent.as_ref().map(|_| {
            if id.starts_with("agent-") {
                ParentKind::Subagent
            } else {
                ParentKind::Fork
            }
        });
        m
    }

    /// Two trees and an orphan whose parent is never stored: `root` with a fork, a subagent
    /// and the fork's own subagent; `other` with a fork; `orphan` naming a missing `ghost`, with a
    /// child of its own. Every session's first row names its parent except `late`, which only
    /// learns it on its second row.
    fn forest() -> Vec<Message> {
        vec![
            tree_row("root", None, 0, "root words"),
            tree_row("fork", Some("root"), 10, "fork words"),
            tree_row("agent-a", Some("root"), 11, "subagent words"),
            tree_row("agent-b", Some("fork"), 12, "nested needle words"),
            tree_row("late", None, 13, "late words"),
            tree_row("late", Some("fork"), 14, "late words again"),
            tree_row("other", None, 20, "other words"),
            tree_row("other-fork", Some("other"), 21, "other fork words"),
            tree_row("orphan", Some("ghost"), 30, "orphan words"),
            tree_row("orphan-child", Some("orphan"), 31, "orphan child words"),
        ]
    }

    async fn roots_of(db: &AiSessionDatabase) -> Vec<(String, String)> {
        let mut roots: Vec<_> = db
            .list_sessions(&SessionFilter::default())
            .await
            .unwrap()
            .into_iter()
            .map(|s| (s.handle.session.to_string(), s.group().session.to_string()))
            .collect();
        roots.sort();
        roots
    }

    /// The root every session of [`forest`] groups under, sorted.
    fn forest_roots() -> Vec<(String, String)> {
        [
            ("agent-a", "root"),
            ("agent-b", "root"),
            ("fork", "root"),
            ("late", "root"),
            ("orphan", "orphan"),
            ("orphan-child", "orphan"),
            ("other", "other"),
            ("other-fork", "other"),
            ("root", "root"),
        ]
        .map(|(id, root)| (id.to_owned(), root.to_owned()))
        .to_vec()
    }

    /// Every session groups under its top-most stored ancestor whatever order its rows (and
    /// its ancestors') arrive in: children before parents, parents learned late.
    #[rstest]
    fn grouping_does_not_depend_on_arrival_order() {
        let shuffled =
            proptest::strategy::Strategy::prop_shuffle(proptest::strategy::Just(forest()));
        proptest::proptest!(|(rows in shuffled)| {
            let roots = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let db = AiSessionDatabase::in_memory().await.unwrap();
                    for m in &rows {
                        db.append(m).await.unwrap();
                    }
                    roots_of(&db).await
                });
            proptest::prop_assert_eq!(roots, forest_roots());
        });
    }

    /// The missing parent arriving at last adopts the group that waited for it.
    #[rstest]
    #[tokio::test]
    async fn a_late_parent_adopts_its_waiting_children() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        db.append(&tree_row("child", Some("parent"), 1, "x")).await.unwrap();
        db.append(&tree_row("grandchild", Some("child"), 2, "x")).await.unwrap();
        let child = db.get_session(&handle(HarnessKind::ClaudeCode, "child")).await.unwrap();
        assert!(child.unwrap().is_root(), "a session whose parent is not stored is a root");

        db.append(&tree_row("parent", Some("grandparent"), 0, "x")).await.unwrap();
        db.append(&tree_row("grandparent", None, 0, "x")).await.unwrap();
        let roots = roots_of(&db).await;
        assert!(roots.iter().all(|(_, root)| root == "grandparent"), "{roots:?}");
    }

    /// Sessions continued in other harnesses group under the session
    /// they continue, in whichever order their rows arrive (as a reprojection from the synced
    /// records replays them), and are its continuations.
    #[rstest]
    #[tokio::test]
    async fn continuations_in_other_harnesses_group_under_the_original(
        #[values(false, true)] reversed: bool,
    ) {
        let row = |harness, id: &str, parent: Option<(HarnessKind, &str)>, seconds| {
            let mut m = message_in(&handle(harness, id), seconds, "words");
            m.source_id = SourceId::from(format!("{id}-{seconds}"));
            m.parent = parent.map(|(h, p)| handle(h, p));
            m.parent_kind = m.parent.as_ref().map(|_| ParentKind::Continuation);
            m
        };
        let mut rows = vec![
            row(HarnessKind::Codex, "orig", None, 0),
            // The parent is named after a line naming nothing (Pi's header, Codex's
            // session_meta).
            row(HarnessKind::ClaudeCode, "in-claude", None, 10),
            row(HarnessKind::ClaudeCode, "in-claude", Some((HarnessKind::Codex, "orig")), 11),
            row(HarnessKind::Pi, "in-pi", Some((HarnessKind::ClaudeCode, "in-claude")), 20),
        ];
        if reversed {
            rows.reverse();
        }
        let db = AiSessionDatabase::in_memory().await.unwrap();
        for m in &rows {
            db.append(m).await.unwrap();
        }
        let original = handle(HarnessKind::Codex, "orig");
        for (harness, id) in [(HarnessKind::ClaudeCode, "in-claude"), (HarnessKind::Pi, "in-pi")] {
            let s = db.get_session(&handle(harness, id)).await.unwrap().unwrap();
            assert_eq!(s.group(), &original, "{id}");
            assert_eq!(s.parent_kind, Some(ParentKind::Continuation), "{id}");
        }
        let children: Vec<String> = db
            .children(&original)
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.handle.session.to_string())
            .collect();
        assert_eq!(children, ["in-pi", "in-claude"]);
    }

    /// A cycle of parent links (`a` → `b` → `c` → `a`, with `x` hanging off it) cannot loop, and
    /// has no top: it and what hangs off it group under its least member, whatever order its
    /// rows arrive in, and as a regroup of everything decides.
    #[rstest]
    #[tokio::test]
    async fn a_parent_cycle_groups_under_its_least_member(
        #[values([0, 1, 2, 3], [3, 2, 1, 0], [1, 3, 0, 2], [2, 0, 3, 1])] order: [usize; 4],
    ) {
        let rows = [
            tree_row("x", Some("a"), 0, "x"),
            tree_row("a", Some("b"), 1, "x"),
            tree_row("b", Some("c"), 2, "x"),
            tree_row("c", Some("a"), 3, "x"),
        ];
        let db = AiSessionDatabase::in_memory().await.unwrap();
        for i in order {
            db.append(&rows[i]).await.unwrap();
        }
        let expected: Vec<_> =
            ["a", "b", "c", "x"].map(|id| (id.to_owned(), "a".to_owned())).to_vec();
        assert_eq!(roots_of(&db).await, expected);

        db.write(|conn| AiSessionDatabase::regroup_all(conn)).await.unwrap();
        assert_eq!(roots_of(&db).await, expected);
    }

    /// `s000` ← `s001` ← … ← `s{n-1}`: a chain of parents `n` long.
    fn chain_ids(n: usize) -> Vec<(String, Option<String>)> {
        (0..n).map(|i| (format!("s{i:03}"), i.checked_sub(1).map(|p| format!("s{p:03}")))).collect()
    }

    /// However long a chain of forks, it is one group, whether placed as its rows arrive or
    /// regrouped all at once.
    #[rstest]
    #[tokio::test]
    async fn a_deep_chain_is_one_group() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        for (i, (id, parent)) in chain_ids(100).iter().enumerate() {
            let seconds = i64::try_from(i).unwrap();
            db.append(&tree_row(id, parent.as_deref(), seconds, "x")).await.unwrap();
        }
        let one_group = |roots: Vec<(String, String)>| roots.iter().all(|(_, r)| r == "s000");
        assert!(one_group(roots_of(&db).await));

        db.write(|conn| AiSessionDatabase::regroup_all(conn)).await.unwrap();
        assert!(one_group(roots_of(&db).await), "{:?}", roots_of(&db).await);
    }

    // --- copies ---------------------------------------------------------------------------------

    /// A line of Claude Code session `id`: its own uuid `source`, and for an assistant line the
    /// API message id `turn`, with the call's usage.
    fn claude_row(
        id: &str,
        parent: Option<&str>,
        source: &str,
        seconds: i64,
        turn: Option<&str>,
        output: u64,
    ) -> Message {
        let mut m = tree_row(id, parent, seconds, "words");
        m.source_id = SourceId::from(source.to_owned());
        if let Some(turn) = turn {
            m.role = Role::Assistant;
            m.turn_id = Some(turn.to_owned());
            m.usage = Some(Usage {
                input: Some(1),
                output: Some(output),
                cache_read: Some(0),
                cache_write: Some(0),
                reasoning: None,
            });
        }
        m
    }

    /// Sessions as `claude --resume <id> --fork-session` (or a `--resume` Claude Code turns into
    /// a fork) leave them. `resumed` starts with a copy of `original`'s lines (their uuids,
    /// timestamps and API message ids) under its own session id, naming `original` nowhere, then
    /// goes on; `original` goes on too. `twice` is a copy of `resumed` in turn. `agent-x` is a
    /// subagent of `resumed` and `branch` a `/branch` fork of `original`, both naming their
    /// parent, and `zeta` shares nothing.
    fn copies() -> Vec<Message> {
        let history = [
            ("u1", 0, None, 0),
            ("a1", 1, Some("msg_A"), 10),
            ("u2", 2, None, 0),
            ("a2", 3, Some("msg_B"), 20),
        ];
        let mut rows = Vec::new();
        for id in ["original", "resumed", "twice"] {
            for (source, seconds, turn, output) in history {
                rows.push(claude_row(id, None, source, seconds, turn, output));
            }
        }
        for id in ["resumed", "twice"] {
            rows.push(claude_row(id, None, "u3", 100, None, 0));
            rows.push(claude_row(id, None, "a3", 101, Some("msg_C"), 7));
        }
        rows.extend([
            claude_row("original", None, "a9", 50, Some("msg_D"), 5),
            claude_row("twice", None, "a4", 200, Some("msg_G"), 3),
            claude_row("agent-x", Some("resumed"), "x1", 102, Some("msg_E"), 2),
            claude_row("branch", Some("original"), "u1", 0, None, 0),
            claude_row("branch", Some("original"), "a1", 1, Some("msg_A"), 10),
            claude_row("branch", Some("original"), "b1", 60, Some("msg_F"), 4),
            claude_row("zeta", None, "z1", 0, Some("msg_Z"), 1),
        ]);
        rows
    }

    /// Every session's group, and the session it was found to be a copy of.
    async fn copy_links(db: &AiSessionDatabase) -> Vec<(String, String, Option<String>)> {
        let mut links: Vec<_> = db
            .list_sessions(&SessionFilter::default())
            .await
            .unwrap()
            .into_iter()
            .map(|s| {
                let copy_of = s.copy_of.as_ref().map(|c| c.session.to_string());
                (s.handle.session.to_string(), s.group().session.to_string(), copy_of)
            })
            .collect();
        links.sort();
        links
    }

    fn copies_links() -> Vec<(String, String, Option<String>)> {
        [
            ("agent-x", "original", None),
            ("branch", "original", None),
            ("original", "original", None),
            ("resumed", "original", Some("original")),
            ("twice", "original", Some("original")),
            ("zeta", "zeta", None),
        ]
        .map(|(id, root, copy_of)| (id.to_owned(), root.to_owned(), copy_of.map(str::to_owned)))
        .to_vec()
    }

    /// Each session's attributed output, from [`copies`].
    async fn copies_output(db: &AiSessionDatabase) -> Vec<(String, u64)> {
        let mut out = Vec::new();
        for s in db.list_sessions(&SessionFilter::default()).await.unwrap() {
            out.push((s.handle.session.to_string(), s.usage.output.unwrap()));
        }
        out.sort();
        out
    }

    /// A copy groups under the session it was copied from, which names it nowhere, whatever
    /// order the rows arrive in: copied lines before the original's, a start that moves
    /// earlier, a copy of a copy. Each shared call still counts once, with the group's root.
    #[rstest]
    fn copies_group_under_their_original_in_any_order() {
        let shuffled =
            proptest::strategy::Strategy::prop_shuffle(proptest::strategy::Just(copies()));
        proptest::proptest!(|(rows in shuffled)| {
            let (links, output) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let db = AiSessionDatabase::in_memory().await.unwrap();
                    for m in &rows {
                        db.append(m).await.unwrap();
                    }
                    (copy_links(&db).await, copies_output(&db).await)
                });
            proptest::prop_assert_eq!(links, copies_links());
            let expected: Vec<_> = [
                ("agent-x", 2),
                ("branch", 4),
                ("original", 35),
                ("resumed", 7),
                ("twice", 3),
                ("zeta", 1),
            ]
            .map(|(id, out)| (id.to_owned(), out))
            .to_vec();
            proptest::prop_assert_eq!(output, expected);
        });
    }

    /// An assistant row of `harness` session `id` holding model call `turn`.
    fn turn_row(harness: HarnessKind, id: &str, seconds: i64, turn: &str) -> Message {
        let mut m = message_in(&handle(harness, id), seconds, "words");
        m.source_id = SourceId::from(format!("{id}-{seconds}"));
        m.role = Role::Assistant;
        m.turn_id = Some(turn.to_owned());
        m
    }

    /// The turn ids of each harness's form: whether the harness gave it, so that two sessions
    /// holding it were copied one from the other, or capture derived it from the line's content,
    /// which unrelated sessions can share.
    fn turn_forms() -> Vec<(HarnessKind, &'static str, bool)> {
        vec![
            (HarnessKind::ClaudeCode, "msg_01ABC", true),
            (HarnessKind::Codex, "resp_0123abcd", true),
            (HarnessKind::Codex, "token_count:12000.0.40.0.12040", false),
            (HarnessKind::Codex, "token_count:2026-09-18T10:00:00.000Z:12000.0.40.0.12040", false),
            (HarnessKind::Codex, "thread:12000.0.40.0.12040", false),
            (HarnessKind::Pi, "entry:a1b2c3d4:2026-09-18T10:00:00.000Z", true),
            (HarnessKind::Pi, "line:message:2026-09-18T10:00:00.000Z:1758189600000:10:5::", false),
            (HarnessKind::Opencode, "1758189600000:anthropic/claude-sonnet-4", false),
            (HarnessKind::Opencode, "1758189600000:anthropic/claude#10/5/0/0/0", false),
        ]
    }

    /// Two parentless sessions holding one call are linked, the later a copy of the earlier,
    /// only when the harness gave the call its id.
    #[rstest]
    #[tokio::test]
    async fn only_a_harness_given_turn_id_links_copies() {
        for (harness, turn, links) in turn_forms() {
            let db = AiSessionDatabase::in_memory().await.unwrap();
            db.append(&turn_row(harness, "first", 0, turn)).await.unwrap();
            db.append(&turn_row(harness, "second", 10, turn)).await.unwrap();
            let second = db.get_session(&handle(harness, "second")).await.unwrap().unwrap();
            let expected = links.then(|| handle(harness, "first"));
            assert_eq!(second.copy_of, expected, "{harness:?} {turn}");
            assert_eq!(second.is_root(), !links, "{harness:?} {turn}");
        }
    }

    /// [`turn_row`] reporting `output` tokens, in a session naming `parent` (if any).
    fn usage_row(
        harness: HarnessKind,
        id: &str,
        parent: Option<&str>,
        seconds: i64,
        turn: &str,
        output: u64,
    ) -> Message {
        let mut m = turn_row(harness, id, seconds, turn);
        m.parent = parent.map(|p| handle(harness, p));
        m.usage = Some(Usage {
            input: Some(1),
            output: Some(output),
            cache_read: Some(0),
            cache_write: Some(0),
            reasoning: None,
        });
        m
    }

    async fn output_in(db: &AiSessionDatabase, harness: HarnessKind, id: &str) -> u64 {
        let session = db.get_session(&handle(harness, id)).await.unwrap().unwrap();
        session.usage.output.unwrap()
    }

    /// Two unrelated sessions holding one call count it once, with the earlier, only when the
    /// harness gave the call its id: one derived from content (two fresh Codex sessions sent the
    /// same first prompt report the same `token_count:` totals) is each session's own call.
    #[rstest]
    #[tokio::test]
    async fn only_a_harness_given_turn_id_shares_usage_across_unrelated_sessions() {
        for (harness, turn, shared) in turn_forms() {
            for reversed in [false, true] {
                let db = AiSessionDatabase::in_memory().await.unwrap();
                let mut rows = vec![
                    usage_row(harness, "first", None, 0, turn, 10),
                    usage_row(harness, "second", None, 10, turn, 7),
                ];
                if reversed {
                    rows.reverse();
                }
                for row in &rows {
                    db.append(row).await.unwrap();
                }
                let got = [
                    output_in(&db, harness, "first").await,
                    output_in(&db, harness, "second").await,
                ];
                let expected = if shared {
                    [10, 0]
                } else {
                    [10, 7]
                };
                assert_eq!(got, expected, "{harness:?} {turn} reversed={reversed}");
            }
        }
    }

    /// A row of session `id` holding no call, naming `parent` (if any).
    fn plain_row(harness: HarnessKind, id: &str, parent: Option<&str>, seconds: i64) -> Message {
        let mut m = message_in(&handle(harness, id), seconds, "words");
        m.parent = parent.map(|p| handle(harness, p));
        m
    }

    /// A content-derived call a fork copied from its parent (a Codex fork copies the parent's
    /// `token_count` lines) still counts once, with the parent, while an unrelated session
    /// holding the same id keeps its own, in any arrival order: also when a parent link arrives
    /// after the session's first row, or runs through a session holding no copy (`mid`).
    #[rstest]
    fn a_content_derived_call_counts_once_per_lineage() {
        let turn = "token_count:12000.0.40.0.12040";
        let rows = vec![
            usage_row(HarnessKind::Codex, "parent", None, 10, turn, 40),
            plain_row(HarnessKind::Codex, "fork", None, 21),
            usage_row(HarnessKind::Codex, "fork", Some("parent"), 20, turn, 40),
            plain_row(HarnessKind::Codex, "mid", None, 25),
            plain_row(HarnessKind::Codex, "mid", Some("fork"), 26),
            usage_row(HarnessKind::Codex, "forkfork", Some("mid"), 30, turn, 40),
            usage_row(HarnessKind::Codex, "stranger", None, 5, turn, 9),
        ];
        let shuffled = proptest::strategy::Strategy::prop_shuffle(proptest::strategy::Just(rows));
        proptest::proptest!(|(rows in shuffled)| {
            let totals = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let db = AiSessionDatabase::in_memory().await.unwrap();
                    for m in &rows {
                        db.append(m).await.unwrap();
                    }
                    let mut totals = Vec::new();
                    for id in ["parent", "fork", "forkfork", "stranger"] {
                        totals.push(output_in(&db, HarnessKind::Codex, id).await);
                    }
                    totals
                });
            proptest::prop_assert_eq!(totals, vec![40, 0, 0, 9]);
        });
    }

    /// Two sessions holding a content-derived call, `a` and `b` (under `c`), are unrelated and
    /// count it each, until `c`, which holds none, learns it was forked from `a`: then it is
    /// one call, counted once with `a`, whichever holder arrived first.
    #[rstest]
    #[tokio::test]
    async fn a_parent_learned_late_by_a_non_holder_joins_the_holders_counts(
        #[values(false, true)] reversed: bool,
    ) {
        let codex = HarnessKind::Codex;
        let turn = "token_count:12000.0.40.0.12040";
        let db = AiSessionDatabase::in_memory().await.unwrap();
        db.append(&plain_row(codex, "c", None, 15)).await.unwrap();
        let mut holders = [
            usage_row(codex, "a", None, 10, turn, 40),
            usage_row(codex, "b", Some("c"), 20, turn, 40),
        ];
        if reversed {
            holders.reverse();
        }
        for m in &holders {
            db.append(m).await.unwrap();
        }
        let mut got = Vec::new();
        for id in ["a", "b", "c"] {
            got.push(output_in(&db, codex, id).await);
        }
        assert_eq!(got, [40, 40, 0]);

        db.append(&plain_row(codex, "c", Some("a"), 16)).await.unwrap();
        let mut got = Vec::new();
        for id in ["a", "b", "c"] {
            got.push(output_in(&db, codex, id).await);
        }
        assert_eq!(got, [40, 0, 0]);
    }

    /// A parent cycle (`p` → `q` → `r` → `p`) holding no copy of a content-derived call has no
    /// top, but is one group: sessions forked from different members of it (`x` from `p`, `y`
    /// from `q`) count the call once, with the earlier, whatever order the rows arrive in.
    #[rstest]
    #[tokio::test]
    async fn holders_entering_a_parent_cycle_at_different_members_count_once(
        #[values([0, 1, 2, 3, 4], [4, 3, 2, 1, 0], [3, 0, 4, 1, 2], [1, 4, 0, 3, 2])] order: [usize;
            5],
    ) {
        let codex = HarnessKind::Codex;
        let turn = "token_count:12000.0.40.0.12040";
        let rows = [
            plain_row(codex, "p", Some("q"), 1),
            plain_row(codex, "q", Some("r"), 2),
            plain_row(codex, "r", Some("p"), 3),
            usage_row(codex, "x", Some("p"), 10, turn, 40),
            usage_row(codex, "y", Some("q"), 20, turn, 40),
        ];
        let db = AiSessionDatabase::in_memory().await.unwrap();
        for i in order {
            db.append(&rows[i]).await.unwrap();
        }
        let mut got = Vec::new();
        for id in ["x", "y"] {
            got.push(output_in(&db, codex, id).await);
        }
        assert_eq!(got, [40, 0]);
    }

    /// A Claude Code `--resume` copy holds the original's calls under their API message ids:
    /// each counts once, with the earliest holder, whichever arrives first.
    #[rstest]
    #[tokio::test]
    async fn a_resumed_copy_counts_shared_calls_once() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        for m in [
            claude_row("resumed", None, "a1", 1, Some("msg_A"), 10),
            claude_row("resumed", None, "a2", 5, Some("msg_B"), 3),
            claude_row("original", None, "a1", 1, Some("msg_A"), 10),
            claude_row("original", None, "u0", 0, None, 0),
        ] {
            db.append(&m).await.unwrap();
        }
        assert_eq!(output_in(&db, HarnessKind::ClaudeCode, "original").await, 10);
        assert_eq!(output_in(&db, HarnessKind::ClaudeCode, "resumed").await, 3);
    }

    /// One roots-only row for the lot, with the copies counted as its children and shown as
    /// forks (the copy's subagent is grouped under it too, but is no child a person carried on).
    #[rstest]
    #[tokio::test]
    async fn a_copy_is_listed_under_its_original() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        for m in copies() {
            db.append(&m).await.unwrap();
        }
        let groups: Vec<_> = db
            .list_sessions(&roots_only())
            .await
            .unwrap()
            .into_iter()
            .map(|s| (s.handle.session.to_string(), s.child_count))
            .collect();
        assert_eq!(groups, [("original".to_owned(), 3), ("zeta".to_owned(), 0)]);
        let resumed = db.get_session(&handle(HarnessKind::ClaudeCode, "resumed")).await.unwrap();
        assert_eq!(resumed.unwrap().inferred_parent_kind(), Some(ParentKind::Fork));
    }

    /// A copy that learns its parent after all groups by it, and its own copies find another
    /// original.
    #[rstest]
    #[tokio::test]
    async fn a_parent_learned_late_outranks_a_copy_link() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        // The copies take up from the original's second line, so start after it.
        db.append(&claude_row("original", None, "u1", 0, None, 0)).await.unwrap();
        db.append(&claude_row("original", None, "a1", 1, Some("msg_A"), 1)).await.unwrap();
        db.append(&claude_row("copy", None, "a1", 1, Some("msg_A"), 1)).await.unwrap();
        db.append(&claude_row("copy2", None, "a1", 1, Some("msg_A"), 1)).await.unwrap();
        db.append(&claude_row("other", None, "o1", 0, None, 0)).await.unwrap();
        assert!(
            copy_links(&db).await.iter().all(|(id, root, _)| id == "other" || root == "original")
        );

        db.append(&claude_row("original", Some("other"), "a2", 5, None, 0)).await.unwrap();

        let links = copy_links(&db).await;
        assert_eq!(
            links,
            [
                ("copy", "copy", None),
                ("copy2", "copy", Some("copy")),
                ("original", "other", None),
                ("other", "other", None),
            ]
            .map(|(id, root, copy_of): (&str, &str, Option<&str>)| {
                (id.to_owned(), root.to_owned(), copy_of.map(str::to_owned))
            })
        );
    }

    /// Forgetting the host that captured an original leaves its copies linked to the best
    /// original left.
    #[rstest]
    #[tokio::test]
    async fn forgetting_an_original_relinks_its_copies() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        for (id, n) in [("original", 1), ("resumed", 2), ("twice", 2)] {
            let mut m = claude_row(id, None, "a1", 0, Some("msg_A"), 1);
            m.host = Some(host(n));
            db.append(&m).await.unwrap();
        }
        db.forget_host(host(1)).await.unwrap();

        let links = copy_links(&db).await;
        assert_eq!(links, [
            ("resumed".to_owned(), "resumed".to_owned(), None),
            ("twice".to_owned(), "resumed".to_owned(), Some("resumed".to_owned())),
        ]);
    }

    fn roots_only() -> SessionFilter {
        SessionFilter {
            roots_only: true,
            ..SessionFilter::default()
        }
    }

    #[rstest]
    #[tokio::test]
    async fn roots_only_lists_each_group_once_with_its_size() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        for m in forest() {
            db.append(&m).await.unwrap();
        }
        let groups: Vec<_> = db
            .list_sessions(&roots_only())
            .await
            .unwrap()
            .into_iter()
            .map(|s| {
                assert!(s.is_root());
                (s.handle.session.to_string(), s.child_count, s.group_updated_at.unwrap())
            })
            .collect();
        let at = |seconds| Timestamp::UNIX_EPOCH + jiff::SignedDuration::from_secs(seconds);
        // Newest activity in the group first: `root`'s newest is `late`, at 14. Its size counts
        // `fork` and `late`, not the subagents grouped under it.
        assert_eq!(groups, [
            ("orphan".to_owned(), 1, at(31)),
            ("other".to_owned(), 1, at(21)),
            ("root".to_owned(), 2, at(14)),
        ]);
    }

    /// How capture recorded a child relates to its parent decides, whatever its harness or id: a
    /// Codex subagent is not counted in its root's group size, a Codex fork is, and so is a
    /// Claude Code child named like a subagent that is a fork.
    #[rstest]
    #[case::codex_subagent(HarnessKind::Codex, "t2", ParentKind::Subagent)]
    #[case::codex_fork(HarnessKind::Codex, "t2", ParentKind::Fork)]
    #[case::opencode_fork(HarnessKind::Opencode, "ses_2", ParentKind::Fork)]
    #[case::claude_fork(HarnessKind::ClaudeCode, "agent-z", ParentKind::Fork)]
    #[case::claude_subagent(HarnessKind::ClaudeCode, "sub", ParentKind::Subagent)]
    #[case::codex_continuation(HarnessKind::Codex, "t2", ParentKind::Continuation)]
    #[tokio::test]
    async fn a_recorded_parent_kind_decides_the_kind_and_the_group_size(
        #[case] harness: HarnessKind,
        #[case] child: &str,
        #[case] kind: ParentKind,
    ) {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        db.append(&message_in(&handle(harness, "root"), 0, "root words")).await.unwrap();
        let mut m = message_in(&handle(harness, child), 1, "child words");
        m.parent = Some(handle(harness, "root"));
        m.parent_kind = Some(kind);
        db.append(&m).await.unwrap();

        let stored = db.get_session(&handle(harness, child)).await.unwrap().unwrap();
        assert_eq!(stored.inferred_parent_kind(), Some(kind));
        let groups = db.list_sessions(&roots_only()).await.unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].child_count, u64::from(kind != ParentKind::Subagent));
    }

    /// Excluding subagents drops their matches, alone and grouped under their root, and keeps
    /// forks.
    #[rstest]
    #[case::flat(false)]
    #[case::roots_only(true)]
    #[tokio::test]
    async fn search_can_leave_out_subagents(#[case] roots_only: bool) {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let root = handle(HarnessKind::ClaudeCode, "root");
        db.append(&message_in(&root, 0, "root words")).await.unwrap();
        for (id, kind) in [
            ("sub", Some(ParentKind::Subagent)),
            ("unknown", None),
            ("fork", Some(ParentKind::Fork)),
        ] {
            let mut m = message_in(&handle(HarnessKind::ClaudeCode, id), 1, "shared keyword");
            m.parent = Some(root.clone());
            m.parent_kind = kind;
            db.append(&m).await.unwrap();
        }
        let found = |exclude_subagents| {
            let filter = SessionFilter {
                roots_only,
                exclude_subagents,
                ..SessionFilter::default()
            };
            db.search(SearchTerms::All(words("shared")), &filter, 0).try_collect::<Vec<_>>()
        };

        let all = found(false).await.unwrap();
        let without = found(true).await.unwrap();

        if roots_only {
            assert_eq!(all.len(), 1);
            assert_eq!(without.len(), 1);
            let matched = without[0].matched.as_ref().map(|m| m.handle.session.as_ref());
            assert_eq!(matched, Some("fork"), "the match is the fork's, not a subagent's");
        } else {
            assert_eq!(all.len(), 3);
            let ids: Vec<_> = without.iter().map(|m| m.session.handle.session.as_ref()).collect();
            assert_eq!(ids, ["fork"]);
        }
    }

    /// A child of a kind this build does not know (a newer build's) is grouped under its root
    /// but, like a subagent, not counted in its size.
    #[rstest]
    #[tokio::test]
    async fn a_child_of_unknown_kind_is_not_counted() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let root = handle(HarnessKind::Codex, "root");
        db.append(&message_in(&root, 0, "root words")).await.unwrap();
        let mut m = message_in(&handle(HarnessKind::Codex, "child"), 1, "child words");
        m.parent = Some(root.clone());
        db.append(&m).await.unwrap();

        let stored = db.get_session(&handle(HarnessKind::Codex, "child")).await.unwrap().unwrap();
        assert_eq!(stored.inferred_parent_kind(), None);
        assert_eq!(stored.root, Some(root));
        let groups = db.list_sessions(&roots_only()).await.unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].child_count, 0);
    }

    /// A match in a nested child is its root's, snippet included.
    #[rstest]
    #[tokio::test]
    async fn a_childs_match_counts_toward_its_root() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        for m in forest() {
            db.append(&m).await.unwrap();
        }
        let hits = search_with(&db, "needle", &roots_only(), 0).await;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session.handle, handle(HarnessKind::ClaudeCode, "root"));
        assert_eq!(hits[0].session.child_count, 2);
        assert!(marked(&hits[0].preview).contains("[needle]"));

        // Every session of a group matching counts once, as its root.
        let hits = search_with(&db, "words", &roots_only(), 0).await;
        assert_eq!(hits.len(), 3);
        let all = search(&db, "words").await;
        assert_eq!(all.len(), 9);
    }

    /// A root whose group matches only in a child names that child, with the matched message's
    /// place in it and the child's title highlighted; the root's title, which only shares a word
    /// with the query, is not highlighted as if it matched.
    #[rstest]
    #[tokio::test]
    async fn a_match_in_a_child_names_the_child() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let titled = |mut m: Message, title: &str| {
            m.session_title = Some(title.to_owned());
            m
        };
        for m in [
            titled(tree_row("root", None, 0, "root words"), "haystack plans"),
            titled(tree_row("fork", Some("root"), 10, "fork words"), "needle hunt"),
            titled(tree_row("fork", Some("root"), 11, "a haystack in the fork"), "needle hunt"),
        ] {
            db.append(&m).await.unwrap();
        }

        let hits = search_with(&db, "needle haystack", &roots_only(), 0).await;
        assert_eq!(hits.len(), 1);
        let hit = &hits[0];
        assert_eq!(hit.session.handle, handle(HarnessKind::ClaudeCode, "root"));
        let matched = hit.matched.as_ref().expect("the match is the child's");
        assert_eq!(matched.handle, handle(HarnessKind::ClaudeCode, "fork"));
        assert_eq!(marked(&matched.title), "[needle] hunt");
        assert_eq!(spans(&matched.title), [(0, 6)]);
        assert_eq!(marked(&hit.title), "haystack plans", "the root's title did not match");
        assert_eq!(hit.message_index, 1, "the message's place in the child");
        assert!(marked(&hit.preview).contains("[haystack]"));

        // Without grouping, the child is returned itself, and names nothing else.
        let hits = search_with(&db, "needle haystack", &SessionFilter::default(), 0).await;
        assert_eq!(hits[0].session.handle, handle(HarnessKind::ClaudeCode, "fork"));
        assert!(hits[0].matched.is_none());
        assert_eq!(hits[0].message_index, 1);
        assert_eq!(marked(&hits[0].title), "[needle] hunt");

        // With any term, the root's title holds one, so it is highlighted too.
        let hits: Vec<SessionMatch> = db
            .search(SearchTerms::Any(words("needle haystack")), &roots_only(), 0)
            .try_collect()
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(marked(&hits[0].title), "[haystack] plans");
        let matched = hits[0].matched.as_ref().expect("the match is the child's");
        assert_eq!(marked(&matched.title), "[needle] hunt");
    }

    /// Whether a title alone matches the query as the index would: every term, or any with
    /// [`SearchTerms::Any`], each as a prefix, or the last as a prefix while typing.
    #[rstest]
    #[case::every_term(SearchTerms::All(words("needle haystack")), "a haystack needle", true)]
    #[case::one_term_short(SearchTerms::All(words("needle haystack")), "haystack plans", false)]
    #[case::whole_word(SearchTerms::All(words("needle hay")), "needle haystack", false)]
    #[case::any_term(SearchTerms::Any(words("needle haystack")), "haystack plans", true)]
    #[case::any_prefix(SearchTerms::Any(words("nee hay")), "haystack plans", true)]
    #[case::typed_prefix(SearchTerms::Typed("needle hay".into()), "needle haystack", true)]
    #[case::no_term(SearchTerms::Any(words("needle haystack")), "other plans", false)]
    #[case::phrase(SearchTerms::All(vec!["haystack needle".into()]), "a haystack needle", true)]
    #[case::phrase_in_order(
        SearchTerms::All(vec!["needle haystack".into()]),
        "a haystack needle",
        false
    )]
    fn a_title_matches_the_query_alone(
        #[case] terms: SearchTerms,
        #[case] title: &str,
        #[case] expected: bool,
    ) {
        assert_eq!(QueryTerms::parse(&terms).matched_by(title), expected);
    }

    // --- filters --------------------------------------------------------------------------------

    fn filtered_row(id: &str, cwd: &str, branch: &str, model: &str, host_n: u128) -> Message {
        let mut m = message_in(&handle(HarnessKind::Codex, id), 0, "shared words");
        m.cwd = Some(std::path::PathBuf::from(cwd));
        m.git_branch = Some(branch.to_owned());
        m.model = Some(model.to_owned());
        m.host = Some(host(host_n));
        m
    }

    #[rstest]
    #[case::host(SessionFilter { host: Some(host(2)), ..SessionFilter::default() }, &["b"])]
    #[case::workspace_is_a_path_prefix(
        SessionFilter { workspace: Some("/work/atuin/".into()), ..SessionFilter::default() },
        &["a", "b"]
    )]
    #[case::root_workspace(
        SessionFilter { workspace: Some("/".into()), ..SessionFilter::default() },
        &["a", "b", "c", "d"]
    )]
    #[case::directory_is_exact(
        SessionFilter { directory: Some("/work/atuin".into()), ..SessionFilter::default() },
        &["a"]
    )]
    #[case::branch(SessionFilter { branch: Some("main".into()), ..SessionFilter::default() }, &["a", "c"])]
    #[case::model_substring_any_case(
        SessionFilter { model: Some("OPUS".into()), ..SessionFilter::default() },
        &["a", "d"]
    )]
    #[case::harness(harness_filter(HarnessKind::Pi), &[])]
    #[case::all_must_hold(
        SessionFilter {
            workspace: Some("/work/atuin".into()),
            branch: Some("main".into()),
            ..SessionFilter::default()
        },
        &["a"]
    )]
    #[tokio::test]
    async fn filters_select_sessions(#[case] filter: SessionFilter, #[case] expected: &[&str]) {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        for m in [
            filtered_row("a", "/work/atuin", "main", "claude-opus-4", 1),
            filtered_row("b", "/work/atuin/crates/x", "feat", "gpt-5", 2),
            // A sibling sharing the workspace's name as a string prefix is not under it.
            filtered_row("c", "/work/atuin2", "main", "gpt-5", 1),
            filtered_row("d", "/home/me", "dev", "opus", 1),
        ] {
            db.append(&m).await.unwrap();
        }

        let ids = |sessions: Vec<Session>| {
            let mut ids: Vec<_> = sessions.iter().map(|s| s.handle.session.to_string()).collect();
            ids.sort();
            ids
        };
        assert_eq!(ids(db.list_sessions(&filter).await.unwrap()), expected, "listing");
        let hits = search_with(&db, "shared", &filter, 0).await;
        assert_eq!(ids(hits.into_iter().map(|m| m.session).collect()), expected, "search");
    }

    /// A host filter, before the limit. Sessions with no recorded host (`e`) count only with
    /// [`SessionFilter::or_unrecorded`].
    #[rstest]
    #[case::one(2, false, 0, &["b"])]
    #[case::several_sessions(1, false, 0, &["a", "c"])]
    #[case::before_the_limit(3, false, 1, &["d"])]
    #[case::with_the_unrecorded(2, true, 0, &["b", "e"])]
    #[case::the_unrecorded_before_the_limit(1, true, 1, &["e"])]
    #[tokio::test]
    async fn a_host_filter_selects_sessions(
        #[case] only: u128,
        #[case] or_unrecorded: bool,
        #[case] limit: u32,
        #[case] expected: &[&str],
    ) {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let mut e = filtered_row("e", "/work/atuin", "main", "opus", 0);
        e.host = None;
        e.timestamp += jiff::SignedDuration::from_secs(1);
        for m in [
            filtered_row("a", "/work/atuin", "main", "opus", 1),
            filtered_row("b", "/work/atuin", "main", "opus", 2),
            filtered_row("c", "/work/atuin", "main", "opus", 1),
            filtered_row("d", "/work/atuin", "main", "opus", 3),
            e,
        ] {
            db.append(&m).await.unwrap();
        }
        let filter = SessionFilter {
            host: Some(host(only)),
            or_unrecorded,
            ..SessionFilter::default()
        };
        let sorted = |mut ids: Vec<String>| {
            ids.sort();
            ids
        };

        if limit == 0 {
            let listed = db.list_sessions(&filter).await.unwrap();
            let listed = listed.iter().map(|s| s.handle.session.to_string()).collect();
            assert_eq!(sorted(listed), expected, "listing");
        }
        for query in ["shared", ""] {
            let hits: Vec<SessionMatch> = db
                .search(SearchTerms::Typed(query.to_owned()), &filter, limit)
                .try_collect()
                .await
                .unwrap();
            let hits = hits.iter().map(|m| m.session.handle.session.to_string()).collect();
            assert_eq!(sorted(hits), expected, "search {query:?}");
        }
    }

    /// With roots only, a group passes when any of its sessions does, and shows as its root.
    #[rstest]
    #[tokio::test]
    async fn a_child_passing_the_filter_brings_its_root() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let mut root = tree_row("root", None, 0, "words");
        root.model = Some("claude-opus".to_owned());
        let mut agent = tree_row("agent-a", Some("root"), 1, "words");
        agent.model = Some("claude-haiku".to_owned());
        db.append(&root).await.unwrap();
        db.append(&agent).await.unwrap();

        let filter = SessionFilter {
            model: Some("haiku".to_owned()),
            roots_only: true,
            ..SessionFilter::default()
        };
        let listed = db.list_sessions(&filter).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].handle, handle(HarnessKind::ClaudeCode, "root"));
        assert_eq!(search_with(&db, "words", &filter, 0).await.len(), 1);
    }

    // --- lookups by id and group ----------------------------------------------------------------

    #[rstest]
    #[case::plain("ab", &["ab", "ab%c", "ab_c", "abc", "abxc"])]
    #[case::percent_is_literal("ab%", &["ab%c"])]
    #[case::underscore_is_literal("ab_", &["ab_c"])]
    #[case::exact("abc", &["abc"])]
    #[case::case_matters("AB", &["AB"])]
    #[case::nothing("abz", &[])]
    #[case::empty("", &["AB", "ab", "ab%c", "ab_c", "abc", "abxc", "ac", "é\u{10FFFF}x"])]
    #[case::the_last_code_point("é\u{10FFFF}", &["é\u{10FFFF}x"])]
    #[tokio::test]
    async fn an_id_prefix_is_not_a_pattern(#[case] prefix: &str, #[case] expected: &[&str]) {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let ids = ["ab", "ab%c", "ab_c", "abc", "abxc", "ac", "AB", "é\u{10FFFF}x"];
        for (i, id) in ids.into_iter().enumerate() {
            // Across harnesses: an id prefix doesn't say which.
            let harness = if i % 2 == 0 {
                HarnessKind::ClaudeCode
            } else {
                HarnessKind::Codex
            };
            db.append(&message_in(&handle(harness, id), 0, "words")).await.unwrap();
        }

        let mut found: Vec<String> = db
            .sessions_with_id_prefix(prefix)
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.handle.session.to_string())
            .collect();
        found.sort();
        assert_eq!(found, expected);
    }

    #[rstest]
    #[case::whole(32, 1)]
    #[case::past_the_timestamp(16, 1)]
    #[case::only_the_timestamp(12, 2)]
    #[case::odd_length(9, 2)]
    #[tokio::test]
    async fn an_atuin_id_or_its_prefix_finds_a_session(#[case] len: usize, #[case] found: usize) {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let wanted = handle(HarnessKind::ClaudeCode, "wanted");
        // The same start, so the ids share their timestamp digits (the first 12).
        let id = |n: u128| {
            AtuinSessionId::from(Uuid::from_u128(
                0x0199_6dc4_0800_7000_8000_0000_0000_0000 | n << 64,
            ))
        };
        for (session, n) in [(&wanted, 1), (&handle(HarnessKind::Pi, "other"), 2)] {
            let mut msg = message_in(session, 1_790_000_000, "words");
            msg.atuin_id = Some(id(n));
            db.append(&msg).await.unwrap();
        }

        let id = id(1);
        let sessions = db.sessions_with_id_prefix(&id.to_string()[..len]).await.unwrap();
        assert_eq!(sessions.len(), found);
        assert!(sessions.iter().any(|s| s.handle == wanted));
    }

    #[rstest]
    #[case::short(8, 1)]
    #[case::shortest(6, 1)]
    #[case::too_short(4, 0)]
    #[tokio::test]
    async fn the_end_of_an_atuin_id_finds_a_session(#[case] len: usize, #[case] found: usize) {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let wanted = handle(HarnessKind::ClaudeCode, "wanted");
        // The ids differ only in their last six digits, given in upper case.
        let id = |n: u128| {
            AtuinSessionId::from(Uuid::from_u128(0x0199_6dc4_0800_7000_8000_00ab_cd00_0000 | n))
        };
        for (session, n) in [(&wanted, 0x12_3456), (&handle(HarnessKind::Pi, "other"), 0x65_4321)] {
            let mut msg = message_in(session, 1_790_000_000, "words");
            msg.atuin_id = Some(id(n));
            db.append(&msg).await.unwrap();
        }

        let hex = id(0x12_3456).to_string().to_uppercase();
        let sessions = db.sessions_with_id_prefix(&hex[hex.len() - len..]).await.unwrap();
        assert_eq!(sessions.len(), found);
        assert!(sessions.iter().all(|s| s.handle == wanted));
    }

    #[rstest]
    #[tokio::test]
    async fn rows_disagreeing_on_the_id_settle_on_the_smaller(
        #[values(false, true)] reversed: bool,
    ) {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        let mut rows = [message_in(&session, 0, "one"), message_in(&session, 1, "two")];
        rows[0].atuin_id = Some(AtuinSessionId::from(Uuid::from_u128(2)));
        rows[1].atuin_id = Some(AtuinSessionId::from(Uuid::from_u128(1)));
        if reversed {
            rows.reverse();
        }
        for row in &rows {
            db.append(row).await.unwrap();
        }

        assert_eq!(
            db.get_session(&session).await.unwrap().unwrap().atuin_id,
            AtuinSessionId::from(Uuid::from_u128(1))
        );
    }

    #[rstest]
    #[tokio::test]
    async fn a_duplicate_row_settles_on_the_smaller_id() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let session = sample_handle();
        let mut row = message_in(&session, 0, "one");
        row.atuin_id = Some(AtuinSessionId::from(Uuid::from_u128(2)));
        db.append(&row).await.unwrap();
        row.id = RecordId(atuin_common::utils::uuid_v7());
        row.atuin_id = Some(AtuinSessionId::from(Uuid::from_u128(1)));

        assert!(matches!(db.append(&row).await.unwrap(), Appended::Duplicate));
        assert_eq!(
            db.get_session(&session).await.unwrap().unwrap().atuin_id,
            AtuinSessionId::from(Uuid::from_u128(1))
        );
    }

    /// Links stay (harness, native id): their atuin ids are looked up when read, so a child
    /// stored before its parent names the parent's id once the parent arrives.
    #[rstest]
    #[tokio::test]
    async fn links_resolve_to_atuin_ids_when_read() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let (root, child, grandchild) = (
            handle(HarnessKind::Codex, "root"),
            handle(HarnessKind::Codex, "child"),
            handle(HarnessKind::Codex, "grandchild"),
        );
        let id = |s: &HarnessSession| {
            let n = ["root", "child", "grandchild"].iter().position(|n| *n == s.session.as_ref());
            AtuinSessionId::from(Uuid::from_u128(n.unwrap() as u128 + 1))
        };
        let store = |session: &HarnessSession, parent: Option<&HarnessSession>, index| {
            let mut m = message_in(session, index, "words");
            m.parent = parent.cloned();
            m.atuin_id = Some(id(session));
            m
        };

        db.append(&store(&grandchild, Some(&child), 2)).await.unwrap();
        let alone = db.get_session(&grandchild).await.unwrap().unwrap();
        assert_eq!(
            (alone.parent_atuin_id, alone.root_atuin_id),
            (None, None),
            "parent not stored yet"
        );

        db.append(&store(&child, Some(&root), 1)).await.unwrap();
        db.append(&store(&root, None, 0)).await.unwrap();
        let (r, c, g) = (
            db.get_session(&root).await.unwrap().unwrap(),
            db.get_session(&child).await.unwrap().unwrap(),
            db.get_session(&grandchild).await.unwrap().unwrap(),
        );
        assert_eq!(
            (r.parent_atuin_id, r.root_atuin_id, &r.child_atuin_ids),
            (None, None, &vec![id(&child)])
        );
        assert_eq!(
            (c.parent_atuin_id, c.root_atuin_id, &c.child_atuin_ids),
            (Some(id(&root)), Some(id(&root)), &vec![id(&grandchild)])
        );
        assert_eq!(
            (g.parent_atuin_id, g.root_atuin_id, g.child_atuin_ids.is_empty()),
            (Some(id(&child)), Some(id(&root)), true)
        );

        // Lists resolve them the same way.
        let listed = db.list_sessions(&SessionFilter::default()).await.unwrap();
        let listed_child = listed.iter().find(|s| s.handle == child).unwrap();
        assert_eq!(listed_child, &c);
    }

    #[rstest]
    #[case::ascii("ab", Some("ac"))]
    #[case::empty("", None)]
    #[case::last_code_point("a\u{10FFFF}", Some("b"))]
    #[case::only_the_last_code_point("\u{10FFFF}", None)]
    #[case::skips_surrogates("\u{D7FF}", Some("\u{E000}"))]
    fn prefix_successors(#[case] prefix: &str, #[case] expected: Option<&str>) {
        assert_eq!(prefix_successor(prefix).as_deref(), expected);
    }

    #[rstest]
    #[tokio::test]
    async fn children_are_the_group_under_a_root() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        for m in forest() {
            db.append(&m).await.unwrap();
        }
        let children = |id: &'static str| {
            let db = db.clone();
            async move {
                db.children(&handle(HarnessKind::ClaudeCode, id))
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|s| s.handle.session.to_string())
                    .collect::<Vec<_>>()
            }
        };
        // Newest first, nested ones included, the root itself not.
        assert_eq!(children("root").await, ["late", "agent-b", "agent-a", "fork"]);
        assert_eq!(children("other").await, ["other-fork"]);
        // Only roots have groups.
        assert!(children("fork").await.is_empty());
        assert!(children("missing").await.is_empty());
    }

    // --- previews -------------------------------------------------------------------------------

    fn text(t: &str) -> Content {
        Content::Text(t.to_owned())
    }

    fn tool_use() -> Content {
        Content::ToolUse(ToolUse {
            id: ToolCallId::from("call".to_owned()),
            name: "bash".to_owned(),
            input: serde_json::json!({ "command": "ls" }),
        })
    }

    /// Break the stored content of `session`'s message at `index`, so reading it fails.
    async fn corrupt(db: &AiSessionDatabase, session: &HarnessSession, index: i64) {
        db::query(
            "UPDATE messages SET content = '', content_z = x'00' WHERE session = (SELECT id FROM \
             sessions WHERE session_id = ?) AND source_id = ?",
        )
        .bind(session.session.as_ref())
        .bind(format!("source-{index}"))
        .execute(db.db.pool())
        .await
        .unwrap();
    }

    #[rstest]
    #[tokio::test]
    async fn the_conversation_leaves_out_a_message_it_cant_decode_and_keeps_the_rest_in_place() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let s = sample_handle();
        let messages = [
            message_with(&s, 0, Role::User, vec![text("first prompt")]),
            message_with(&s, 1, Role::Assistant, vec![text("a reply")]),
            message_with(&s, 2, Role::User, vec![text("second prompt")]),
        ];
        for m in &messages {
            db.append(m).await.unwrap();
        }
        corrupt(&db, &s, 1).await;
        let conversation = db.conversation(&s).await.unwrap();
        let read: Vec<(u64, Role)> =
            conversation.messages.iter().map(|(i, r, _)| (*i, r.clone())).collect();
        // The broken reply is left out; the prompt after it keeps its place, as the search counts.
        assert_eq!(read, [(0, Role::User), (2, Role::User)]);
        assert_eq!(conversation.messages[1].2, vec![text("second prompt")]);
        // Counted as the session counts its messages: the broken one had something in it.
        assert_eq!(conversation.message_count, 3);
        let session = db.get_session(&s).await.unwrap().unwrap();
        assert_eq!(conversation.message_count, session.message_count);
    }

    #[rstest]
    #[tokio::test]
    async fn preview_parts_read_only_the_first_prompt_and_the_last_reply_with_text() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let s = sample_handle();
        let long = "a long reply ".repeat(COMPRESS_THRESHOLD);
        let messages = [
            message_with(&s, 0, Role::System, vec![text("system prompt")]),
            message_with(&s, 1, Role::User, vec![text("first prompt")]),
            message_with(&s, 2, Role::Assistant, vec![text("an early reply")]),
            message_with(&s, 3, Role::User, vec![text("second prompt")]),
            message_with(&s, 4, Role::Assistant, vec![text(&long), tool_use()]),
            // The tail: nothing to show.
            message_with(&s, 5, Role::Assistant, vec![tool_use()]),
            message_with(&s, 6, Role::Tool, vec![text("tool output")]),
            message_with(&s, 7, Role::Assistant, vec![Content::Reasoning("hmm".to_owned())]),
            message_with(&s, 8, Role::Assistant, vec![text("  \n "), tool_use()]),
            message_with(&s, 9, Role::Assistant, vec![Content::Error("overloaded".to_owned())]),
        ];
        for m in &messages {
            db.append(m).await.unwrap();
        }
        // Content the preview must not need: reading it would fail. Nor are the other messages'
        // roles read: these two aren't JSON.
        for index in [0, 2, 3, 6] {
            corrupt(&db, &s, index).await;
        }
        db::query("INSERT INTO interned (value) VALUES ('not json')")
            .execute(db.db.pool())
            .await
            .unwrap();
        for index in [0, 6] {
            db::query(
                "UPDATE messages SET role = (SELECT id FROM interned WHERE value = 'not json') \
                 WHERE session = (SELECT id FROM sessions WHERE session_id = ?) AND source_id = ?",
            )
            .bind(s.session.as_ref())
            .bind(format!("source-{index}"))
            .execute(db.db.pool())
            .await
            .unwrap();
        }

        let parts = db.preview_parts(&s).await.unwrap();
        assert_eq!(parts.first_user, Some(vec![text("first prompt")]));
        // Compressed, and with a tool call beside the text: the whole content, for the caller
        // to render.
        assert_eq!(parts.last_assistant, Some(vec![text(&long), tool_use()]));
    }

    /// Messages at the same time are in the order they were recorded (their ids'), and the walk
    /// back to a reply with text passes over the newer ones at that time, and only those.
    #[rstest]
    #[tokio::test]
    async fn preview_parts_order_messages_at_one_time_by_id() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let s = sample_handle();
        let at = |index, role, content, source: &str| {
            let mut m = message_with(&s, index, role, content);
            m.source_id = SourceId::from(source.to_owned());
            m
        };
        // Ids are UUIDv7s, so these are recorded in this order.
        for m in [
            at(1, Role::User, vec![text("the first prompt")], "a"),
            at(1, Role::User, vec![text("a later prompt, at the same time")], "b"),
            at(2, Role::Assistant, vec![text("an older reply")], "c"),
            at(3, Role::Assistant, vec![text("the reply")], "d"),
            at(3, Role::Assistant, vec![tool_use()], "e"),
            at(3, Role::Assistant, vec![Content::Reasoning("hmm".to_owned())], "f"),
        ] {
            db.append(&m).await.unwrap();
        }
        let parts = db.preview_parts(&s).await.unwrap();
        assert_eq!(parts.first_user, Some(vec![text("the first prompt")]));
        assert_eq!(parts.last_assistant, Some(vec![text("the reply")]));
    }

    /// The preview's queries walk the session's messages by time through the index, rather
    /// than scanning the table.
    #[rstest]
    #[tokio::test]
    async fn preview_parts_use_the_session_time_index() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        for sql in [
            "SELECT content, content_z FROM messages WHERE session = 1 AND role = (SELECT id FROM \
             interned WHERE value = '\"User\"') ORDER BY timestamp, id LIMIT 1",
            "SELECT timestamp, id, content, content_z FROM messages WHERE session = 1 AND role = \
             (SELECT id FROM interned WHERE value = '\"Assistant\"') AND (timestamp < 5 OR \
             (timestamp = 5 AND id < x'00')) ORDER BY timestamp DESC, id DESC LIMIT 1",
        ] {
            let plan: Vec<(i64, i64, i64, String)> =
                db::query_as(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {sql}")))
                    .fetch_all(db.db.pool())
                    .await
                    .unwrap();
            let plan: Vec<&str> = plan.iter().map(|(_, _, _, detail)| detail.as_str()).collect();
            assert!(
                plan.iter().any(|d| d.contains("USING INDEX messages_session_timestamp")),
                "{plan:?}"
            );
        }
    }

    /// A stored session comes back as its harness can write it out: every message, in
    /// transcript order, with what a transcript line needs, to resume in the directory given.
    #[rstest]
    #[tokio::test]
    async fn a_session_converts_to_one_to_rehydrate() {
        use std::path::PathBuf;

        use atuin_common::harnesstools::session::StopReason;

        let db = AiSessionDatabase::in_memory().await.unwrap();
        let s = sample_handle();
        let mut prompt = message_with(&s, 0, Role::User, vec![text("first prompt")]);
        prompt.cwd = Some(PathBuf::from("/remote/proj"));
        prompt.git_branch = Some("main".to_owned());
        let mut reply = message_with(&s, 1, Role::Assistant, vec![text("reply"), tool_use()]);
        reply.parent_source_id = Some(SourceId::from("source-0".to_owned()));
        reply.turn_id = Some("msg_1".to_owned());
        // The newest row's title is the session's.
        reply.session_title = Some("the title".to_owned());
        reply.session_title_source = Some(TitleSource::Named);
        reply.model = Some("claude-opus-5".to_owned());
        reply.stop_reason = Some(StopReason::ToolUse);
        reply.usage = Some(Usage {
            input: Some(3),
            output: Some(5),
            cache_read: Some(7),
            cache_write: Some(11),
            reasoning: Some(2),
        });
        // Stored out of order: the transcript's order is the timestamps'.
        db.append(&reply).await.unwrap();
        db.append(&prompt).await.unwrap();

        let here = PathBuf::from("/local/proj");
        let session = db.rehydrate_session(&s, here.clone()).await.unwrap().unwrap();
        assert_eq!(session.id, "ordered-session");
        assert_eq!(session.title.as_deref(), Some("the title"));
        assert_eq!(session.cwd, here);
        assert_eq!(session.original_cwd, Some(PathBuf::from("/remote/proj")));
        assert_eq!(session.git_branch.as_deref(), Some("main"));
        assert_eq!(session.started_at, prompt.timestamp);

        let ids: Vec<&str> = session.messages.iter().map(|m| m.source_id.as_str()).collect();
        assert_eq!(ids, ["source-0", "source-1"]);
        let m = &session.messages[1];
        assert_eq!(m.parent_source_id.as_deref(), Some("source-0"));
        assert_eq!((m.role.clone(), m.content.clone()), (Role::Assistant, reply.content.clone()));
        assert_eq!(m.turn_id.as_deref(), Some("msg_1"));
        assert_eq!(m.model.as_deref(), Some("claude-opus-5"));
        assert_eq!(m.stop_reason, Some(StopReason::ToolUse));
        assert_eq!(m.usage, reply.usage);
        assert_eq!(m.timestamp, reply.timestamp);
        assert_eq!(session.messages[0].cwd, Some(PathBuf::from("/remote/proj")));

        let missing = HarnessSession {
            harness: HarnessKind::Pi,
            session: NativeSessionId::from("nope".to_owned()),
        };
        assert!(db.rehydrate_session(&missing, here).await.unwrap().is_none());
    }

    /// A continuation from a machine whose clock is behind is stored before the rows it follows;
    /// the transcript still has it after them (see `rehydrate::parent_order`).
    #[rstest]
    #[tokio::test]
    async fn a_continuation_from_a_slow_clock_follows_its_parent() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let s = sample_handle();
        let prompt = message_with(&s, 10, Role::User, vec![text("first")]);
        let mut reply = message_with(&s, 11, Role::Assistant, vec![text("reply")]);
        reply.parent_source_id = Some(SourceId::from("source-10".to_owned()));
        let mut later_prompt = message_with(&s, 2, Role::User, vec![text("go on")]);
        later_prompt.parent_source_id = Some(SourceId::from("source-11".to_owned()));
        let mut later_reply = message_with(&s, 3, Role::Assistant, vec![text("went on")]);
        later_reply.parent_source_id = Some(SourceId::from("source-2".to_owned()));
        for m in [&prompt, &reply, &later_prompt, &later_reply] {
            db.append(m).await.unwrap();
        }

        let session = db.rehydrate_session(&s, "/local".into()).await.unwrap().unwrap();
        let ids: Vec<&str> = session.messages.iter().map(|m| m.source_id.as_str()).collect();
        assert_eq!(ids, ["source-10", "source-11", "source-2", "source-3"]);
    }

    #[rstest]
    #[tokio::test]
    async fn a_summary_is_reply_text() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let s = sample_handle();
        db.append(&message_with(&s, 0, Role::Assistant, vec![text("before")])).await.unwrap();
        let summary = vec![Content::Summary("compacted".to_owned())];
        db.append(&message_with(&s, 1, Role::Assistant, summary.clone())).await.unwrap();

        let parts = db.preview_parts(&s).await.unwrap();
        assert_eq!(parts.last_assistant, Some(summary));
        assert_eq!(parts.first_user, None, "no user message");
    }

    #[rstest]
    #[tokio::test]
    async fn preview_parts_without_a_reply_or_a_session() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let s = sample_handle();
        // The first user message is the first prompt, even without text.
        db.append(&message_with(&s, 0, Role::User, vec![tool_use()])).await.unwrap();
        db.append(&message_with(&s, 1, Role::Assistant, vec![tool_use()])).await.unwrap();
        db.append(&message_with(&s, 2, Role::User, vec![text("second")])).await.unwrap();

        let parts = db.preview_parts(&s).await.unwrap();
        assert_eq!(parts.first_user, Some(vec![tool_use()]));
        assert_eq!(parts.last_assistant, None);

        let missing = handle(HarnessKind::Codex, "missing");
        assert_eq!(db.preview_parts(&missing).await.unwrap(), super::PreviewParts::default());
    }

    // --- schema ---------------------------------------------------------------------------------

    /// [`SCHEMA_VERSION`] is the newest migration's version.
    #[rstest]
    fn the_schema_version_is_the_newest_migration() {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ai_session/migrations");
        let newest = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|entry| {
                let name = entry.unwrap().file_name().into_string().unwrap();
                name.split('_').next()?.parse::<i64>().ok()
            })
            .max();
        assert_eq!(newest, Some(SCHEMA_VERSION));
    }

    // --- read-only open -------------------------------------------------------------------------

    #[fixture]
    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[rstest]
    #[tokio::test]
    async fn a_read_only_open_reads_beside_the_writer(dir: tempfile::TempDir) {
        let path = dir.path().join("sidecar.db");
        let writer = AiSessionDatabase::open(&path).await.unwrap();
        writer.append(&message_in(&sample_handle(), 0, "first words")).await.unwrap();

        let reader = AiSessionDatabase::open_read_only(&path).await.unwrap();
        assert_eq!(reader.list_sessions(&SessionFilter::default()).await.unwrap().len(), 1);

        // The writer keeps writing, and the reader sees it.
        writer.append(&message_in(&sample_handle(), 1, "second words")).await.unwrap();
        assert_eq!(search(&reader, "second").await.len(), 1);

        assert!(
            reader.append(&message_in(&sample_handle(), 2, "x")).await.is_err(),
            "a read-only sidecar refuses writes"
        );
    }

    #[rstest]
    #[tokio::test]
    async fn a_read_only_open_never_creates_the_file(dir: tempfile::TempDir) {
        let path = dir.path().join("missing.db");
        assert!(matches!(AiSessionDatabase::open_read_only(&path).await, Err(DbError::Open(_))));
        assert!(!path.exists());
    }

    #[rstest]
    #[case::uninitialized(None)]
    #[case::outdated(Some(SCHEMA_VERSION - 1))]
    #[case::unknown(Some(99))]
    #[tokio::test]
    async fn a_read_only_open_refuses_another_schema(
        dir: tempfile::TempDir,
        #[case] version: Option<i64>,
    ) {
        let path = dir.path().join("sidecar.db");
        {
            let db = Sqlite::builder(path.as_os_str()).open().await.unwrap();
            if let Some(version) = version {
                #[allow(clippy::disallowed_macros)]
                sqlx::migrate!("./src/ai_session/migrations").run(db.pool()).await.unwrap();
                // One migration row, claiming `version`.
                db::query("DELETE FROM _sqlx_migrations WHERE version > 1")
                    .execute(db.pool())
                    .await
                    .unwrap();
                db::query("UPDATE _sqlx_migrations SET version = ?")
                    .bind(version)
                    .execute(db.pool())
                    .await
                    .unwrap();
            }
            db.close().await;
        }

        let err = AiSessionDatabase::open_read_only(&path).await.expect_err("must refuse");
        match version {
            None => assert!(matches!(err, DbError::Uninitialized {
                expected: SCHEMA_VERSION
            })),
            Some(99) => assert!(matches!(err, DbError::UnknownSchema { found: 99, .. })),
            Some(found) => {
                assert!(matches!(err, DbError::OutdatedSchema { found: f, .. } if f == found));
            }
        }
        // Each says what to do about it, which always involves the daemon.
        assert!(err.to_string().contains("atuin daemon"), "{err}");
    }

    // --- sidecars from other builds -------------------------------------------------------------

    /// A sidecar another build migrated past this one: this build's migration, then others it
    /// does not know.
    async fn dev_build_sidecar(path: &Path) {
        let db = Sqlite::builder(path.as_os_str()).open().await.unwrap();
        #[allow(clippy::disallowed_macros)]
        sqlx::migrate!("./src/ai_session/migrations").run(db.pool()).await.unwrap();
        for (version, description) in
            [(SCHEMA_VERSION + 1, "a newer table"), (SCHEMA_VERSION + 2, "another")]
        {
            db::query(
                "INSERT INTO _sqlx_migrations (version, description, success, checksum, \
                 execution_time) VALUES (?, ?, 1, x'00', 0)",
            )
            .bind(version)
            .bind(description)
            .execute(db.pool())
            .await
            .unwrap();
        }
        db::query(
            "INSERT INTO sessions (harness, session_id, atuin_id, started_at, updated_at) VALUES \
             (1, 'old', x'00', 0, 0)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        db.close().await;
    }

    /// A sidecar another build migrated fails to open, left as it is, with an error saying how to
    /// start it over.
    #[rstest]
    #[tokio::test]
    async fn a_sidecar_from_another_build_is_refused(dir: tempfile::TempDir) {
        let path = dir.path().join("sidecar.db");
        dev_build_sidecar(&path).await;

        let err = AiSessionDatabase::open(&path).await.expect_err("must refuse");
        assert!(matches!(err, DbError::IncompatibleSchema { .. }), "{err}");
        let message = err.to_string();
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert!(message.contains("delete"), "{message}");

        let reader =
            Sqlite::builder(path.as_os_str()).access(Access::ReadOnly).open().await.unwrap();
        let sessions: i64 = db::query_scalar("SELECT count(*) FROM sessions")
            .fetch_one(reader.pool())
            .await
            .unwrap();
        assert_eq!(sessions, 1, "the sidecar was touched");
    }

    /// A newer build's sidecar is left alone: that build owns it, and this one reports it.
    #[rstest]
    #[tokio::test]
    async fn a_newer_builds_sidecar_is_kept(dir: tempfile::TempDir) {
        let path = dir.path().join("sidecar.db");
        {
            let db = AiSessionDatabase::open(&path).await.unwrap();
            db.append(&message_in(&sample_handle(), 0, "kept")).await.unwrap();
            db::query(
                "INSERT INTO _sqlx_migrations (version, description, success, checksum, \
                 execution_time) VALUES (99, 'future', 1, x'00', 0)",
            )
            .execute(db.db.pool())
            .await
            .unwrap();
            db.db.close().await;
        }

        let err = AiSessionDatabase::open(&path).await.expect_err("must refuse");
        assert!(matches!(err, DbError::IncompatibleSchema { .. }), "{err}");
        let reader =
            Sqlite::builder(path.as_os_str()).access(Access::ReadOnly).open().await.unwrap();
        let sessions: i64 = db::query_scalar("SELECT count(*) FROM sessions")
            .fetch_one(reader.pool())
            .await
            .unwrap();
        assert_eq!(sessions, 1);
    }

    /// A timestamp past the years a date can name, appended or stored, is held to the range
    /// rather than failing every read that meets it.
    #[rstest]
    #[case::appended(Timestamp::MAX, None)]
    #[case::stored_late(Timestamp::UNIX_EPOCH, Some(i64::MAX))]
    #[case::stored_early(Timestamp::UNIX_EPOCH, Some(i64::MIN))]
    #[tokio::test]
    async fn an_out_of_range_timestamp_reads_as_the_nearest_in_range(
        #[case] timestamp: Timestamp,
        #[case] stored: Option<i64>,
    ) {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let mut odd = message_in(&sample_handle(), 0, "odd");
        odd.timestamp = timestamp;
        db.append(&odd).await.unwrap();
        db.append(&three_sessions_oldest_first()[0]).await.unwrap();
        if let Some(stored) = stored {
            db::query("UPDATE messages SET timestamp = ?1 WHERE source_id = 'source-0'")
                .bind(stored)
                .execute(db.db.pool())
                .await
                .unwrap();
            db::query("UPDATE sessions SET started_at = ?1, updated_at = ?1")
                .bind(stored)
                .execute(db.db.pool())
                .await
                .unwrap();
        }

        let sessions = db.list_sessions(&SessionFilter::default()).await.unwrap();
        assert_eq!(sessions.len(), 2);
        let messages: Vec<_> = db.messages(&sample_handle()).try_collect().await.unwrap();
        let read = messages[0].timestamp;
        assert!((Message::EARLIEST..=Message::LATEST).contains(&read), "{read}");
        let found: Vec<_> = db
            .search(SearchTerms::All(words("odd")), &SessionFilter::default(), 0)
            .try_collect()
            .await
            .unwrap();
        assert_eq!(found.len(), 1);
    }

    /// Usage counts past any model call's are stored held to a bound, so a session's totals never
    /// overflow.
    #[rstest]
    #[tokio::test]
    async fn huge_usage_never_breaks_a_sessions_totals() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let s = sample_handle();
        for i in 0..3 {
            let mut m = message_in(&s, i, "reply");
            m.turn_id = Some(format!("msg_{i}"));
            m.usage = Some(Usage {
                input: Some(u64::MAX),
                output: Some(u64::MAX),
                cache_read: Some(u64::MAX),
                cache_write: Some(u64::MAX),
                reasoning: Some(u64::MAX),
            });
            db.append(&m).await.unwrap();
        }
        let session = db.get_session(&s).await.unwrap().unwrap();
        assert_eq!(session.usage.input, Some(3 << 40));
        assert_eq!(db.list_sessions(&SessionFilter::default()).await.unwrap().len(), 1);
    }
}
