//! Making a packed copy of the threads database, for `atuin config enable smolqlite`.
//!
//! A conversion only reads the database in use. It takes a snapshot into a working directory,
//! packs the snapshot there, and compares every row of the result with the snapshot before it
//! moves the result out to [`ThreadsFiles::staged`]. That one rename is the first and only effect
//! of the conversion, so stopping it at any earlier point, in any way, leaves the database as it
//! was. The messages that the daemon stores meanwhile reach the packed copy when the daemon puts
//! it into use and replays the records that came after the snapshot.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use atuin_common::db::sqlite::Sqlite;
use atuin_common::fs::lock::LockError;
use atuin_common::os::disk::Disk;
use bytesize::ByteSize;
use parking_lot::Mutex;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, InterruptHandle, OpenFlags};
use sqlx::migrate::MigrateError;
use sqlx::sqlite::SqliteSynchronous;
use strum::IntoEnumIterator as _;
use strum_macros::EnumIter;
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;
use tracing::{info, warn};
use xxhash_rust::xxh3::Xxh3Default;

use super::files::DbFile;
use super::maintainer::{Job, Progress};
use super::{AiSessionDatabase, ContentFormat, DbError, Inflater, ThreadsFiles};

#[derive(Debug, thiserror::Error)]
pub enum ConvertError {
    #[error("stopped before it finished")]
    Cancelled,
    #[error("another conversion is running")]
    AlreadyRunning,
    #[error("the threads database is packed already")]
    AlreadyPacked,
    #[error("there is no threads database")]
    NoDatabase,
    /// The disk has too little space, or ran low on the way.
    #[error("it needs {needed} of free disk space, and {available} is free")]
    NoSpace {
        needed: ByteSize,
        available: ByteSize,
    },
    /// Another build's daemon owns the database in use.
    #[error(
        "the threads database is at schema version {found}, and this atuin reads version \
         {expected}"
    )]
    OtherSchema {
        found: i64,
        expected: i64,
    },
    #[error("the packed copy differs from the threads database in the table `{table}`")]
    Differs {
        table: String,
    },
    #[error("failed to read the threads database: {0}")]
    Source(#[source] DbError),
    #[error("failed to make the packed copy: {0}")]
    Copy(#[from] DbError),
    #[error("failed to use {}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

impl From<rusqlite::Error> for ConvertError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Copy(err.into())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Converted {
    pub before: ByteSize,
    pub after: ByteSize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumIter)]
pub enum ConversionStage {
    /// Copying the database in use, and noting what is in it.
    Copying,
    /// Undoing the compression of each message.
    Unpacking,
    Packing,
    /// Writing the packed copy out without the space that packing freed.
    Writing,
    /// Comparing the packed copy with the database in use.
    Checking,
}

impl ConversionStage {
    /// The share of the whole that this stage takes, in percent, measured on a database of 1.6
    /// million messages.
    const fn weight(self) -> u64 {
        match self {
            Self::Copying => 14,
            Self::Unpacking => 22,
            Self::Packing => 49,
            Self::Writing => 2,
            Self::Checking => 13,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConversionProgress {
    pub stage: ConversionStage,
    /// How much of the whole conversion is done, out of [`Self::WHOLE`].
    pub done: u64,
}

impl ConversionProgress {
    pub const WHOLE: u64 = 10_000;

    /// `done` out of `total` through `stage`.
    pub(super) fn at(stage: ConversionStage, done: u64, total: u64) -> Self {
        const PERCENT: u64 = ConversionProgress::WHOLE / 100;

        let before: u64 = ConversionStage::iter()
            .take_while(|earlier| *earlier != stage)
            .map(ConversionStage::weight)
            .sum();
        let within = done.min(total).saturating_mul(stage.weight() * PERCENT) / total.max(1);
        Self {
            stage,
            done: before * PERCENT + within,
        }
    }
}

impl Default for ConversionProgress {
    fn default() -> Self {
        Self::at(ConversionStage::Copying, 0, 1)
    }
}

impl ThreadsFiles {
    /// Make a packed copy of the database in use, for the daemon to put into use when it next
    /// starts.
    ///
    /// The database in use is only read, and the daemon can go on writing to it. Once `cancelled`
    /// completes, this stops as soon as it can and returns [`ConvertError::Cancelled`], unless the
    /// copy is ready.
    pub async fn convert(
        &self,
        progress: watch::Sender<ConversionProgress>,
        cancelled: impl Future<Output = ()>,
    ) -> Result<Converted, ConvertError> {
        /// How often to report progress, look at the free space, and interrupt a statement that
        /// began after the previous interruption.
        const TICK: Duration = Duration::from_millis(100);

        let conversion = Arc::new(Conversion {
            files: self.clone(),
            runtime: tokio::runtime::Handle::current(),
            progress,
            stopped: Mutex::new(None),
            statement: Mutex::new(None),
            output: Mutex::new(None),
        });
        // The thread outlives this future unless told to stop.
        let _stop = StopOnDrop(Arc::clone(&conversion));
        let mut work = tokio::task::spawn_blocking({
            let conversion = Arc::clone(&conversion);
            move || conversion.run()
        });
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        tokio::pin!(cancelled);
        loop {
            tokio::select! {
                done = &mut work => {
                    return match done {
                        Ok(done) => done.map_err(|err| conversion.why(err)),
                        Err(err) => std::panic::resume_unwind(err.into_panic()),
                    };
                }
                () = &mut cancelled, if conversion.stopped.lock().is_none() => {
                    conversion.stop(ConvertError::Cancelled);
                }
                _ = tick.tick() => conversion.tick(),
            }
        }
    }
}

struct StopOnDrop(Arc<Conversion>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.stop(ConvertError::Cancelled);
    }
}

struct Conversion {
    files: ThreadsFiles,
    /// Runs the migrations, which sqlx has no blocking way to do.
    runtime: tokio::runtime::Handle,
    progress: watch::Sender<ConversionProgress>,
    /// Why the work has to stop, until the caller is told.
    stopped: Mutex<Option<ConvertError>>,
    /// Interrupts the statement that is running.
    statement: Mutex<Option<Interrupt>>,
    /// The file that a statement is writing, whose size says how far it has come.
    output: Mutex<Option<Output>>,
}

/// Stops the statement that is running on one of the conversion's connections.
enum Interrupt {
    Rusqlite(InterruptHandle),
    /// Read by the progress handler of an sqlx connection, which has no interrupt handle.
    Flag(Arc<AtomicBool>),
}

impl Interrupt {
    fn interrupt(&self) {
        match self {
            Self::Rusqlite(handle) => handle.interrupt(),
            Self::Flag(flag) => flag.store(true, Ordering::Relaxed),
        }
    }
}

struct Output {
    path: PathBuf,
    stage: ConversionStage,
    expected: u64,
}

impl Conversion {
    /// Space to leave free on the disk, because the history database and everything else there
    /// needs some too.
    const RESERVE: ByteSize = ByteSize::gib(1);

    /// The free space under which a conversion stops. Less than [`Self::RESERVE`], so that a
    /// conversion that was let start has some room to be wrong about.
    const STOP_UNDER: ByteSize = ByteSize::mib(512);

    /// How many times its size a database takes at the peak: the snapshot, the content without its
    /// compression, the WAL, and the result. It was 3 on a database of 1.5 GB.
    const PEAK: u64 = 4;

    /// How many rows to read between two looks at whether to stop.
    const BATCH: i64 = 4096;

    /// Run the whole conversion, on a thread that may block.
    fn run(&self) -> Result<Converted, ConvertError> {
        let _lock = ThreadsFiles::CONVERSION_LOCK.try_open(&self.files.lock_path()).map_err(
            |err| match err {
                LockError::WouldBlock | LockError::Timeout => ConvertError::AlreadyRunning,
                LockError::CreateDir(source)
                | LockError::Open(source)
                | LockError::Lock(source) => ConvertError::Io {
                    path: self.files.lock_path(),
                    source,
                },
            },
        )?;
        let source = DbFile(self.files.current());
        if !source.exists() {
            return Err(ConvertError::NoDatabase);
        }
        if ContentFormat::of(&source.0).map_err(ConvertError::Source)? != ContentFormat::PerRow {
            return Err(ConvertError::AlreadyPacked);
        }
        ContentFormat::Smolqlite.load()?;

        let before = Self::len(&source.0)?;
        self.require_space(before.as_u64().saturating_mul(Self::PEAK))?;
        let work = WorkDir::create(self.files.work_dir())?;
        let snapshot = DbFile(work.0.join("snapshot.db"));
        let packed = DbFile(work.0.join("packed.db"));

        self.reach("copy")?;
        let copied = self.snapshot(&source, &snapshot).map_err(|err| match err {
            // The copy was just written, so damage is most likely the source's.
            ConvertError::Copy(err) if err.is_damage() => ConvertError::Source(err),
            err => err,
        })?;
        self.require_space(
            (Self::len(&snapshot.0)?.as_u64() + copied.content_bytes).saturating_mul(2),
        )?;
        self.reach("unpack")?;
        self.unpack(&snapshot, &copied)?;
        self.reach("pack")?;
        self.pack(&snapshot)?;
        self.reach("write")?;
        self.write_out(&snapshot, &packed, &copied)?;
        self.reach("check")?;
        self.check(&packed, &copied)?;
        self.reach("stage")?;
        let after = self.stage(&packed)?;

        let converted = Converted { before, after };
        info!(?converted, "packed a copy of the threads database");
        Ok(converted)
    }

    /// Copy `source` as it is at one point in time, and note what is in the copy.
    fn snapshot(&self, source: &DbFile, snapshot: &DbFile) -> Result<Contents, ConvertError> {
        let expected = ContentFormat::PerRow.schema_version();
        let conn = self.interruptible(source.open_read_only()?);
        let found: i64 =
            conn.query_row("SELECT max(version) FROM _sqlx_migrations", [], |row| row.get(0))?;
        if found != expected {
            return Err(ConvertError::OtherSchema { found, expected });
        }
        self.vacuum_into(&conn, snapshot, Output {
            path: snapshot.0.clone(),
            stage: ConversionStage::Copying,
            expected: Self::len(&source.0)?.as_u64(),
        })?;
        Job::check_file(&self.interruptible(snapshot.open_read_only()?))?;
        Contents::read(&self.interruptible(snapshot.open_read_only()?), &mut |_| self.keep_going())
    }

    /// Undo the compression of each message in `snapshot`, then have smolqlite take over the
    /// column.
    fn unpack(&self, snapshot: &DbFile, contents: &Contents) -> Result<(), ConvertError> {
        {
            let conn = self.interruptible(Self::open_scratch(snapshot)?);
            let mut inflater = Inflater::new();
            let (mut after, mut done) = (0_i64, 0_u64);
            while let Some(last) =
                AiSessionDatabase::inflate_batch(&conn, &mut inflater, after, Self::BATCH)?
            {
                after = last;
                // The last batch can be short.
                done = (done + Self::BATCH.unsigned_abs()).min(contents.messages());
                // The migration after this takes about as long.
                self.report(ConversionStage::Unpacking, done, contents.messages() * 2)?;
            }
        }
        self.migrate(snapshot)?;
        self.report(ConversionStage::Unpacking, 1, 1)
    }

    /// Run the migrations that have smolqlite take over the content of `snapshot`.
    fn migrate(&self, snapshot: &DbFile) -> Result<(), ConvertError> {
        /// How many SQLite instructions run between two looks at whether to stop. A look costs an
        /// atomic load, and SQLite runs millions of instructions a second.
        const INSTRUCTIONS_PER_LOOK: i32 = 1000;

        let stop = Arc::new(AtomicBool::new(false));
        *self.statement.lock() = Some(Interrupt::Flag(Arc::clone(&stop)));
        // Stopped before the flag could be set.
        self.keep_going()?;
        self.files.steps.reach("migrate")?;
        self.runtime.block_on(async {
            let sqlite = Sqlite::builder(snapshot.0.as_os_str())
                .synchronous(SqliteSynchronous::Off)
                .open()
                .await
                .map_err(DbError::from)?;
            let migrated = async {
                let mut conn = sqlite.pool().acquire().await.map_err(MigrateError::Execute)?;
                conn.lock_handle()
                    .await
                    .map_err(MigrateError::Execute)?
                    .set_progress_handler(INSTRUCTIONS_PER_LOOK, move || {
                        !stop.load(Ordering::Relaxed)
                    });
                ContentFormat::Smolqlite.migrator().run(&mut *conn).await
            }
            .await;
            sqlite.close().await;
            migrated.map_err(DbError::from)
        })?;
        Ok(())
    }

    fn pack(&self, snapshot: &DbFile) -> Result<(), ConvertError> {
        /// Long enough that the start of each call costs little. An interruption stops a call.
        const BUDGET_MS: u16 = 1000;
        /// How often to count the rows that are left, which takes a while on a large database.
        const COUNT_EVERY: Duration = Duration::from_secs(2);

        let conn = self.interruptible(Self::open_scratch(snapshot)?);
        let total = Self::unpacked_rows(&conn)?;
        let mut counted = Instant::now();
        while Job::pack_within(&conn, BUDGET_MS)? == Progress::MoreToDo {
            if counted.elapsed() < COUNT_EVERY {
                self.keep_going()?;
                continue;
            }
            let left = Self::unpacked_rows(&conn)?;
            self.report(ConversionStage::Packing, total.saturating_sub(left), total)?;
            counted = Instant::now();
        }
        Ok(())
    }

    fn unpacked_rows(conn: &Connection) -> Result<u64, DbError> {
        // The condition of the index that smolqlite finds these rows by.
        let rows: i64 = conn.query_row(
            "SELECT count(*) FROM messages WHERE content_inline COLLATE BINARY >= '' AND \
             content_inline IS NOT x''",
            [],
            |row| row.get(0),
        )?;
        Ok(rows.unsigned_abs())
    }

    fn write_out(
        &self,
        snapshot: &DbFile,
        packed: &DbFile,
        contents: &Contents,
    ) -> Result<(), ConvertError> {
        let conn = self.interruptible(Self::open_scratch(snapshot)?);
        self.vacuum_into(&conn, packed, Output {
            path: packed.0.clone(),
            stage: ConversionStage::Writing,
            expected: contents.content_bytes,
        })
    }

    /// Check that `packed` is sound, and that every row reads back from it as it was copied.
    fn check(&self, packed: &DbFile, expected: &Contents) -> Result<(), ConvertError> {
        let conn = self.interruptible(packed.open_read_only()?);
        Job::check_file(&conn)?;
        let rows = AtomicU64::new(0);
        let found = Contents::read(&conn, &mut |read| {
            let done = rows.fetch_add(read, Ordering::Relaxed);
            self.report(ConversionStage::Checking, done, expected.rows())
        })?;
        match expected.first_difference(&found) {
            Some(table) => Err(ConvertError::Differs {
                table: table.to_owned(),
            }),
            None => Ok(()),
        }
    }

    /// Hand the finished copy over, as the last step, and return its size.
    ///
    /// A daemon that starts can put the copy into use as soon as it is handed over.
    fn stage(&self, packed: &DbFile) -> Result<ByteSize, ConvertError> {
        let staged = self.files.staged();
        staged.remove()?;
        // `VACUUM INTO` writes a database in rollback mode. The switch to WAL mode goes through a
        // rollback journal, so it happens before the copy is in use. The connection closes last,
        // which deletes the WAL that the check left.
        Self::open_scratch(packed)?.pragma_update(None, "journal_mode", "WAL")?;
        Self::make_durable(&packed.0)?;
        let size = Self::len(&packed.0)?;
        // Nothing stops the conversion after this.
        self.keep_going()?;
        packed.move_to(&staged, &self.files.steps).map_err(|err| {
            // The move may have come so far that the daemon would put the copy into use, after the
            // user was told that nothing changed.
            if let Err(err) = staged.remove() {
                warn!(?err, "failed to delete the packed copy of the threads database");
            }
            ConvertError::from(err)
        })?;
        Ok(size)
    }

    fn make_durable(path: &Path) -> Result<(), ConvertError> {
        let io = |source| ConvertError::Io {
            path: path.to_path_buf(),
            source,
        };
        let file = std::fs::OpenOptions::new().write(true).open(path).map_err(io)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;

            // SQLite gives the file that `VACUUM INTO` writes the permissions that the umask allows.
            file.set_permissions(std::fs::Permissions::from_mode(0o600)).map_err(io)?;
        }
        file.sync_all().map_err(io)
    }

    /// Open a database that is deleted if anything goes wrong, so it needs no protection from that.
    fn open_scratch(file: &DbFile) -> Result<Connection, DbError> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(&file.0, flags)?;
        conn.busy_timeout(ContentFormat::BUSY_TIMEOUT)?;
        conn.pragma_update(None, "synchronous", "OFF")?;
        Ok(conn)
    }

    fn vacuum_into(
        &self,
        conn: &Connection,
        to: &DbFile,
        output: Output,
    ) -> Result<(), ConvertError> {
        *self.output.lock() = Some(output);
        // sqlx refuses such a path too, so no database that Atuin opened is at one.
        let path = to.0.to_str().ok_or_else(|| ConvertError::Io {
            path: to.0.clone(),
            source: std::io::ErrorKind::InvalidFilename.into(),
        })?;
        let written = conn.execute("VACUUM INTO ?", [path]);
        *self.output.lock() = None;
        written?;
        self.keep_going()
    }

    /// `conn`, with [`Self::tick`] interrupting its statements once the work has to stop.
    fn interruptible(&self, conn: Connection) -> Connection {
        *self.statement.lock() = Some(Interrupt::Rusqlite(conn.get_interrupt_handle()));
        conn
    }

    fn report(&self, stage: ConversionStage, done: u64, total: u64) -> Result<(), ConvertError> {
        self.progress.send_replace(ConversionProgress::at(stage, done, total));
        self.keep_going()
    }

    /// Fails once the work has to stop. The caller is told why by [`Self::why`].
    fn keep_going(&self) -> Result<(), ConvertError> {
        match *self.stopped.lock() {
            Some(_) => Err(ConvertError::Cancelled),
            None => Ok(()),
        }
    }

    fn stop(&self, why: ConvertError) {
        self.stopped.lock().get_or_insert(why);
        self.interrupt();
    }

    fn interrupt(&self) {
        if let Some(statement) = &*self.statement.lock() {
            statement.interrupt();
        }
    }

    /// Why the work failed with `err`: an interrupted statement fails with an error of its own.
    fn why(&self, err: ConvertError) -> ConvertError {
        let stopped = self.stopped.lock().take();
        if let Some(why) = stopped {
            return why;
        }
        match err {
            ConvertError::Copy(full) | ConvertError::Source(full) if full.is_disk_full() => {
                self.no_space(Self::RESERVE.as_u64())
            }
            err => err,
        }
    }

    fn tick(&self) {
        if self.stopped.lock().is_some() {
            self.interrupt();
            return;
        }
        if self.available().is_some_and(|available| available < Self::STOP_UNDER) {
            self.stop(self.no_space(Self::RESERVE.as_u64()));
            return;
        }
        if let Some(Output {
            path,
            stage,
            expected,
        }) = &*self.output.lock()
        {
            let written = std::fs::metadata(path).map_or(0, |meta| meta.len());
            self.progress.send_replace(ConversionProgress::at(*stage, written, *expected));
        }
    }

    fn require_space(&self, bytes: u64) -> Result<(), ConvertError> {
        let needed = bytes.saturating_add(Self::RESERVE.as_u64());
        match self.available() {
            Some(available) if available.as_u64() < needed => Err(self.no_space(needed)),
            _ => Ok(()),
        }
    }

    fn no_space(&self, needed: u64) -> ConvertError {
        ConvertError::NoSpace {
            needed: ByteSize::b(needed),
            available: self.available().unwrap_or_default(),
        }
    }

    /// The free space, or `None` on a disk that doesn't say.
    fn available(&self) -> Option<ByteSize> {
        let dir = self.files.lock_path();
        match Disk::of_path(dir.parent()?) {
            Ok(disk) => Some(disk.available),
            Err(err) => {
                warn!(?err, "failed to read how much disk space is free");
                None
            }
        }
    }

    fn len(path: &Path) -> Result<ByteSize, ConvertError> {
        match std::fs::metadata(path) {
            Ok(meta) => Ok(ByteSize::b(meta.len())),
            Err(source) => Err(ConvertError::Io {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    fn reach(&self, step: &'static str) -> Result<(), ConvertError> {
        info!(step, "packing the threads database");
        self.files.steps.reach(step)?;
        self.keep_going()
    }
}

/// The directory that holds everything a conversion writes before its last step. Deleted on drop.
struct WorkDir(PathBuf);

impl WorkDir {
    /// Make an empty directory at `path`, in place of what a conversion that was killed left there.
    #[cfg_attr(windows, allow(unused_mut, reason = "only Unix sets the mode"))]
    fn create(path: PathBuf) -> Result<Self, ConvertError> {
        let io = |source| ConvertError::Io {
            path: path.clone(),
            source,
        };
        match std::fs::remove_dir_all(&path) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(io(err)),
            _ => {}
        }
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;

            builder.mode(0o700);
        }
        builder.create(&path).map_err(io)?;
        Ok(Self(path))
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_dir_all(&self.0) {
            warn!(?err, path = ?self.0, "failed to delete what a smolqlite conversion wrote");
        }
    }
}

/// What is in a threads database, in a form that is equal for both formats: the rows of each table,
/// with the content of each message as it reads.
#[derive(Debug)]
struct Contents {
    tables: BTreeMap<String, Rows>,
    /// The size of the content of all messages, without compression.
    content_bytes: u64,
}

/// The number of rows, and the sum of their hashes: equal for equal rows in any order.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Rows {
    count: u64,
    hash: u128,
}

impl Contents {
    /// How many rows to read between two calls of `read`.
    const BATCH: u64 = 4096;

    /// Read every table of `conn`. Calls `read` with a number of rows each time that many more were
    /// read, and stops if it fails.
    fn read(
        conn: &Connection,
        read: &mut dyn FnMut(u64) -> Result<(), ConvertError>,
    ) -> Result<Self, ConvertError> {
        // A shadow table holds the data of a full-text index. sqlx's table differs between the
        // formats, and smolqlite's and SQLite's own say how the rows are stored.
        let tables: Vec<String> = conn
            .prepare(
                "SELECT name FROM pragma_table_list WHERE schema = 'main' AND type IN ('table', \
                 'shadow') AND name NOT IN ('_sqlx_migrations', 'messages') AND name NOT GLOB \
                 'sqlite_*' AND name NOT GLOB '_smolqlite_*'",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let mut contents = Self {
            tables: BTreeMap::new(),
            content_bytes: 0,
        };
        for table in tables {
            let columns = Self::columns(conn, &table)?;
            let sql = format!("SELECT {columns} FROM \"{table}\"");
            let rows = contents.read_rows(conn, &sql, None, read)?;
            contents.tables.insert(table, rows);
        }
        // In the order that smolqlite packs the rows in, so that each chunk is unpacked once.
        let columns = Self::columns(conn, "messages")?;
        let sql = format!(
            "SELECT content, content_z, {columns} FROM messages ORDER BY session, timestamp"
        );
        let rows = contents.read_rows(conn, &sql, Some(Inflater::new()), read)?;
        contents.tables.insert("messages".to_owned(), rows);
        Ok(contents)
    }

    /// The columns of `table` in an order that doesn't depend on its format, except for those that
    /// hold the content of a message.
    fn columns(conn: &Connection, table: &str) -> Result<String, DbError> {
        let columns: Vec<String> = conn
            .prepare(
                "SELECT '\"' || name || '\"' FROM pragma_table_info(?1) WHERE ?1 != 'messages' OR \
                 name NOT IN ('content', 'content_z', 'content_inline') ORDER BY name",
            )?
            .query_map([table], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(columns.join(", "))
    }

    /// Hash the rows that `sql` selects. With `content`, the first two columns are the content of
    /// a message.
    fn read_rows(
        &mut self,
        conn: &Connection,
        sql: &str,
        mut content: Option<Inflater>,
        read: &mut dyn FnMut(u64) -> Result<(), ConvertError>,
    ) -> Result<Rows, ConvertError> {
        let mut total = Rows::default();
        let mut stmt = conn.prepare(sql)?;
        let columns = stmt.column_count();
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let mut hasher = Xxh3Default::new();
            let first = if let Some(inflater) = &mut content {
                let text = match row.get_ref(1)? {
                    // Content that doesn't inflate reads as nothing in either format.
                    ValueRef::Blob(bytes) => {
                        inflater.inflate(bytes).map(str::as_bytes).unwrap_or_default()
                    }
                    _ => row.get_ref(0)?.as_bytes().map_err(rusqlite::Error::from)?,
                };
                self.content_bytes += text.len() as u64;
                Self::hash(&mut hasher, ValueRef::Text(text));
                2
            } else {
                0
            };
            for column in first..columns {
                Self::hash(&mut hasher, row.get_ref(column)?);
            }
            total.count += 1;
            total.hash = total.hash.wrapping_add(hasher.digest128());
            if total.count.is_multiple_of(Self::BATCH) {
                read(Self::BATCH)?;
            }
        }
        Ok(total)
    }

    /// Hash `value` with its type and length, so that no two rows hash the same bytes.
    fn hash(hasher: &mut Xxh3Default, value: ValueRef<'_>) {
        let (kind, bytes): (u8, &[u8]) = match value {
            ValueRef::Null => (0, &[]),
            ValueRef::Integer(value) => (1, &value.to_le_bytes()),
            ValueRef::Real(value) => (2, &value.to_bits().to_le_bytes()),
            ValueRef::Text(text) => (3, text),
            ValueRef::Blob(bytes) => (4, bytes),
        };
        hasher.update(&[kind]);
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }

    fn messages(&self) -> u64 {
        self.tables.get("messages").map_or(0, |rows| rows.count)
    }

    fn rows(&self) -> u64 {
        self.tables.values().map(|rows| rows.count).sum()
    }

    /// A table that `other` is missing, has more, or has with other rows.
    fn first_difference<'a>(&'a self, other: &'a Self) -> Option<&'a str> {
        self.tables
            .keys()
            .chain(other.tables.keys())
            .find(|table| self.tables.get(*table) != other.tables.get(*table))
            .map(String::as_str)
    }
}
