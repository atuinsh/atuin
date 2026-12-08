//! Taylor's typing game: its phases, strokes and layout (W/player/game.rs:44-260,
//! W/player/game/draw.rs, W/player/game/target.rs).
//!
//! The game's clock ticks only while the game holds the screen, as hers: once over, its phases
//! and times stay where they ended.

use std::borrow::Cow;
use std::time::Duration;

use atuin_wrapped_film::wire::{GameOutcome, GameResult, GameTiming, Strings, Timing};
use unicode_normalization::UnicodeNormalization as _;
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use super::clock::ms;
use super::layout::{WrapCursor, box_border, box_inner, column_width};
use super::view::{Cell, CellRect, GamePhase, GameView, GraphemeView, Stroke};
use crate::size::Grid;

/// The rows of her block font, for the countdown and the seconds left.
const BIG_ROWS: u16 = 6;
/// The rows of the time bar.
const BAR_ROWS: u16 = 3;
/// The status line and the target box's two borders.
const FRAME_ROWS: u16 = 3;
/// The blank rows between the parts, when the screen has room for them.
const GAPS: u16 = 3;

/// A game as it plays.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct GameState {
    /// How the viewer types each grapheme.
    keys: Vec<Key>,
    /// The strokes from the target's start.
    strokes: Vec<Keystroke>,
    allowed: Duration,
    /// The time since the game started.
    elapsed: Duration,
    stopped: Option<Ended>,
    backspaces: u32,
    timing: GameTiming,
}

/// One keystroke: whether it typed its grapheme, the game's time then, and the key; `None` for a
/// grapheme the game typed for the viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Keystroke {
    stroke: Stroke,
    at: Duration,
    key: Option<char>,
}

/// How the viewer types a grapheme (W/player/game/target.rs `Key`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    /// The key that equals the grapheme's NFC form, a single character.
    Char(char),
    /// No key: its NFC form is several characters, such as a flag, and the game types it for the
    /// viewer; or it stands in for a typed key that a cell can't show.
    Automatic,
}

/// How and when the typing ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ended {
    end: End,
    /// From the start of the game.
    at: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    OutOfTime,
    GaveUp,
    Typed,
}

impl GameState {
    pub(super) fn new(target: &str, allowed_ms: u32, timing: GameTiming) -> Self {
        let mut game = Self {
            keys: glyphs(target).map(|glyph| glyph.key).collect(),
            strokes: Vec::new(),
            allowed: ms(allowed_ms),
            elapsed: Duration::ZERO,
            stopped: None,
            backspaces: 0,
            timing,
        };
        game.type_automatic_keys();
        game
    }

    /// The time since the game started.
    pub(super) const fn elapsed(&self) -> Duration {
        self.elapsed
    }

    pub(super) const fn tick(&mut self, dt: Duration) {
        self.elapsed = self.elapsed.saturating_add(dt);
    }

    /// Types `key`, from GO! until the typing ends. Any key ends a target the game typed whole
    /// for the viewer.
    pub(super) fn type_key(&mut self, key: char) {
        if !self.takes_typing() {
            return;
        }
        if let Some(&expected) = self.keys.get(self.strokes.len()) {
            let stroke = if expected == Key::Char(key) {
                Stroke::Right
            } else {
                Stroke::Wrong
            };
            self.strokes.push(Keystroke {
                stroke,
                at: self.elapsed,
                key: Some(key),
            });
            self.type_automatic_keys();
        }
        let complete = self.strokes.len() == self.keys.len();
        if complete && self.strokes.iter().all(|keystroke| keystroke.stroke == Stroke::Right) {
            self.stopped = Some(Ended {
                end: End::Typed,
                at: self.elapsed,
            });
        }
    }

    /// Takes back the last key the viewer typed, and what the game typed after it, from GO!
    /// until the typing ends.
    pub(super) fn backspace(&mut self) {
        if !self.takes_typing() {
            return;
        }
        if let Some(typed) = self.strokes.iter().rposition(|keystroke| keystroke.key.is_some()) {
            self.strokes.truncate(typed);
            self.backspaces = self.backspaces.saturating_add(1);
            self.type_automatic_keys();
        }
    }

