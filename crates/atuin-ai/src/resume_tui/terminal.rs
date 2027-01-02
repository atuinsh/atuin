//! Terminal setup for the picker: raw mode, alternate screen (unless inline), mouse, bracketed
//! paste and keyboard enhancement, restored on drop, and on a panic before the panic is reported.
//! Mirrors the history search's `Stdout`.
//!
//! Also the picker's input: [`Events`] reads terminal events on a thread of its own.

use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use atuin_common::terminal::{RawModeGuard, Writer};
use crossterm::event::Event;
#[cfg(not(target_os = "windows"))]
use crossterm::event::{
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::{cursor, event, execute, terminal};
use parking_lot::{Mutex, Once};
use tokio::sync::mpsc;

/// How long [`Events`] waits for input before letting go of crossterm's input lock, so a cursor
/// position query (which gives up after two seconds without it) always gets its turn.
const POLL: Duration = Duration::from_millis(100);
/// How long [`Events`] waits once no input has come for as long. Each wait ends in about a
/// millisecond of busy polling (crossterm rounds what's left down to whole milliseconds, and polls
/// without a timeout until it's gone), so an idle picker waits longer. The cursor position queries
/// follow input (a resize, ctrl-l), and so still get their turn within [`POLL`]. Not on Windows,
/// where a resumed agent runs beside the picker on the same console, and a reader still waiting
/// would take its first key.
const IDLE_POLL: Duration = Duration::from_secs(1);

/// Terminal events, read on a thread of their own.
///
/// crossterm's `EventStream` waits for input holding crossterm's input lock for as long as none
/// comes. Anything that asks the terminal something meanwhile (ratatui asks where the cursor is
/// when it clears or resizes an inline viewport) can't take the lock, gives up after two seconds,
/// and fails with "The cursor position could not be read within a normal duration". The picker
/// often ends on a worker's answer (enter waits for the session's plan) while such a wait is
/// going on, so it failed on its way out. This waits in short polls instead, as the history
/// search does, letting go of the lock between them.
pub struct Events {
    rx: mpsc::UnboundedReceiver<io::Result<Event>>,
    stop: Arc<AtomicBool>,
}

impl Events {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        std::thread::spawn(move || {
            let mut last = Instant::now();
            while !stopped.load(Ordering::Relaxed) && !tx.is_closed() {
                let wait = if cfg!(windows) || last.elapsed() < IDLE_POLL {
                    POLL
                } else {
                    IDLE_POLL
                };
                let event = match event::poll(wait) {
                    Ok(false) => continue,
                    Ok(true) => event::read(),
                    Err(e) => Err(e),
                };
                last = Instant::now();
                let failed = event.is_err();
                if tx.send(event).is_err() || failed {
                    return;
                }
            }
        });
        Self { rx, stop }
    }

    /// Whether more input is waiting: the picker catches up with it before drawing again.
    pub fn behind(&self) -> bool {
        !self.rx.is_empty()
    }

    /// The next event; `None` once reading has failed.
    pub async fn next(&mut self) -> Option<io::Result<Event>> {
        self.rx.recv().await
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// How the terminal was set up, while it is: what a panic has to undo.
static SETUP: Mutex<Option<(bool, bool)>> = Mutex::new(None);

fn take_setup() -> Option<(bool, bool)> {
    SETUP.lock().take()
}

/// Put the terminal back as [`TuiStdout::new`] found it, before a panic is reported, so the report
/// is readable and the shell isn't left in raw mode with the mouse captured. Once per process;
/// it does nothing while no picker is open.
fn restore_on_panic() {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if let Some((inline_mode, no_mouse)) = take_setup()
                && let Ok(mut writer) = Writer::new()
            {
                restore(&mut writer, inline_mode, no_mouse);
                // The guard's drop would come after the report.
                let _ = terminal::disable_raw_mode();
            }
            previous(info);
        }));
    });
}

/// Undo what [`TuiStdout::new`] did to the terminal, except for raw mode.
fn restore(writer: &mut Writer, inline_mode: bool, no_mouse: bool) {
    #[cfg(not(target_os = "windows"))]
    let _ = execute!(writer, PopKeyboardEnhancementFlags);
    if !inline_mode {
        let _ = execute!(writer, terminal::LeaveAlternateScreen);
    }
    if !no_mouse {
        let _ = execute!(writer, event::DisableMouseCapture);
    }
    let _ = execute!(writer, event::DisableBracketedPaste);
    // Ratatui hides the cursor on some screens, and shows it again only as it drops.
    let _ = execute!(writer, cursor::Show);
}

pub struct TuiStdout {
    writer: Writer,
    inline_mode: bool,
    no_mouse: bool,
    _raw_mode: RawModeGuard,
}

#[cfg(not(target_os = "windows"))]
fn keyboard_enhancement_flags() -> KeyboardEnhancementFlags {
    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
        | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
}

impl TuiStdout {
    pub fn new(inline_mode: bool, no_mouse: bool) -> io::Result<Self> {
        restore_on_panic();
        *SETUP.lock() = Some((inline_mode, no_mouse));
        let raw_mode = RawModeGuard::enable()?;
        let mut writer = Writer::new()?;
        if !inline_mode {
            execute!(writer, terminal::EnterAlternateScreen)?;
        }
        if !no_mouse {
            execute!(writer, event::EnableMouseCapture)?;
        }
        execute!(writer, event::EnableBracketedPaste)?;
        // REPORT_ALL_KEYS_AS_ESCAPE_CODES drops layout text because crossterm cannot request associated text.
        #[cfg(not(target_os = "windows"))]
        execute!(writer, PushKeyboardEnhancementFlags(keyboard_enhancement_flags()))?;
        Ok(Self {
            writer,
            inline_mode,
            no_mouse,
            _raw_mode: raw_mode,
        })
    }
}

impl Drop for TuiStdout {
    fn drop(&mut self) {
        // Already undone when a panic's hook got here first.
        if take_setup().is_some() {
            restore(&mut self.writer, self.inline_mode, self.no_mouse);
        }
    }
}

impl Write for TuiStdout {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.writer.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

#[cfg(all(test, not(target_os = "windows")))]
mod tests {
    use rstest::rstest;

    #[rstest]
    fn keyboard_enhancement_flags_omit_report_all_keys() {
        use super::{KeyboardEnhancementFlags, keyboard_enhancement_flags};

        let flags = keyboard_enhancement_flags();
        assert!(flags.contains(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES));
        assert!(flags.contains(KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS));
        assert!(!flags.contains(KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES));
    }
}
