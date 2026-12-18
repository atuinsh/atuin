//! Migrations of a SQLite database that several processes open.
//!
//! sqlx's migrator reads which migrations a database has applied, and then applies the rest.
//! Postgres and MySQL lock the migrator for that whole time, but SQLite gives sqlx nothing to lock.
//! Two processes that open a database at once could then both apply its next migration. The second
//! process would fail once the first commits, because the migration had already changed the schema.
//! Every process here takes a lock file in the database's directory before it applies anything, so
//! the second process waits, and then finds the migration applied.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sqlx::migrate::{MigrateError, Migrator};
use sqlx::sqlite::SqlitePool;
use sqlx::{AssertSqlSafe, Row as _};

use super::quote_ident;
use crate::db::{query, query_scalar};
use crate::futures::Backoff;

/// The name of the lock file that the migrations of every database in a directory share.
///
/// The name doesn't depend on any database's name, so a database that is built under a temporary
/// name and then renamed leaves no lock file of its own behind.
const LOCK_FILE_NAME: &str = "atuin-migrations.lock";

/// How often a process that waits for another process's migration checks the lock again.
const LOCK_POLL: Backoff = Backoff::Exponential {
    initial: Duration::from_millis(10),
    max: Duration::from_millis(250),
    factor: NonZeroU32::new(2).unwrap(),
};

/// Brings the database that `pool` opens up to date with `migrator`.
///
/// Processes apply the migrations of the databases in one directory one at a time. A process that
/// opens the database during another process's migration waits for that migration to finish.
pub(in crate::db) async fn migrate(
    pool: &SqlitePool,
    migrator: &Migrator,
) -> Result<(), MigrateError> {
    // A current database needs no lock. Most opens find their database current, and a lock file
    // can't be created in a read-only directory.
    if is_current(pool, migrator).await {
        return Ok(());
    }
    let _lock = MigrationLock::acquire(pool).await;
    migrator.run(pool).await
}

/// Whether the database that `pool` opens has applied exactly the migrations of `migrator`.
///
/// Returns `false` when the database has no record of its migrations, or when the record can't be
/// read, so that [`Migrator::run`] creates the record or reports what is wrong with it.
async fn is_current(pool: &SqlitePool, migrator: &Migrator) -> bool {
    let sql = format!(
        "SELECT version, checksum, success FROM {} ORDER BY version",
        quote_ident(&migrator.table_name)
    );
    let Ok(rows) = query(AssertSqlSafe(sql)).fetch_all(pool).await else {
        return false;
    };

    let mut wanted = migrator.iter().filter(|migration| migration.migration_type.is_up_migration());
    for row in &rows {
        let Some(migration) = wanted.next() else {
            return false;
        };
        let (Ok(version), Ok(checksum), Ok(success)) = (
            row.try_get::<i64, _>("version"),
            row.try_get::<&[u8], _>("checksum"),
            row.try_get::<bool, _>("success"),
        ) else {
            return false;
        };
        if version != migration.version || checksum != &*migration.checksum || !success {
            return false;
        }
    }
    wanted.next().is_none()
}

/// The exclusive lock on the migrations of the databases in one directory.
///
/// The lock is released when this is dropped.
struct MigrationLock {
    _file: File,
}

impl MigrationLock {
    /// Waits for the lock on the migrations of the databases in the directory of the database that
    /// `pool` opens.
    ///
    /// Returns `None` for a database that has no file, such as an in-memory database, and for a
    /// lock that can't be taken, for example in a read-only directory. The migrations then run
    /// without the lock.
    async fn acquire(pool: &SqlitePool) -> Option<Self> {
        let path = lock_file_path(pool).await?;
        let file = match open_lock_file(&path) {
            Ok(file) => file,
            Err(err) => {
                tracing::debug!(%err, path = %path.display(), "migrating without the migration lock");
                return None;
            }
        };

        let mut delays = LOCK_POLL.delays();
        let mut waited = false;
        loop {
            match file.try_lock() {
                Ok(()) => return Some(Self { _file: file }),
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(err)) => {
                    tracing::warn!(
                        %err,
                        path = %path.display(),
                        "migrating without the migration lock"
                    );
                    return None;
                }
            }
            if !waited {
                tracing::info!(
                    path = %path.display(),
                    "waiting for another process to finish migrating the database"
                );
                waited = true;
            }
            tokio::time::sleep(delays.next_delay()).await;
        }
    }
}

