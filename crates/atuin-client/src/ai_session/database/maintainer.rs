use std::path::Path;
use std::time::{Duration, Instant};

use atuin_common::os::disk::Disk;
use bytesize::ByteSize;
use futures::future::join_all;
use rusqlite::{Connection, ffi};
use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::query::query_scalar;
use super::search::Reader;
use super::write::Writer;
use super::{ContentFormat, DbError};

/// Returns the free space of the sidecar to the disk. Also packs the sidecar of
/// [`ContentFormat::Smolqlite`] as it grows, and looks for damage to it.
#[derive(Debug)]
pub(super) struct Maintainer {
    stop: CancellationToken,
    task: JoinSet<()>,
}

impl Maintainer {
    pub(super) fn spawn(format: ContentFormat, writer: Writer, reader: Reader) -> Self {
        let stop = CancellationToken::new();
        Self {
            task: JoinSet::from_iter([Self::maintain(format, writer, reader, stop.clone())]),
            stop,
        }
    }

    /// Stop once the job that is running has finished, and let go of the database.
    pub(super) async fn stop(mut self) {
        self.stop.cancel();
        while self.task.join_next().await.is_some() {}
    }

    async fn maintain(
        format: ContentFormat,
        writer: Writer,
        reader: Reader,
        stop: CancellationToken,
    ) {
        // In order, so that a sidecar that has much to pack shrinks now: the vacuum reclaims the
        // space that packing frees.
        for job in Job::of(format) {
            if stop.is_cancelled() {
                return;
            }
            job.attempt(&writer, &reader, &stop).await;
        }
        join_all(Job::of(format).iter().map(|job| job.repeat(&writer, &reader, &stop))).await;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Job {
    Pack,
    /// Rewrite the file without its free space. Captures wait for this.
    Vacuum(ContentFormat),
    /// Read the whole file for damage, so that the next daemon that starts replaces a damaged
    /// sidecar.
    Check,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Progress {
    Done,
    MoreToDo,
}

impl Job {
    const PACK_BUDGET_MS: u16 = 250;

    /// The jobs of a sidecar, in the order in which they run when it opens.
    const fn of(format: ContentFormat) -> &'static [Self] {
        match format {
            ContentFormat::PerRow => &[Self::Vacuum(ContentFormat::PerRow)],
            ContentFormat::Smolqlite => {
                &[Self::Pack, Self::Vacuum(ContentFormat::Smolqlite), Self::Check]
            }
        }
    }

    const fn period(self) -> Duration {
        match self {
            Self::Pack => Duration::from_mins(1),
            Self::Vacuum(_) => Duration::from_hours(1),
            Self::Check => Duration::from_hours(24),
        }
    }

    async fn repeat(self, writer: &Writer, reader: &Reader, stop: &CancellationToken) {
        let period = self.period();
        let mut due = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        due.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = due.tick() => {}
                () = stop.cancelled() => return,
            }
            self.attempt(writer, reader, stop).await;
        }
    }

    async fn attempt(self, writer: &Writer, reader: &Reader, stop: &CancellationToken) {
        if let Err(err) = self.run(writer, reader, stop).await {
            warn!(?err, job = ?self, retry_in = ?self.period(), "threads database maintenance failed");
        }
    }

    async fn run(
        self,
        writer: &Writer,
        reader: &Reader,
        stop: &CancellationToken,
    ) -> Result<(), DbError> {
        match self {
            Self::Pack => Self::pack_all(writer, stop).await,
            Self::Vacuum(format) => writer.run(move |conn| Self::vacuum(conn, format)).await,
            Self::Check => reader.run(Self::check).await,
        }
    }

    /// Pack everything, or until `stop` is cancelled.
    pub(super) async fn pack_all(writer: &Writer, stop: &CancellationToken) -> Result<(), DbError> {
        while !stop.is_cancelled()
            && writer.run(|conn| Self::pack(conn)).await? == Progress::MoreToDo
        {}
        Ok(())
    }

    pub(super) fn pack(conn: &Connection) -> Result<Progress, DbError> {
        Self::pack_within(conn, Self::PACK_BUDGET_MS)
    }

    /// Pack for about `budget_ms`.
    pub(super) fn pack_within(conn: &Connection, budget_ms: u16) -> Result<Progress, DbError> {
        let started = Instant::now();
        conn.query_row("SELECT smolqlite_service(?)", [budget_ms], |_| Ok(()))?;
        // `smolqlite_service` doesn't say whether it finished, only stops once its budget is spent.
        if started.elapsed() < Duration::from_millis(budget_ms.into()) {
            Ok(Progress::Done)
        } else {
            Ok(Progress::MoreToDo)
        }
    }

    /// Fails with an error that means damage if any of the file or of the packed content is damaged.
    pub(super) fn check(conn: &Connection) -> Result<(), DbError> {
        Self::check_file(conn)?;
        // SQLite can't tell that the bytes of a chunk are wrong.
        conn.query_row("SELECT sum(length(content)) FROM messages", [], |_| Ok(()))?;
        Ok(())
    }

