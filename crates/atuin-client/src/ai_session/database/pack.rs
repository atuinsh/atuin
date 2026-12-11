//! Packs message content into smolqlite's zstd chunks in the background, and returns the space
//! that packing frees to the filesystem.
//!
//! smolqlite packs a session once it has gone as long without a new message as migration 11's
//! first tier says. It learns how long from its own `smolqlite_service` calls, so the calls have to
//! keep coming while the sidecar is open. Each pass runs on the writer, between appends, for at
//! most [`Packer::PASS_BUDGET`]. A pass that used its whole budget probably left work behind, so
//! the next one starts right away.
//!
//! A packed row keeps its place in `messages` with empty content, so packing mostly leaves part
//! full leaf pages behind rather than free ones. On a copy of a real 2.6 GB sidecar, packing freed
//! 391 MiB of pages and left another 941 MiB unused inside `messages`. Only a `VACUUM` gives that
//! space back, so [`Space`] counts both.

use std::time::{Duration, Instant};

use bytesize::ByteSize;
use rusqlite::Connection;
use tokio::time::{Interval, MissedTickBehavior};
use tokio_util::task::AbortOnDropHandle;
use tracing::{info, warn};

use super::DbError;
use super::query::query_scalar;
use super::write::Writer;

/// The background task packing the sidecar, stopped when this drops.
#[derive(Debug)]
pub(super) struct Packer {
    _task: AbortOnDropHandle<()>,
}

impl Packer {
    /// How often smolqlite looks for idle sessions. Packing an hour-idle session a minute late
    /// costs nothing.
    const PACK_PERIOD: Duration = Duration::from_mins(1);

    /// How often to measure whether a `VACUUM` is worth it. A session is packed an hour after its
    /// last message at the soonest, so measuring more often finds nothing new.
    const VACUUM_PERIOD: Duration = Duration::from_hours(1);

    /// The longest one pass holds the writer, so an append waits at most this long for it.
    const PASS_BUDGET: Duration = Duration::from_millis(Self::PASS_BUDGET_MS as u64);

    /// [`Self::PASS_BUDGET`] as `smolqlite_service` takes it: whole milliseconds, at most
    /// `u16::MAX` of them.
    const PASS_BUDGET_MS: u16 = 250;

    pub(super) fn spawn(writer: Writer) -> Self {
        Self {
            _task: AbortOnDropHandle::new(tokio::spawn(Self::run(writer))),
        }
    }

    async fn run(writer: Writer) {
        let mut pack = Self::interval(Self::PACK_PERIOD);
        let mut vacuum = Self::interval(Self::VACUUM_PERIOD);
        loop {
            tokio::select! {
                _ = pack.tick() => {
                    if let Err(err) = Self::pack(&writer).await {
                        warn!(?err, "failed to pack thread content; trying again in a minute");
                    }
                }
                _ = vacuum.tick() => {
                    if let Err(err) = writer.run(Self::vacuum_if_worth_it).await {
                        warn!(?err, "failed to vacuum the threads database; trying again in an hour");
                    }
                }
            }
        }
    }

    /// An interval whose first tick is a whole period away, so opening the sidecar costs nothing.
    fn interval(period: Duration) -> Interval {
        let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        interval
    }

    async fn pack(writer: &Writer) -> Result<(), DbError> {
        loop {
            let elapsed = writer.run(Self::pass).await?;
            if elapsed < Self::PASS_BUDGET {
                return Ok(());
            }
            // Let the appends that queued behind the pass take the writer first.
            tokio::task::yield_now().await;
        }
    }

    /// One `smolqlite_service` call, and how long it took.
    fn pass(conn: &mut Connection) -> Result<Duration, DbError> {
        let started = Instant::now();
        conn.query_row("SELECT smolqlite_service(?)", [Self::PASS_BUDGET_MS], |_| Ok(()))?;
        Ok(started.elapsed())
    }

    fn vacuum_if_worth_it(conn: &mut Connection) -> Result<(), DbError> {
        let space = Space::measure(conn)?;
        if !space.worth_vacuuming() {
            return Ok(());
        }

        let started = Instant::now();
        conn.execute_batch("VACUUM")?;
        // The VACUUM wrote the whole database to the WAL. Give that space back too.
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        info!(?space, elapsed = ?started.elapsed(), "vacuumed the threads database");
        Ok(())
    }
}

/// How much of the sidecar's file a `VACUUM` would give back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Space {
    pub(super) file: ByteSize,
    pub(super) reclaimable: ByteSize,
}

impl Space {
    /// Reclaimable space below which a `VACUUM`, which rewrites the whole file, is not worth it.
    const MIN_RECLAIMABLE: ByteSize = ByteSize::mib(64);

    /// Count free pages, and the unused bytes left inside `messages`' pages.
    ///
    /// Reads every page of `messages`: about 0.3 s for a 1.2 GB table.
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

    /// Whether at least a quarter of the file, and [`Self::MIN_RECLAIMABLE`], is reclaimable.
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
