//! The files that hold the threads database, and which of them is in use.
//!
//! Atuin creates `threads.db`, which compresses each message alone. [`ThreadsFiles::convert`]
//! makes a packed copy of it and stages the copy, and the daemon puts the staged copy into use
//! when it next starts. `threads.db` stays as it was, to fall back on.
//!
//! Each change to which file is in use is one rename or one new marker file, so a crash leaves
//! either the old file in use or the new one. Only the daemon makes these changes, before it opens
//! the database, because it is the one process that writes to the database. Whichever file it
//! opens, it then replays the records that the file is missing.

use std::io;
use std::path::{Path, PathBuf};

use atuin_common::fs::lock::{LockMode, LockOptions};
use atuin_common::fs::sync_dir;
use rusqlite::{Connection, OpenFlags};
use tracing::{error, info, warn};

use super::damage::Damage;
use super::index::IndexDir;
use super::{AiSessionDatabase, ContentFormat, DbError};
use crate::ai_session::{LEGACY_SIDECAR, migrate_sidecar_name};
use crate::settings::Settings;

#[derive(Debug, Clone)]
pub struct ThreadsFiles {
    data_dir: PathBuf,
    pub(super) steps: Steps,
}

/// How far turning smolqlite on has come on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmolqliteState {
    Off,
    /// A packed copy is ready, and the daemon will put it into use when it next starts.
    Staged,
    On,
    /// The packed database is damaged, and the daemon will replace it when it next starts.
    Damaged,
}

impl ThreadsFiles {
    #[must_use]
    pub fn new(settings: &Settings) -> Self {
        Self::in_dir(&settings.data_dir)
    }

