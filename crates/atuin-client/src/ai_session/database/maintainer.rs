use std::time::{Duration, Instant};

use bytesize::ByteSize;
use futures::future::join_all;
use rusqlite::Connection;
use strum::IntoEnumIterator as _;
use strum_macros::EnumIter;
use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;
use tracing::{info, warn};

use super::DbError;
use super::query::query_scalar;
use super::write::Writer;

#[derive(Debug)]
pub(super) struct Maintainer {
    _task: JoinSet<()>,
}

impl Maintainer {
    pub(super) fn spawn(writer: Writer) -> Self {
        Self {
            _task: JoinSet::from_iter([Self::maintain(writer)]),
        }
    }

    async fn maintain(writer: Writer) {
        // In order, so that a sidecar that was just upgraded shrinks now: the vacuum reclaims the
        // space that packing frees.
        for job in Job::iter() {
            job.attempt(&writer).await;
        }
        join_all(Job::iter().map(|job| job.repeat(&writer))).await;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumIter)]
pub(super) enum Job {
    Pack,
    Vacuum,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Progress {
    Done,
    MoreToDo,
}

impl Job {
    const PACK_BUDGET_MS: u16 = 250;

    const fn period(self) -> Duration {
        match self {
            Self::Pack => Duration::from_mins(1),
            Self::Vacuum => Duration::from_hours(1),
        }
    }

    async fn repeat(self, writer: &Writer) {
        let period = self.period();
        let mut due = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        due.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            due.tick().await;
            self.attempt(writer).await;
        }
    }

    async fn attempt(self, writer: &Writer) {
        if let Err(err) = self.run(writer).await {
            warn!(?err, job = ?self, retry_in = ?self.period(), "threads database maintenance failed");
        }
    }

    pub(super) async fn run(self, writer: &Writer) -> Result<(), DbError> {
        while writer.run(move |conn| self.step(conn)).await? == Progress::MoreToDo {}
        Ok(())
    }

    fn step(self, conn: &Connection) -> Result<Progress, DbError> {
        match self {
            Self::Pack => Self::pack(conn),
            Self::Vacuum => Self::vacuum(conn),
        }
    }

    fn pack(conn: &Connection) -> Result<Progress, DbError> {
        let started = Instant::now();
        conn.query_row("SELECT smolqlite_service(?)", [Self::PACK_BUDGET_MS], |_| Ok(()))?;
        // `smolqlite_service` doesn't say whether it finished, only stops once its budget is spent.
        if started.elapsed() < Duration::from_millis(Self::PACK_BUDGET_MS.into()) {
            Ok(Progress::Done)
        } else {
            Ok(Progress::MoreToDo)
        }
    }

    fn vacuum(conn: &Connection) -> Result<Progress, DbError> {
        let space = Space::measure(conn)?;
        if space.worth_vacuuming() {
            let started = Instant::now();
            conn.execute_batch("VACUUM")?;
            // The `VACUUM` wrote the whole database to the WAL.
            conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
            info!(?space, elapsed = ?started.elapsed(), "vacuumed the threads database");
        }
        Ok(Progress::Done)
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
