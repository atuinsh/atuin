//! Giving the terminal back on every path (11-session-input.md §11.7-§11.9).
//!
//! One [`RestoreState`] per session holds the teardown bytes and how many of them reached the
//! terminal. Three paths write them: the writer on quit (blocking writes on `tty_out`), the
//! panic hook and [`RestoreGuard`]'s drop (the state's non-blocking dup of `tty_in`, in a poll
//! loop with a 500 ms deadline). `written` only grows, so whoever comes second writes only what
//! is left. The write lock keeps the hook from cutting into a segment the writer is writing; the
//! hook waits for it only 200 ms, since a writer stuck on a frozen terminal never lets go.

use std::os::fd::{AsFd as _, BorrowedFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use std::{io, thread};

use parking_lot::{Mutex, MutexGuard, Once};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use rustix::termios::{OptionalActions, QueueSelector, Termios, tcflush, tcsetattr};

use super::{Caps, PlaySetup, ResizeReports, Route, SixelRegisters, SyncOutput, ThreadRole};
use crate::kitty::ImageIds;
use crate::outgoing::SegmentKind;

/// The teardown before the probe returns `Ready`: the probe may have entered the alternate
/// screen and hidden the cursor. A decline or a failed probe puts back the sixel register count
/// itself.
const BEFORE_READY: &[u8] = b"\x1b[?25h\x1b[?1049l";
const DA1: &[u8] = b"\x1b[c";
const STRING_CLOSER: &[u8] = b"\x1b\\";
/// Two closers end tmux's DCS whether or not the cut fell inside a doubled `ESC ESC`.
const WRAPPED_CLOSER: &[u8] = b"\x1b\\\x1b\\";

/// How long the hook and the guard keep writing to a terminal that doesn't drain.
const WRITE_DEADLINE: Duration = Duration::from_millis(500);
/// How long the hook and the guard wait for a writer holding the write lock.
const WRITE_LOCK_WAIT: Duration = Duration::from_millis(200);
/// How long the panic hook waits for the final DA1's answer.
const HOOK_ANSWER_WAIT: Duration = Duration::from_millis(200);
const HOOK_SLOT_WAIT: Duration = Duration::from_millis(50);
const ANSWER_POLL: Duration = Duration::from_millis(2);

/// The final DA1 waits this long for its answer, or [`REMOTE_FINAL_WAIT`] on
/// [`Route::Remote`] (11 §11.9 step 9).
pub const FINAL_WAIT: Duration = Duration::from_millis(250);
pub const REMOTE_FINAL_WAIT: Duration = Duration::from_millis(1000);

/// The active session's state, for the panic hook.
static RESTORE: Mutex<Option<Arc<RestoreState>>> = parking_lot::const_mutex(None);
static HOOK: Once = Once::new();

/// Why playback was stopped from outside the player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Panicked(ThreadRole),
    Interrupted,
}

/// The name a crate thread runs under, which tells the panic hook whose panic it saw.
#[must_use]
pub const fn thread_name(role: ThreadRole) -> &'static str {
    match role {
        ThreadRole::Writer => "awg-writer",
        ThreadRole::Input => "awg-input",
        ThreadRole::Palettes => "awg-palettes",
        ThreadRole::Gpu => "awg-gpu",
        ThreadRole::Stdin => "awg-stdin",
    }
}

fn stop_for(thread: Option<&str>) -> Stop {
    [
        ThreadRole::Writer,
        ThreadRole::Input,
        ThreadRole::Palettes,
        ThreadRole::Gpu,
        ThreadRole::Stdin,
    ]
    .into_iter()
    .find(|&role| thread == Some(thread_name(role)))
    .map_or(Stop::Interrupted, Stop::Panicked)
}

/// What the teardown undoes besides the alternate screen and the cursor (11 §11.9 steps 2-7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Teardown {
    pub sync: SyncOutput,
    /// Kitty only: the session's frame images, deleted before the alternate screen is left.
    pub kitty: Option<ImageIds>,
    pub resize_reports: ResizeReports,
    pub registers: SixelRegisters,
}