    pub(super) fn in_dir(data_dir: &Path) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            steps: Steps::default(),
        }
    }

    /// The database in use. The file doesn't exist until a daemon has created it.
    #[must_use]
    pub fn current(&self) -> PathBuf {
        self.in_use().0
    }

    pub fn state(&self) -> Result<SmolqliteState, DbError> {
        let current = self.in_use();
        if self.staged().exists() && !self.packed().exists() {
            return Ok(SmolqliteState::Staged);
        }
        if current != self.packed() && ContentFormat::of(&current.0)? == ContentFormat::PerRow {
            return Ok(SmolqliteState::Off);
        }
        Ok(if current.damage_marker().exists() {
            SmolqliteState::Damaged
        } else {
            SmolqliteState::On
        })
    }

    /// Open the database for the daemon, after putting the right file into use.
    ///
    /// Only the process that owns the database may call this.
    pub async fn open(&self) -> Result<AiSessionDatabase, DbError> {
        let this = self.clone();
        let current = tokio::task::spawn_blocking(move || this.settle())
            .await
            .map_err(|_| DbError::WriterCancelled)??;
        let err = match self.open_file(&current).await {
            Ok(db) => return Ok(db),
            Err(err) => err,
        };
        let packed = current == self.packed()
            || matches!(ContentFormat::of(&current.0), Ok(ContentFormat::Smolqlite));
        if !packed || !Self::is_damage(&current, &err) {
            return Err(err);
        }
        error!(?err, path = ?current.0, "the smolqlite threads database is damaged; replacing it");
        self.set_aside(&current)?;
        self.open_file(&self.in_use()).await
    }

    /// Whether `err`, from opening the packed database `file`, means that the file is damaged.
    fn is_damage(file: &DbFile, err: &DbError) -> bool {
        match err {
            DbError::Replacing => true,
            // A newer Atuin's migrations are no damage, and a newer Atuin can still read the file.
            DbError::IncompatibleSchema { .. } => !ContentFormat::Smolqlite.is_older_than(&file.0),
            err => err.is_damage(),
        }
    }

    async fn open_file(&self, file: &DbFile) -> Result<AiSessionDatabase, DbError> {
        if !file.exists() {
            // SQLite would take a WAL that a deleted database left for the new database's own.
            file.remove_beside()?;
        }
        file.roll_back_journal()?;
        // A file under this name that isn't packed lost what was written to it.
        if *file == self.packed() && ContentFormat::of(&file.0)? != ContentFormat::Smolqlite {
            return Err(DbError::Replacing);
        }
        let mut db = AiSessionDatabase::open(&file.0).await?;
        if *file == self.packed() {
            db.fallback = Some(self.per_row());
        }
        Ok(db)
    }

    /// Finish what turning smolqlite on, finding damage, or a crash left for the daemon to do, and
    /// return the file to use.
    fn settle(&self) -> Result<DbFile, DbError> {
        migrate_sidecar_name(&self.data_dir).map_err(|source| DbError::File {
            path: self.data_dir.join(LEGACY_SIDECAR),
            source,
        })?;
        if let Err(err) = self.clean_up_conversion() {
            warn!(?err, "failed to delete what an unfinished smolqlite conversion left behind");
        }
        self.settle_damage()?;
        if let Err(err) = self.adopt() {
            error!(?err, "failed to put the smolqlite threads database into use");
        }
        if let Err(err) = self.remove_replaced() {
            warn!(?err, "failed to delete the threads database that smolqlite replaced");
        }
        Ok(self.in_use())
    }

    /// Delete the per-row database once the packed one is in use. The record store rebuilds the
    /// index if the packed one is ever damaged.
    fn remove_replaced(&self) -> Result<(), DbError> {
        let replaced = self.per_row();
        if !self.packed().exists() || !replaced.exists() {
            return Ok(());
        }
        replaced.remove()?;
        info!(path = ?replaced.0, "deleted the threads database that smolqlite replaced");
        Ok(())
    }

    fn settle_damage(&self) -> Result<(), DbError> {
        let current = self.in_use();
        if !current.damage_marker().exists() {
            return Ok(());
        }
        if current != self.packed()
            && matches!(ContentFormat::of(&current.0), Ok(ContentFormat::PerRow))
        {
            // Left by a packed database that was in this place before.
            return current.remove_damage_marker();
        }
        // An error here stops the daemon from opening the damaged database again, which would only
        // find the same damage.
        self.set_aside(&current)
    }

    /// Put the staged database into use, unless the one in use was invalidated since the staged one
    /// was copied from it. What an invalidation removed would come back with the copy.
    fn adopt(&self) -> Result<(), DbError> {
        let (staged, packed) = (self.staged(), self.packed());
        if !staged.exists() {
            return Ok(());
        }
        if packed.exists() {
            return staged.remove();
        }
        let current = self.in_use();
        if current.exists() {
            let copied = staged.generation();
            // A database that can't be read is no reason to refuse a copy that can.
            let outdated = current
                .generation()
                .is_ok_and(|generation| copied.as_ref().is_ok_and(|copied| *copied != generation));
            if copied.is_err() || outdated {
                warn!(
                    ?copied,
                    "discarding the smolqlite copy of the threads database, which is out of date"
                );
                return staged.remove();
            }
        }
        staged.move_to(&packed, &self.steps)?;
        info!(path = ?packed.0, "smolqlite is on for the threads database");
        Ok(())
    }

    /// Take a damaged database out of use, and keep it for a look at what happened to it.
    fn set_aside(&self, file: &DbFile) -> Result<(), DbError> {
        let aside = self.set_aside_file();
        aside.remove()?;
        file.move_to(&aside, &self.steps)?;
        warn!(path = ?aside.0, "kept the damaged smolqlite threads database");
        file.remove_damage_marker()
    }

    /// Delete the working directory of a conversion that was killed. Leaves the directory of a
    /// conversion that is still running.
    fn clean_up_conversion(&self) -> Result<(), DbError> {
        let dir = self.work_dir();
        if !dir.exists() {
            return Ok(());
        }
        let Ok(_lock) = Self::CONVERSION_LOCK.try_open(&self.lock_path()) else {
            return Ok(());
        };
        std::fs::remove_dir_all(&dir).map_err(|source| DbError::File { path: dir, source })
    }

    pub(super) const CONVERSION_LOCK: LockOptions = LockOptions {
        create: true,
        mode: LockMode::Exclusive,
    };

    fn in_use(&self) -> DbFile {
        let packed = self.packed();
        if packed.exists() {
            packed
        } else {
            self.per_row()
        }
    }

    fn per_row(&self) -> DbFile {
        let (path, legacy) = (self.file("threads.db"), self.file(LEGACY_SIDECAR));
        if !path.exists() && legacy.exists() {
            legacy
        } else {
            path
        }
    }

    pub(super) fn packed(&self) -> DbFile {
        self.file("threads-smolqlite.db")
    }

    /// A finished packed copy that isn't in use yet.
    pub(super) fn staged(&self) -> DbFile {
        self.file("threads-smolqlite.new.db")
    }

    fn set_aside_file(&self) -> DbFile {
        self.file("threads-smolqlite.damaged.db")
    }

    /// Where a conversion works. Nothing reads it but that conversion.
    pub(super) fn work_dir(&self) -> PathBuf {
        self.data_dir.join("threads-smolqlite.tmp")
    }

    pub(super) fn lock_path(&self) -> PathBuf {
        self.data_dir.join("threads-smolqlite.lock")
    }

    fn file(&self, name: &str) -> DbFile {
        DbFile(self.data_dir.join(name))
    }
}

