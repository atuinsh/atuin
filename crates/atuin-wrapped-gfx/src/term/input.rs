//! The input thread: keys, answers, signals and the wake pipe (02 §2.2, 11 §11.1).

use std::io::{Read as _, Write as _};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, poll};
use rustix::io::Errno;

use super::ThreadRole;
use super::parse::{Answer, Parsed, Parser};
use super::restore::{RestoreState, thread_name, timespec};
use super::signals::{Caught, SignalWatch};
use crate::play::PlayError;
use crate::play::event::Event;
use crate::play::fence::{Da1Outcome, FenceLedger, StatusOutcome};
use crate::play::slot::Slot;

/// The longest the thread sleeps before it checks for a stop.
const POLL_SLICE: Duration = Duration::from_millis(100);
const READ_BYTES: usize = 4096;

/// The `awg-input` thread. Dropping it stops and joins the thread.
#[derive(Debug)]
pub struct InputHandle {
    stop: Arc<AtomicBool>,
    /// Write end of the wake pipe.
    wake: UnixStream,
    thread: Option<JoinHandle<()>>,
}

impl InputHandle {
    /// Starts the `awg-input` thread.
    ///
    /// # Errors
    /// [`PlayError::Spawn`] with [`ThreadRole::Input`].
    pub fn spawn(
        tty_in: Arc<OwnedFd>,
        signals: &'static SignalWatch,
        slot: Arc<Slot>,
        restore: Arc<RestoreState>,
        events: mpsc::Sender<Event>,
    ) -> Result<Self, PlayError> {
        let spawn_error = |source| PlayError::Spawn {
            role: ThreadRole::Input,
            source,
        };
        let (woken, wake) = UnixStream::pair().map_err(spawn_error)?;
        woken.set_nonblocking(true).map_err(spawn_error)?;
        wake.set_nonblocking(true).map_err(spawn_error)?;
        let stop = Arc::new(AtomicBool::new(false));
        let reader = Reader {
            tty: tty_in,
            signals,
            slot,
            restore,
            events,
            woken,
            stop: Arc::clone(&stop),
        };
        let thread = thread::Builder::new()
            .name(thread_name(ThreadRole::Input).to_owned())
            .spawn(move || reader.run())
            .map_err(spawn_error)?;
        Ok(Self {
            stop,
            wake,
            thread: Some(thread),
        })
    }
}

impl Drop for InputHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // A full pipe already holds a wake byte, so a failed write is fine.
        let _ = (&self.wake).write(&[1]);
        if let Some(thread) = self.thread.take() {
            // A panic was already reported by the panic hook.
            let _ = thread.join();
        }
    }
}

struct Reader {
    tty: Arc<OwnedFd>,
    signals: &'static SignalWatch,
    slot: Arc<Slot>,
    restore: Arc<RestoreState>,
    events: mpsc::Sender<Event>,
    /// Read end of the wake pipe.
    woken: UnixStream,
    stop: Arc<AtomicBool>,
}

/// What `poll` found ready.
#[derive(Debug, Clone, Copy)]
struct Polled {
    tty: PollFlags,
    /// Whether the poll asked for input: false while handed back.
    reading: bool,
    signals: bool,
    woken: bool,
}

impl Reader {
    fn run(self) {
        let mut parser = Parser::new();
        let mut parsed = Vec::new();
        let mut buf = [0_u8; READ_BYTES];
        while !self.stop.load(Ordering::Acquire) && self.restore.stopped().is_none() {
            let polled = match self.poll(parser.deadline()) {
                Ok(polled) => polled,
                Err(err) => {
                    tracing::debug!(?err, "failed to poll the terminal");
                    let _ = self.events.send(Event::TerminalGone);
                    return;
                }
            };
            if polled.woken {
                drain(&self.woken);
            }
            if polled.signals {
                for caught in self.signals.take() {
                    self.send(signal_event(caught));
                }
            }
            if !polled.tty.is_empty() {
                // Asked for nothing, only a hang-up or an error wakes the poll.
                if !polled.reading {
                    return self.send(Event::TerminalGone);
                }
                match rustix::io::read(&*self.tty, &mut buf) {
                    Ok(0) | Err(Errno::IO) => return self.send(Event::TerminalGone),
                    Ok(n) => {
                        parser.feed(buf.get(..n).unwrap_or_default(), Instant::now(), &mut parsed);
                    }
                    // A hang-up with nothing to read would wake every poll: the terminal is gone.
                    Err(Errno::AGAIN) if polled.tty.intersects(gone_flags()) => {
                        return self.send(Event::TerminalGone);
                    }
                    Err(Errno::INTR | Errno::AGAIN) => {}
                    Err(err) => {
                        tracing::debug!(?err, "failed to read the terminal");
                        return self.send(Event::TerminalGone);
                    }
                }
            }
            parser.tick(Instant::now(), &mut parsed);
            for item in std::mem::take(&mut parsed) {
                if let Some(event) = self.event(item) {
                    self.send(event);
                }
            }
        }
    }

