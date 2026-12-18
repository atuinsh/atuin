//! Sqlite-related utilities.

mod builder;
mod compactor;
mod files;
pub mod fts;
mod info;
mod migrate;
pub mod observe;

use std::ffi::OsStr;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::str::FromStr as _;
use std::time::Duration;

pub use builder::{Access, Journaling, PageSize, SqliteBuilder};
use compactor::Compactor;
pub use files::{move_database_into, remove_database_files};
pub use info::{Info, VersionError};
pub(super) use migrate::migrate;
use sqlx::Row as _;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions, SqliteRow};
use thiserror::Error;

use crate::futures::Backoff;
use crate::path::AbsPath;
use crate::sync::EagerFutureCell;

/// SQLite (extended) result codes that indicate transient lock contention and
/// are therefore worth retrying, as opposed to a terminal failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransientResultCode {
    Busy,
    Locked,
    BusyRecovery,
    LockedSharedCache,
    BusySnapshot,
    LockedVtab,
    BusyTimeout,
}

impl TransientResultCode {
    /// Classify a SQLite result code (as `sqlx` reports it, i.e. the decimal extended code) into a
    /// transient variant, or `None` if it is not one.
    #[must_use]
    pub fn from_code(code: &str) -> Option<Self> {
        Some(match code {
            "5" => Self::Busy,
            "6" => Self::Locked,
            "261" => Self::BusyRecovery,
            "262" => Self::LockedSharedCache,
            "517" => Self::BusySnapshot,
            "518" => Self::LockedVtab,
            "773" => Self::BusyTimeout,
            _ => return None,
        })
    }

    /// Classify the result code carried by `e`, or `None` if `e` is not a transient database error.
    #[must_use]
    pub fn from_error(e: &sqlx::Error) -> Option<Self> {
        Self::from_code(&e.as_database_error()?.code()?)
    }
}

/// Reads `column` of `row` as a UUID that is stored as hyphenated `TEXT`.
pub fn parse_uuid_column(row: &SqliteRow, column: &'static str) -> sqlx::Result<uuid::Uuid> {
    // sqlx decodes `Uuid` from blobs, so the column is read as a string and parsed.
    let raw: &str = row.try_get(column)?;
    uuid::Uuid::from_str(raw).map_err(|source| sqlx::Error::ColumnDecode {
        index: column.to_owned(),
        source: Box::new(source),
    })
}

/// Returns an SQLite URI that opens the database file at `path` read-only.
///
/// Returns `None` if `path` isn't valid Unicode on a platform whose paths must be Unicode.
#[must_use]
pub fn read_only_uri(path: &AbsPath) -> Option<String> {
    use std::fmt::Write as _;

    #[cfg(unix)]
    let bytes = {
        use std::os::unix::ffi::OsStrExt as _;
        path.as_os_str().as_bytes()
    };
    #[cfg(not(unix))]
    let bytes = path.as_os_str().to_str()?.as_bytes();

    let mut uri = String::with_capacity(bytes.len() + 16);
    uri.push_str("file:");
    // A Windows path such as `C:\dir` needs a slash before its drive letter.
    if !bytes.starts_with(b"/") {
        uri.push('/');
    }
    for &byte in bytes {
        match byte {
            b'\\' if cfg!(windows) => uri.push('/'),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => {
                uri.push(char::from(byte));
            }
            _ => {
                let _ = write!(uri, "%{byte:02X}");
            }
        }
    }
    uri.push_str("?mode=ro");
    Some(uri)
}

/// Quotes `ident` as an SQLite identifier, doubling any `` ` `` inside it.
#[must_use]
pub fn quote_ident(ident: &str) -> String {
    format!("`{}`", ident.replace('`', "``"))
}

/// An atuin-specific wrapper around Sqlite.
///
/// This has atuin-specific utilities.
#[derive(Debug, Clone)]
pub struct Sqlite {
    pool: SqlitePool,

    /// Sqlite has a limit on the total number of parameters you can bind in a single query.
    ///
    /// This value represents that.
    info: EagerFutureCell<Info>,

    /// A periodic task which compacts the WAL if necessary.
    compactor: Compactor,

    /// Whether this handle was opened in read-only mode.
    read_only: bool,
}

#[derive(Debug, Error)]
pub enum SqliteOpenOrCreateError {
    #[error("the given path is a dangling symlink")]
    BadSymlink(PathBuf),

    #[error("failed to create directory for sqlite database: {0}")]
    FailedToCreateDir(std::io::Error),

