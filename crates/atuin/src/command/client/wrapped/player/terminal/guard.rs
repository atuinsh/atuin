//! Restoring the terminal when the film ends, however it ends.

use std::io::{self, Stdout, Write};
use std::mem;
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::cursor::{Hide, Show};
use crossterm::style::Print;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use crossterm::{execute, queue};
use parking_lot::{Mutex, const_mutex};

/// Whether a guard holds the terminal full screen and nothing has restored it yet.
///
/// Leaving the alternate screen a second time moves the cursor back to where it was before the
/// film started, in tmux and xterm, so only the first of the guard and the panic hook restores
/// the screen.
static HELD: AtomicBool = AtomicBool::new(false);

/// The escape sequence that deletes the images that the film showed.
///
/// The images belong to the alternate screen, so whatever restores the terminal writes the
/// sequence before it leaves that screen.
static ERASER: Mutex<String> = const_mutex(String::new());

/// Makes the restore of the terminal, by a guard or on a panic, write `eraser` first, so that the
/// terminal deletes the images that the film showed.
pub fn erase_images_on_exit(eraser: String) {
    *ERASER.lock() = eraser;
}

/// Puts the terminal back as the shell had it, once the guard drops.
///
/// The terminal is back before a panic's message prints, and the guard then leaves the screen
/// alone.
pub struct TerminalGuard<W: Write = Stdout> {
    out: W,
    /// Whether the film has taken this guard's terminal over full screen.
    full_screen: bool,
}

impl<W: Write> TerminalGuard<W> {
    /// Guards the terminal that `out` writes to, which the film is about to take over.
    ///
    /// The guard leaves raw mode when it drops. After [`TerminalGuard::hold`], it also deletes the
    /// film's images, leaves the alternate screen and shows the cursor.
    pub const fn new(out: W) -> Self {
        Self {
            out,
            full_screen: false,
        }
    }

    /// Records that the film has taken the terminal over full screen.
    ///
    /// Call this after `ratatui::try_init`, so that a panic deletes the film's images before
    /// ratatui's panic hook leaves the alternate screen.
    pub fn hold(&mut self) {
        restore_on_panic();
        self.full_screen = true;
        HELD.store(true, Ordering::SeqCst);
    }

    /// Gives the terminal back to the shell as the guard's drop does, except that the film's
    /// images stay on record, so that [`TerminalGuard::resume`] and the final restore delete them
    /// again.
    ///
    /// Does nothing if the terminal isn't full screen.
    pub fn suspend(&mut self) -> io::Result<()> {
        if !self.holds() {
            return Ok(());
        }
        HELD.store(false, Ordering::SeqCst);
        let raw_mode = disable_raw_mode();
        discard_input();
        let eraser = ERASER.lock().clone();
        leave_full_screen(&mut self.out, &eraser).and(raw_mode)
    }

    /// Takes the terminal over full screen again after [`TerminalGuard::suspend`].
    #[expect(
        clippy::disallowed_methods,
        reason = "this guard, and ratatui's panic hook, end the raw mode that ratatui started"
    )]
    pub fn resume(&mut self) -> io::Result<()> {
        enable_raw_mode()?;
        enter_full_screen(&mut self.out)?;
        self.full_screen = true;
        HELD.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// Whether the terminal is still full screen, which ends when a panic's hook restores it.
    pub fn holds(&self) -> bool {
        self.full_screen && HELD.load(Ordering::SeqCst)
    }
}

impl<W: Write> Drop for TerminalGuard<W> {
    fn drop(&mut self) {
        let raw_mode = disable_raw_mode();
        discard_input();
        let screen = if self.full_screen && HELD.swap(false, Ordering::SeqCst) {
            leave_full_screen(&mut self.out, &mem::take(&mut *ERASER.lock()))
        } else {
            Ok(())
        };
        if let Err(err) = raw_mode.and(screen) {
            // A terminal that has hung up can't take the message either.
            let _ = writeln!(io::stderr(), "Failed to restore the terminal: {err}");
        }
    }
}