    /// Fails with an error that means damage if SQLite finds any.
    pub(super) fn check_file(conn: &Connection) -> Result<(), DbError> {
        let found: String = query_scalar("PRAGMA quick_check(1)").fetch_one(conn)?;
        if found == "ok" {
            return Ok(());
        }
        Err(DbError::Write(rusqlite::Error::SqliteFailure(
            ffi::Error::new(ffi::SQLITE_CORRUPT),
            Some(found),
        )))
    }

    pub(super) fn vacuum(conn: &Connection, format: ContentFormat) -> Result<(), DbError> {
        let space = Space::measure(conn, format)?;
        if space.worth_vacuuming(format) {
            if let Some(dir) = conn.path().and_then(|path| Path::new(path).parent()) {
                let available = Disk::of_path(dir).map_err(DbError::Disk)?.available;
                if available < space.needed_to_vacuum() {
                    warn!(?space, %available, "not enough disk space to vacuum the threads database");
                    return Ok(());
                }
            }
            let started = Instant::now();
            conn.execute_batch("VACUUM")?;
            // The `VACUUM` wrote the whole database to the WAL.
            let busy: bool =
                conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
            if busy {
                // The writer's first commits after the readers finish truncate the WAL instead.
                warn!(
                    ?space,
                    elapsed = ?started.elapsed(),
                    "vacuumed the threads database, but readers kept its WAL from being truncated"
                );
            } else {
                info!(?space, elapsed = ?started.elapsed(), "vacuumed the threads database");
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Space {
    pub(super) file: ByteSize,
    pub(super) reclaimable: ByteSize,
}

impl Space {
    pub(super) fn measure(conn: &Connection, format: ContentFormat) -> Result<Self, DbError> {
        // SQLite caps a page at 64 KiB and a database at 4294967294 pages, so each fits a u32.
        let page_size: u32 = query_scalar("PRAGMA page_size").fetch_one(conn)?;
        let pages: u32 = query_scalar("PRAGMA page_count").fetch_one(conn)?;
        let free_pages: u32 = query_scalar("PRAGMA freelist_count").fetch_one(conn)?;
        let unused: i64 = match format {
            // Nothing shrinks a message in place, and finding this out reads every page.
            ContentFormat::PerRow => 0,
            ContentFormat::Smolqlite => {
                query_scalar("SELECT coalesce(sum(unused), 0) FROM dbstat WHERE name = 'messages'")
                    .fetch_one(conn)?
            }
        };
        let unused = u64::try_from(unused)
            .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, unused))?;
        let page_size = u64::from(page_size);
        Ok(Self {
            file: ByteSize::b(u64::from(pages) * page_size),
            reclaimable: ByteSize::b(u64::from(free_pages) * page_size) + unused,
        })
    }

    fn worth_vacuuming(self, format: ContentFormat) -> bool {
        let (least, share) = match format {
            // Only a migration or a delete frees much here, so the space would stay free for good.
            ContentFormat::PerRow => (ByteSize::mib(16), 8),
            // Packing keeps freeing space.
            ContentFormat::Smolqlite => (ByteSize::mib(64), 4),
        };
        self.reclaimable >= least
            && self.reclaimable.as_u64().saturating_mul(share) >= self.file.as_u64()
    }

    /// `VACUUM` writes what is in use to a temporary file, and from there to the WAL.
    fn needed_to_vacuum(self) -> ByteSize {
        let used = self.file.as_u64().saturating_sub(self.reclaimable.as_u64());
        ByteSize::b(used.saturating_mul(2))
    }
}

#[cfg(test)]
mod tests {
    use bytesize::ByteSize;
    use rstest::rstest;

    use super::super::ContentFormat::{self, PerRow, Smolqlite};
    use super::Space;

    #[rstest]
    #[case::upgraded_sidecar(Smolqlite, ByteSize::mib(2596), ByteSize::mib(1332), true)]
    #[case::exactly_a_quarter(Smolqlite, ByteSize::gib(1), ByteSize::mib(256), true)]
    #[case::under_a_quarter(Smolqlite, ByteSize::gib(1), ByteSize::mib(255), false)]
    #[case::small_file_mostly_free(Smolqlite, ByteSize::mib(100), ByteSize::mib(63), false)]
    #[case::fresh_file(Smolqlite, ByteSize::b(0), ByteSize::b(0), false)]
    #[case::exactly_an_eighth(PerRow, ByteSize::gib(1), ByteSize::mib(128), true)]
    #[case::under_an_eighth(PerRow, ByteSize::gib(1), ByteSize::mib(127), false)]
    #[case::little_to_gain(PerRow, ByteSize::mib(20), ByteSize::mib(15), false)]
    #[case::fresh_per_row_file(PerRow, ByteSize::b(0), ByteSize::b(0), false)]
    fn vacuums_when_enough_is_reclaimable(
        #[case] format: ContentFormat,
        #[case] file: ByteSize,
        #[case] reclaimable: ByteSize,
        #[case] expected: bool,
    ) {
        let space = Space { file, reclaimable };
        assert_eq!(space.worth_vacuuming(format), expected);
    }

    #[rstest]
    fn a_vacuum_needs_room_for_two_copies_of_what_is_in_use() {
        let space = Space {
            file: ByteSize::mib(100),
            reclaimable: ByteSize::mib(40),
        };
        assert_eq!(space.needed_to_vacuum(), ByteSize::mib(120));
    }
}
