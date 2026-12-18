use std::time::{Duration, Instant};

use bytesize::ByteSize;
use futures::future::join_all;
use rusqlite::{Connection, ffi};
use strum::IntoEnumIterator as _;
use strum_macros::EnumIter;
use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::DbError;
use super::query::query_scalar;
use super::search::Reader;
use super::write::Writer;

/// Packs the sidecar of [`ContentFormat::Smolqlite`] as it grows, and looks for damage to it.
///
/// [`ContentFormat::Smolqlite`]: super::ContentFormat::Smolqlite
#[derive(Debug)]
pub(super) struct Maintainer {
    stop: CancellationToken,
    task: JoinSet<()>,
}

impl Maintainer {
    pub(super) fn spawn(writer: Writer, reader: Reader) -> Self {
        let stop = CancellationToken::new();
        Self {
            task: JoinSet::from_iter([Self::maintain(writer, reader, stop.clone())]),
            stop,
        }
    }

    /// Stop once the job that is running has finished, and let go of the database.
    pub(super) async fn stop(mut self) {
        self.stop.cancel();
        while self.task.join_next().await.is_some() {}
    }

    async fn maintain(writer: Writer, reader: Reader, stop: CancellationToken) {
        // In order, so that a sidecar that has much to pack shrinks now: the vacuum reclaims the
        // space that packing frees.
        for job in Job::iter() {
            if stop.is_cancelled() {
                return;
            }
            job.attempt(&writer, &reader, &stop).await;
        }
        join_all(Job::iter().map(|job| job.repeat(&writer, &reader, &stop))).await;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumIter)]
pub(super) enum Job {
    Pack,
    Vacuum,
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

    const fn period(self) -> Duration {
        match self {
            Self::Pack => Duration::from_mins(1),
            Self::Vacuum => Duration::from_hours(1),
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
            Self::Vacuum => writer.run(|conn| Self::vacuum(conn)).await,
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

    fn vacuum(conn: &Connection) -> Result<(), DbError> {
        let space = Space::measure(conn)?;
        if space.worth_vacuuming() {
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
    const MIN_RECLAIMABLE: ByteSize = ByteSize::mib(64);

    pub(super) fn measure(conn: &Connection) -> Result<Self, DbError> {
        // SQLite caps a page at 64 KiB and a database at 4294967294 pages, so each fits a u32.
        let page_size: u32 = query_scalar("PRAGMA page_size").fetch_one(conn)?;
        let pages: u32 = query_scalar("PRAGMA page_count").fetch_one(conn)?;
        let free_pages: u32 = query_scalar("PRAGMA freelist_count").fetch_one(conn)?;
        let unused: i64 =
            query_scalar("SELECT coalesce(sum(unused), 0) FROM dbstat WHERE name = 'messages'")
                .fetch_one(conn)?;
        let unused = u64::try_from(unused)
            .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, unused))?;
        let page_size = u64::from(page_size);
        Ok(Self {
            file: ByteSize::b(u64::from(pages) * page_size),
            reclaimable: ByteSize::b(u64::from(free_pages) * page_size) + unused,
        })
    }

    fn worth_vacuuming(self) -> bool {
        self.reclaimable >= Self::MIN_RECLAIMABLE
            && self.reclaimable.as_u64().saturating_mul(4) >= self.file.as_u64()
    }
}

#[cfg(test)]
mod tests {
    use bytesize::ByteSize;
    use rstest::rstest;

    use super::Space;

    #[rstest]
    #[case::upgraded_sidecar(ByteSize::mib(2596), ByteSize::mib(1332), true)]
    #[case::exactly_a_quarter(ByteSize::gib(1), ByteSize::mib(256), true)]
    #[case::under_a_quarter(ByteSize::gib(1), ByteSize::mib(255), false)]
    #[case::small_file_mostly_free(ByteSize::mib(100), ByteSize::mib(63), false)]
    #[case::fresh_file(ByteSize::b(0), ByteSize::b(0), false)]
    fn vacuums_when_a_quarter_and_64_mib_are_reclaimable(
        #[case] file: ByteSize,
        #[case] reclaimable: ByteSize,
        #[case] expected: bool,
    ) {
        let space = Space { file, reclaimable };
        assert_eq!(space.worth_vacuuming(), expected);
    }
}
