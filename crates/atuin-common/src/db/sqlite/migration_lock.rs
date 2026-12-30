//! Keeping processes that open a SQLite database at the same time from racing its migrations.
//!
//! sqlx's own migration lock does nothing on SQLite. Without another lock, each process reads which
//! migrations are applied before any process has applied one, so they all apply the same one, and
//! all but one process fail.
//!
//! The lock is on a file beside the database. A transaction around the migrations can't replace it,
//! because SQLite refuses to run a `VACUUM` migration in one. Locking the database file itself could
//! corrupt the database: closing any handle to that file drops the locks that SQLite holds on it.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use sqlx::AssertSqlSafe;
use sqlx::migrate::{MigrateError, Migrator};
use sqlx::sqlite::{SqliteConnection, SqlitePool};
use thiserror::Error;
use tracing::warn;

use crate::db;
use crate::fs::lock::{LockError, LockMode, LockOptions};

/// How long to wait for another process to finish migrating. A shell hook can be the one waiting,
/// but migrating a large history takes seconds, and a process that gives up loses its command.
const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Error)]
#[error(
    "another process has been migrating this database for over {timeout:?} (it holds {})",
    .path.display()
)]
struct StillMigrating {
    path: PathBuf,
    timeout: Duration,
}

/// Wait until no other process is migrating the database of `pool`, and keep others from doing so
/// until the returned file is dropped.
///
/// Returns `None` if nothing in `migrator` is pending, if the database is in memory, or if its
/// storage doesn't take a lock file.
pub async fn lock(pool: &SqlitePool, migrator: &Migrator) -> Result<Option<File>, MigrateError> {
    lock_within(pool, migrator, TIMEOUT).await
}

async fn lock_within(
    pool: &SqlitePool,
    migrator: &Migrator,
    timeout: Duration,
) -> Result<Option<File>, MigrateError> {
    let path = {
        let mut conn = pool.acquire().await?;
        if !has_pending(&mut conn, migrator).await {
            return Ok(None);
        }
        lock_path(&mut conn).await?
    };
    let Some(path) = path else {
        return Ok(None);
    };

    let options = LockOptions {
        create: true,
        mode: LockMode::Exclusive,
    };
    match options.wait(&path, timeout).await {
        Ok(file) => Ok(Some(file)),
        Err(LockError::Timeout) => {
            let err = io::Error::new(io::ErrorKind::TimedOut, StillMigrating { path, timeout });
            Err(MigrateError::Execute(sqlx::Error::Io(err)))
        }
        // The database can still take the migrations, or say better why it can't.
        Err(
            err @ (LockError::CreateDir(_)
            | LockError::Open(_)
            | LockError::Lock(_)
            | LockError::WouldBlock),
        ) => {
            warn!(
                ?err,
                ?path,
                "could not lock the database's migrations; migrating without a lock"
            );
            Ok(None)
        }
    }
}

/// Whether the database lacks a migration of `migrator`, as far as can be told: a database whose
/// applied migrations can't be read counts as lacking one, which leaves the error to the migrator.
async fn has_pending(conn: &mut SqliteConnection, migrator: &Migrator) -> bool {
    let sql = format!("SELECT version FROM {}", migrator.table_name);
    let applied: HashSet<i64> = match db::query_scalar(AssertSqlSafe(sql)).fetch_all(conn).await {
        Ok(versions) => versions.into_iter().collect(),
        Err(_) => return true,
    };
    migrator.iter().any(|migration| !applied.contains(&migration.version))
}

