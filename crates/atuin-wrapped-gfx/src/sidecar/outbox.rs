//! The side-car's messages to the parent, one JSON line each on stdout.

use std::io::{self, BufWriter, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::Duration;

use atuin_wrapped_film::wire::{Act, ActionId, FromSidecar, Started};
use parking_lot::Mutex;

use crate::film::Parent;
use crate::play::event::Event;

/// One JSON line per message on stdout, flushed; the parent's view of the player.
pub(crate) struct Outbox {
    out: Mutex<Box<dyn Write + Send>>,
    events: Sender<Event>,
    /// A write failed: the parent is gone, so later messages are dropped.
    gone: AtomicBool,
    /// `started` went out: a failure from now on is `ended failed`, not a decline.
    started: AtomicBool,
}

impl Outbox {
    pub(crate) fn new(events: Sender<Event>) -> Self {
        Self::to(Box::new(BufWriter::new(io::stdout())), events)
    }

    fn to(out: Box<dyn Write + Send>, events: Sender<Event>) -> Self {
        Self {
            out: Mutex::new(out),
            events,
            gone: AtomicBool::new(false),
            started: AtomicBool::new(false),
        }
    }

    /// A failed write sends `Event::ParentGone` and drops later messages.
    pub(crate) fn send(&self, message: &FromSidecar) {
        if self.gone.load(Ordering::Acquire) {
            return;
        }
        let written = {
            let mut out = self.out.lock();
            serde_json::to_writer(&mut *out, message)
                .map_err(io::Error::from)
                .and_then(|()| out.write_all(b"\n"))
                .and_then(|()| out.flush())
        };
        if let Err(err) = written {
            tracing::debug!(%err, "stdout failed; the parent is gone");
            if !self.gone.swap(true, Ordering::AcqRel) {
                let _ = self.events.send(Event::ParentGone);
            }
        }
    }

    pub(crate) fn has_started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }
}

impl Parent for Outbox {
    fn started(&self, since_spawn: Duration) {
        self.started.store(true, Ordering::Release);
        let ms = u64::try_from(since_spawn.as_millis()).unwrap_or(u64::MAX);
        self.send(&FromSidecar::Started(Started { ms }));
    }

    fn act(&self, id: ActionId) {
        self.send(&FromSidecar::Act(Act { id }));
    }
}
