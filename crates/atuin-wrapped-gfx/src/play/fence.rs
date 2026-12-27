//! The fence ledger (08-pacing.md §8.4-§8.5). It lives inside the slot's mutex.
//!
//! Every frame is recorded before its bytes are written, so an answer that beats the writer's
//! `write` still finds its entry. `sent` and `answered` only grow, `answered` never passes
//! `sent`, and differences use `saturating_sub`. After a timeout every outstanding frame is
//! abandoned and DA1 answers are dropped until the barrier's `CSI 0n`: answers come back in the
//! order the queries were parsed, so a late answer can never credit a frame recorded after it.
//!
//! An answer says only that the terminal parsed a frame; a kitty error reply says it never showed.
//! The input thread marks the frame before the answer behind it, so a rejected frame's answer
//! can't end a run of kitty errors. With DA1 the reply comes before its frame's answer and marks
//! the oldest outstanding frame; on the clock or a file read it comes after and marks the next.

use std::collections::VecDeque;
use std::mem;
use std::time::{Duration, Instant};

use crate::kitty::MediaName;
use crate::outgoing::FrameNo;
use crate::term::FenceKind;

/// A frame the writer is about to write.
#[derive(Debug)]
pub struct Sent {
    pub frame: FrameNo,
    pub name: Option<MediaName>,
    pub bytes: u32,
    pub submitted: Instant,
    pub write_start: Instant,
}

