use std::ffi::CStr;
use std::path::{Path, PathBuf};
use std::str::Utf8Error;
use std::sync::Arc;
use std::time::Duration;

use sqlx::sqlite::{LockedSqliteHandle, SqlitePool};
use thiserror::Error;
use tracing::warn;

use crate::sync::EagerFutureCell;

/// How long startup metadata queries retry when SQLite reports a transient lock error.
const LOCK_RETRY_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Debug, Error)]
pub enum VersionError {
    #[error("failed to parse the sqlite version: {0}")]
    Parsing(#[from] semver::Error),
    #[error("failed to query the sqlite version: {0}")]
    Query(#[from] sqlx::Error),
}

#[derive(Debug, Clone, Error)]
pub enum SqlitePathError {
    #[error("the path reported by sqlite is NULL.")]
    NullPath,

    #[error("the path reported by sqlite is not a utf8 path")]
    NonUtf8Path(#[from] Utf8Error),

    #[error("failed to acquire a connection to query the sqlite path: {0}")]
    Acquire(#[from] Arc<sqlx::Error>),
}

/// Metadata which is queried on startup, and never again.
#[derive(Debug, Clone)]
pub struct Info {
    // Info returned by FFI calls.
    ffi_info: FfiInfo,

    /// The version of the currently active database.
    ///
    /// Note that the error is behind an Arc. Annoyingly, [`VersionError`] cannot be [`Clone`], so
    /// we have to wrap it in an [`Arc`]. It's the cold path anyways.
    pub version: Result<semver::Version, Arc<VersionError>>,
}

/// Data which can only be queried through raw FFI cals.
#[derive(Debug, Clone)]
struct FfiInfo {
    variable_number_limit: Option<usize>,
    wal_path: Result<PathBuf, SqlitePathError>,
}

impl FfiInfo {
    async fn query(pool: &SqlitePool) -> Self {
        // Connections can fail transiently during operations such as migrations when SQLite
        // returns `SQLITE_BUSY` or `SQLITE_LOCKED`.
        let mut conn = match super::retry_when_locked(LOCK_RETRY_TIMEOUT, || pool.acquire()).await {
            Ok(conn) => conn,
            Err(err) => return Self::unavailable(err),
        };

        let mut handle = match conn.lock_handle().await {
            Ok(handle) => handle,
            Err(err) => return Self::unavailable(err),
        };

        let vnl = Self::query_variable_number_limit(&mut handle);
        let wal_path = Self::query_wal_path(&mut handle);

        drop(handle);

        Self {
            variable_number_limit: vnl,
            wal_path,
        }
    }

    fn unavailable(err: sqlx::Error) -> Self {
        Self {
            variable_number_limit: None,
            wal_path: Err(SqlitePathError::Acquire(Arc::new(err))),
        }
    }

    fn query_variable_number_limit(handle: &mut LockedSqliteHandle<'_>) -> Option<usize> {
        let raw_handle = handle.as_raw_handle();

        // SAFETY: `raw_handle` is a valid sqlite3 handle from the locked connection; the call
        // only reads a configured limit and does not retain the pointer.
        #[allow(unsafe_code, reason = "FFI call to read SQLITE_LIMIT_VARIABLE_NUMBER")]
        let limit = unsafe {
            libsqlite3_sys::sqlite3_limit(
                raw_handle.as_ptr(),
                libsqlite3_sys::SQLITE_LIMIT_VARIABLE_NUMBER,
                -1,
            )
        };

        match usize::try_from(limit) {
            Ok(l) => Some(l),
            Err(err) => {
                warn!(
                    "failed to convert {limit} to a number to compute bind param count: {err}. \
                     performance could be degraded."
                );
                None
            }
        }
    }

    fn query_wal_path(handle: &mut LockedSqliteHandle<'_>) -> Result<PathBuf, SqlitePathError> {
        // SAFETY: `handle` is a valid, locked sqlite3 connection; the returned pointer is checked
        // for null before it is used.
        #[allow(unsafe_code)]
        let db_filename = unsafe {
            libsqlite3_sys::sqlite3_db_filename(handle.as_raw_handle().as_ptr(), c"main".as_ptr())
        };

        if db_filename.is_null() {
            return Err(SqlitePathError::NullPath);
        }

        // Worth noting here that you have to be careful -- sqlite docs explicitly specify that the
        // path you give this function **must** be the return pointer coming from
        // `sqlite3_db_filename`.
        // SAFETY: `db_filename` is the exact pointer returned by `sqlite3_db_filename`, which is
        // what `sqlite3_filename_wal` requires.
        #[allow(unsafe_code)]
        let wal_filename = unsafe { libsqlite3_sys::sqlite3_filename_wal(db_filename) };

        if wal_filename.is_null() {
            return Err(SqlitePathError::NullPath);
        }

        // SAFETY: `wal_filename` is non-null (checked above) and points to a NUL-terminated string
        // owned by sqlite that outlives this borrow.
        #[allow(unsafe_code)]
        let file_cstr = unsafe { CStr::from_ptr(wal_filename).to_bytes() };

        Ok(PathBuf::from(std::str::from_utf8(file_cstr)?))
    }
}

impl Info {
    /// Old versions of sqlite supported up to 999 params.
    ///
    /// This is used as a fallback in case our query fails.
    const MAX_BIND_PARAMS_FALLBACK: usize = 999;

    /// # Panics
    ///
    /// Panics if there is no active [`tokio::runtime::Handle`].
    #[must_use]
    pub fn new_eager_future(pool: SqlitePool) -> EagerFutureCell<Self> {
        EagerFutureCell::new(
            async move {
                // Please note that `query_variable_number_limit` will take a lock on the database
                // pool, meaning that all connections will have to wait. We definitely want to do
                // that last and parallelize the rest.

                // First we do the things that do not need the whole connection lock.
                let version = Self::query_version(&pool).await.map_err(Arc::new);

                // Finally, we do the things that need that nasty lock.
                let ffi_info = FfiInfo::query(&pool).await;

                Self { ffi_info, version }
            },
            &tokio::runtime::Handle::current(),
        )
    }

    async fn query_version(pool: &SqlitePool) -> Result<semver::Version, VersionError> {
        let str: String = super::retry_when_locked(LOCK_RETRY_TIMEOUT, || {
            crate::db::query_scalar("SELECT sqlite_version()").fetch_one(pool)
        })
        .await?;
        Ok(semver::Version::parse(&str)?)
    }

    /// Get the maximum number of `?` binds a SQL query can have.
    #[must_use]
    pub fn variable_number_limit(&self) -> usize {
        self.ffi_info.variable_number_limit.unwrap_or(Self::MAX_BIND_PARAMS_FALLBACK)
    }

    /// Get the path to the WAL database.
    pub fn wal_path(&self) -> Result<&Path, SqlitePathError> {
        self.ffi_info.wal_path.as_deref().map_err(Clone::clone)
    }
}

/// Returns whether SQLite opened the `main` database on `pool` in read-only mode.
pub(super) async fn is_main_read_only(pool: &SqlitePool) -> Result<bool, sqlx::Error> {
    let mut conn = super::retry_when_locked(LOCK_RETRY_TIMEOUT, || pool.acquire()).await?;
    let mut handle = conn.lock_handle().await?;

    // SAFETY: `handle` is a valid, locked sqlite3 connection and `c"main"` is a NUL-terminated
    // static string; `sqlite3_db_readonly` reads pager flags without retaining any pointer.
    #[allow(unsafe_code, reason = "FFI call to check whether SQLite opened main read-only")]
    let readonly = unsafe {
        libsqlite3_sys::sqlite3_db_readonly(handle.as_raw_handle().as_ptr(), c"main".as_ptr())
    };

    Ok(readonly == 1)
}

#[cfg(test)]
mod tests {
    use rstest::{fixture, rstest};
    use sqlx::Sqlite;

    use super::*;
    use crate::db::sqlite::Sqlite as CommonSqlite;

    #[fixture]
    async fn memory() -> CommonSqlite {
        CommonSqlite::builder_in_memory().open().await.unwrap()
    }

    /// In-memory databases run in shared-cache mode, where a schema change in flight on one
    /// connection (e.g. a migration) makes every other connection fail with
    /// `SQLITE_LOCKED_SHAREDCACHE` instead of waiting. The version query must ride that out.
    #[rstest]
    #[tokio::test]
    async fn query_version_waits_out_a_schema_lock(#[future] memory: CommonSqlite) {
        let sqlite = memory.await;
        let mut tx = sqlite.pool().begin().await.unwrap();
        crate::db::query::<Sqlite>("create table held (x integer)")
            .execute(&mut *tx)
            .await
            .unwrap();

        let release = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            tx.commit().await.unwrap();
        });

        let version = Info::query_version(sqlite.pool()).await;
        release.await.unwrap();

        version.unwrap();
    }
}