/// Discards the input that the terminal has queued, so that the shell doesn't read it.
///
/// For example, the queue can hold late answers to the image query, or keys that the viewer
/// pressed as the film ended. The flush comes after the terminal leaves raw mode, because a
/// terminal that switches to canonical mode with unread input can make the shell print that input
/// again.
fn discard_input() {
    // TODO: Flush the console's input buffer on Windows too, which doesn't use termios.
    #[cfg(unix)]
    {
        // The controlling terminal is the terminal that crossterm reads when stdin isn't one.
        if let Ok(tty) = std::fs::File::open("/dev/tty")
            && in_foreground(&tty)
        {
            discard_queued_input(&tty);
        }
    }
}

/// Whether this process is in the foreground process group of `terminal`.
///
/// The input of a terminal belongs to the terminal's foreground job, and the terminal stops a
/// background process that flushes it.
#[cfg(unix)]
fn in_foreground(terminal: impl std::os::fd::AsFd) -> bool {
    rustix::termios::tcgetpgrp(terminal).is_ok_and(|group| group == rustix::process::getpgrp())
}

/// Discards the input that `terminal` has queued and that nothing has read.
#[cfg(unix)]
fn discard_queued_input(terminal: impl std::os::fd::AsFd) {
    let _ = rustix::termios::tcflush(terminal, rustix::termios::QueueSelector::IFlush);
}

/// Deletes the film's images, leaves the alternate screen as `ratatui::restore` does, and shows
/// the cursor, by writing to `out`.
fn leave_full_screen(out: &mut impl Write, eraser: &str) -> io::Result<()> {
    queue!(out, Print(eraser), LeaveAlternateScreen, Show)?;
    out.flush()
}

/// Enters the alternate screen again, and hides the cursor, by writing to `out`.
fn enter_full_screen(out: &mut impl Write) -> io::Result<()> {
    queue!(out, EnterAlternateScreen, Hide)?;
    out.flush()
}