/// A SQLite database file, with the files that SQLite and Atuin keep beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DbFile(pub(super) PathBuf);

impl DbFile {
    /// The files that SQLite keeps beside a database. SQLite takes whichever it finds there for the
    /// database's own.
    const BESIDE: [&str; 3] = ["-wal", "-shm", "-journal"];

    pub(super) fn exists(&self) -> bool {
        self.0.exists()
    }

    fn with_suffix(&self, suffix: &str) -> PathBuf {
        let mut path = self.0.as_os_str().to_owned();
        path.push(suffix);
        PathBuf::from(path)
    }

    fn damage_marker(&self) -> PathBuf {
        Damage::marker(&self.0)
    }

    fn remove_damage_marker(&self) -> Result<(), DbError> {
        Self::remove_file(self.damage_marker())
    }

    /// Delete the database with everything beside it.
    pub(super) fn remove(&self) -> Result<(), DbError> {
        // Before the database: nothing looks for the index of a database that is gone, and the
        // index holds the words of its threads.
        self.remove_search_index()?;
        // The database first: without its WAL it could be missing transactions or be malformed, but
        // SQLite ignores a WAL that has no database.
        Self::remove_file(self.0.clone())?;
        self.sync_dir()?;
        self.remove_beside()?;
        self.remove_damage_marker()
    }

    fn remove_beside(&self) -> Result<(), DbError> {
        Self::BESIDE.iter().try_for_each(|suffix| Self::remove_file(self.with_suffix(suffix)))?;
        self.drop_search_index();
        Ok(())
    }

    /// Delete the search index if possible. No database uses an index that was built for another
    /// one, so an index that stays only takes up space.
    fn drop_search_index(&self) {
        if let Err(err) = self.remove_search_index() {
            warn!(?err, "could not delete the thread search index");
        }
    }

    /// Delete the search index, which the daemon builds again from the database.
    fn remove_search_index(&self) -> Result<(), DbError> {
        let dir = IndexDir::of(&self.0);
        match std::fs::remove_dir_all(&dir) {
            Err(source) if source.kind() != io::ErrorKind::NotFound => Err(DbError::File {
                path: dir.to_path_buf(),
                source,
            }),
            _ => Ok(()),
        }
    }