impl Teardown {
    #[must_use]
    pub fn new(caps: &Caps, setup: &PlaySetup) -> Self {
        Self {
            sync: caps.sync,
            kitty: setup.kitty.as_ref().map(|kitty| kitty.ids),
            resize_reports: setup.resize_reports,
            registers: setup.registers,
        }
    }

    /// Steps 2-8, then the final `CSI c`.
    #[must_use]
    pub fn bytes(self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.sync == SyncOutput::Supported {
            out.extend_from_slice(b"\x1b[?2026l");
        }
        if let Some(ids) = self.kitty {
            out.extend_from_slice(&ids.delete_all().bytes);
        }
        out.extend_from_slice(b"\x1b[0m\x1b[2J\x1b[?2004l\x1b[?1004l");
        if self.resize_reports == ResizeReports::On {
            out.extend_from_slice(b"\x1b[?2048l");
        }
        if self.registers == SixelRegisters::Set {
            out.extend_from_slice(b"\x1b[?1;2;0S");
        }
        out.extend_from_slice(BEFORE_READY);
        out.extend_from_slice(DA1);
        out
    }
}

/// How long the final DA1 waits for its answer on `route`.
#[must_use]
pub const fn final_wait(route: Route) -> Duration {
    match route {
        Route::Remote => REMOTE_FINAL_WAIT,
        Route::Local | Route::Tmux => FINAL_WAIT,
    }
}

/// The segment a writer was in the middle of, so a cut can be closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum OpenSegment {
    None = 0,
    String = 1,
    Wrapped = 2,
}

impl OpenSegment {
    const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::String,
            2 => Self::Wrapped,
            _ => Self::None,
        }
    }

    const fn closer(self) -> Option<&'static [u8]> {
        match self {
            Self::None => None,
            Self::String => Some(STRING_CLOSER),
            Self::Wrapped => Some(WRAPPED_CLOSER),
        }
    }
}

/// The bytes that give the terminal back, and everything needed to write them from any thread.
#[derive(Debug)]
pub struct RestoreState {
    /// Set once after the probe returns `Ready`; until then the bytes are [`BEFORE_READY`].
    ready: OnceLock<ReadyBytes>,
    /// How much of the bytes reached the terminal. Only grows.
    written: AtomicUsize,
    /// An [`OpenSegment`]: set by the writer before a string segment and cleared after its last
    /// byte, so a cut one is still set.
    open_segment: AtomicU8,
    /// Held by whoever writes to the terminal, one segment at a time.
    write_lock: Mutex<()>,
    /// A dup of `tty_in`, so non-blocking: for the hook and the guard.
    tty: OwnedFd,
    saved: Termios,
    termios_restored: AtomicBool,
    /// Between a suspend's termios restore and the resume's raw mode: see [`Self::hand_back`].
    handed_back: AtomicBool,
    stop: OnceLock<Stop>,
    /// Every DA1 written: fences and the final one. Only grows.
    da1_sent: AtomicU64,
    /// Every DA1 answer the input thread parsed. Only grows.
    da1_answered: AtomicU64,
}

#[derive(Debug)]
struct ReadyBytes {
    /// [`Teardown::bytes`]: steps 2-8, then the final DA1.
    bytes: Box<[u8]>,
    /// How long the guard waits for the final DA1's answer when it is the one to send it.
    final_wait: Duration,
}

impl RestoreState {
    /// `saved`: the settings to put back; `tty`: a dup of the non-blocking input fd.
    #[must_use]
    pub const fn new(saved: Termios, tty: OwnedFd) -> Self {
        Self {
            ready: OnceLock::new(),
            written: AtomicUsize::new(0),
            open_segment: AtomicU8::new(OpenSegment::None as u8),
            write_lock: parking_lot::const_mutex(()),
            tty,
            saved,
            termios_restored: AtomicBool::new(false),
            handed_back: AtomicBool::new(false),
            stop: OnceLock::new(),
            da1_sent: AtomicU64::new(0),
            da1_answered: AtomicU64::new(0),
        }
    }

