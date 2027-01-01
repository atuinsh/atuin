//! Noticing that a packed threads database is damaged, so that the daemon replaces it.
//!
//! A packed database has a fallback that loses nothing: the record store, which the daemon replays
//! into a new database. So a process that finds damage leaves a marker beside the file, and the
//! next daemon that starts sets the file aside and opens a new database (`ThreadsFiles::open`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use atuin_common::db::sqlite::SqliteOpenOrCreateError;
use rusqlite::ffi;
use sqlx::migrate::MigrateError;
use tracing::error;

use super::{ContentFormat, DbError};

/// A SQLite error, as either driver reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Failure {
    extended_code: i32,
}

impl Failure {
    /// Whether the content of a packed database can cause it.
    ///
    /// The statements that Atuin runs are sound, so even SQLite's generic error means that the
    /// database isn't as Atuin left it. smolqlite reports damage to its own tables with that error.
    const fn is_damage(self) -> bool {
        // The low byte of an extended code is its primary code.
        match self.extended_code & 0xff {
            ffi::SQLITE_ERROR
            | ffi::SQLITE_INTERNAL
            | ffi::SQLITE_CORRUPT
            | ffi::SQLITE_TOOBIG
            | ffi::SQLITE_CONSTRAINT
            | ffi::SQLITE_MISMATCH
            | ffi::SQLITE_NOTADB => true,
            ffi::SQLITE_IOERR => matches!(
                self.extended_code,
                ffi::SQLITE_IOERR_READ
                    | ffi::SQLITE_IOERR_SHORT_READ
                    | ffi::SQLITE_IOERR_DATA
                    | ffi::SQLITE_IOERR_CORRUPTFS
            ),
            _ => false,
        }
    }

    const fn is_disk_full(self) -> bool {
        self.extended_code & 0xff == ffi::SQLITE_FULL
    }
}

impl DbError {
    /// Whether this error from a packed database means that its content is damaged, so that trying
    /// again won't help.
    pub(super) fn is_damage(&self) -> bool {
        if let Some(failure) = self.sqlite_failure() {
            return failure.is_damage();
        }
        match self {
            // Values that Atuin didn't write.
            Self::UnknownHarness(_)
            | Self::InvalidRecordId
            | Self::InvalidAtuinId
            | Self::InvalidMetadata(_) => true,
            Self::Query(err)
            | Self::Migrate(MigrateError::Execute(err) | MigrateError::ExecuteMigration(err, _)) => {
                matches!(
                    err,
                    sqlx::Error::ColumnDecode { .. }
                        | sqlx::Error::Decode(_)
                        | sqlx::Error::RowNotFound
                )
            }
            Self::Write(err) => matches!(
                err,
                rusqlite::Error::FromSqlConversionFailure(..)
                    | rusqlite::Error::IntegralValueOutOfRange(..)
                    | rusqlite::Error::InvalidColumnType(..)
                    | rusqlite::Error::Utf8Error(..)
                    | rusqlite::Error::QueryReturnedNoRows
            ),
            // A message that was unreadable before it was packed is unreadable after, too. smolqlite
            // keeps a checksum of what it packed, and reports damage to that itself.
            Self::Json(_) | Self::Decompress(_) | Self::InvalidContentEncoding => false,
            Self::Open(_)
            | Self::Migrate(_)
            | Self::WriterCancelled
            | Self::InvalidDeletion
            | Self::Replacing
            | Self::ReadOnly
            | Self::Compress(_)
            | Self::Smolqlite(_)
            | Self::File { .. }
            | Self::Disk(_)
            | Self::Uninitialized { .. }
            | Self::OutdatedSchema { .. }
            | Self::IncompatibleSchema { .. }
            | Self::UnknownSchema { .. } => false,
        }
    }

    /// Whether SQLite failed because the disk is full.
    pub(super) fn is_disk_full(&self) -> bool {
        self.sqlite_failure().is_some_and(Failure::is_disk_full)
    }

    fn sqlite_failure(&self) -> Option<Failure> {
        let extended_code = match self {
            Self::Write(
                rusqlite::Error::SqliteFailure(err, _)
                | rusqlite::Error::SqlInputError { error: err, .. },
            ) => err.extended_code,
            Self::Query(err)
            | Self::Open(SqliteOpenOrCreateError::PoolCreateError(err))
            | Self::Migrate(MigrateError::Execute(err) | MigrateError::ExecuteMigration(err, _)) => {
                err.as_database_error()?.code()?.parse().ok()?
            }
            _ => return None,
        };
        Some(Failure { extended_code })
    }
}

