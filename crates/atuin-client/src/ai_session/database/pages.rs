//! Moving a sidecar that an older build created onto the page size this build creates one with.
//!
//! SQLite changes the page size of a database only in a `VACUUM` run outside WAL mode, and a
//! connection can leave WAL mode only while no other connection has the file open. By the time
//! migrations run, the pool and the writer hold the sidecar in WAL mode, so the move happens
//! before either opens it.

use std::path::Path;
use std::time::Instant;

use rusqlite::{Connection, ErrorCode, OpenFlags};
use tracing::{debug, info, warn};

use super::write::BUSY_TIMEOUT;
use super::{DbError, PAGE_SIZE};

/// What [`PageGrowth::try_grow`] did to a sidecar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PageGrowth {
    /// The sidecar doesn't exist yet, or its pages are already [`PAGE_SIZE`] or larger.
    Unneeded,
    /// Another connection had the sidecar open, so it keeps its pages until an open finds it
    /// alone.
    InUse,
    /// The sidecar was rewritten in [`PAGE_SIZE`] pages from pages of `from` bytes.
    Grown {
        from: u32,
    },
}

impl PageGrowth {
    /// [`Self::try_grow`] on a blocking thread, logging what it did. The sidecar keeps its pages
    /// when that fails.
    pub(super) async fn on_open(path: &Path) {
        let started = Instant::now();
        let owned = path.to_owned();
        let task = tokio::task::spawn_blocking(move || Self::try_grow(&owned));
        match task.await {
            Ok(Ok(Self::Grown { from })) => info!(
                from,
                to = PAGE_SIZE.bytes(),
                elapsed = ?started.elapsed(),
                "rewrote the threads database in larger pages"
            ),
            Ok(Ok(Self::InUse)) => {
                debug!("another connection has the threads database open; it keeps its pages");
            }
            Ok(Ok(Self::Unneeded)) => {}
            Ok(Err(err)) => warn!(
                ?err,
                path = %path.display(),
                "failed to rewrite the threads database in larger pages; it keeps its pages"
            ),
            Err(err) => {
                if let Ok(panic) = err.try_into_panic() {
                    std::panic::resume_unwind(panic);
                }
            }
        }
    }

    /// Rewrite the sidecar at `path` in [`PAGE_SIZE`] pages when an older build created it with
    /// smaller ones, unless another connection has it open.
    ///
    /// The rewrite is a `VACUUM`: it needs free space for a copy of the sidecar and for a rollback
    /// journal, and other connections wait for it. It leaves the sidecar in WAL mode unless setting
    /// that fails, which the pool's connections then set as they open.
    pub(super) fn try_grow(path: &Path) -> Result<Self, DbError> {
        let conn = match Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE) {
            Ok(conn) => conn,
            // The pool creates the sidecar with PAGE_SIZE pages.
            Err(_) if matches!(path.try_exists(), Ok(false)) => return Ok(Self::Unneeded),
            Err(err) => return Err(err.into()),
        };
        conn.busy_timeout(BUSY_TIMEOUT)?;
        let from: u32 = conn.pragma_query_value(None, "page_size", |row| row.get(0))?;
        if from >= PAGE_SIZE.bytes() {
            return Ok(Self::Unneeded);
        }

        // Reading finds the WAL, so that leaving WAL mode below is the change it checks for other
        // connections on. Each connection that has read a WAL database keeps a shared lock on it,
        // and leaving WAL mode takes an exclusive one.
        conn.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get::<_, i64>(0))?;
        let journal = conn
            .pragma_update_and_check(None, "journal_mode", "DELETE", |row| row.get::<_, String>(0));
        match journal {
            Ok(mode) if mode.eq_ignore_ascii_case("delete") => {}
            Ok(_) => return Ok(Self::InUse),
            Err(err) if err.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => {
                return Ok(Self::InUse);
            }
            Err(err) => return Err(err.into()),
        }

        let grown = conn
            .pragma_update(None, "page_size", PAGE_SIZE.bytes())
            .and_then(|()| conn.execute_batch("VACUUM"));
        let wal = conn.pragma_update(None, "journal_mode", "WAL");
        grown?;
        wal?;
        Ok(Self::Grown { from })
    }
}