    /// Types the graphemes from the next one on that no key types.
    fn type_automatic_keys(&mut self) {
        while self.keys.get(self.strokes.len()) == Some(&Key::Automatic) {
            self.strokes.push(Keystroke {
                stroke: Stroke::Right,
                at: self.elapsed,
                key: None,
            });
        }
    }

    /// Gives up at any time before the typing ends, which ends it as if the time ran out.
    pub(super) fn give_up(&mut self) {
        if self.ended().is_none() {
            self.stopped = Some(Ended {
                end: End::GaveUp,
                at: self.elapsed,
            });
        }
    }

    pub(super) fn phase(&self) -> GamePhase {
        if let Some(ended) = self.ended() {
            let ending = ms(self.timing.ending_ms);
            return match ended.end {
                _ if self.elapsed >= ended.at.saturating_add(ending) => GamePhase::Done,
                End::OutOfTime => GamePhase::Lost { gave_up: false },
                End::GaveUp => GamePhase::Lost { gave_up: true },
                End::Typed => GamePhase::Won,
            };
        }
        let Some(counted) = self.elapsed.checked_sub(ms(self.timing.get_ready_ms)) else {
            return GamePhase::GetReady;
        };
        if self.count(counted).is_some() {
            return GamePhase::Countdown;
        }
        if self.elapsed.saturating_sub(self.typing_start()) < ms(self.timing.go_ms) {
            GamePhase::Go
        } else {
            GamePhase::Typing
        }
    }

    /// The countdown's number `counted` into it, if it still shows one.
    fn count(&self, counted: Duration) -> Option<u8> {
        let steps = counted.as_nanos() / ms(self.timing.count_ms).as_nanos().max(1);
        let step = u8::try_from(steps).ok().filter(|&step| step < self.timing.count_from)?;
        Some(self.timing.count_from - step)
    }

    /// Whether the game is over: the typing ended and its ending showed for `ending_ms`.
    pub(super) fn finished(&self) -> bool {
        let ending = ms(self.timing.ending_ms);
        self.ended().is_some_and(|ended| self.elapsed >= ended.at.saturating_add(ending))
    }

    /// The time left to type: frozen once typed, zero once out of time or given up.
    pub(super) fn time_left(&self) -> Duration {
        let now = match self.ended() {
            Some(Ended {
                end: End::OutOfTime | End::GaveUp,
                ..
            }) => return Duration::ZERO,
            Some(Ended { at, .. }) => at,
            None => self.elapsed,
        };
        self.allowed.saturating_sub(now.saturating_sub(self.typing_start()))
    }

    /// What the game reports once the typing ended.
    pub(super) fn result(&self) -> Option<GameResult> {
        let ended = self.ended()?;
        let outcome = match ended.end {
            End::OutOfTime => GameOutcome::OutOfTime,
            End::GaveUp => GameOutcome::GaveUp,
            End::Typed => GameOutcome::Typed,
        };
        let used = ended.at.saturating_sub(self.typing_start()).min(self.allowed);
        let count = |stroke| self.strokes.iter().filter(|done| done.stroke == stroke).count();
        let u32_of = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        Some(GameResult {
            outcome,
            allowed_ms: u32::try_from(self.allowed.as_millis()).unwrap_or(u32::MAX),
            used_ms: u32::try_from(used.as_millis()).unwrap_or(u32::MAX),
            graphemes: u32_of(self.keys.len()),
            right: u32_of(count(Stroke::Right)),
            wrong: u32_of(count(Stroke::Wrong)),
            backspaces: self.backspaces,
        })
    }

