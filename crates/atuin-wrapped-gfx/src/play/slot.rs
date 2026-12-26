//! The slot between the player and the writer (02-architecture.md §2.2).

use std::collections::VecDeque;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

use super::fence::{FenceLedger, Sent};
use crate::outgoing::{Outgoing, Segment};

/// Bytes for the writer besides plain frames. Control messages go before the pending frame.
#[derive(Debug)]
pub enum Control {
    /// Mode switches, the too-small notice, resume bytes.
    Write(Vec<Segment>),
    /// `CSI 5n`, the barrier after a fence timeout (08-pacing.md §8.5).
    Barrier,
    /// Teardown steps 2-8 and a DA1, then `done.send(())` once every DA1 is answered or the
    /// final wait is over (11-session-input.md §11.5). Sent by [`Slot::suspend`], which holds
    /// frames back until [`Slot::resume`].
    Suspend {
        done: mpsc::SyncSender<()>,
    },
}

impl Control {
    /// Whether the writer writes it while the parent has the terminal: a suspend still has to
    /// give the terminal back before the job stops.
    const fn goes_out_while_lent(&self) -> bool {
        match self {
            Self::Suspend { .. } => true,
            Self::Write(_) | Self::Barrier => false,
        }
    }
}

#[derive(Debug)]
pub enum Job {
    Control(Control),
    Frame(Outgoing),
    Quit,
}

#[derive(Debug)]
pub struct Slot {
    state: Mutex<SlotState>,
    wake: Condvar,
}

#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about what the writer may take and whether it is writing"
)]
struct SlotState {
    pending: Option<(Outgoing, Instant)>,
    control: VecDeque<Control>,
    ledger: FenceLedger,
    quit: bool,
    /// Suspended: no frame is written until the resume, since the shell has the screen.
    held: bool,
    /// Lent to the parent, which writes to the terminal too: nothing but `Suspend` and `Quit` is
    /// written until [`Slot::reclaim`].
    lent: bool,
    /// The writer took a job and hasn't asked for the next one, so it may be inside a string.
    writing: bool,
}

impl Slot {
    #[must_use]
    pub const fn new(ledger: FenceLedger) -> Self {
        let state = SlotState {
            pending: None,
            control: VecDeque::new(),
            ledger,
            quit: false,
            held: false,
            lent: false,
            writing: false,
        };
        Self {
            state: Mutex::new(state),
            wake: Condvar::new(),
        }
    }

    /// Puts `frame` up for writing. A frame the writer hasn't taken is dropped (its name
    /// unlinked), so the newest frame is always the next one written.
    pub fn submit(&self, frame: Outgoing, now: Instant) {
        let replaced = self.state.lock().pending.replace((frame, now));
        self.wake.notify_all();
        // The replaced frame drops here, outside the lock: unlinking its name is a syscall.
        drop(replaced);
    }

    /// Takes back the frame the writer hasn't taken, if any.
    pub fn withdraw(&self) -> Option<Outgoing> {
        self.state.lock().pending.take().map(|(frame, _)| frame)
    }

    pub fn control(&self, message: Control) {
        self.state.lock().control.push_back(message);
        self.wake.notify_all();
    }

    /// Drops the frame the writer hasn't taken and holds back frames until [`Self::resume`],
    /// then queues [`Control::Suspend`] with `done`.
    pub fn suspend(&self, done: mpsc::SyncSender<()>) {
        let dropped = {
            let mut state = self.state.lock();
            state.held = true;
            state.control.push_back(Control::Suspend { done });
            state.pending.take()
        };
        self.wake.notify_all();
        // Unlinking the dropped frame's name is a syscall, so it happens outside the lock.
        drop(dropped);
    }

    /// Lets frames through again after [`Self::suspend`].
    pub fn resume(&self) {
        self.state.lock().held = false;
        self.wake.notify_all();
    }

    /// Lends the terminal to the parent: from now on the writer takes only `Suspend` and `Quit`.
    /// Returns whether the writer is between jobs, so the parent's bytes can't land inside ours.
    pub fn lend(&self) -> bool {
        let mut state = self.state.lock();
        state.lent = true;
        !state.writing
    }

    /// Lets the writer take every job again after [`Self::lend`].
    pub fn reclaim(&self) {
        self.state.lock().lent = false;
        self.wake.notify_all();
    }

    /// Asks the writer to write the teardown and stop.
    pub fn quit(&self) {
        self.state.lock().quit = true;
        self.wake.notify_all();
    }

    /// The writer's next job, waiting up to `timeout`: control messages first, then `Quit`
    /// (dropping any pending frame), then the pending frame unless suspended or lent; while lent,
    /// a `Suspend` is the only control message taken. For a frame or a redraw, the fence is
    /// recorded (`FenceLedger::record`, with the name moved into the ledger and
    /// `write_start = now()`) before the lock is released.
    pub fn next_job(&self, timeout: Duration, now: impl Fn() -> Instant) -> Option<Job> {
        let deadline = Instant::now().checked_add(timeout);
        let mut state = self.state.lock();
        loop {
            if let Some(job) = state.take_job(&now) {
                return Some(job);
            }
            let timed_out = if let Some(deadline) = deadline {
                self.wake.wait_until(&mut state, deadline).timed_out()
            } else {
                self.wake.wait(&mut state);
                false
            };
            if timed_out {
                return state.take_job(&now);
            }
        }
    }

    /// Runs `f` on the ledger under the lock, then wakes the writer.
    pub fn ledger<R>(&self, f: impl FnOnce(&mut FenceLedger) -> R) -> R {
        let result = f(&mut self.state.lock().ledger);
        self.wake.notify_all();
        result
    }

    /// The pending frame and outstanding fences (08-pacing.md §8.3).
    pub fn in_flight(&self) -> u32 {
        let state = self.state.lock();
        u32::from(state.pending.is_some()).saturating_add(state.ledger.outstanding())
    }
}

impl SlotState {
    fn take_job(&mut self, now: &impl Fn() -> Instant) -> Option<Job> {
        let job = self.pick_job(now);
        self.writing = job.is_some();
        job
    }

    fn pick_job(&mut self, now: &impl Fn() -> Instant) -> Option<Job> {
        if let Some(control) = self.next_control() {
            return Some(Job::Control(control));
        }
        if self.quit {
            self.pending = None;
            return Some(Job::Quit);
        }
        if self.held || self.lent {
            return None;
        }
        let (mut frame, submitted) = self.pending.take()?;
        self.record(&mut frame, submitted, now());
        Some(Job::Frame(frame))
    }

    /// The oldest control message, or while lent the oldest that still goes out.
    fn next_control(&mut self) -> Option<Control> {
        if !self.lent {
            return self.control.pop_front();
        }
        let position = self.control.iter().position(Control::goes_out_while_lent)?;
        self.control.remove(position)
    }

    fn record(&mut self, frame: &mut Outgoing, submitted: Instant, write_start: Instant) {
        self.ledger.record(Sent {
            frame: frame.frame,
            name: frame.name.take(),
            bytes: u32::try_from(frame.len()).unwrap_or(u32::MAX),
            submitted,
            write_start,
        });
    }
}
