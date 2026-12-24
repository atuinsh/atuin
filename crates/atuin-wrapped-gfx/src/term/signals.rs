//! Signals, registered once per process, and the one-session-per-process flag (11 §11.6).
//!
//! Registration is never undone, because `signal_hook::low_level::unregister` leaves the
//! handler installed and the signal caught. Instead the four ending signals carry a conditional
//! default on `idle`: with no session active they end the process exactly as if nothing were
//! registered.

use std::ffi::c_int;
use std::io::{self, Read as _};
use std::os::fd::{AsFd as _, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;
use signal_hook::consts::signal::{SIGCONT, SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGWINCH};

use super::ProbeError;
use crate::play::report::Signal;

static SIGNALS: OnceLock<SignalWatch> = OnceLock::new();
/// Held while registering, so two first probes can't both register.
static REGISTERING: Mutex<()> = parking_lot::const_mutex(());
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// A signal the input thread reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caught {
    Ending(Signal),
    Resize,
    Continue,
}

const WATCHED: [(c_int, Caught); 6] = [
    (SIGINT, Caught::Ending(Signal::Interrupt)),
    (SIGTERM, Caught::Ending(Signal::Terminate)),
    (SIGQUIT, Caught::Ending(Signal::Quit)),
    (SIGHUP, Caught::Ending(Signal::Hangup)),
    (SIGWINCH, Caught::Resize),
    (SIGCONT, Caught::Continue),
];

/// The process's signal flags and the read end of their wake pipe.
#[derive(Debug)]
pub struct SignalWatch {
    /// True while no session is active.
    idle: Arc<AtomicBool>,
    /// One flag per entry of `WATCHED`, set by its handler before the wake byte is written.
    seen: [Arc<AtomicBool>; 6],
    /// Non-blocking; a full pipe drops wake bytes, which is fine since the flags say what came.
    read: UnixStream,
}

impl SignalWatch {
    /// Readable when a watched signal arrived.
    #[must_use]
    pub fn wake_fd(&self) -> BorrowedFd<'_> {
        self.read.as_fd()
    }

    /// Drains the wake pipe, then yields each signal seen since the last call.
    pub fn take(&self) -> impl Iterator<Item = Caught> + '_ {
        let mut buf = [0_u8; 64];
        while matches!((&self.read).read(&mut buf), Ok(n) if n > 0) {}
        WATCHED
            .iter()
            .zip(&self.seen)
            .filter(|(_, flag)| flag.swap(false, Ordering::AcqRel))
            .map(|(&(_, caught), _)| caught)
    }
}

/// Registers the handlers on first use and returns the process's watch.
///
/// # Errors
/// [`ProbeError::Signals`].
pub fn watch() -> Result<&'static SignalWatch, ProbeError> {
    let _registering = REGISTERING.lock();
    if let Some(watch) = SIGNALS.get() {
        return Ok(watch);
    }
    let watch = register().map_err(ProbeError::Signals)?;
    Ok(SIGNALS.get_or_init(|| watch))
}

fn register() -> io::Result<SignalWatch> {
    let (read, write) = UnixStream::pair()?;
    read.set_nonblocking(true)?;
    write.set_nonblocking(true)?;
    let idle = Arc::new(AtomicBool::new(true));
    let seen = std::array::from_fn(|_| Arc::new(AtomicBool::new(false)));
    for (signal, caught) in WATCHED {
        if let Caught::Ending(_) = caught {
            signal_hook::flag::register_conditional_default(signal, Arc::clone(&idle))?;
        }
    }
    // The flag goes first, so it is set before the wake byte arrives.
    for (&(signal, _), flag) in WATCHED.iter().zip(&seen) {
        signal_hook::flag::register(signal, Arc::clone(flag))?;
        signal_hook::low_level::pipe::register(signal, write.try_clone()?)?;
    }
    Ok(SignalWatch { idle, seen, read })
}

/// Marks a session active until dropped.
#[derive(Debug)]
#[must_use = "dropping it frees the session flag at once"]
pub struct ActiveGuard {
    /// Set once armed: the ending signals no longer end the process.
    armed: Option<&'static SignalWatch>,
}

impl ActiveGuard {
    /// # Errors
    /// [`ProbeError::AlreadyActive`].
    pub fn take() -> Result<Self, ProbeError> {
        ACTIVE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| ProbeError::AlreadyActive)?;
        Ok(Self { armed: None })
    }

    /// Stops `watch`'s ending signals from ending the process until this guard drops.
    pub fn arm(&mut self, watch: &'static SignalWatch) {
        watch.idle.store(false, Ordering::Release);
        self.armed = Some(watch);
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        if let Some(watch) = self.armed {
            watch.idle.store(true, Ordering::Release);
        }
        ACTIVE.store(false, Ordering::Release);
    }
}