/// Watches what reading and writing one database returns. Shared by clones.
#[derive(Debug, Clone, Default)]
pub(super) struct Damage(Option<Arc<Watched>>);

#[derive(Debug)]
struct Watched {
    marker: PathBuf,
    marked: AtomicBool,
}

impl Damage {
    /// Where a process that finds the database at `path` damaged says so.
    pub(in crate::ai_session) fn marker(path: &Path) -> PathBuf {
        let mut marker = path.as_os_str().to_owned();
        marker.push(".damaged");
        PathBuf::from(marker)
    }

    /// Watches the database at `path`, unless its format has no fallback.
    pub(super) fn of(format: ContentFormat, path: &Path) -> Self {
        match format {
            ContentFormat::PerRow => Self::default(),
            ContentFormat::Smolqlite => Self::watching(path),
        }
    }

    fn watching(path: &Path) -> Self {
        Self(Some(Arc::new(Watched {
            marker: Self::marker(path),
            marked: AtomicBool::new(false),
        })))
    }
}

pub(super) trait CheckDamage<T> {
    /// This result, with [`DbError::Replacing`] in place of an error that means damage, which
    /// `damage` notices.
    fn checked(self, damage: &Damage) -> Result<T, DbError>;
}

impl<T, E> CheckDamage<T> for Result<T, E>
where
    DbError: From<E>,
{
    fn checked(self, damage: &Damage) -> Result<T, DbError> {
        self.map_err(|err| {
            let err = DbError::from(err);
            match &damage.0 {
                Some(watched) if err.is_damage() => {
                    watched.notice(&err);
                    DbError::Replacing
                }
                _ => err,
            }
        })
    }
}

impl Watched {
    fn notice(&self, err: &DbError) {
        if self.marked.swap(true, Ordering::Relaxed) {
            return;
        }
        error!(?err, marker = ?self.marker, "the smolqlite threads database is damaged");
        if let Err(err) = std::fs::write(&self.marker, err.to_string()) {
            error!(?err, "failed to mark the threads database as damaged");
        }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn failure(code: i32, message: &str) -> DbError {
        DbError::Write(rusqlite::Error::SqliteFailure(
            ffi::Error::new(code),
            Some(message.to_owned()),
        ))
    }

    #[rstest]
    #[case::malformed(ffi::SQLITE_CORRUPT, true)]
    #[case::malformed_index(ffi::SQLITE_CORRUPT_VTAB, true)]
    #[case::not_a_database(ffi::SQLITE_NOTADB, true)]
    #[case::generic(ffi::SQLITE_ERROR, true)]
    #[case::unreadable_sector(ffi::SQLITE_IOERR_READ, true)]
    #[case::busy(ffi::SQLITE_BUSY, false)]
    #[case::busy_snapshot(ffi::SQLITE_BUSY_SNAPSHOT, false)]
    #[case::interrupted(ffi::SQLITE_INTERRUPT, false)]
    #[case::disk_full(ffi::SQLITE_FULL, false)]
    #[case::failed_write(ffi::SQLITE_IOERR_WRITE, false)]
    #[case::no_permission(ffi::SQLITE_CANTOPEN, false)]
    #[case::out_of_memory(ffi::SQLITE_NOMEM, false)]
    fn trouble_around_the_database_is_not_damage(#[case] code: i32, #[case] expected: bool) {
        assert_eq!(failure(code, "").is_damage(), expected);
    }

    /// rusqlite reports an error at a known place in a statement as its own variant.
    #[rstest]
    fn a_statement_that_does_not_fit_the_schema_is_damage() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let err = conn.prepare("SELECT missing").unwrap_err();
        assert!(matches!(err, rusqlite::Error::SqlInputError { .. }), "{err:?}");
        assert!(DbError::Write(err).is_damage());
    }

    #[rstest]
    #[tokio::test]
    async fn damage_is_marked_for_the_daemon_and_hidden_from_the_caller() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("threads.db");
        let damage = Damage::watching(&path);

        let fine = Err::<(), _>(failure(ffi::SQLITE_BUSY, "locked")).checked(&damage);
        assert!(matches!(fine, Err(DbError::Write(_))));
        assert!(!Damage::marker(&path).exists());

        let damaged = failure(ffi::SQLITE_CORRUPT, "database disk image is malformed");
        let shown = Err::<(), _>(damaged).checked(&damage).unwrap_err();

        assert!(matches!(shown, DbError::Replacing));
        assert!(!shown.to_string().contains("malformed"), "{shown}");
        assert!(Damage::marker(&path).exists());
    }
}
