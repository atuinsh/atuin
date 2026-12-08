//! The writer thread: control messages, frames with their fences, then teardown (02 §2.2).

use std::io;
use std::os::fd::{AsFd as _, OwnedFd};
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustix::io::Errno;

use super::restore::{RestoreState, thread_name};
use super::{FenceKind, SyncOutput, ThreadRole};
use crate::outgoing::{Outgoing, Segment, SegmentKind};
use crate::play::PlayError;
use crate::play::event::Event;
use crate::play::slot::{Control, Job, Slot};

const SYNC_ON: &[u8] = b"\x1b[?2026h";
const SYNC_OFF: &[u8] = b"\x1b[?2026l";
const DA1: &[u8] = b"\x1b[c";
const STATUS: &[u8] = b"\x1b[5n";

/// How long the writer waits for a job before it checks `RestoreState::stopped` again.
const JOB_WAIT: Duration = Duration::from_millis(100);
/// How long dropping the handle waits for the teardown before it detaches the thread: a
/// frozen terminal never takes the bytes, and quitting must not hang on it.
const QUIT_WAIT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy)]
pub struct WriterSetup {
    pub fence: FenceKind,
    /// `Unsupported` under tmux whatever DECRQM said (05-kitty.md §5.5, 06-sixel.md §6.6).
    pub sync: SyncOutput,
    /// How long the final DA1 is waited for: 250 ms, 1000 ms on `Route::Remote` (11 §11.9).
    pub final_wait: Duration,
}

/// The `awg-writer` thread. Dropping it asks for the teardown and waits up to 2 s.
#[derive(Debug)]
pub struct WriterHandle {
    slot: Arc<Slot>,
    /// Disconnects when the thread ends.
    done: mpsc::Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

impl WriterHandle {
    /// Starts the `awg-writer` thread.
    ///
    /// # Errors
    /// [`PlayError::Spawn`] with [`ThreadRole::Writer`].
    pub fn spawn(
        tty_out: Arc<OwnedFd>,
        slot: Arc<Slot>,
        restore: Arc<RestoreState>,
        events: mpsc::Sender<Event>,
        setup: WriterSetup,
    ) -> Result<Self, PlayError> {
        let (done_tx, done) = mpsc::channel();
        let writer = Writer {
            out: tty_out,
            slot: Arc::clone(&slot),
            restore,
            events,
            setup,
        };
        let thread = thread::Builder::new()
            .name(thread_name(ThreadRole::Writer).to_owned())
            .spawn(move || {
                let _done: mpsc::Sender<()> = done_tx;
                writer.run();
            })
            .map_err(|source| PlayError::Spawn {
                role: ThreadRole::Writer,
                source,
            })?;
        Ok(Self {
            slot,
            done,
            thread: Some(thread),
        })
    }
}

impl Drop for WriterHandle {
    fn drop(&mut self) {
        self.slot.quit();
        let Some(thread) = self.thread.take() else {
            return;
        };
        match self.done.recv_timeout(QUIT_WAIT) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                // A panic was already reported by the panic hook.
                let _ = thread.join();
            }
            Err(RecvTimeoutError::Timeout) => {
                tracing::debug!("the writer did not finish within {QUIT_WAIT:?}; detached");
                drop(thread);
            }
        }
    }
}

/// Why a write stopped.
#[derive(Debug)]
enum WriteError {
    /// The panic hook stopped the session.
    Stopped,
    Io(Errno),
}

struct Writer {
    out: Arc<OwnedFd>,
    slot: Arc<Slot>,
    restore: Arc<RestoreState>,
    events: mpsc::Sender<Event>,
    setup: WriterSetup,
}

impl Writer {
    fn run(self) {
        // After a failed write nothing more is written, but `Suspend` and `Quit` are answered.
        let mut healthy = true;
        while self.restore.stopped().is_none() {
            let Some(job) = self.slot.next_job(JOB_WAIT, Instant::now) else {
                continue;
            };
            let result = match job {
                Job::Quit => return self.quit(healthy),
                Job::Control(Control::Suspend { done }) => {
                    let result = if healthy {
                        self.suspend()
                    } else {
                        Ok(())
                    };
                    let _ = done.send(());
                    result
                }
                Job::Control(_) | Job::Frame(_) if !healthy => Ok(()),
                Job::Frame(frame) => self.frame(&frame),
                Job::Control(Control::Write(segments)) => self.segments(&segments),
                Job::Control(Control::Barrier) => self.write(SegmentKind::Plain, STATUS),
            };
            match result {
                Ok(()) => {}
                Err(WriteError::Stopped) => return,
                Err(WriteError::Io(err)) => {
                    healthy = false;
                    let _ = self.events.send(failure_event(err));
                }
            }
        }
    }

    /// `frame`'s segments before `synced_from`, then the rest inside one 2026 block when the
    /// terminal has one, then the DA1 fence.
    fn frame(&self, frame: &Outgoing) -> Result<(), WriteError> {
        let split = frame.synced_from.min(frame.segments.len());
        let (before, synced) = frame.segments.split_at(split);
        let sync = self.setup.sync == SyncOutput::Supported;
        self.segments(before)?;
        if sync {
            self.write(SegmentKind::Plain, SYNC_ON)?;
        }
        self.segments(synced)?;
        if sync {
            self.write(SegmentKind::Plain, SYNC_OFF)?;
        }
        match self.setup.fence {
            FenceKind::Da1 => {
                self.restore.note_da1_sent();
                self.write(SegmentKind::Plain, DA1)?;
            }
            FenceKind::FileRead | FenceKind::Clock => {}
        }
        let now = Instant::now();
        self.slot.ledger(|ledger| ledger.wrote(frame.frame, now));
        Ok(())
    }

    /// The suspend bytes and a DA1, then a wait for every DA1's answer: one that arrived after
    /// the terminal settings are back would be typed into the shell (11-session-input.md §11.5).
    fn suspend(&self) -> Result<(), WriteError> {
        self.write(SegmentKind::Plain, self.restore.suspend_bytes())?;
        self.restore.note_da1_sent();
        self.write(SegmentKind::Plain, DA1)?;
        self.restore.wait_for_answers(self.setup.final_wait);
        Ok(())
    }

    fn segments(&self, segments: &[Segment]) -> Result<(), WriteError> {
        segments.iter().try_for_each(|segment| self.write(segment.kind, &segment.bytes))
    }

    /// Writes `bytes` whole with blocking writes, holding the terminal's write lock.
    fn write(&self, kind: SegmentKind, bytes: &[u8]) -> Result<(), WriteError> {
        let lock = self.restore.lock_segment(kind).ok_or(WriteError::Stopped)?;
        lock.write(self.out.as_fd(), bytes).map_err(WriteError::Io)
    }

    fn quit(&self, healthy: bool) {
        if !healthy {
            return;
        }
        if let Err(err) = self.restore.finish(self.out.as_fd(), self.setup.final_wait) {
            tracing::debug!(?err, "failed to write the teardown");
        }
    }
}

/// `EIO` and `ENXIO` mean the terminal is gone (11-session-input.md §11.10).
fn failure_event(err: Errno) -> Event {
    match err {
        Errno::IO | Errno::NXIO => Event::TerminalGone,
        other => Event::WriteFailed(io::Error::from(other)),
    }
}