/// The lock file of the database, or `None` for an in-memory one.
///
/// SQLite reports the file with symlinks resolved, so every name of a database leads to one lock.
async fn lock_path(conn: &mut SqliteConnection) -> Result<Option<PathBuf>, sqlx::Error> {
    let file: Option<String> =
        db::query_scalar("SELECT file FROM pragma_database_list WHERE name = 'main'")
            .fetch_one(conn)
            .await?;
    Ok(file.filter(|file| !file.is_empty()).map(|file| {
        let mut path = OsString::from(file);
        path.push("-migrate.lock");
        path.into()
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rstest::{fixture, rstest};
    use sqlx::SqlSafeStr as _;
    use sqlx::migrate::{Migration, MigrationType};
    use tempfile::TempDir;
    use tokio::sync::Barrier;

    use super::*;
    use crate::db::sqlite::Sqlite;

    struct Database {
        dir: TempDir,
    }

    impl Database {
        fn path(&self) -> PathBuf {
            self.dir.path().join("test.db")
        }

        fn lock_file(&self) -> PathBuf {
            self.dir.path().join("test.db-migrate.lock")
        }

        async fn open(&self) -> Sqlite {
            Sqlite::builder(self.path().as_os_str()).open().await.unwrap()
        }

        /// Hold the lock, as another process that is migrating the database does.
        fn hold_lock(&self) -> File {
            LockOptions {
                create: true,
                mode: LockMode::Exclusive,
            }
            .open(&self.lock_file())
            .unwrap()
        }
    }

    #[fixture]
    fn database() -> Database {
        Database {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    /// Migrations whose version is their place in `sql`, from 1. Like the threads database's, each
    /// that is a `VACUUM` runs outside a transaction.
    fn migrations(sql: &[&'static str]) -> Migrator {
        let migrations = (1..).zip(sql).map(|(version, sql)| {
            let no_tx = *sql == "VACUUM";
            Migration::new(version, "".into(), MigrationType::Simple, sql.into_sql_str(), no_tx)
        });
        Migrator::with_migrations(migrations.collect())
    }

    /// The first migration takes long enough that every connection which doesn't wait for it reads
    /// that nothing is applied.
    fn slow_migrations() -> Migrator {
        migrations(&[
            "CREATE TABLE t (n INTEGER); WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n + 1 \
             FROM c WHERE n < 300000) INSERT INTO t SELECT n FROM c",
            "VACUUM",
            "CREATE INDEX t_n ON t (n)",
        ])
    }

    async fn migrate(sqlite: &Sqlite, migrator: Migrator) -> Result<(), MigrateError> {
        db::migrate!(sqlite.pool(), with = migrator).await
    }

    /// GUARD: Each of the connections used to read that no migration was applied, and then apply
    /// the first one, which failed for all but one with `table t already exists`.
    #[rstest]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn connections_that_migrate_a_database_at_once_all_succeed(database: Database) {
        const CONNECTIONS: usize = 8;

        // Creates the table of applied migrations. Creating it takes a write lock, which would let
        // the first connection's migration hold up the others until it was applied.
        migrate(&database.open().await, migrations(&[])).await.unwrap();

        let start = Arc::new(Barrier::new(CONNECTIONS));
        let mut migrating = tokio::task::JoinSet::new();
        for _ in 0..CONNECTIONS {
            let sqlite = database.open().await;
            let start = Arc::clone(&start);
            migrating.spawn(async move {
                start.wait().await;
                migrate(&sqlite, slow_migrations()).await.map_err(|err| err.to_string())
            });
        }

        let failed: Vec<_> =
            migrating.join_all().await.into_iter().filter_map(Result::err).collect();
        assert!(failed.is_empty(), "{} of {CONNECTIONS} failed: {failed:?}", failed.len());
    }

    /// A database with nothing pending opens without the lock and without a write, so a reader
    /// opens it during another process's long write or migration.
    #[rstest]
    #[tokio::test]
    async fn a_migrated_database_waits_for_neither_the_lock_nor_a_writer(database: Database) {
        let writer = database.open().await;
        migrate(&writer, slow_migrations()).await.unwrap();
        let _lock = database.hold_lock();
        let mut conn = writer.pool().acquire().await.unwrap();
        db::query("BEGIN IMMEDIATE").execute(&mut *conn).await.unwrap();

        let reader = database.open().await;
        tokio::time::timeout(Duration::from_secs(2), migrate(&reader, slow_migrations()))
            .await
            .expect("nothing to wait for")
            .unwrap();
    }

    /// Only a held lock stops a migration: the file that a process left when it was killed doesn't.
    #[rstest]
    #[tokio::test]
    async fn a_lock_file_that_nothing_holds_is_taken(database: Database) {
        drop(database.hold_lock());
        let sqlite = database.open().await;
        assert!(lock(sqlite.pool(), &slow_migrations()).await.unwrap().is_some());
    }

    #[rstest]
    #[tokio::test]
    async fn waiting_for_the_lock_ends_with_an_error_that_names_the_file(database: Database) {
        let _lock = database.hold_lock();
        let sqlite = database.open().await;
        let err = lock_within(sqlite.pool(), &slow_migrations(), Duration::from_millis(50))
            .await
            .unwrap_err();
        assert!(matches!(&err, MigrateError::Execute(sqlx::Error::Io(_))), "{err:?}");
        assert!(err.to_string().contains("test.db-migrate.lock"), "{err}");
    }

    #[rstest]
    #[tokio::test]
    async fn an_in_memory_database_takes_no_lock() {
        let sqlite = Sqlite::builder_in_memory().open().await.unwrap();
        assert!(lock(sqlite.pool(), &slow_migrations()).await.unwrap().is_none());
        migrate(&sqlite, slow_migrations()).await.unwrap();
    }

    /// A migration history that doesn't match the build's fails as sqlx reports it, for a build
    /// with and without a migration of its own pending.
    #[rstest]
    #[case::newer(&["CREATE TABLE a (n)"], MigrateError::VersionMissing(2))]
    #[case::changed(
        &["CREATE TABLE a (n)", "CREATE TABLE c (n)"],
        MigrateError::VersionMismatch(2)
    )]
    #[case::changed_with_one_pending(
        &["CREATE TABLE a (n)", "CREATE TABLE c (n)", "CREATE TABLE d (n)"],
        MigrateError::VersionMismatch(2)
    )]
    #[tokio::test]
    async fn a_foreign_migration_history_keeps_its_error(
        database: Database,
        #[case] build: &[&'static str],
        #[case] expected: MigrateError,
    ) {
        let sqlite = database.open().await;
        let applied = migrations(&["CREATE TABLE a (n)", "CREATE TABLE b (n)"]);
        migrate(&sqlite, applied).await.unwrap();

        let err = migrate(&sqlite, migrations(build)).await.unwrap_err();
        assert_eq!(err.to_string(), expected.to_string());
    }

    /// A symlink to a database shares the lock of the database.
    #[cfg(unix)]
    #[rstest]
    #[tokio::test]
    async fn a_symlinked_database_has_one_lock(database: Database) {
        let _target = database.open().await;
        let link = database.dir.path().join("link.db");
        std::os::unix::fs::symlink(database.path(), &link).unwrap();
        let sqlite = Sqlite::builder(link.as_os_str()).open().await.unwrap();

        let _lock = lock(sqlite.pool(), &slow_migrations()).await.unwrap().expect("a lock");
        assert!(database.lock_file().exists());
        assert!(!database.dir.path().join("link.db-migrate.lock").exists());
    }

    /// Storage that refuses writes still opens a migrated database, and fails a pending migration
    /// with SQLite's own error.
    #[cfg(unix)]
    #[rstest]
    #[case::migrated(slow_migrations(), true)]
    #[case::pending(
        migrations(&["CREATE TABLE t (n INTEGER)"]),
        false
    )]
    #[tokio::test]
    async fn storage_that_refuses_writes_is_opened_without_a_lock(
        database: Database,
        #[case] applied: Migrator,
        #[case] opens: bool,
    ) {
        use crate::db::sqlite::Access;
        use crate::test_utils::ReadOnlyTree;

        let build: &[&'static str] = &["CREATE TABLE t (n INTEGER)", "CREATE INDEX t_n ON t (n)"];
        let build = if opens {
            slow_migrations()
        } else {
            migrations(build)
        };
        let writer = database.open().await;
        migrate(&writer, applied).await.unwrap();
        writer.close().await;
        std::fs::remove_file(database.lock_file()).unwrap();
        let Some(_locked) = ReadOnlyTree::lock(database.dir.path()) else {
            return;
        };

        let sqlite = Sqlite::builder(database.path().as_os_str())
            .access(Access::PreferReadWrite)
            .open()
            .await
            .unwrap();
        match migrate(&sqlite, build).await {
            Ok(()) => assert!(opens, "a read-only database took a migration"),
            Err(err) => {
                assert!(!opens, "{err}");
                assert!(err.to_string().contains("readonly"), "{err}");
            }
        }
        assert!(!database.lock_file().exists());
    }
}