    /// The time since the current phase started.
    fn since_phase(&self) -> Duration {
        let get_ready = ms(self.timing.get_ready_ms);
        let ending = ms(self.timing.ending_ms);
        let started = match (self.phase(), self.ended()) {
            (GamePhase::Done, Some(ended)) => ended.at.saturating_add(ending),
            (GamePhase::Won | GamePhase::Lost { .. }, Some(ended)) => ended.at,
            (GamePhase::Countdown, _) => {
                let counted = self.elapsed.saturating_sub(get_ready);
                let into = self.count(counted).unwrap_or(0);
                let steps = u32::from(self.timing.count_from.saturating_sub(into));
                get_ready.saturating_add(ms(self.timing.count_ms).saturating_mul(steps))
            }
            (GamePhase::Go, _) => self.typing_start(),
            (GamePhase::Typing, _) => self.typing_start().saturating_add(ms(self.timing.go_ms)),
            (
                GamePhase::GetReady | GamePhase::Done | GamePhase::Won | GamePhase::Lost { .. },
                _,
            ) => Duration::ZERO,
        };
        self.elapsed.saturating_sub(started)
    }

    /// How and when the typing ended: early, or when the time ran out.
    fn ended(&self) -> Option<Ended> {
        let deadline = self.typing_start().saturating_add(self.allowed);
        self.stopped.or_else(|| {
            (self.elapsed >= deadline).then_some(Ended {
                end: End::OutOfTime,
                at: deadline,
            })
        })
    }

    fn takes_typing(&self) -> bool {
        matches!(self.phase(), GamePhase::Go | GamePhase::Typing)
    }

    /// The time from the start to GO!, when typing starts.
    fn typing_start(&self) -> Duration {
        let count = ms(self.timing.count_ms).saturating_mul(u32::from(self.timing.count_from));
        ms(self.timing.get_ready_ms).saturating_add(count)
    }

    /// The game on `grid`, in her layout: the target, with the wrong keys in place of their
    /// graphemes (W/player/game/draw.rs:186-235).
    ///
    /// A key can be wider or narrower than the grapheme it stands for, so the rest of the target
    /// moves with the keys; what passes the box's padding is left out.
    pub(super) fn view<'f>(
        &self,
        target: &'f str,
        grid: Grid,
        strings: &'f Strings,
        timing: &Timing,
    ) -> GameView<'f> {
        let layout = Layout::new(target, grid, timing);
        let phase = self.phase();
        let typing = matches!(phase, GamePhase::Go | GamePhase::Typing);
        let wrong: Vec<Option<String>> = self.strokes.iter().map(Keystroke::wrong_key).collect();
        let target_glyphs: Vec<TargetGlyph<'f>> = glyphs(target).collect();
        let shown = target_glyphs.iter().enumerate().map(|(index, &glyph)| {
            wrong.get(index).and_then(Option::as_deref).map_or(glyph, typed_glyph)
        });
        let mut graphemes = Vec::new();
        let mut end = layout.text;
        let mut count = 0;
        let mut cursor = None;
        for (index, placed) in wrap_glyphs(shown, layout.wrap).enumerate() {
            if placed.y >= layout.rows {
                break;
            }
            count = index + 1;
            let at = Cell {
                col: layout.text.col.saturating_add(placed.x),
                row: layout.text.row.saturating_add(placed.y),
            };
            let right = at.col.saturating_add(placed.glyph.width);
            if right > layout.inside_right.saturating_add(1) {
                continue;
            }
            let keystroke = self.strokes.get(index);
            let is_wrong = wrong.get(index).is_some_and(Option::is_some);
            let text = match target_glyphs.get(index) {
                Some(glyph) if !is_wrong => Cow::Borrowed(glyph.symbol),
                _ => Cow::Owned(placed.glyph.symbol.to_owned()),
            };
            graphemes.push(GraphemeView {
                text,
                at,
                stroke: keystroke.map_or(Stroke::Untyped, |keystroke| keystroke.stroke),
                since_stroke: keystroke.map(|keystroke| self.elapsed.saturating_sub(keystroke.at)),
            });
            if index == self.strokes.len() {
                cursor = Some(at);
            }
            end = Cell { col: right, ..at };
        }
        // Once every grapheme has a stroke, the cursor sits after the last, inside the box.
        if count == self.strokes.len() {
            cursor = Some(Cell {
                col: end.col.min(layout.inside_right),
                ..end
            });
        }
        let cursor = cursor.filter(|_| typing);
        let message = self.message(phase, strings).map(|(text, spacing)| {
            let spacing = if spacing {
                timing.heading_spacing
            } else {
                0
            };
            (text, layout.status_start(text, spacing))
        });
        let count = matches!(phase, GamePhase::Countdown)
            .then(|| self.count(self.elapsed.saturating_sub(ms(self.timing.get_ready_ms))))
            .flatten();
        GameView {
            phase,
            since_phase: self.since_phase(),
            target,
            graphemes,
            left: self.time_left(),
            allowed: self.allowed,
            bar: layout.bar,
            frame: layout.frame,
            message,
            number_at: layout.big,
            count,
            cursor,
        }
    }

    /// The line above the target, and whether it shows letter-spaced.
    fn message<'f>(&self, phase: GamePhase, strings: &'f Strings) -> Option<(&'f str, bool)> {
        match phase {
            GamePhase::GetReady | GamePhase::Countdown => Some((&strings.game_get_ready, false)),
            GamePhase::Go | GamePhase::Typing => None,
            GamePhase::Lost { .. } => Some((&strings.game_out_of_time, true)),
            GamePhase::Won => Some((&strings.game_success, false)),
            GamePhase::Done => match self.ended().map(|ended| ended.end) {
                Some(End::Typed) => Some((&strings.game_success, false)),
                Some(End::OutOfTime | End::GaveUp) => Some((&strings.game_out_of_time, true)),
                None => None,
            },
        }
    }
}

