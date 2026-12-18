//! Upkeep of stored message content: moving the zstd content of earlier builds to smolqlite, and
//! packing idle sessions.

use std::num::{NonZeroU32, NonZeroUsize};
use std::time::{Duration, Instant};

use rusqlite::{Connection, TransactionBehavior, params};
use tracing::{info, warn};

use super::query::query_scalar;
use super::write::Writer;
use super::{DbError, Inflater};

/// How long maintenance pauses after each step.
///
/// A writer that is waiting for the write lock of `store.db` tries again during the pause, because
/// SQLite's busy handler waits at most 100 ms between two tries.
const STEP_PAUSE: Duration = Duration::from_millis(150);

/// About how long one step of packing holds the write lock, in milliseconds.
///
/// smolqlite checks the budget after each chunk that it writes, so a step can run one chunk over.
const PACK_BUDGET_MS: u16 = 250;

/// How far back [`pack_as_week_old`] dates its checkpoint, in milliseconds.
///
/// It equals the idle time of the week-long tier in the smolqlite migration of `thread_messages`,
/// so that the checkpoint counts for both tiers.
const WEEK_MS: i64 = 7 * 24 * 60 * 60 * 1000;

const ZSTD_BELOW_SQL: &str = "SELECT threads_content_z_below FROM store_meta WHERE id = 0";

/// Moves the zstd content of earlier builds to smolqlite, then packs the sessions that went idle.
pub(super) async fn move_and_pack(writer: &Writer) -> Result<(), DbError> {
    move_zstd_content(writer).await?;
    run_steps(writer, pack_step).await
}