    /// Set once by the panic hook; read by the player on each wake.
    #[must_use]
    pub fn stopped(&self) -> Option<Stop> {
        self.stop.get().copied()
    }

    /// Writes what is left of the teardown bytes, then `CSI c`, and waits up to `wait` for its
    /// answer (11-session-input.md §11.9 steps 1-9).
    ///
    /// A second call writes nothing, and so does one while handed back. Before the probe returned
    /// `Ready` the bytes have no `CSI c`, so nothing is waited for.
    ///
    /// # Errors
    /// The first write error.
    pub fn finish(&self, out: BorrowedFd<'_>, wait: Duration) -> io::Result<()> {
        if self.is_handed_back() {
            return Ok(());
        }
        let deadline = Instant::now().checked_add(WRITE_DEADLINE);
        let target = {
            // Writing without the lock after the wait is deliberate: step 1 closes the segment
            // a stuck or panicked writer left open.
            let _lock = self.write_lock.try_lock_for(WRITE_LOCK_WAIT);
            self.close_cut_segment(out, deadline)?;
            self.write_rest(out, deadline)?
        };
        if let Some(target) = target {
            self.wait_for_answer(target, wait);
        }
        Ok(())
    }

    /// Sets the teardown bytes from the probe's result. Only the first call counts.
    pub fn set_teardown(&self, teardown: Teardown, final_wait: Duration) {
        let ready = ReadyBytes {
            bytes: teardown.bytes().into_boxed_slice(),
            final_wait,
        };
        if self.ready.set(ready).is_err() {
            tracing::debug!("the teardown bytes were already set");
        }
    }

    /// Steps 2-8 without the final DA1, for a suspend; writing them leaves `written` alone,
    /// since the same bytes are needed again at the end.
    #[must_use]
    pub fn suspend_bytes(&self) -> &[u8] {
        let bytes = self.bytes();
        bytes.strip_suffix(DA1).unwrap_or(bytes)
    }