    #[error("failed to parse connection options: {0}")]
    ConenctOptionsParsing(sqlx::Error),

    #[error("failed to create the sqlite pool: {0}")]
    PoolCreateError(sqlx::Error),

    #[error("failed to restrict permissions on the sqlite database: {0}")]
    FailedToSetPermissions(std::io::Error),
}

impl Sqlite {
    // TODO(markovejnovic): Modify this to accept the `SqliteDbUrl` type. The change is large at
    // this moment, since it would change settings contracts, etc, which I'd like to avoid for now.
    #[must_use]
    pub fn builder(uri: &OsStr) -> SqliteBuilder<'_> {
        SqliteBuilder::new(uri)
    }

    #[must_use]
    pub fn builder_in_memory() -> SqliteBuilder<'static> {
        SqliteBuilder::memory()
    }

    async fn connect(
        opts: SqliteConnectOptions,
        timeout: Duration,
    ) -> Result<Self, SqliteOpenOrCreateError> {
        let pool =
            create_pool(opts, timeout).await.map_err(SqliteOpenOrCreateError::PoolCreateError)?;

        let read_only = info::is_main_read_only(&pool)
            .await
            .map_err(SqliteOpenOrCreateError::PoolCreateError)?;

        Ok(Self {
            info: Info::new_eager_future(pool.clone()),
            pool,
            compactor: Compactor::inactive(),
            read_only,
        })
    }

    /// Get the pool of this structure.
    #[must_use]
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Returns whether this database handle was opened in read-only mode.
    #[must_use]
    pub const fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Get metadata on the database.
    #[must_use]
    pub async fn info(&self) -> Info {
        self.info.get().await
    }

    /// Close every connection to the database, and wait until they are closed.
    pub async fn close(&self) {
        self.pool.close().await;
        self.compactor.stop().await;
    }
}

/// Creates a pool of connections to the database that `opts` names.
///
/// Retries for up to `timeout` if another connection is holding a lock that the pool's first
/// connection needs.
async fn create_pool(opts: SqliteConnectOptions, timeout: Duration) -> sqlx::Result<SqlitePool> {
    let pool = SqlitePoolOptions::new().acquire_timeout(timeout).connect_lazy_with(opts);
    // A new connection sets the journal mode, so the new connection switches a database that is in
    // another mode. The switch can need a lock that another connection is holding. SQLite then
    // fails the switch at once, because waiting for the lock could deadlock.
    let conn = retry_when_locked(timeout, || pool.acquire()).await?;
    drop(conn);
    Ok(pool)
}