    /// Move the database to `to`, where there is none. The search index stays behind and is deleted.
    pub(super) fn move_to(&self, to: &Self, steps: &Steps) -> Result<(), DbError> {
        steps.reach("clear the new place")?;
        self.drop_search_index();
        to.remove_beside()?;
        to.remove_damage_marker()?;
        // Before the rename reaches the disk: SQLite would replay a WAL that is left there into the
        // database that moves in.
        to.sync_dir()?;
        steps.reach("move the database")?;
        std::fs::rename(&self.0, &to.0).map_err(|source| DbError::File {
            path: self.0.clone(),
            source,
        })?;
        to.sync_dir()?;
        steps.reach("move the WAL")?;
        let wal = self.with_suffix("-wal");
        // A reader that opens the database once it has moved makes a WAL beside it. A WAL moved over
        // that one would leave the reader reading the file that it replaced, and fail with a short
        // read once the daemon writes. A WAL without frames holds nothing to move.
        if Self::holds_frames(&wal) {
            let moved = to.with_suffix("-wal");
            std::fs::rename(&wal, moved).map_err(|source| DbError::File { path: wal, source })?;
        }
        self.remove_beside()
    }

    /// Whether the WAL at `wal` is long enough to hold a transaction.
    fn holds_frames(wal: &Path) -> bool {
        // See https://www.sqlite.org/fileformat.html#the_write_ahead_log.
        const HEADER_BYTES: u64 = 32;
        std::fs::metadata(wal).is_ok_and(|meta| meta.len() > HEADER_BYTES)
    }

    fn remove_file(path: PathBuf) -> Result<(), DbError> {
        match std::fs::remove_file(&path) {
            Err(source) if source.kind() != io::ErrorKind::NotFound => {
                Err(DbError::File { path, source })
            }
            _ => Ok(()),
        }
    }

    pub(super) fn sync_dir(&self) -> Result<(), DbError> {
        let dir = self.0.parent().unwrap_or(&self.0);
        sync_dir(dir).map_err(|source| DbError::File {
            path: dir.to_path_buf(),
            source,
        })
    }

    /// Roll back a transaction that a crash left in a rollback journal beside the database.
    ///
    /// SQLite refuses to open a database that has such a journal through a read-only connection.
    fn roll_back_journal(&self) -> Result<(), DbError> {
        if !self.with_suffix("-journal").exists() {
            return Ok(());
        }
        info!(path = ?self.0, "rolling back what a crash left in the journal of the threads database");
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(&self.0, flags)?;
        conn.busy_timeout(ContentFormat::BUSY_TIMEOUT)?;
        // The first read rolls the journal back.
        conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))?;
        Ok(())
    }

    pub(super) fn open_read_only(&self) -> Result<Connection, DbError> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(&self.0, flags)?;
        conn.busy_timeout(ContentFormat::BUSY_TIMEOUT)?;
        Ok(conn)
    }

    /// How many invalidations the database has seen (see [`super::Generation`]).
    fn generation(&self) -> Result<i64, DbError> {
        Ok(self.open_read_only()?.query_row(
            "SELECT generation FROM projection_state WHERE id = 0",
            [],
            |row| row.get(0),
        )?)
    }
}

/// The points between which a crash can leave the files on disk. Tests crash or fail there.
#[derive(Clone, Default, derive_more::Debug)]
pub(super) struct Steps {
    #[cfg(test)]
    #[debug(skip)]
    pub(super) hook: Option<std::sync::Arc<StepHook>>,
}

#[cfg(test)]
pub(super) type StepHook = dyn Fn(&'static str) -> Result<(), DbError> + Send + Sync;

impl Steps {
    #[cfg_attr(not(test), allow(clippy::unused_self, clippy::unnecessary_wraps))]
    pub(super) fn reach(&self, step: &'static str) -> Result<(), DbError> {
        #[cfg(test)]
        if let Some(hook) = &self.hook {
            return hook(step);
        }
        let _ = step;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