/// Where the parts of the game sit: stacked in the middle above the bottom row, the bar in the
/// bottom third if there is room (her `Layout::new`, W/player/game/draw.rs:66-118).
struct Layout {
    /// The line above the target.
    status: CellRect,
    /// The target's box.
    frame: CellRect,
    /// The target's first cell.
    text: Cell,
    /// The columns the shown keys and target wrap to: the target's widest row.
    wrap: u16,
    /// The target's rows that show; a target too tall for the screen is cut.
    rows: u16,
    /// The last column inside the target's box.
    inside_right: u16,
    /// The top row of the big type, at the screen's centre column.
    big: Cell,
    bar: CellRect,
}

impl Layout {
    fn new(target: &str, grid: Grid, timing: &Timing) -> Self {
        let (cols, height) = (grid.cols.get(), grid.rows.get());
        let room = height.saturating_sub(1);
        let column = column_width(cols, timing);
        let size = size(target, box_inner(column, timing));
        let fixed = FRAME_ROWS + BIG_ROWS + BAR_ROWS;
        let gap = u16::from(fixed.saturating_add(size.rows).saturating_add(GAPS) <= room);
        let gaps = GAPS * gap;
        let rows = size.rows.min(room.saturating_sub(fixed + gaps));
        let total = fixed.saturating_add(rows).saturating_add(gaps);

        let centred = |width: u16| cols.saturating_sub(width) / 2;
        let mut y = room.saturating_sub(total) / 2;
        let status = CellRect {
            at: Cell {
                col: centred(column),
                row: y,
            },
            cols: column,
            rows: 1,
        };
        y = y.saturating_add(1 + gap);
        let border = box_border(timing);
        let frame_cols = size.width.saturating_add(border.saturating_mul(2));
        let frame_at = Cell {
            col: centred(frame_cols),
            row: y,
        };
        y = y.saturating_add(rows.saturating_add(2)).saturating_add(gap);
        let big = Cell {
            col: cols / 2,
            row: y,
        };
        y = y.saturating_add(BIG_ROWS).saturating_add(gap);
        let third = height.saturating_sub(height / 3);
        let lowest = room.saturating_sub(BAR_ROWS);
        let bar = CellRect {
            at: Cell {
                col: 0,
                row: y.max(third.min(lowest)),
            },
            cols,
            rows: BAR_ROWS,
        };
        Self {
            status,
            frame: CellRect {
                at: frame_at,
                cols: frame_cols,
                rows: rows.saturating_add(2),
            },
            text: Cell {
                col: frame_at.col.saturating_add(border),
                row: frame_at.row.saturating_add(1),
            },
            wrap: size.width,
            rows,
            inside_right: frame_at.col.saturating_add(frame_cols).saturating_sub(2),
            big,
            bar,
        }
    }