/// A frame that left the ledger: answered (`answered: Some`) or abandoned (`None`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Done {
    pub frame: FrameNo,
    pub bytes: u32,
    pub submitted: Instant,
    pub write_start: Instant,
    pub write_end: Option<Instant>,
    pub answered: Option<Instant>,
    /// A kitty error reply counts against it: it never showed.
    pub rejected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Da1Outcome {
    Answered,
    Stray,
    Dropped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusOutcome {
    Resumed,
    Ignored,
}

/// A fence timeout: every outstanding frame was abandoned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stall {
    pub abandoned: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LedgerState {
    Flowing,
    Stalled,
}

/// One recorded frame whose fence is not answered yet. Dropping it unlinks its name.
#[derive(Debug)]
struct InFlight {
    frame: FrameNo,
    name: Option<MediaName>,
    bytes: u32,
    submitted: Instant,
    write_start: Instant,
    write_end: Option<Instant>,
    rejected: bool,
}

impl InFlight {
    const fn done(&self, answered: Option<Instant>) -> Done {
        Done {
            frame: self.frame,
            bytes: self.bytes,
            submitted: self.submitted,
            write_start: self.write_start,
            write_end: self.write_end,
            answered,
            rejected: self.rejected,
        }
    }
}

#[derive(Debug)]
pub struct FenceLedger {
    kind: FenceKind,
    timeout: Duration,
    /// Oldest first.
    outstanding: VecDeque<InFlight>,
    sent: u64,
    answered: u64,
    stray: u32,
    state: LedgerState,
    done: Vec<Done>,
    /// A kitty error came with nothing outstanding: the next frame recorded takes it.
    reject_next: bool,
}

impl FenceLedger {
    /// `timeout`: 1 s, or 3 s on `Route::Remote`.
    #[must_use]
    pub const fn new(kind: FenceKind, timeout: Duration) -> Self {
        Self {
            kind,
            timeout,
            outstanding: VecDeque::new(),
            sent: 0,
            answered: 0,
            stray: 0,
            state: LedgerState::Flowing,
            done: Vec::new(),
            reject_next: false,
        }
    }

    /// Records `sent` before its bytes are written; the writer holds the slot lock.
    pub fn record(&mut self, sent: Sent) {
        self.sent = self.sent.saturating_add(1);
        self.outstanding.push_back(InFlight {
            frame: sent.frame,
            name: sent.name,
            bytes: sent.bytes,
            submitted: sent.submitted,
            write_start: sent.write_start,
            write_end: None,
            rejected: mem::take(&mut self.reject_next),
        });
    }

    /// The writer finished writing `frame`; with `FenceKind::Clock` this answers it.
    pub fn wrote(&mut self, frame: FrameNo, at: Instant) {
        let Some(position) = self.outstanding.iter().position(|entry| entry.frame == frame) else {
            // Answered or abandoned before the write returned.
            return;
        };
        let Some(entry) = self.outstanding.get_mut(position) else {
            return;
        };
        entry.write_end = Some(at);
        if self.kind == FenceKind::Clock {
            self.answer(position, at);
        }
    }

    /// A DA1 answer (input thread).
    pub fn on_da1(&mut self, now: Instant) -> Da1Outcome {
        if self.state == LedgerState::Stalled {
            return Da1Outcome::Dropped;
        }
        if self.kind != FenceKind::Da1 || self.outstanding.is_empty() {
            self.stray = self.stray.saturating_add(1);
            return Da1Outcome::Stray;
        }
        self.answer(0, now);
        Da1Outcome::Answered
    }

    /// A kitty error reply (input thread): the oldest outstanding frame never showed, or the next
    /// one recorded when none is outstanding.
    pub fn on_kitty_error(&mut self) {
        match self.outstanding.front_mut() {
            Some(entry) => entry.rejected = true,
            None => self.reject_next = true,
        }
    }

    /// A `CSI 0n` (input thread).
    pub const fn on_status(&mut self, _now: Instant) -> StatusOutcome {
        match self.state {
            LedgerState::Stalled => {
                self.state = LedgerState::Flowing;
                StatusOutcome::Resumed
            }
            LedgerState::Flowing => StatusOutcome::Ignored,
        }
    }

    /// `FenceKind::FileRead`: answers outstanding frames whose names are gone, oldest first.
    ///
    /// While flowing, checking stops at the first name still present, since the terminal reads
    /// in order. While stalled, the newest gone name ends the stall: tmux drops passthrough for a
    /// hidden pane, so an older retry frame may never be read at all.
    pub fn poll_files(&mut self, now: Instant) {
        if self.kind != FenceKind::FileRead {
            return;
        }
        match self.state {
            LedgerState::Flowing => {
                while self.outstanding.front().is_some_and(is_read) {
                    self.answer(0, now);
                }
            }
            LedgerState::Stalled => {
                let Some(read) = self.outstanding.iter().rposition(is_read) else {
                    return;
                };
                self.abandon(read);
                self.answer(0, now);
                self.state = LedgerState::Flowing;
            }
        }
    }

    /// Starts a stall when the oldest outstanding frame is older than the timeout.
    ///
    /// While stalled, frames recorded since (`FileRead` retries) that outlive the timeout are
    /// abandoned too, so a hidden pane never piles up names.
    pub fn check_timeout(&mut self, now: Instant) -> Option<Stall> {
        if self.kind == FenceKind::Clock {
            return None;
        }
        let expired =
            |entry: &InFlight| now.saturating_duration_since(entry.write_start) > self.timeout;
        match self.state {
            LedgerState::Flowing => {
                if !self.outstanding.front().is_some_and(expired) {
                    return None;
                }
                self.state = LedgerState::Stalled;
                let abandoned = self.abandon(self.outstanding.len());
                Some(Stall { abandoned })
            }
            LedgerState::Stalled => {
                let stale = self.outstanding.iter().take_while(|entry| expired(entry)).count();
                self.abandon(stale);
                None
            }
        }
    }

    /// When the oldest frame still waiting for its answer was submitted, if any.
    #[must_use]
    pub fn oldest_submitted(&self) -> Option<Instant> {
        self.outstanding.front().map(|entry| entry.submitted)
    }

    #[must_use]
    pub fn outstanding(&self) -> u32 {
        u32::try_from(self.outstanding.len()).unwrap_or(u32::MAX)
    }

    #[must_use]
    pub fn is_stalled(&self) -> bool {
        self.state == LedgerState::Stalled
    }

    #[must_use]
    pub const fn sent(&self) -> u64 {
        self.sent
    }

    #[must_use]
    pub const fn stray(&self) -> u32 {
        self.stray
    }

    /// Frames answered or abandoned since the last call, for the report.
    pub fn take_done(&mut self) -> Vec<Done> {
        mem::take(&mut self.done)
    }

    /// Answers the entry at `position`, unlinking its name.
    fn answer(&mut self, position: usize, at: Instant) {
        let Some(entry) = self.outstanding.remove(position) else {
            return;
        };
        // Every entry was counted in `sent` when recorded, so this stays at or below it.
        self.answered = self.answered.saturating_add(1).min(self.sent);
        self.done.push(entry.done(Some(at)));
    }

    /// Abandons the `count` oldest entries, unlinking their names.
    fn abandon(&mut self, count: usize) -> u32 {
        let count = count.min(self.outstanding.len());
        let abandoned = self.outstanding.drain(..count).map(|entry| entry.done(None));
        self.done.extend(abandoned);
        u32::try_from(count).unwrap_or(u32::MAX)
    }
}

/// Whether the terminal has read `entry`: its name is gone, or it never had one.
fn is_read(entry: &InFlight) -> bool {
    // An error other than ENOENT leaves the frame outstanding; the timeout then catches it.
    entry.name.as_ref().is_none_or(|name| name.is_gone().unwrap_or(false))
}
