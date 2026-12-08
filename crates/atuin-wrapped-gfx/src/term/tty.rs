//! Opening the terminal by name, raw mode and window size (04-detection.md §4.2).

use std::ffi::OsStr;
use std::io;
use std::num::NonZeroU16;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::path::PathBuf;
use std::sync::Arc;

use rustix::fs::{Mode, OFlags};
use rustix::termios::{OptionalActions, QueueSelector, tcflush, tcsetattr};

use super::restore::RestoreState;
use super::{ProbeError, WindowSize};
use crate::size::{Grid, PixelSize};

/// The terminal on stdout, opened twice by its path.
#[derive(Debug)]
pub struct TtyPair {
    pub input: OwnedFd,
    pub output: OwnedFd,
}

impl TtyPair {
    /// `open`, and the path it opened.
    pub(crate) fn open_named(stdout: BorrowedFd<'_>) -> Result<(Self, PathBuf), ProbeError> {
        let name = rustix::termios::ttyname(stdout, Vec::new())
            .map_err(|err| ProbeError::TtyName(err.into()))?;
        let path = PathBuf::from(OsStr::from_bytes(name.as_bytes()));
        let open = |flags: OFlags| {
            rustix::fs::open(
                name.as_c_str(),
                flags | OFlags::NOCTTY | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|err| ProbeError::Open {
                path: path.clone(),
                source: err.into(),
            })
        };
        let input = open(OFlags::RDWR | OFlags::NONBLOCK)?;
        let output = open(OFlags::WRONLY)?;
        Ok((Self { input, output }, path))
    }
}

/// The terminal's settings from before raw mode; put back on drop unless the panic hook did.
#[derive(Debug)]
#[must_use = "dropping it leaves raw mode at once"]
pub struct RawMode {
    tty: Arc<OwnedFd>,
    restore: Arc<RestoreState>,
}

impl RawMode {
    /// Switches `tty` to raw mode; `restore` holds the settings to put back.
    ///
    /// # Errors
    /// [`ProbeError::SetAttr`].
    pub fn enter(tty: Arc<OwnedFd>, restore: Arc<RestoreState>) -> Result<Self, ProbeError> {
        let mode = Self { tty, restore };
        mode.set_raw().map_err(ProbeError::SetAttr)?;
        Ok(mode)
    }

    /// The saved settings and pending input dropped, before a suspend (11-session-input.md
    /// §11.5); the terminal counts as handed back ([`RestoreState::hand_back`]) until
    /// [`Self::reenter`].
    ///
    /// # Errors
    /// What `tcsetattr` or `tcflush` returns.
    pub fn restore(&self) -> io::Result<()> {
        self.put_back()?;
        self.restore.hand_back();
        // After the restore, as in `drop`: it also clears the PENDIN that ICANON sets on macOS.
        Ok(tcflush(&*self.tty, QueueSelector::IFlush)?)
    }

    /// Raw again and pending input dropped, after a resume.
    ///
    /// # Errors
    /// What `tcsetattr` or `tcflush` returns.
    pub fn reenter(&self) -> io::Result<()> {
        // Taken back even when raw mode fails: the resume writes our modes again regardless, and
        // the teardown must undo them.
        self.restore.take_back();
        self.set_raw()?;
        Ok(tcflush(&*self.tty, QueueSelector::IFlush)?)
    }

    fn put_back(&self) -> io::Result<()> {
        Ok(tcsetattr(&*self.tty, OptionalActions::Now, self.restore.saved())?)
    }

    fn set_raw(&self) -> io::Result<()> {
        let mut raw = self.restore.saved().clone();
        raw.make_raw();
        Ok(tcsetattr(&*self.tty, OptionalActions::Now, &raw)?)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        if self.restore.termios_restored() || self.restore.is_handed_back() {
            return;
        }
        if let Err(err) = self.put_back() {
            tracing::debug!(?err, "failed to put the terminal settings back");
        }
        // The flush drops answers and keys that arrived after the last one was read, so the
        // shell doesn't see them. It comes after the restore: turning ICANON back on sets
        // PENDIN on macOS, and only a flush after it clears the flag, so `stty -g` matches.
        let _ = tcflush(&*self.tty, QueueSelector::IFlush);
    }
}

/// The window size; `None` when the terminal reports 0 rows or columns.
///
/// # Errors
/// What `tcgetwinsize` returns.
pub fn window_size(tty: BorrowedFd<'_>) -> io::Result<Option<WindowSize>> {
    let size = rustix::termios::tcgetwinsize(tty)?;
    let (Some(cols), Some(rows)) = (NonZeroU16::new(size.ws_col), NonZeroU16::new(size.ws_row))
    else {
        return Ok(None);
    };
    let px = PixelSize::new(size.ws_xpixel, size.ws_ypixel).ok();
    Ok(Some(WindowSize {
        grid: Grid { cols, rows },
        px,
    }))
}
