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
    const PASS_BUDGET: Duration = Duration::from_millis(250);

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
        let budget_ms = u16::try_from(Self::PASS_BUDGET.as_millis()).unwrap_or(u16::MAX);
        let started = Instant::now();
        conn.query_row("SELECT smolqlite_service(?)", [budget_ms], |_| Ok(()))?;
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
    pub(super) file_bytes: i64,
    pub(super) reclaimable_bytes: i64,
}

impl Space {
    /// Reclaimable space below which a `VACUUM`, which rewrites the whole file, is not worth it.
    const MIN_RECLAIMABLE_BYTES: i64 = 64 * 1024 * 1024;

    /// Count free pages, and the unused bytes left inside `messages`' pages.
    ///
    /// Reads every page of `messages`: about 0.3 s for a 1.2 GB table.
    pub(super) fn measure(conn: &Connection) -> Result<Self, DbError> {
        let page_size: i64 = query_scalar("PRAGMA page_size").fetch_one(conn)?;
        let pages: i64 = query_scalar("PRAGMA page_count").fetch_one(conn)?;
        let free_pages: i64 = query_scalar("PRAGMA freelist_count").fetch_one(conn)?;
        let unused_bytes: i64 =
            query_scalar("SELECT coalesce(sum(unused), 0) FROM dbstat WHERE name = 'messages'")
                .fetch_one(conn)?;
        Ok(Self {
            file_bytes: pages.saturating_mul(page_size),
            reclaimable_bytes: free_pages.saturating_mul(page_size).saturating_add(unused_bytes),
        })
    }

    /// Whether at least a quarter of the file, and [`Self::MIN_RECLAIMABLE_BYTES`], is
    /// reclaimable.
    const fn worth_vacuuming(self) -> bool {
        self.reclaimable_bytes >= Self::MIN_RECLAIMABLE_BYTES
            && self.reclaimable_bytes.saturating_mul(4) >= self.file_bytes
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::Space;

    const MIB: i64 = 1024 * 1024;

    #[rstest]
    #[case::upgraded_sidecar(2596 * MIB, 1332 * MIB, true)]
    #[case::exactly_a_quarter(1024 * MIB, 256 * MIB, true)]
    #[case::under_a_quarter(1024 * MIB, 255 * MIB, false)]
    #[case::small_file_mostly_free(100 * MIB, 63 * MIB, false)]
    #[case::fresh_file(0, 0, false)]
    fn vacuums_when_a_quarter_and_64_mib_are_reclaimable(
        #[case] file_bytes: i64,
        #[case] reclaimable_bytes: i64,
        #[case] expected: bool,
    ) {
        let space = Space {
            file_bytes,
            reclaimable_bytes,
        };
        assert_eq!(space.worth_vacuuming(), expected);
    }
}