    /// The write lock for one segment of `kind`, or `None` once the panic hook has stopped the
    /// session. A string segment stays recorded as open until [`SegmentLock::write`] finishes.
    pub fn lock_segment(&self, kind: SegmentKind) -> Option<SegmentLock<'_>> {
        let lock = self.write_lock.lock();
        if self.stopped().is_some() {
            return None;
        }
        let open = match kind {
            SegmentKind::Plain => OpenSegment::None,
            SegmentKind::String => OpenSegment::String,
            SegmentKind::Wrapped => OpenSegment::Wrapped,
        };
        self.open_segment.store(open as u8, Ordering::Release);
        Some(SegmentLock {
            state: self,
            _lock: lock,
        })
    }

    /// Counts a DA1 about to be written; call before the write so its answer can't come first.
    pub fn note_da1_sent(&self) {
        self.da1_sent.fetch_add(1, Ordering::AcqRel);
    }

    /// Waits up to `wait` for the answer to every DA1 sent so far.
    pub fn wait_for_answers(&self, wait: Duration) {
        self.wait_for_answer(self.da1_sent.load(Ordering::Acquire), wait);
    }

    /// Counts a DA1 answer (input thread).
    pub fn note_da1_answer(&self) {
        self.da1_answered.fetch_add(1, Ordering::AcqRel);
    }

    /// Marks the terminal as the shell's once a suspend put the saved settings back. Until
    /// [`Self::take_back`], the teardown writes nothing and the settings stay as they are: the
    /// suspend already gave the terminal back, and a background job that writes settings or reads
    /// answers is stopped by SIGTTOU or SIGTTIN.
    pub fn hand_back(&self) {
        self.handed_back.store(true, Ordering::Release);
    }

    pub fn take_back(&self) {
        self.handed_back.store(false, Ordering::Release);
    }

    #[must_use]
    pub fn is_handed_back(&self) -> bool {
        self.handed_back.load(Ordering::Acquire)
    }

    /// Whether the panic hook already put the saved settings back.
    #[must_use]
    pub fn termios_restored(&self) -> bool {
        self.termios_restored.load(Ordering::Acquire)
    }

    #[must_use]
    pub const fn saved(&self) -> &Termios {
        &self.saved
    }

    fn bytes(&self) -> &[u8] {
        self.ready.get().map_or(BEFORE_READY, |ready| &ready.bytes)
    }

    fn close_cut_segment(&self, out: BorrowedFd<'_>, deadline: Option<Instant>) -> io::Result<()> {
        let open = self.open_segment.swap(OpenSegment::None as u8, Ordering::AcqRel);
        let Some(closer) = OpenSegment::from_u8(open).closer() else {
            return Ok(());
        };
        let mut rest = closer;
        while !rest.is_empty() {
            let n = write_some(out, rest, deadline)?;
            rest = rest.get(n..).unwrap_or_default();
        }
        Ok(())
    }

    /// Writes `bytes[written..]`; returns the count the final DA1's answer must reach when this
    /// call is the one that started writing it.
    fn write_rest(
        &self,
        out: BorrowedFd<'_>,
        deadline: Option<Instant>,
    ) -> io::Result<Option<u64>> {
        let bytes = self.bytes();
        let Some(ready) = self.ready.get() else {
            self.write_counted(out, bytes, deadline)?;
            return Ok(None);
        };
        let steps = ready.bytes.strip_suffix(DA1).unwrap_or(&ready.bytes);
        self.write_counted(out, steps, deadline)?;
        let target = (self.written.load(Ordering::Acquire) == steps.len())
            .then(|| self.da1_sent.fetch_add(1, Ordering::AcqRel).saturating_add(1));
        self.write_counted(out, bytes, deadline)?;
        Ok(target)
    }

    /// Writes `bytes[written..]`, adding each write's count to `written`.
    fn write_counted(
        &self,
        out: BorrowedFd<'_>,
        bytes: &[u8],
        deadline: Option<Instant>,
    ) -> io::Result<()> {
        loop {
            let start = self.written.load(Ordering::Acquire);
            let Some(rest) = bytes.get(start..).filter(|rest| !rest.is_empty()) else {
                return Ok(());
            };
            let n = write_some(out, rest, deadline)?;
            self.written.fetch_add(n, Ordering::AcqRel);
        }
    }

    fn wait_for_answer(&self, target: u64, wait: Duration) {
        let deadline = Instant::now().checked_add(wait);
        while self.da1_answered.load(Ordering::Acquire) < target
            && deadline.is_some_and(|deadline| Instant::now() < deadline)
        {
            thread::sleep(ANSWER_POLL);
        }
    }

    /// 11 §11.7 step 6.
    fn restore_termios(&self) {
        if self.is_handed_back() {
            return;
        }
        // Errors are dropped: the hook has no one to tell, and `RawMode` tries again on drop.
        // The flush follows the restore so it also clears the PENDIN that turning ICANON back
        // on sets on macOS.
        if tcsetattr(&self.tty, OptionalActions::Now, &self.saved).is_ok() {
            self.termios_restored.store(true, Ordering::Release);
        }
        let _ = tcflush(&self.tty, QueueSelector::IFlush);
    }
}

/// The write lock, held while one segment is written.
#[derive(Debug)]
#[must_use = "the lock is released when this is dropped"]
pub struct SegmentLock<'a> {
    state: &'a RestoreState,
    _lock: MutexGuard<'a, ()>,
}

