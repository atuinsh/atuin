//! What the input and writer threads tell the player.

use std::io;

use super::report::Signal;
use crate::term::WindowSize;
use crate::term::parse::{Focus, Key, KittyAnswer};

#[derive(Debug)]
#[allow(clippy::large_enum_variant, reason = "`film` arrives once per run")]
pub enum Event {
    Key(Key),
    /// A fence was answered or a stall ended, so room may have freed (08-pacing.md §8.2).
    Answered,
    KittyReply(KittyAnswer),
    /// SIGWINCH (`None`), or the in-band report with its pixel size.
    Resized(Option<WindowSize>),
    Focus(Focus),
    Signal(Signal),
    /// SIGCONT (11-session-input.md §11.5).
    Continue,
    /// A write failed with `EIO` or `ENXIO`, or `tty_in` reached end of file.
    TerminalGone,
    /// A write failed with any other error.
    WriteFailed(io::Error),
    /// A message from the parent on stdin.
    Parent(atuin_wrapped_film::wire::ToSidecar),
    /// stdin reached end of file, or a write to stdout failed: the parent is gone.
    ParentGone,
}

/// The player's event channel, made before the player so `awg-stdin` can feed it from the start.
pub(crate) struct EventChannel {
    pub sender: std::sync::mpsc::Sender<Event>,
    pub receiver: std::sync::mpsc::Receiver<Event>,
}

impl EventChannel {
    #[must_use]
    pub(crate) fn new() -> Self {
        let (sender, receiver) = std::sync::mpsc::channel();
        Self { sender, receiver }
    }
}