/// Moves the zstd content of earlier builds to smolqlite, then packs every stored message as if
/// each session had gone idle a week ago.
pub(super) async fn pack_as_week_old(writer: &Writer) -> Result<(), DbError> {
    move_zstd_content(writer).await?;
    let week_ago_ms = jiff::Timestamp::now().as_millisecond() - WEEK_MS;
    writer
        .run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // smolqlite names the tables of the first column that it manages `_smolqlite_1_*`,
            // and `content` is that column. smolqlite takes the newest checkpoint that is old
            // enough for a tier, so a newer checkpoint would outweigh the checkpoint that this
            // function records.
            tx.execute("DELETE FROM _smolqlite_1_checkpoints WHERE time_ms >= ?1", [week_ago_ms])?;
            tx.execute(
                "INSERT INTO _smolqlite_1_checkpoints (time_ms, counter) SELECT ?1, max(seq) FROM \
                 thread_messages HAVING max(seq) IS NOT NULL",
                [week_ago_ms],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await?;
    tokio::time::sleep(STEP_PAUSE).await;
    run_steps(writer, pack_step).await
}

/// Moves the zstd content of earlier builds into `content_inline`, in steps.
///
/// Packing must wait until the move ends. smolqlite never packs a row whose `seq` lies inside the
/// range of a packed chunk, so a row that the move writes after its session was packed would stay
/// unpacked for good.
async fn move_zstd_content(writer: &Writer) -> Result<(), DbError> {
    run_steps(writer, |conn| InflateBatch::DEFAULT.step(conn)).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Progress {
    Done,
    MoreToDo,
}

/// Runs `step` until the step reports that it's done.
///
/// Pauses after each step, so that the other writers of `store.db` can take the write lock between
/// two steps and after the last one.
async fn run_steps<S>(writer: &Writer, step: S) -> Result<(), DbError>
where
    S: Fn(&mut Connection) -> Result<Progress, DbError> + Copy + Send + 'static,
{
    loop {
        let progress = writer.run(step).await?;
        tokio::time::sleep(STEP_PAUSE).await;
        if progress == Progress::Done {
            return Ok(());
        }
    }
}

/// Returns whether rows below `store_meta.threads_content_z_below` can still hold zstd content.
fn has_zstd_content(conn: &Connection) -> rusqlite::Result<bool> {
    Ok(query_scalar::<i64>(ZSTD_BELOW_SQL).fetch_one(conn)? > 0)
}

/// How much zstd content one step of the move reads and writes.
#[derive(Debug, Clone, Copy)]
pub(super) struct InflateBatch {
    /// How many `seq` values below `store_meta.threads_content_z_below` the step covers.
    pub(super) seqs: NonZeroU32,
    /// How much content the step writes before it ends early, so that a step of large messages
    /// also holds the write lock briefly.
    pub(super) bytes: NonZeroUsize,
}

impl InflateBatch {
    const DEFAULT: Self = Self {
        seqs: NonZeroU32::new(4096).unwrap(),
        bytes: NonZeroUsize::new(16 << 20).unwrap(),
    };

    /// Moves the zstd content of the rows just below `store_meta.threads_content_z_below` into
    /// `content_inline`, and lowers that bound past the rows.
    fn step(self, conn: &mut Connection) -> Result<Progress, DbError> {
        // Most stores don't hold any zstd content, so the step reads the bound before it takes
        // the write lock.
        if !has_zstd_content(conn)? {
            return Ok(Progress::Done);
        }

        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let below: i64 = query_scalar(ZSTD_BELOW_SQL).fetch_one(&tx)?;
        let floor = below.saturating_sub(self.seqs.get().into()).max(0);
        let lowered = self.inflate_rows(&tx, floor, below)?;
        tx.execute("UPDATE store_meta SET threads_content_z_below = ?1 WHERE id = 0", [lowered])?;
        tx.commit()?;

        if lowered > 0 {
            return Ok(Progress::MoreToDo);
        }
        info!("moved the zstd content of earlier builds to smolqlite");
        Ok(Progress::Done)
    }

    /// Moves the zstd content of the rows from `seq` `below - 1` down to `floor`, and returns the
    /// bound below which zstd content can remain.
    fn inflate_rows(self, conn: &Connection, floor: i64, below: i64) -> Result<i64, DbError> {
        let mut next = conn.prepare_cached(
            "SELECT seq, content_z FROM thread_messages WHERE seq >= ?1 AND seq < ?2 AND \
             content_z IS NOT NULL ORDER BY seq DESC LIMIT 1",
        )?;
        let mut update = conn.prepare_cached(
            "UPDATE thread_messages SET content_inline = ?1, content_z = NULL WHERE seq = ?2",
        )?;
        let mut inflater = Inflater::new();
        let mut cursor = below;
        let mut written = 0;
        loop {
            let mut rows = next.query(params![floor, cursor])?;
            let Some(row) = rows.next()? else {
                return Ok(floor);
            };
            let seq: i64 = row.get(0)?;
            if written >= self.bytes.get() {
                // The next step starts at this row.
                return Ok(seq + 1);
            }
            cursor = seq;
            let inflated =
                inflater.inflate(row.get_ref(1)?.as_blob().map_err(rusqlite::Error::from)?);
            drop(rows);
            match inflated {
                Ok(content) => {
                    written += content.len();
                    update.execute(params![content, seq])?;
                }
                // Readers already fail on the content of the row, so the step skips the row.
                Err(err) => warn!(?err, seq, "skipping thread content that doesn't inflate"),
            }
        }
    }

    /// Moves zstd content in steps of this size until the move ends, and returns how many steps
    /// the move took.
    #[cfg(test)]
    pub(super) fn steps_until_done(self, conn: &mut Connection) -> Result<usize, DbError> {
        let mut steps = 1;
        while self.step(conn)? == Progress::MoreToDo {
            steps += 1;
        }
        Ok(steps)
    }
}

/// Packs the sessions that went idle, for about [`PACK_BUDGET_MS`].
fn pack_step(conn: &mut Connection) -> Result<Progress, DbError> {
    let started = Instant::now();
    conn.query_row("SELECT smolqlite_service(?)", [PACK_BUDGET_MS], |_| Ok(()))?;
    // `smolqlite_service` returns when it has finished or when its budget runs out, so a step that
    // used its whole budget counts as unfinished.
    if started.elapsed() < Duration::from_millis(PACK_BUDGET_MS.into()) {
        Ok(Progress::Done)
    } else {
        Ok(Progress::MoreToDo)
    }
}