impl SegmentLock<'_> {
    /// Writes `bytes` whole with blocking writes; once the last byte is out, the segment no
    /// longer counts as open.
    ///
    /// # Errors
    /// The first write error; `Errno::IO` when a write takes nothing.
    pub fn write(self, out: BorrowedFd<'_>, mut bytes: &[u8]) -> Result<(), Errno> {
        while !bytes.is_empty() {
            match rustix::io::write(out, bytes) {
                Ok(0) => return Err(Errno::IO),
                Ok(n) => bytes = bytes.get(n..).unwrap_or_default(),
                Err(Errno::INTR) => {}
                Err(err) => return Err(err),
            }
        }
        self.state.open_segment.store(OpenSegment::None as u8, Ordering::Release);
        Ok(())
    }
}

/// One write of a prefix of `bytes`, waiting for room until `deadline` on a non-blocking fd.
fn write_some(out: BorrowedFd<'_>, bytes: &[u8], deadline: Option<Instant>) -> io::Result<usize> {
    loop {
        match rustix::io::write(out, bytes) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => return Ok(n),
            Err(Errno::INTR) => {}
            Err(Errno::AGAIN) => wait_writable(out, deadline)?,
            Err(err) => return Err(err.into()),
        }
    }
}

fn wait_writable(out: BorrowedFd<'_>, deadline: Option<Instant>) -> io::Result<()> {
    let left = deadline
        .map_or(Duration::ZERO, |deadline| deadline.saturating_duration_since(Instant::now()));
    if left.is_zero() {
        return Err(io::ErrorKind::TimedOut.into());
    }
    let mut fds = [PollFd::new(&out, PollFlags::OUT)];
    match poll(&mut fds, Some(&timespec(left))) {
        Ok(_) | Err(Errno::INTR) => Ok(()),
        Err(err) => Err(err.into()),
    }
}

/// `duration` for `poll`, capped at what `Timespec` holds.
pub fn timespec(duration: Duration) -> Timespec {
    Timespec::try_from(duration).unwrap_or(Timespec {
        tv_sec: i64::MAX,
        tv_nsec: 0,
    })
}

/// Registers a session's state with the panic hook until dropped, then gives the terminal back
/// with whatever bytes are left.
#[derive(Debug)]
#[must_use = "dropping the guard writes the teardown at once"]
pub struct RestoreGuard {
    state: Arc<RestoreState>,
}

impl RestoreGuard {
    /// Installs the panic hook on first use in the process and points it at `state`.
    pub fn new(state: Arc<RestoreState>) -> Self {
        HOOK.call_once(chain_hook);
        *RESTORE.lock() = Some(Arc::clone(&state));
        Self { state }
    }

    #[must_use]
    pub const fn state(&self) -> &Arc<RestoreState> {
        &self.state
    }
}

impl Drop for RestoreGuard {
    fn drop(&mut self) {
        let state = &self.state;
        let wait = state.ready.get().map_or(Duration::ZERO, |ready| ready.final_wait);
        if let Err(err) = state.finish(state.tty.as_fd(), wait) {
            tracing::debug!(?err, "failed to write the terminal's restore bytes");
        }
        let mut slot = RESTORE.lock();
        if slot.as_ref().is_some_and(|active| Arc::ptr_eq(active, state)) {
            *slot = None;
        }
    }
}

/// Puts our hook in front of the one installed now.
fn chain_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_on_panic();
        previous(info);
    }));
}

/// 11 §11.7 steps 1-6, then tmux's passthrough, which the bytes of those steps may need. The
/// caller runs the previous hook (step 7).
fn restore_on_panic() {
    let Some(state) = RESTORE.try_lock_for(HOOK_SLOT_WAIT).and_then(|slot| slot.clone()) else {
        return;
    };
    let _ = state.stop.set(stop_for(thread::current().name()));
    // A write error is dropped: the previous hook prints the panic, and `RestoreGuard` tries the
    // rest again on drop.
    let _ = state.finish(state.tty.as_fd(), HOOK_ANSWER_WAIT);
    state.restore_termios();
    super::tmux::PassthroughGuard::restore_on_panic(HOOK_SLOT_WAIT);
}
