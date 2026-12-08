//! The composition of a screen: what appears where, and when.

use std::cmp::Ordering;
use std::time::Duration;

use ratatui::layout::Rect;

use crate::command::client::wrapped::content::painted_art::PaintedArt;
use crate::command::client::wrapped::player::prose::Role;
use crate::command::client::wrapped::player::script::Flood;
use crate::command::client::wrapped::player::ticker::TimedTicker;

/// One screen in its final layout, with the time at which each piece appears.
///
/// Everything lies inside the area that the screen was composed for, and the cells are in the
/// order in which they appear.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Composition {
    pub cells: Vec<TimedCell>,
    pub frames: Vec<TimedFrame>,
    pub effects: Vec<TimedEffect>,
    pub segments: Vec<Segment>,
    /// Where the logo image sits, if the screen shows it.
    pub logo: Option<TimedLogo>,
    /// Where the logotype sits, if the screen shows it in block characters.
    pub logotype: Option<TimedPaintedArt>,
    /// The prompt that names what the engulf after the screen reveals, if an engulf follows the
    /// screen. The prompt sits after everything else, as the screen's last line.
    pub reveal_prompt: Option<RevealPrompt>,
    /// The tickers, which move with the screen's clock. A leaving screen keeps its clock for its
    /// effects, so the effects draw the tickers.
    pub tickers: Vec<TimedTicker>,
    /// The lines of text that type side by side, each with a cursor of its own.
    pub typing_runs: Vec<TypingRun>,
}

/// A line of cells with [`Appearance::Parallel`] that types while other lines type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypingRun {
    /// The columns that the line covers, on one row.
    pub rect: Rect,
    pub segment: usize,
    /// When the typing of the line starts, relative to the start of its segment.
    pub start: Duration,
}

/// The prompt that ends a screen that an engulf floods next, and names what the engulf reveals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RevealPrompt {
    pub text: &'static str,
    /// The cells that the text covers.
    pub rect: Rect,
    /// The flood of the engulf, in full color.
    pub flood: Flood,
}

impl Composition {
    /// Whether an effect that loops, or a ticker that cycles, is moving at `at`.
    ///
    /// A looping effect moves from its start to the end of its segment. A later segment shows the
    /// effect still, as it shows every effect of an earlier segment finished. A ticker cycles from
    /// the end of its segment for as long as the playhead stays in the segment, if the ticker has
    /// enough entries to loop.
    pub fn has_looping_effects(&self, at: &Playhead) -> bool {
        let looping = self.effects.iter().any(|effect| {
            effect.kind.loops()
                && effect.segment == at.segment
                && effect.elapsed_since_start(at).is_some()
        });
        looping || self.tickers.iter().any(|ticker| ticker.cycles_at(at))
    }
}

/// A grapheme at its final position, with the time at which it appears.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimedCell {
    pub x: u16,
    pub y: u16,
    /// The grapheme, or an empty string for a column that the wide grapheme on its left covers.
    pub symbol: String,
    pub role: Role,
    pub appearance: Appearance,
    pub segment: usize,
    /// When the cell appears, relative to the start of its segment.
    pub at: Duration,
}

/// How a glyph or a cell appears, which decides whether the typing cursor can stand beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appearance {
    /// Typed one grapheme at a time.
    Typed,
    /// Typed one grapheme at a time, together with other lines. Each of the lines has a
    /// [`TypingRun`] with a cursor, which a single cursor after the last grapheme can't stand in
    /// for.
    Parallel,
    /// Shown whole, together with the rest of its text or art. Every cell of a
    /// [`Step::Art`](crate::command::client::wrapped::player::script::Step::Art) is shown.
    Shown,
}

/// The rounded frame of a box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimedFrame {
    pub rect: Rect,
    pub segment: usize,
    /// When the frame appears, relative to the start of its segment.
    pub at: Duration,
}

/// The area that the logo image takes up, and when it appears.
///
/// The terminal draws the image over the finished frame, because a terminal shows images outside
/// the cell grid, where effects can't reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimedLogo {
    pub rect: Rect,
    pub segment: usize,
    /// When the logo appears, relative to the start of its segment.
    pub at: Duration,
}

/// Art in block characters with colors of its own, and when it appears.
///
/// The art is drawn in the colors of the terminal's color depth, and the art's cells set their
/// own backgrounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimedPaintedArt {
    pub art: &'static PaintedArt,
    /// The cells that the art covers. The art's rows below the rect are cut off.
    pub rect: Rect,
    pub segment: usize,
    /// When the art appears, relative to the start of its segment.
    pub at: Duration,
}

/// An effect over an area, which starts at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimedEffect {
    pub kind: EffectKind,
    pub area: Rect,
    pub segment: usize,
    /// When the effect starts, relative to the start of its segment.
    pub at: Duration,
}

impl TimedEffect {
    /// The time since the effect started, or `None` if the playhead hasn't reached the effect.
    ///
    /// The time is [`Duration::MAX`] for an effect of an earlier segment, so that the effect
    /// shows finished.
    pub fn elapsed_since_start(&self, at: &Playhead) -> Option<Duration> {
        match self.segment.cmp(&at.segment) {
            Ordering::Less => Some(Duration::MAX),
            Ordering::Equal => at.elapsed.checked_sub(self.at),
            Ordering::Greater => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectKind {
    /// Text that appears at once lands in place over the duration.
    Land(Duration),
    /// The background washes over with the flood's colors.
    Flood(Flood),
    /// The screen shows in the flood's colors at once, as a flood that has washed over it does.
    Flooded(Flood),
    /// The text takes the heading's gradient, and its colors move in a loop until the
    /// segment ends.
    Shimmer,
}

impl EffectKind {
    /// Whether the effect loops until its segment ends, so that it never finishes by itself.
    pub const fn loops(self) -> bool {
        matches!(self, Self::Shimmer)
    }
}

/// A part of a screen that plays until a blocker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// The time until everything in the segment has appeared.
    pub duration: Duration,
    pub blocker: Blocker,
}

/// What holds playback at the end of a segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocker {
    /// A key press.
    Key,
    /// An answer to a choice. `options` has the rect of each option's label, in order, and
    /// `start` is the option that the selection starts on.
    Choice {
        options: Vec<Rect>,
        start: usize,
    },
    /// The typing game, which takes the screen over until the game is over.
    Game,
    /// The end of the screen.
    End,
}

/// A point in the playback of a composition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Playhead {
    pub segment: usize,
    /// The time since the start of `segment`.
    pub elapsed: Duration,
}

impl Playhead {
    /// A playhead past every segment, which shows a composition complete.
    pub const COMPLETE: Self = Self {
        segment: usize::MAX,
        elapsed: Duration::MAX,
    };
}