    /// Where `text`, `spacing` blank columns after each grapheme, starts centred on the status
    /// line (her `draw_line`).
    fn status_start(&self, text: &str, spacing: u16) -> Cell {
        let advance = |grapheme: &str| {
            u16::try_from(grapheme.width()).unwrap_or(u16::MAX).saturating_add(spacing)
        };
        let width = text.graphemes(true).map(advance).fold(0, u16::saturating_add);
        let width = width.saturating_sub(spacing).min(self.status.cols);
        Cell {
            col: self.status.at.col.saturating_add((self.status.cols - width) / 2),
            row: self.status.at.row,
        }
    }
}

impl Keystroke {
    /// The key, if it was the wrong one.
    fn wrong_key(&self) -> Option<String> {
        self.key.filter(|_| self.stroke == Stroke::Wrong).map(String::from)
    }
}

/// A grapheme of the target as the game shows and types it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TargetGlyph<'t> {
    symbol: &'t str,
    width: u16,
    key: Key,
}

/// A grapheme at its place in the wrapped target, from the target's top left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TargetAt<'t> {
    glyph: TargetGlyph<'t>,
    x: u16,
    y: u16,
}

/// The columns and rows a wrapped target takes; rows are at least one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Size {
    width: u16,
    rows: u16,
}

/// The graphemes of `target` a cell can show; a tab shows and types as a space.
fn glyphs(target: &str) -> impl Iterator<Item = TargetGlyph<'_>> + Clone {
    target.graphemes(true).filter_map(glyph)
}

/// A key the viewer typed, as the game shows it: U+FFFD for one a cell can't show alone, such
/// as a lone combining accent.
fn typed_glyph(key: &str) -> TargetGlyph<'_> {
    glyph(key).unwrap_or(TargetGlyph {
        symbol: "\u{fffd}",
        width: 1,
        key: Key::Automatic,
    })
}

fn glyph(grapheme: &str) -> Option<TargetGlyph<'_>> {
    if matches!(grapheme, " " | "\t") {
        return Some(TargetGlyph {
            symbol: " ",
            width: 1,
            key: Key::Char(' '),
        });
    }
    if grapheme.contains(char::is_control) {
        return None;
    }
    let width = u16::try_from(grapheme.width()).unwrap_or(u16::MAX);
    let mut chars = grapheme.nfc();
    let key = chars.next().filter(|_| chars.next().is_none()).map_or(Key::Automatic, Key::Char);
    (width > 0).then_some(TargetGlyph {
        symbol: grapheme,
        width,
        key,
    })
}

/// Wraps the target onto rows `width` wide, as [`wrap_glyphs`] does.
fn wrap(target: &str, width: u16) -> impl Iterator<Item = TargetAt<'_>> {
    wrap_glyphs(glyphs(target), width)
}

/// Wraps `glyphs` onto rows `width` wide between graphemes, as a boxed command wraps, so every
/// row but the last fills the width; a space that doesn't fit at a row's end starts the next.
fn wrap_glyphs<'t>(
    glyphs: impl Iterator<Item = TargetGlyph<'t>>,
    width: u16,
) -> impl Iterator<Item = TargetAt<'t>> {
    let mut cursor = WrapCursor::new(width);
    glyphs.map(move |glyph| {
        let (x, y) = cursor.place(glyph.width);
        TargetAt { glyph, x, y }
    })
}

fn size(target: &str, width: u16) -> Size {
    let mut size = Size { width: 0, rows: 1 };
    for placed in wrap(target, width) {
        let right = placed.x.saturating_add(placed.glyph.width).min(width);
        size.width = size.width.max(right);
        size.rows = placed.y.saturating_add(1);
    }
    size
}
