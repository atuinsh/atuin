//! Writing to the terminal, and terminal modes that are undone when a guard is dropped, or when a
//! panic aborts the process.

use std::io;

use crossterm::terminal;

use crate::panic::OnPanicAbort;

mod writer;

pub use writer::Writer;

/// Keeps the terminal in raw mode until dropped, or until a panic aborts the process.
///
/// Raw mode belongs to the whole process, so the first of two guards to be dropped ends it.
#[must_use = "raw mode ends as soon as this is dropped"]
#[derive(Debug)]
pub struct RawModeGuard {
    _on_abort: OnPanicAbort,
}

impl RawModeGuard {
    pub fn enable() -> io::Result<Self> {
        let on_abort = OnPanicAbort::new(Box::new(|| {
            // Logging could panic, or wait for a lock that the panicking thread holds.
            let _ = terminal::disable_raw_mode();
        }));
        #[expect(clippy::disallowed_methods, reason = "this is the guard to use instead")]
        terminal::enable_raw_mode()?;
        Ok(Self {
            _on_abort: on_abort,
        })
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if let Err(err) = terminal::disable_raw_mode() {
            tracing::error!(?err, "failed to disable raw mode");
        }
    }
}
