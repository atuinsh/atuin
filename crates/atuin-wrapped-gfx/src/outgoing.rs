//! Bytes on their way to the terminal: encoded frames split into segments.

use crate::kitty::MediaName;

/// The number of a frame sent in this session, counting from 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FrameNo(pub u32);

impl FrameNo {
    /// The next number, saturating at `u32::MAX`.
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// What a segment's bytes are, so a writer that was cut short knows how to close them
/// (11-session-input.md §11.8-§11.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentKind {
    /// Text and CSI sequences: safe to cut anywhere.
    Plain,
    /// One or more whole APC or DCS strings: a cut leaves a string open, which `ESC \` closes.
    String,
    /// One whole `DCS tmux;` passthrough string: a cut is closed by `ESC \ ESC \`.
    Wrapped,
}

/// Bytes the writer sends as one unit, holding the terminal's write lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub kind: SegmentKind,
    pub bytes: Vec<u8>,
}

impl Segment {
    #[must_use]
    pub const fn plain(bytes: Vec<u8>) -> Self {
        Self {
            kind: SegmentKind::Plain,
            bytes,
        }
    }

    #[must_use]
    pub const fn string(bytes: Vec<u8>) -> Self {
        Self {
            kind: SegmentKind::String,
            bytes,
        }
    }

    #[must_use]
    pub const fn wrapped(bytes: Vec<u8>) -> Self {
        Self {
            kind: SegmentKind::Wrapped,
            bytes,
        }
    }
}

/// One encoded frame, without its fence or 2026 brackets, and the object or file it names.
#[derive(Debug)]
pub struct Outgoing {
    pub frame: FrameNo,
    pub segments: Vec<Segment>,
    /// Segments from this index on go inside one synchronized update when the writer uses one:
    /// kitty's place and delete (05-kitty.md §5.4), all of a sixel frame (06-sixel.md §6.5).
    pub synced_from: usize,
    /// Unlinked when this frame (or its entry in the fence ledger) is dropped.
    pub name: Option<MediaName>,
}

impl Outgoing {
    /// The total bytes over all segments.
    #[must_use]
    pub fn len(&self) -> usize {
        self.segments.iter().map(|segment| segment.bytes.len()).sum()
    }
}