/// Makes a panic delete the film's images and show the cursor if a guard holds the terminal, once
/// per process.
///
/// `ratatui::try_init` installs a panic hook that leaves raw mode and the alternate screen. This
/// hook runs first if it's installed after ratatui's hook, so the images are deleted while the
/// alternate screen that holds them is still showing. Together, the two hooks put the terminal
/// back before the panic's message prints.
fn restore_on_panic() {
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if HELD.swap(false, Ordering::SeqCst) {
            // A panic while the eraser is locked would deadlock on a second lock.
            let eraser = ERASER.try_lock().map(|mut eraser| mem::take(&mut *eraser));
            let _ = execute!(io::stdout(), Print(eraser.unwrap_or_default()), Show);
        }
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::thread;

    use rstest::rstest;

    #[cfg(unix)]
    use super::discard_queued_input;
    use super::{TerminalGuard, enter_full_screen, erase_images_on_exit, leave_full_screen};
    use crate::command::client::wrapped::player::terminal::test_child;

    /// A held guard restores the screen when it drops. On a panic, the guard leaves the screen to
    /// the panic hooks, because leaving the alternate screen again would move the cursor back
    /// over the panic's message.
    ///
    /// The cases share one test because every guard shares whether the screen is held. The test
    /// runs in a child process, so that no other test of this binary can change that state. A
    /// panic in another test would end the hold. An eraser that another test sets would leak into
    /// the cases.
    #[rstest]
    fn guard_restores_on_drop() {
        const TEST: &str = concat!(module_path!(), "::guard_restores_on_drop");
        if !test_child::is_child(TEST) {
            let output = test_child::command(TEST).output().expect("the child");
            assert!(
                output.status.success(),
                "the child failed: {}\n{}{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            );
            return;
        }

        // A guard that never held the screen leaves only raw mode.
        let mut out = Vec::new();
        drop(TerminalGuard::new(&mut out));
        assert_eq!(String::from_utf8_lossy(&out), "");

        let mut out = Vec::new();
        let mut guard = TerminalGuard::new(&mut out);
        assert!(!guard.holds());
        guard.hold();
        assert!(guard.holds());
        drop(guard);
        // Leave the alternate screen, then show the cursor.
        assert_eq!(String::from_utf8_lossy(&out), "\x1b[?1049l\x1b[?25h");

        let mut out = Vec::new();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut guard = TerminalGuard::new(&mut out);
            guard.hold();
            panic!("a panic in the frame loop");
        }));
        assert!(result.is_err());
        assert_eq!(String::from_utf8_lossy(&out), "");

        // A panic on another thread ends the hold, which the frame loop checks.
        let mut out = Vec::new();
        let mut guard = TerminalGuard::new(&mut out);
        guard.hold();
        let panicked = thread::spawn(|| panic!("a panic in the facts thread")).join();
        assert!(panicked.is_err());
        assert!(!guard.holds());
        drop(guard);
        assert_eq!(String::from_utf8_lossy(&out), "");

        // A guard deletes the film's images before it leaves the alternate screen that holds
        // them, once.
        let mut out = Vec::new();
        let mut guard = TerminalGuard::new(&mut out);
        guard.hold();
        erase_images_on_exit("<erase>".to_owned());
        drop(guard);
        assert_eq!(String::from_utf8_lossy(&out), "<erase>\x1b[?1049l\x1b[?25h");
        let mut out = Vec::new();
        let mut guard = TerminalGuard::new(&mut out);
        guard.hold();
        drop(guard);
        assert_eq!(String::from_utf8_lossy(&out), "\x1b[?1049l\x1b[?25h");
    }

    /// Entering the screen hides the cursor, and leaving it deletes the images before it shows the
    /// cursor again.
    #[rstest]
    fn suspend_leaves_the_screen_and_resume_enters_it() {
        let mut out = Vec::new();
        enter_full_screen(&mut out).unwrap();
        assert_eq!(String::from_utf8_lossy(&out), "\x1b[?1049h\x1b[?25l");

        let mut out = Vec::new();
        leave_full_screen(&mut out, "<erase>").unwrap();
        assert_eq!(String::from_utf8_lossy(&out), "<erase>\x1b[?1049l\x1b[?25h");
    }

    /// The flush removes the bytes that a terminal has queued, such as late answers to a query.
    #[cfg(unix)]
    #[rstest]
    fn discarding_input_empties_the_terminal_queue() {
        use std::fs::File;
        use std::io::{Read, Write};

        use rustix::fs::{Mode, OFlags, open};
        use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
        use rustix::termios::{OptionalActions, SpecialCodeIndex, tcgetattr, tcsetattr};

        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&master).unwrap();
        unlockpt(&master).unwrap();
        let name = ptsname(&master, Vec::new()).unwrap();
        let slave = File::from(
            open(name.as_c_str(), OFlags::RDWR | OFlags::NOCTTY, Mode::empty()).unwrap(),
        );

        // Reads return at once, so that an empty queue reads as zero bytes.
        let mut modes = tcgetattr(&slave).unwrap();
        modes.make_raw();
        modes.special_codes[SpecialCodeIndex::VMIN] = 0;
        modes.special_codes[SpecialCodeIndex::VTIME] = 0;
        tcsetattr(&slave, OptionalActions::Now, &modes).unwrap();

        // The master stays open, because closing it discards the slave's queue.
        let mut master = File::from(master);
        master.write_all(b"\x1b[?64;1;2c").unwrap();
        // The line discipline moves the bytes to the slave's queue before the write returns.
        let mut queued = [0; 1];
        assert_eq!((&slave).read(&mut queued).unwrap(), 1);
        master.write_all(b"late").unwrap();

        discard_queued_input(&slave);
        assert_eq!((&slave).read(&mut queued).unwrap(), 0);
    }
}