    /// Waits up to 100 ms, or until the parser's deadline when that is sooner.
    fn poll(&self, deadline: Option<Instant>) -> rustix::io::Result<Polled> {
        let wait = deadline.map_or(POLL_SLICE, |deadline| {
            deadline.saturating_duration_since(Instant::now()).min(POLL_SLICE)
        });
        // Handed back, the tty is left alone: a read from the background stops the job with
        // SIGTTIN.
        let reading = !self.restore.is_handed_back();
        let interest = if reading {
            PollFlags::IN
        } else {
            PollFlags::empty()
        };
        let signals = self.signals.wake_fd();
        let mut fds = [
            PollFd::new(&*self.tty, interest),
            PollFd::new(&signals, PollFlags::IN),
            PollFd::new(&self.woken, PollFlags::IN),
        ];
        match poll(&mut fds, Some(&timespec(wait))) {
            Ok(_) => {}
            Err(Errno::INTR) => return Ok(Polled::none()),
            Err(err) => return Err(err),
        }
        let [tty, signals, woken] = fds.map(|fd| fd.revents());
        Ok(Polled {
            tty,
            reading,
            signals: !signals.is_empty(),
            woken: !woken.is_empty(),
        })
    }

    fn event(&self, parsed: Parsed) -> Option<Event> {
        let now = Instant::now();
        match parsed {
            Parsed::Key(key) => Some(Event::Key(key)),
            Parsed::Answer(Answer::Da1 { .. }) => {
                self.restore.note_da1_answer();
                let outcome = self.slot.ledger(|ledger| ledger.on_da1(now));
                (outcome == Da1Outcome::Answered).then_some(Event::Answered)
            }
            Parsed::Answer(Answer::Status) => {
                let outcome = self.slot.ledger(|ledger| ledger.on_status(now));
                (outcome == StatusOutcome::Resumed).then_some(Event::Answered)
            }
            Parsed::Answer(Answer::Kitty(answer)) => {
                // Marked here, before the answer behind it, so the player never sees the
                // rejected frame answered first and ends the run of kitty errors.
                if answer.reply.is_err() {
                    self.slot.ledger(FenceLedger::on_kitty_error);
                }
                Some(Event::KittyReply(answer))
            }
            Parsed::Answer(Answer::Resized(size)) => Some(Event::Resized(Some(size))),
            Parsed::Answer(Answer::Focus(focus)) => Some(Event::Focus(focus)),
            Parsed::Answer(
                Answer::Da2 { .. }
                | Answer::Version(_)
                | Answer::CellSize { .. }
                | Answer::TextArea { .. }
                | Answer::Mode { .. }
                | Answer::Graphics { .. }
                | Answer::ITermCellSize { .. },
            ) => None,
        }
    }

    fn send(&self, event: Event) {
        // The player may be gone during teardown; the thread still counts the final DA1.
        let _ = self.events.send(event);
    }
}

impl Polled {
    const fn none() -> Self {
        Self {
            tty: PollFlags::empty(),
            reading: true,
            signals: false,
            woken: false,
        }
    }
}

const fn gone_flags() -> PollFlags {
    PollFlags::HUP.union(PollFlags::ERR).union(PollFlags::NVAL)
}

const fn signal_event(caught: Caught) -> Event {
    match caught {
        Caught::Ending(signal) => Event::Signal(signal),
        Caught::Resize => Event::Resized(None),
        Caught::Continue => Event::Continue,
    }
}

fn drain(mut pipe: &UnixStream) {
    let mut buf = [0_u8; 64];
    while matches!(pipe.read(&mut buf), Ok(n) if n > 0) {}
}