/// The path of the lock file for the database that `pool` opens, or `None` if the database has no
/// file.
async fn lock_file_path(pool: &SqlitePool) -> Option<PathBuf> {
    let file: String = query_scalar("SELECT file FROM pragma_database_list WHERE name = 'main'")
        .fetch_one(pool)
        .await
        .ok()?;
    if file.is_empty() {
        return None;
    }
    let mut path = PathBuf::from(file);
    if !path.pop() {
        return None;
    }
    path.push(LOCK_FILE_NAME);
    Some(path)
}

fn open_lock_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::time::Duration;

    use rstest::{fixture, rstest};
    use sqlx::migrate::{MigrateError, Migration, MigrationType, Migrator};
    use sqlx::{AssertSqlSafe, SqlSafeStr as _};
    use tempfile::TempDir;

    use super::{LOCK_FILE_NAME, migrate};
    use crate::db::query_scalar;
    use crate::db::sqlite::Sqlite;

    /// A migration that creates `table`.
    fn creates(version: i64, table: &str) -> Migration {
        Migration::new(
            version,
            Cow::Owned(format!("create {table}")),
            MigrationType::Simple,
            AssertSqlSafe(format!("CREATE TABLE {table} (n INTEGER);")).into_sql_str(),
            false,
        )
    }

    /// A migration that creates and fills a table, and so holds the write lock for a while.
    fn slow(version: i64) -> Migration {
        Migration::new(
            version,
            Cow::Borrowed("slow"),
            MigrationType::Simple,
            AssertSqlSafe(
                "CREATE TABLE slow (n INTEGER);
                 WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 2000000)
                 INSERT INTO slow SELECT x FROM c;",
            )
            .into_sql_str(),
            false,
        )
    }

    fn migrator(migrations: impl IntoIterator<Item = Migration>) -> Migrator {
        Migrator::with_migrations(migrations.into_iter().collect())
    }

    #[fixture]
    fn dir() -> TempDir {
        tempfile::tempdir().unwrap()
    }

    async fn open(dir: &TempDir) -> Sqlite {
        Sqlite::builder(dir.path().join("test.db").as_os_str()).open().await.unwrap()
    }

    /// Two processes that find the same migration pending both open the database, and the
    /// migration runs once.
    #[rstest]
    #[tokio::test]
    async fn concurrent_opens_apply_a_pending_migration_once(dir: TempDir) {
        let first = open(&dir).await;
        let second = open(&dir).await;
        migrate(first.pool(), &migrator([creates(1, "base")])).await.unwrap();

        let upgrade = migrator([creates(1, "base"), slow(2)]);
        let (a, b) =
            tokio::join!(migrate(first.pool(), &upgrade), migrate(second.pool(), &upgrade));
        a.unwrap();
        b.unwrap();

        let applied: i64 = query_scalar("SELECT count(version) FROM _sqlx_migrations")
            .fetch_one(first.pool())
            .await
            .unwrap();
        assert_eq!(applied, 2);
        let rows: i64 =
            query_scalar("SELECT count(n) FROM slow").fetch_one(first.pool()).await.unwrap();
        assert_eq!(rows, 2_000_000);
    }

    /// A current database opens without waiting for a migration lock that another process holds.
    #[rstest]
    #[tokio::test]
    async fn a_current_database_ignores_the_migration_lock(dir: TempDir) {
        let db = open(&dir).await;
        let migrations = migrator([creates(1, "base")]);
        migrate(db.pool(), &migrations).await.unwrap();

        let held = std::fs::File::open(dir.path().join(LOCK_FILE_NAME)).unwrap();
        held.lock().unwrap();

        tokio::time::timeout(Duration::from_secs(5), migrate(db.pool(), &migrations))
            .await
            .expect("waited for the lock")
            .unwrap();
    }

    /// A database that this build's migrations don't describe fails to migrate, as sqlx reports.
    #[rstest]
    #[case::unknown_migration(
        migrator([creates(1, "base")]),
        |err: &MigrateError| matches!(err, MigrateError::VersionMissing(2)),
    )]
    #[case::changed_migration(
        migrator([creates(1, "other"), creates(2, "more")]),
        |err: &MigrateError| matches!(err, MigrateError::VersionMismatch(1)),
    )]
    #[tokio::test]
    async fn a_database_from_another_build_fails(
        dir: TempDir,
        #[case] build: Migrator,
        #[case] expected: fn(&MigrateError) -> bool,
    ) {
        let db = open(&dir).await;
        migrate(db.pool(), &migrator([creates(1, "base"), creates(2, "more")])).await.unwrap();

        let err = migrate(db.pool(), &build).await.expect_err("migrated a foreign database");
        assert!(expected(&err), "{err:?}");
    }
}