/// Runs `operation` and retries for up to `timeout` when SQLite reports a transient lock error.
///
/// The first attempt runs to completion, and retries run within the portion of `timeout` that
/// remains after the first attempt finishes.
async fn retry_when_locked<T, F, Fut>(timeout: Duration, mut operation: F) -> sqlx::Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = sqlx::Result<T>>,
{
    const BACKOFF: Backoff = Backoff::Exponential {
        initial: Duration::from_millis(10),
        max: Duration::from_millis(200),
        factor: NonZeroU32::new(2).unwrap(),
    };

    let started = tokio::time::Instant::now();
    let mut last_err = match operation().await {
        Err(err) if TransientResultCode::from_error(&err).is_some() => err,
        result => return result,
    };

    let Some(remaining) =
        timeout.checked_sub(started.elapsed()).filter(|remaining| !remaining.is_zero())
    else {
        return Err(last_err);
    };

    let mut delays = BACKOFF.delays();
    match tokio::time::timeout(remaining, async {
        loop {
            tokio::time::sleep(delays.next_delay()).await;
            match operation().await {
                Err(err) if TransientResultCode::from_error(&err).is_some() => last_err = err,
                result => return result,
            }
        }
    })
    .await
    {
        Ok(result) => result,
        Err(_) => Err(last_err),
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::error::Error as StdError;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use pretty_assertions::assert_eq;
    use rstest::{fixture, rstest};
    use sqlx::AssertSqlSafe;
    use thiserror::Error;

    use super::{
        Access, Journaling, Sqlite, SqliteOpenOrCreateError, TransientResultCode, quote_ident,
        retry_when_locked,
    };
    use crate::db::{query, query_scalar};

    #[fixture]
    async fn sqlite() -> Sqlite {
        Sqlite::builder_in_memory().open().await.unwrap()
    }

    #[rstest]
    #[tokio::test]
    async fn is_read_only_reflects_access_mode() {
        let memory = Sqlite::builder_in_memory().open().await.unwrap();
        assert!(!memory.is_read_only());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");

        let read_write = Sqlite::builder(path.as_os_str()).open().await.unwrap();
        assert!(!read_write.is_read_only());

        let read_only =
            Sqlite::builder(path.as_os_str()).access(Access::ReadOnly).open().await.unwrap();
        assert!(read_only.is_read_only());
    }

    #[rstest]
    #[case::backtick("a`b")]
    #[case::double_quote("a\"b")]
    #[case::statement_breakout("x`; DROP TABLE t; --")]
    #[tokio::test]
    async fn quote_ident_round_trips(#[future(awt)] sqlite: Sqlite, #[case] name: &str) {
        let sql = format!("CREATE TABLE t ({} INTEGER)", quote_ident(name));
        query::<sqlx::Sqlite>(AssertSqlSafe(sql)).execute(sqlite.pool()).await.unwrap();

        let columns: Vec<String> =
            query_scalar::<sqlx::Sqlite, String>("SELECT name FROM pragma_table_info('t')")
                .fetch_all(sqlite.pool())
                .await
                .unwrap();
        assert_eq!(columns, [name]);
    }

    #[rstest]
    #[tokio::test]
    async fn quote_ident_misspelled_column_is_an_error(#[future(awt)] sqlite: Sqlite) {
        query::<sqlx::Sqlite>("CREATE TABLE t (id INTEGER)").execute(sqlite.pool()).await.unwrap();

        let sql = format!("SELECT {} FROM t", quote_ident("idd"));
        let err =
            query::<sqlx::Sqlite>(AssertSqlSafe(sql)).execute(sqlite.pool()).await.unwrap_err();
        assert!(err.to_string().contains("no such column"), "{err}");
    }

    /// A database attached by its read-only URI is the file that its path names, even with
    /// characters that URIs reserve, and the attached database refuses writes.
    #[rstest]
    #[case::plain("plain.db")]
    #[case::reserved("a ?#%&=b.db")]
    #[case::unicode("ü.db")]
    #[tokio::test]
    async fn read_only_uri_attaches_the_file_read_only(
        #[future(awt)] sqlite: Sqlite,
        #[case] name: &str,
    ) {
        let dir = tempfile::tempdir().unwrap();
        // sqlx would read the reserved characters of `name` as options, so the file is created
        // under a plain name and then renamed.
        let created = dir.path().join("created.db");
        let writer = Sqlite::builder(created.as_os_str())
            .journal(Some(super::Journaling::Delete))
            .open()
            .await
            .unwrap();
        query::<sqlx::Sqlite>("CREATE TABLE t (x INTEGER)").execute(writer.pool()).await.unwrap();
        writer.pool().close().await;
        let path = crate::path::AbsPathBuf::from_current_dir(dir.path().join(name)).unwrap();
        std::fs::rename(&created, &path).unwrap();

        let mut conn = sqlite.pool().acquire().await.unwrap();
        query::<sqlx::Sqlite>("ATTACH DATABASE ?1 AS other")
            .bind(super::read_only_uri(&path).unwrap())
            .execute(&mut *conn)
            .await
            .unwrap();
        let tables: i64 =
            query_scalar::<sqlx::Sqlite, i64>("SELECT count(*) FROM other.sqlite_master")
                .fetch_one(&mut *conn)
                .await
                .unwrap();
        assert_eq!(tables, 1);
        let write =
            query::<sqlx::Sqlite>("INSERT INTO other.t VALUES (1)").execute(&mut *conn).await;
        assert!(write.unwrap_err().to_string().contains("readonly"));
    }

    /// A temporary database in `DELETE` journal mode with an open `IMMEDIATE` write transaction.
    struct LockedDeleteDb {
        conn: sqlx::pool::PoolConnection<sqlx::Sqlite>,
        _writer: Sqlite,
        path: PathBuf,
        _dir: tempfile::TempDir,
    }

    #[fixture]
    async fn locked_delete_db() -> LockedDeleteDb {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let writer = Sqlite::builder(path.as_os_str())
            .journal(Some(Journaling::Delete))
            .open()
            .await
            .unwrap();
        let mut conn = writer.pool().acquire().await.unwrap();
        query::<sqlx::Sqlite>("CREATE TABLE t (x INTEGER)").execute(&mut *conn).await.unwrap();
        query::<sqlx::Sqlite>("BEGIN IMMEDIATE").execute(&mut *conn).await.unwrap();
        LockedDeleteDb {
            conn,
            _writer: writer,
            path,
            _dir: dir,
        }
    }

    #[derive(Debug, Error)]
    #[error("fake sqlite error {0}")]
    struct FakeDbError(&'static str);

    impl sqlx::error::DatabaseError for FakeDbError {
        fn message(&self) -> &str {
            self.0
        }

        fn code(&self) -> Option<Cow<'_, str>> {
            Some(Cow::Borrowed(self.0))
        }

        fn as_error(&self) -> &(dyn StdError + Send + Sync + 'static) {
            self
        }

        fn as_error_mut(&mut self) -> &mut (dyn StdError + Send + Sync + 'static) {
            self
        }

        fn into_error(self: Box<Self>) -> Box<dyn StdError + Send + Sync + 'static> {
            self
        }

        fn kind(&self) -> sqlx::error::ErrorKind {
            sqlx::error::ErrorKind::Other
        }
    }

    /// An open that is switching a database into WAL mode waits until another connection's write
    /// transaction ends.
    #[rstest]
    #[tokio::test]
    async fn open_waits_for_a_write_transaction_to_switch_into_wal(
        #[future(awt)] mut locked_delete_db: LockedDeleteDb,
    ) {
        let mut open = std::pin::pin!(Sqlite::builder(locked_delete_db.path.as_os_str()).open());
        let early = tokio::time::timeout(Duration::from_millis(200), &mut open).await;
        assert!(early.is_err(), "the open finished during the write transaction: {early:?}");
        query::<sqlx::Sqlite>("COMMIT").execute(&mut *locked_delete_db.conn).await.unwrap();

        let journal_mode = query_scalar::<sqlx::Sqlite, String>("PRAGMA journal_mode")
            .fetch_one(open.await.unwrap().pool())
            .await
            .unwrap();
        assert_eq!(journal_mode, "wal");
    }

    /// An open that is switching a database into WAL mode fails with the SQLite lock error when the
    /// blocking transaction outlasts the open's timeout.
    #[rstest]
    #[tokio::test]
    async fn open_fails_after_timeout_when_write_transaction_persists(
        #[future(awt)] locked_delete_db: LockedDeleteDb,
    ) {
        let err = Sqlite::builder(locked_delete_db.path.as_os_str())
            .timeout(Duration::from_millis(80))
            .open()
            .await
            .unwrap_err();
        let SqliteOpenOrCreateError::PoolCreateError(sqlx_err) = err else {
            panic!("expected PoolCreateError, got {err:?}");
        };
        assert!(
            TransientResultCode::from_error(&sqlx_err).is_some(),
            "expected transient lock error, got {sqlx_err:?}"
        );
    }

    /// A non-transient open failure returns at once with the underlying error.
    #[rstest]
    #[tokio::test]
    async fn open_returns_non_transient_error_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.db");

        let started = tokio::time::Instant::now();
        let err = Sqlite::builder(missing.as_os_str())
            .access(Access::ReadOnly)
            .timeout(Duration::from_secs(5))
            .open()
            .await
            .unwrap_err();
        assert!(
            matches!(err, SqliteOpenOrCreateError::PoolCreateError(_)),
            "expected PoolCreateError, got {err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "non-transient failure waited too long: {:?}",
            started.elapsed()
        );
    }

    /// Retries share the remaining timeout after the first attempt finishes.
    #[rstest]
    #[case::attempt_shorter_than_timeout(
        Duration::from_secs(4),
        Duration::from_secs(5),
        Duration::from_secs(5),
        2
    )]
    #[case::attempt_longer_than_timeout(
        Duration::from_secs(6),
        Duration::from_secs(5),
        Duration::from_secs(6),
        1
    )]
    #[tokio::test(start_paused = true)]
    async fn retry_when_locked_bounds_total_time_to_timeout(
        #[case] attempt_duration: Duration,
        #[case] timeout: Duration,
        #[case] expected_elapsed: Duration,
        #[case] expected_attempts: usize,
    ) {
        let attempts = AtomicUsize::new(0);
        let started = tokio::time::Instant::now();

        let err = retry_when_locked::<(), _, _>(timeout, || {
            attempts.fetch_add(1, Ordering::SeqCst);
            async move {
                tokio::time::sleep(attempt_duration).await;
                Err(sqlx::Error::Database(Box::new(FakeDbError("5"))))
            }
        })
        .await
        .unwrap_err();

        assert_eq!(TransientResultCode::from_error(&err), Some(TransientResultCode::Busy));
        assert_eq!(started.elapsed(), expected_elapsed);
        assert_eq!(attempts.load(Ordering::SeqCst), expected_attempts);
    }
}
