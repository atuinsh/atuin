//! How a threads database stores message content.
//!
//! Both formats share every migration except [`ContentFormat::SMOLQLITE_MIGRATIONS`], which only a
//! packed database runs. The file says which format it is in, so a database keeps working whether
//! or not smolqlite was turned on here.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension as _};
use sqlx::migrate::Migrator;

use super::DbError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentFormat {
    /// Each message is compressed alone, once it is long enough to gain from compression.
    PerRow,
    /// smolqlite packs the messages of a session into shared compressed chunks.
    Smolqlite,
}

impl ContentFormat {
    /// The migration that turns a per-row database into a packed one.
    const PACKS: i64 = 14;

    const SMOLQLITE_MIGRATIONS: [i64; 2] = [Self::PACKS, 15];

    /// Long enough to wait out another connection recovering the WAL.
    pub(super) const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

    /// The format of the database at `path`. A missing or empty file is [`Self::PerRow`], the
    /// format that Atuin creates.
    pub fn of(path: &Path) -> Result<Self, DbError> {
        if !path.exists() {
            return Ok(Self::PerRow);
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)?;
        conn.busy_timeout(Self::BUSY_TIMEOUT)?;
        Self::of_connection(&conn)
    }

    pub(super) fn of_connection(conn: &Connection) -> Result<Self, DbError> {
        let tracked: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if tracked.is_none() {
            return Ok(Self::PerRow);
        }
        let packed: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM _sqlx_migrations WHERE version = ?)",
            [Self::PACKS],
            |row| row.get(0),
        )?;
        Ok(if packed {
            Self::Smolqlite
        } else {
            Self::PerRow
        })
    }

    /// Load what the connections of this format need, for every connection opened from now on.
    ///
    /// smolqlite loads into every SQLite connection of the process, so a process that only meets
    /// per-row databases never loads it.
    pub(super) fn load(self) -> Result<(), DbError> {
        match self {
            Self::PerRow => Ok(()),
            Self::Smolqlite => Ok(smolqlite::register()?),
        }
    }

    /// Whether a newer build of Atuin migrated the database at `path`: it has every migration of
    /// this format, and more.
    pub(super) fn is_older_than(self, path: &Path) -> bool {
        let applied = || -> Result<Vec<i64>, DbError> {
            let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            let conn = Connection::open_with_flags(path, flags)?;
            conn.busy_timeout(Self::BUSY_TIMEOUT)?;
            let mut versions = conn.prepare("SELECT version FROM _sqlx_migrations")?;
            let applied = versions.query_map([], |row| row.get(0))?.collect::<Result<_, _>>()?;
            Ok(applied)
        };
        let Ok(applied) = applied() else {
            return false;
        };
        let newest = self.schema_version();
        self.migrator().iter().all(|migration| applied.contains(&migration.version))
            && applied.iter().any(|version| *version > newest)
    }

    pub(super) fn migrator(self) -> Migrator {
        #[allow(clippy::disallowed_macros)]
        let every = sqlx::migrate!("./src/ai_session/migrations");
        match self {
            Self::Smolqlite => every,
            Self::PerRow => Migrator::with_migrations(
                every
                    .iter()
                    .filter(|migration| !Self::SMOLQLITE_MIGRATIONS.contains(&migration.version))
                    .cloned()
                    .collect(),
            ),
        }
    }

    /// The newest migration of this format that this build knows.
    /// [`AiSessionDatabase::open_read_only`] reads only a database at exactly this version.
    ///
    /// [`AiSessionDatabase::open_read_only`]: super::AiSessionDatabase::open_read_only
    pub(super) fn schema_version(self) -> i64 {
        self.migrator().iter().map(|migration| migration.version).max().unwrap_or_default()
    }
}
