//! Taylor's composer in cells: one screen's steps placed one below another and timed, then
//! centred on the grid (W/player/compose/composer.rs, measure.rs).
//!
//! A screen is composed with the viewer's answers: an answered choice has its option's `then`
//! inlined, the first unanswered choice ends the screen, and the screen is centred on its
//! tallest possible height, so answering moves nothing already shown (composer.rs:67-93,
//! 257-289).

use std::ops::ControlFlow;
use std::slice;
use std::time::Duration;

use atuin_wrapped_film::wire::{
    Action, Art, ChoiceOption, Column, Cue, Flood, Prose, Rgb, Role, Step, TickerEntry, Timing,
    Wrap,
};

use super::clock::{Clock, Pace, ms};
use super::columns::{self, Lists, Part};
use super::layout::{
    Align, Appearance, Band, Glyph, HEADING_ART_COLS, HEADING_ART_ROWS, HEADING_ART_TEXT,
    QUOTE_INDENT, Text, TextStyle, art_fits, box_border, box_inner, logo_size, one_line_width,
    quote_inner,
};
use super::ticker::TimedTicker;
use super::view::{Cell, CellRect, ItemKind, RowView, RunView};
use crate::size::Grid;

/// A moment of a screen's playback: a segment and the time since it started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Timed {
    pub segment: usize,
    pub at: Duration,
}

impl Timed {
    /// The time since this moment at `playhead`, or `None` if the playhead hasn't reached it.
    ///
    /// An earlier segment is complete, so its moments are `Duration::MAX` ago (her
    /// `elapsed_since_start`, W/player/effects.rs:255-261).
    pub(super) fn since(self, playhead: Playhead) -> Option<Duration> {
        match self.segment.cmp(&playhead.segment) {
            std::cmp::Ordering::Less => Some(Duration::MAX),
            std::cmp::Ordering::Equal => playhead.elapsed.checked_sub(self.at),
            std::cmp::Ordering::Greater => None,
        }
    }
}

/// A point in a composition's playback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Playhead {
    pub segment: usize,
    /// The time since `segment` started; it keeps growing at the segment's blocker.
    pub elapsed: Duration,
}

/// One screen in its final layout, with when each piece appears.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Composition<'f> {
    pub items: Vec<Placed<'f>>,
    pub choices: Vec<ChoiceAt<'f>>,
    pub floods: Vec<(Flood, Timed, Wash)>,
    /// The first game the answers lead to.
    pub game: Option<GameAt<'f>>,
    pub segments: Vec<Segment>,
    pub tickers: Vec<TimedTicker>,
    /// The lines that type beside each other, each with a cursor of its own.
    pub typing_runs: Vec<TypingRun>,
    /// The prompt naming what the engulf after the screen reveals, its last line, if one follows.
    pub reveal_prompt: Option<RevealPrompt<'f>>,
}

/// An item of [`Appearance::Parallel`] glyphs, and when its typing starts (her `TypingRun`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TypingRun {
    pub item: usize,
    pub start: Timed,
}

/// The engulf that floods a screen when the viewer moves on: its flood and the prompt that
/// names what it reveals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct EngulfAfter<'f> {
    pub flood: Flood,
    pub prompt: &'f str,
}

/// Her `RevealPrompt`: a blank row below the last line, centred.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RevealPrompt<'f> {
    pub text: &'f str,
    /// The cells its text covers; empty when it falls off the grid, and the reel shows it on
    /// the bottom row instead.
    pub rect: CellRect,
    pub flood: Flood,
}

/// How a flood comes over the screen (her `EffectKind::Flood` and `Flooded`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Wash {
    /// Sweeps in over `flood_ms`.
    Sweeps,
    /// Already there: an engulf brought it.
    Flooded,
}

/// A part of a screen that plays until a blocker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Segment {
    /// The time until everything in it has appeared and its effects have finished.
    pub duration: Duration,
    pub blocker: Blocker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Blocker {
    Key,
    /// An answer to the screen's choice number `ordinal`, in the order the composer meets them.
    Choice {
        ordinal: usize,
    },
    /// The game, which takes the screen over until it is over.
    Game,
    End,
}

/// An item of the screen: what one step (or one entry of a columns step) placed.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Placed<'f> {
    pub step: Vec<u16>,
    pub kind: ItemKind,
    pub rect: CellRect,
    pub glyphs: Vec<PlacedGlyph<'f>>,
    pub frame: Option<(CellRect, Timed)>,
    /// A quotation's bar: a cell beside each row of its words, appearing with the row.
    pub bar: Vec<(Cell, Timed)>,
    /// When it lands, and over how long.
    pub land: Option<(Timed, Duration)>,
    /// When its first piece appears.
    pub shown: Timed,
}

/// A glyph at its cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PlacedGlyph<'f> {
    pub at: Cell,
    pub glyph: Glyph<'f>,
    /// Its role in its step's style.
    pub role: Role,
    pub when: Timed,
}

/// A choice's option row.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ChoiceAt<'f> {
    pub step: Vec<u16>,
    pub ordinal: usize,
    pub row: u16,
    pub options: Vec<OptionAt<'f>>,
    pub answer: Option<usize>,
    pub shown: Timed,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct OptionAt<'f> {
    pub col: u16,
    pub width: u16,
    /// The label, cut to the cells it shows in when the row is too wide.
    pub label: &'f str,
    pub action: Option<&'f Action>,
    pub glyphs: Vec<PlacedGlyph<'f>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct GameAt<'f> {
    pub target: &'f str,
    pub allowed_ms: u32,
}

/// Lays out one screen's steps on `grid` with `answers`, timed with the jitter of `seed`;
/// `engulf` is the engulf after the screen, if one follows, whose prompt ends it.
pub(super) fn compose<'f>(
    steps: &'f [Step],
    engulf: Option<EngulfAfter<'f>>,
    answers: &[usize],
    seed: u64,
    grid: Grid,
    timing: &Timing,
) -> Composition<'f> {
    let mut composer = Composer::new(grid, timing, seed);
    let flow = composer.steps(steps, &mut answers.iter(), &[]);
    if let Some(engulf) = engulf {
        composer.reveal_prompt(engulf, flow);
    }
    composer.finish(flow)
}

/// The rows the reveal prompt takes: a blank row, then its own.
const REVEAL_PROMPT_ROWS: u16 = 2;

/// Places steps one below another and times them; rows count from the top of the steps until
/// [`Composer::finish`] centres them.
struct Composer<'f, 't> {
    cols: u16,
    rows: u16,
    timing: &'t Timing,
    column: Band,
    row: u16,
    /// Rows kept below the placed steps for those not placed: the options not picked, and
    /// everything after an unanswered choice.
    reserved: u16,
    segment: usize,
    placed_in_segment: bool,
    clock: Clock,
    out: Composition<'f>,
}

impl<'f, 't> Composer<'f, 't> {
    fn new(grid: Grid, timing: &'t Timing, seed: u64) -> Self {
        let cols = grid.cols.get();
        Self {
            cols,
            rows: grid.rows.get(),
            timing,
            column: Band::column(cols, timing),
            row: 0,
            reserved: 0,
            segment: 0,
            placed_in_segment: false,
            clock: Clock::new(seed, Pace::new(timing)),
            out: Composition::default(),
        }
    }

    /// Places the steps; breaks at an unanswered choice.
    fn steps(
        &mut self,
        steps: &'f [Step],
        answers: &mut slice::Iter<'_, usize>,
        prefix: &[u16],
    ) -> ControlFlow<()> {
        for (index, step) in (0_u16..).zip(steps) {
            let path: Vec<u16> = prefix.iter().copied().chain([index]).collect();
            if self.step(step, answers, path).is_break() {
                let rest = steps.get(usize::from(index) + 1..).unwrap_or_default();
                // The steps after an unanswered choice appear once it is answered.
                self.reserve(tallest(rest, self.cols, self.rows, self.timing));
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    }

    /// Places the prompt that names what `engulf` reveals a blank row below everything; with a
    /// choice still waiting, keeps its rows below the answers, since it shows once the screen
    /// has ended.
    fn reveal_prompt(&mut self, engulf: EngulfAfter<'f>, flow: ControlFlow<()>) {
        if flow.is_break() {
            self.reserve(REVEAL_PROMPT_ROWS);
            return;
        }
        let width = one_line_width(engulf.prompt).min(self.column.width);
        self.out.reveal_prompt = Some(RevealPrompt {
            text: engulf.prompt,
            rect: CellRect {
                at: Cell {
                    col: self.column.align(width, Align::Center),
                    row: self.row.saturating_add(REVEAL_PROMPT_ROWS - 1),
                },
                cols: width,
                rows: 1,
            },
            flood: engulf.flood,
        });
        self.row = self.row.saturating_add(REVEAL_PROMPT_ROWS);
    }

    /// Ends the last segment, centres the steps vertically and returns the composition.
    fn finish(mut self, flow: ControlFlow<()>) -> Composition<'f> {
        if flow.is_continue() {
            self.end_screen();
        }
        let height = self.row.saturating_add(self.reserved);
        let top = self.rows.saturating_sub(height) / 2;
        self.move_down(top);
        self.out
    }

    fn step(
        &mut self,
        step: &'f Step,
        answers: &mut slice::Iter<'_, usize>,
        path: Vec<u16>,
    ) -> ControlFlow<()> {
        match step {
            Step::Line { prose } => self.text(prose, TextStyle::Body, ItemKind::Line, path),
            Step::Heading { prose } => {
                self.text(prose, TextStyle::Heading, ItemKind::Heading, path);
            }
            Step::Subtitle { prose } => {
                self.text(prose, TextStyle::Subtitle, ItemKind::Subtitle, path);
            }
            Step::Boxed { prose, wrap } => self.boxed(prose, *wrap, path),
            Step::Blank => self.row = self.row.saturating_add(1),
            Step::Pause { ms: pause } => self.clock.wait(ms(*pause)),
            Step::Reveal { lead, prose, flood } => self.reveal(lead.as_ref(), prose, *flood, path),
            Step::Columns { columns, cues } => self.columns(columns, cues, &path),
            Step::Ticker { entries } => self.ticker(entries),
            Step::Quote {
                words,
                attribution,
                accent,
            } => self.quote(words, attribution, *accent, path),
            Step::Engulf { flood, .. } => self.engulfed(*flood),
            Step::NewScreen | Step::Unknown | Step::Art { art: Art::Other } => {}
            Step::WaitForKey => self.end_segment(Blocker::Key),
            Step::Choice { options } => return self.choice(options, answers, path),
            Step::Art { art: Art::Heading } => self.heading(path),
            Step::Art { art: Art::Logo } => self.logo(path),
            Step::Game { target, allowed_ms } => {
                self.out.game.get_or_insert(GameAt {
                    target,
                    allowed_ms: *allowed_ms,
                });
                self.end_segment(Blocker::Game);
            }
        }
        ControlFlow::Continue(())
    }

    fn text(&mut self, prose: &'f Prose, style: TextStyle, kind: ItemKind, path: Vec<u16>) {
        let mut text = Text::from_prose(prose, self.clock.pace());
        self.clock.type_out(&mut text);
        let shown = self.first_shown(&text);
        let item = self.item(path, kind, shown);
        let rect = self.place_lines(&text, self.column, Align::Center, style, item);
        self.out.items[item].rect = rect;
    }

    /// Frames the text, whose lines start at the box's left.
    fn boxed(&mut self, prose: &'f Prose, wrap: Wrap, path: Vec<u16>) {
        let border = box_border(self.timing);
        let mut text = Text::from_prose(prose, self.clock.pace());
        let inner = box_inner(self.column.width, self.timing);
        let text_width =
            text.wrapped_lines(wrap, inner, 0).map(|line| line.width).max().unwrap_or(0);
        let width = text_width.saturating_add(border.saturating_mul(2));
        let height = text.wrapped_rows(wrap, inner, 0).saturating_add(2);
        let frame = CellRect {
            at: Cell {
                col: self.column.align(width, Align::Center),
                row: self.row,
            },
            cols: width,
            rows: height,
        };
        let shown = self.now();
        let item = self.item(path, ItemKind::Boxed, shown);
        self.out.items[item].frame = Some((frame, shown));
        self.out.items[item].rect = frame;
        self.placed_in_segment = true;
        self.clock.wait(ms(self.timing.frame_draw_ms));
        self.clock.type_out(&mut text);
        let band = Band {
            x: frame.at.col.saturating_add(border),
            width: inner,
        };
        self.row = self.row.saturating_add(1);
        self.place_wrapped_lines(&text, wrap, band, Align::Start, TextStyle::Body, item);
        self.row = self.row.saturating_add(1);
    }

    /// Types the words with a bar beside each of their rows, then the attribution under them
    /// from the words' column; bar, words and attribution are centred together.
    fn quote(&mut self, words: &'f Prose, attribution: &'f Prose, accent: Rgb, path: Vec<u16>) {
        let mut words = Text::from_prose(words, self.clock.pace());
        let mut attribution = Text::from_prose(attribution, self.clock.pace());
        self.clock.type_out(&mut words);
        self.clock.type_out(&mut attribution);
        let inner = quote_inner(self.column.width, self.timing);
        let spacing = TextStyle::Quote.spacing(self.timing);
        let widest = words
            .lines(inner, spacing)
            .chain(attribution.lines(inner, TextStyle::Body.spacing(self.timing)))
            .map(|line| line.width)
            .max()
            .unwrap_or(0);
        let bar_x = self.column.align(widest.saturating_add(QUOTE_INDENT), Align::Center);
        let band = Band {
            x: bar_x.saturating_add(QUOTE_INDENT),
            width: inner,
        };
        let shown = self.first_shown(&words);
        let item = self.item(path, ItemKind::Quote { accent }, shown);
        let top = self.row;
        let mut rows: u16 = 0;
        for line in words.lines(inner, spacing) {
            let row = top.saturating_add(rows);
            if let Some(first) = line.glyphs.first().filter(|_| bar_x < self.cols) {
                let when = self.timed(first.at);
                self.out.items[item].bar.push((Cell { col: bar_x, row }, when));
                self.placed_in_segment = true;
            }
            self.place_glyphs(line.glyphs, band.x, row, TextStyle::Quote, item);
            rows = rows.saturating_add(1);
        }
        // Words without any lines still take their row.
        self.row = top.saturating_add(rows.max(1));
        self.place_lines(&attribution, band, Align::Start, TextStyle::Body, item);
        let placed = &mut self.out.items[item];
        let bar = placed.bar.iter().map(|&(at, _)| CellRect {
            at,
            cols: 1,
            rows: 1,
        });
        let empty = CellRect {
            at: Cell {
                col: bar_x,
                row: top,
            },
            cols: 0,
            rows: 1,
        };
        placed.rect = bounds(&placed.glyphs).into_iter().chain(bar).reduce(union).unwrap_or(empty);
    }

    /// Types the lead, if any, as a line, then shows the prose at once on the lead's line as the
    /// reveal, which alone lands.
    fn reveal(
        &mut self,
        lead: Option<&'f Prose>,
        prose: &'f Prose,
        flood: Option<Flood>,
        path: Vec<u16>,
    ) {
        let pace = *self.clock.pace();
        let mut text = lead.map_or_else(Text::default, |lead| Text::from_prose(lead, &pace));
        self.clock.type_out(&mut text);
        let typed = (!text.glyphs.is_empty())
            .then(|| self.item(path.clone(), ItemKind::Line, self.first_shown(&text)));
        let mut revealed = Text::from_prose(prose, &pace);
        let at = self.clock.show(&mut revealed);
        text.glyphs.append(&mut revealed.glyphs);
        let shown = self.timed(at);
        if let Some(flood) = flood {
            self.out.floods.push((flood, shown, Wash::Sweeps));
            self.placed_in_segment = true;
        }
        let land = ms(self.timing.land_ms);
        let item = self.item(path, ItemKind::Reveal, shown);
        let rect = self.place_lines(&text, self.column, Align::Center, TextStyle::Body, item);
        self.out.items[item].rect = rect;
        if let Some(typed) = typed {
            self.split_typed(item, typed);
        }
        self.out.items[item].land = Some((shown, land));
        self.placed_in_segment = true;
        // The clock waits for the effects, so a segment that ends here shows them finished.
        let effects = if flood.is_some() {
            land.max(ms(self.timing.flood_ms))
        } else {
            land
        };
        self.clock.wait(effects);
    }

    /// Moves the typed glyphs of item `from` to item `to`, and fits both rects to their glyphs.
    fn split_typed(&mut self, from: usize, to: usize) {
        let glyphs = std::mem::take(&mut self.out.items[from].glyphs);
        let (typed, shown) =
            glyphs.into_iter().partition(|placed| placed.glyph.appearance == Appearance::Typed);
        self.out.items[to].glyphs = typed;
        self.out.items[from].glyphs = shown;
        for item in [from, to] {
            let placed = &mut self.out.items[item];
            placed.rect = bounds(&placed.glyphs).unwrap_or(placed.rect);
        }
    }

    /// The screen on `flood` from now on, the bare flood held for a short beat.
    fn engulfed(&mut self, flood: Flood) {
        self.out.floods.push((flood, self.now(), Wash::Flooded));
        self.placed_in_segment = true;
        self.clock.wait(ms(self.timing.beat_short_ms));
    }

    /// WRAPPED at once: in block letters where they fit, else in spaced letters; it lands.
    fn heading(&mut self, path: Vec<u16>) {
        let shown = self.now();
        let item = self.item(path, ItemKind::Art(Art::Heading), shown);
        let rect = if art_fits(HEADING_ART_COLS, self.cols, self.timing) {
            self.place_art(HEADING_ART_COLS, HEADING_ART_ROWS)
        } else {
            let mut text = Text::plain(HEADING_ART_TEXT, Role::Emphasis);
            self.clock.show(&mut text);
            self.place_lines(&text, self.column, Align::Center, TextStyle::Heading, item)
        };
        self.out.items[item].rect = rect;
        let art_land = ms(self.timing.art_land_ms);
        self.out.items[item].land = Some((shown, art_land));
        self.placed_in_segment = true;
        self.clock.wait(art_land);
    }

    /// The logo's cells, centred; the look draws it there. It appears at once.
    fn logo(&mut self, path: Vec<u16>) {
        let shown = self.now();
        let (cols, rows) = logo_size(self.cols, self.rows, self.timing);
        let item = self.item(path, ItemKind::Art(Art::Logo), shown);
        self.out.items[item].rect = CellRect {
            at: Cell {
                col: self.cols.saturating_sub(cols) / 2,
                row: self.row,
            },
            cols,
            rows,
        };
        self.out.items[item].land = Some((shown, ms(self.timing.land_ms)));
        self.placed_in_segment = true;
        self.row = self.row.saturating_add(rows);
    }

    /// Block art `cols` x `rows`, centred on the screen from the current row down.
    const fn place_art(&mut self, cols: u16, rows: u16) -> CellRect {
        let rect = CellRect {
            at: Cell {
                col: self.cols.saturating_sub(cols) / 2,
                row: self.row,
            },
            cols,
            rows,
        };
        self.placed_in_segment = true;
        self.row = self.row.saturating_add(rows);
        rect
    }
}

impl<'f> Composer<'f, '_> {
    /// Lays lists side by side in their final form, and reveals their parts in the order of
    /// `cues`; the parts no cue names show at once after the last.
    fn columns(&mut self, columns: &'f [Column], cues: &[Cue], path: &[u16]) {
        let gap = self.timing.list_gap;
        let mut lists = Lists::new(columns, self.column, self.row, gap, self.clock.pace());
        for cue in cues {
            match *cue {
                Cue::Pause { ms: pause } => self.clock.wait(ms(pause)),
                Cue::Type { part } => {
                    if let Some(mut part) = lists.take(part) {
                        self.clock.type_out(&mut part.text);
                        self.place_part(&part, path);
                    }
                }
                Cue::Show { part } => {
                    if let Some(mut part) = lists.take(part) {
                        self.clock.show(&mut part.text);
                        self.place_part(&part, path);
                    }
                }
                Cue::TypeRow { item } => self.type_row(lists.take_row_entries(item), path),
                Cue::Other => {}
            }
        }
        for mut part in lists.take_rest() {
            self.clock.show(&mut part.text);
            self.place_part(&part, path);
        }
        self.row = self.row.saturating_add(columns::height(columns));
    }

    /// Types `entries` side by side at an even pace, each with a cursor of its own; waits for
    /// the longest.
    fn type_row(&mut self, entries: impl Iterator<Item = Part<'f>>, path: &[u16]) {
        let start = self.clock.now();
        let mut longest = 0;
        for mut part in entries {
            longest = longest.max(self.clock.type_evenly(start, &mut part.text));
            let item = self.place_part(&part, path);
            self.out.typing_runs.push(TypingRun {
                item,
                start: self.timed(start),
            });
        }
        self.clock.wait_for_typing(longest);
    }

    /// One part of a list as an item, whose index it returns; its rect is the cells it takes.
    fn place_part(&mut self, part: &Part<'f>, path: &[u16]) -> usize {
        let shown = self.first_shown(&part.text);
        let item = self.item(path.to_vec(), part.kind, shown);
        self.place_glyphs(&part.text.glyphs, part.col, part.row, TextStyle::Body, item);
        self.out.items[item].rect = CellRect {
            at: Cell {
                col: part.col,
                row: part.row,
            },
            cols: part.text.width(),
            rows: 1,
        };
        item
    }

    /// The ticker's rows from the current row down, centred; waits for it to fill up. It loops
    /// from the end of the segment.
    fn ticker(&mut self, entries: &[TickerEntry]) {
        let start = (self.segment, self.clock.now());
        let Some(ticker) = TimedTicker::new(entries, self.column, self.row, start, self.timing)
        else {
            return;
        };
        self.clock.wait(ticker.fill_time(self.timing));
        self.row = self.row.saturating_add(ticker.rows);
        self.out.tickers.push(ticker);
        self.placed_in_segment = true;
    }

    /// The option labels on one row, then the picked option's steps if there is a pick.
    fn choice(
        &mut self,
        options: &'f [ChoiceOption],
        answers: &mut slice::Iter<'_, usize>,
        path: Vec<u16>,
    ) -> ControlFlow<()> {
        let answer = answers.next().copied().filter(|&answer| answer < options.len());
        let ordinal = self.out.choices.len();
        self.option_row(options, answer, path.clone(), ordinal);
        self.end_segment(Blocker::Choice { ordinal });

        let (cols, rows, timing) = (self.cols, self.rows, self.timing);
        let tallest_other = (0..)
            .zip(options)
            .filter(|&(index, _)| Some(index) != answer)
            .map(|(_, option)| tallest(&option.then, cols, rows, timing))
            .max()
            .unwrap_or(0);
        let Some((answer, option)) = answer.and_then(|at| Some((at, options.get(at)?))) else {
            self.reserve(tallest_other);
            return ControlFlow::Break(());
        };
        let start_row = self.row;
        let start_reserved = self.reserved;
        let pick = u16::try_from(answer).unwrap_or(u16::MAX);
        let prefix: Vec<u16> = path.into_iter().chain([pick]).collect();
        let flow = self.steps(&option.then, answers, &prefix);
        // The picked option's steps take their rows already, so only the rows by which another
        // option is taller stay reserved.
        let picked = self
            .row
            .saturating_sub(start_row)
            .saturating_add(self.reserved.saturating_sub(start_reserved));
        self.reserve(tallest_other.saturating_sub(picked));
        flow
    }

    /// The labels side by side on the current row; once answered, the pick is emphasis and the
    /// rest muted.
    fn option_row(
        &mut self,
        options: &'f [ChoiceOption],
        answer: Option<usize>,
        step: Vec<u16>,
        ordinal: usize,
    ) {
        let count = u16::try_from(options.len()).unwrap_or(u16::MAX);
        let (padding, gap) = (self.timing.option_padding, self.timing.option_gap);
        let gaps = gap.saturating_mul(count.saturating_sub(1));
        let both = padding.saturating_mul(2);
        let natural = options
            .iter()
            .map(|option| one_line_width(&option.label).saturating_add(both))
            .fold(gaps, u16::saturating_add);
        // Labels that don't fit side by side are cut to equal shares of the column.
        let limit = if natural <= self.column.width {
            u16::MAX
        } else {
            (self.column.width.saturating_sub(gaps) / count.max(1)).saturating_sub(both)
        };
        let mut labels: Vec<Text<'f>> = options
            .iter()
            .enumerate()
            .map(|(index, option)| {
                let role = match answer {
                    None => Role::Plain,
                    Some(answer) if answer == index => Role::Emphasis,
                    Some(_) => Role::Muted,
                };
                let mut label = Text::plain(&option.label, role);
                label.fit_on_one_line(limit);
                label
            })
            .collect();
        let total = labels
            .iter()
            .map(|label| label.width().saturating_add(both))
            .fold(gaps, u16::saturating_add);

        let row = self.row;
        let mut x = self.column.align(total, Align::Center);
        let mut placed = Vec::with_capacity(labels.len());
        let mut shown = None;
        for (label, option) in labels.iter_mut().zip(options) {
            let at = self.clock.show(label);
            shown.get_or_insert_with(|| self.timed(at));
            let width = label.width().saturating_add(both);
            placed.push(OptionAt {
                col: x,
                width,
                label: shown_label(&option.label, label),
                action: option.action.as_ref(),
                glyphs: self.label_glyphs(label, x.saturating_add(padding), row),
            });
            x = x.saturating_add(width).saturating_add(gap);
        }
        self.placed_in_segment = true;
        self.row = row.saturating_add(1);
        self.out.choices.push(ChoiceAt {
            step,
            ordinal,
            row,
            options: placed,
            answer,
            shown: shown.unwrap_or_else(|| self.now()),
        });
    }

    fn label_glyphs(&self, label: &Text<'f>, x: u16, row: u16) -> Vec<PlacedGlyph<'f>> {
        let mut col = x;
        let mut glyphs = Vec::with_capacity(label.glyphs.len());
        for glyph in &label.glyphs {
            glyphs.extend(self.fit_glyph(glyph, col, row, TextStyle::Body));
            col = col.saturating_add(glyph.advance(0));
        }
        glyphs
    }

    const fn reserve(&mut self, rows: u16) {
        self.reserved = self.reserved.saturating_add(rows);
    }

    fn end_segment(&mut self, blocker: Blocker) {
        let duration = self.clock.now();
        for ticker in &mut self.out.tickers {
            if ticker.segment == self.segment {
                ticker.cycles_from = duration;
            }
        }
        self.out.segments.push(Segment { duration, blocker });
        self.segment += 1;
        self.placed_in_segment = false;
        self.clock.restart();
    }

    /// Ends the last segment of a screen that no unanswered choice ends.
    fn end_screen(&mut self) {
        let placed = self.placed_in_segment;
        match self.out.segments.last_mut() {
            // A `WaitForKey` with nothing after it ends the screen; otherwise the viewer would
            // press a key twice to see nothing new.
            Some(last) if !placed && last.blocker == Blocker::Key => last.blocker = Blocker::End,
            _ => self.end_segment(Blocker::End),
        }
    }

    /// Moves everything down by `top` rows and leaves out what then falls off the grid.
    fn move_down(&mut self, top: u16) {
        let (cols, rows) = (self.cols, self.rows);
        let down = |rect: CellRect| {
            let at = Cell {
                row: rect.at.row.saturating_add(top),
                ..rect.at
            };
            clip(CellRect { at, ..rect }, cols, rows)
        };
        let glyph_down = |glyph: &mut PlacedGlyph<'_>| {
            glyph.at.row = glyph.at.row.saturating_add(top);
            glyph.at.row < rows
        };
        self.out.items.retain_mut(|item| {
            let below = item.rect.at.row.saturating_add(top) >= rows;
            item.glyphs.retain_mut(glyph_down);
            item.rect = down(item.rect);
            item.frame = item.frame.and_then(|(frame, when)| {
                let frame = down(frame);
                (frame.cols > 0 && frame.rows > 0).then_some((frame, when))
            });
            item.bar.retain_mut(|(at, _)| {
                at.row = at.row.saturating_add(top);
                at.row < rows
            });
            !below
        });
        for choice in &mut self.out.choices {
            choice.row = choice.row.saturating_add(top);
            for option in &mut choice.options {
                option.glyphs.retain_mut(glyph_down);
            }
        }
        self.out.choices.retain(|choice| choice.row < rows);
        // A prompt that falls off keeps its text, which the reel shows on the bottom row.
        if let Some(prompt) = &mut self.out.reveal_prompt {
            prompt.rect = down(prompt.rect);
        }
        self.out.tickers.retain_mut(|ticker| {
            ticker.rect = down(ticker.rect);
            ticker.rect.cols > 0 && ticker.rect.rows > 0
        });
    }

    /// Places the lines from the current row down, each aligned in `band`, into `item`;
    /// returns the cells they cover.
    fn place_lines(
        &mut self,
        text: &Text<'f>,
        band: Band,
        align: Align,
        style: TextStyle,
        item: usize,
    ) -> CellRect {
        self.place_wrapped_lines(text, Wrap::Words, band, align, style, item)
    }

    /// Places the lines of `text` wrapped as `wrap` says, as [`Self::place_lines`] does.
    fn place_wrapped_lines(
        &mut self,
        text: &Text<'f>,
        wrap: Wrap,
        band: Band,
        align: Align,
        style: TextStyle,
        item: usize,
    ) -> CellRect {
        let top = self.row;
        let mut rows: u16 = 0;
        let mut widest = 0;
        for line in text.wrapped_lines(wrap, band.width, style.spacing(self.timing)) {
            let x = band.align(line.width, align);
            self.place_glyphs(line.glyphs, x, top.saturating_add(rows), style, item);
            rows = rows.saturating_add(1);
            widest = widest.max(line.width);
        }
        // Text without any lines still takes its row.
        let rows = rows.max(1);
        self.row = top.saturating_add(rows);
        CellRect {
            at: Cell {
                col: band.align(widest, align),
                row: top,
            },
            cols: widest,
            rows,
        }
    }

    fn place_glyphs(
        &mut self,
        glyphs: &[Glyph<'f>],
        x: u16,
        row: u16,
        style: TextStyle,
        item: usize,
    ) {
        let spacing = style.spacing(self.timing);
        let mut col = x;
        for glyph in glyphs {
            if let Some(placed) = self.fit_glyph(glyph, col, row, style) {
                self.out.items[item].glyphs.push(placed);
                self.placed_in_segment = true;
            }
            col = col.saturating_add(glyph.advance(spacing));
        }
    }

    /// The glyph at `col`, if every column it covers is on the grid.
    const fn fit_glyph(
        &self,
        glyph: &Glyph<'f>,
        col: u16,
        row: u16,
        style: TextStyle,
    ) -> Option<PlacedGlyph<'f>> {
        let right = col.saturating_add(glyph.width);
        if glyph.width == 0 || right > self.cols {
            return None;
        }
        Some(PlacedGlyph {
            at: Cell { col, row },
            glyph: *glyph,
            role: style.role(glyph.role),
            when: self.timed(glyph.at),
        })
    }

    /// A new item, empty until placed; returns its index.
    fn item(&mut self, step: Vec<u16>, kind: ItemKind, shown: Timed) -> usize {
        self.out.items.push(Placed {
            step,
            kind,
            rect: CellRect::default(),
            glyphs: Vec::new(),
            frame: None,
            bar: Vec::new(),
            land: None,
            shown,
        });
        self.out.items.len() - 1
    }

    const fn timed(&self, at: Duration) -> Timed {
        Timed {
            segment: self.segment,
            at,
        }
    }

    const fn now(&self) -> Timed {
        self.timed(self.clock.now())
    }

    /// When the first glyph of `text` appears, or now for text without glyphs.
    fn first_shown(&self, text: &Text<'_>) -> Timed {
        text.glyphs.first().map_or_else(|| self.now(), |glyph| self.timed(glyph.at))
    }
}

/// The cells that `glyphs` cover, or `None` for no glyphs.
fn bounds(glyphs: &[PlacedGlyph<'_>]) -> Option<CellRect> {
    let left = glyphs.iter().map(|placed| placed.at.col).min()?;
    let top = glyphs.iter().map(|placed| placed.at.row).min()?;
    let right =
        glyphs.iter().map(|placed| placed.at.col.saturating_add(placed.glyph.width)).max()?;
    let bottom = glyphs.iter().map(|placed| placed.at.row).max()?;
    Some(CellRect {
        at: Cell {
            col: left,
            row: top,
        },
        cols: right.saturating_sub(left),
        rows: bottom.saturating_sub(top).saturating_add(1),
    })
}

/// The smallest rect that holds `a` and `b`.
fn union(a: CellRect, b: CellRect) -> CellRect {
    let left = a.at.col.min(b.at.col);
    let top = a.at.row.min(b.at.row);
    let right = a.at.col.saturating_add(a.cols).max(b.at.col.saturating_add(b.cols));
    let bottom = a.at.row.saturating_add(a.rows).max(b.at.row.saturating_add(b.rows));
    CellRect {
        at: Cell {
            col: left,
            row: top,
        },
        cols: right.saturating_sub(left),
        rows: bottom.saturating_sub(top),
    }
}

/// The part of `label` that `cut` shows, without the ellipsis a cut adds.
fn shown_label<'f>(label: &'f str, cut: &Text<'f>) -> &'f str {
    let ends = cut.glyphs.iter().filter_map(|glyph| {
        let (_, offset) = glyph.source?;
        Some(offset + glyph.symbol.len())
    });
    label.get(..ends.max().unwrap_or(0)).unwrap_or(label)
}

const fn clip(rect: CellRect, cols: u16, rows: u16) -> CellRect {
    let col = if rect.at.col < cols {
        rect.at.col
    } else {
        cols
    };
    let row = if rect.at.row < rows {
        rect.at.row
    } else {
        rows
    };
    let room_cols = cols - col;
    let room_rows = rows - row;
    CellRect {
        at: Cell { col, row },
        cols: if rect.cols < room_cols {
            rect.cols
        } else {
            room_cols
        },
        rows: if rect.rows < room_rows {
            rect.rows
        } else {
            room_rows
        },
    }
}

/// The rows the steps take on a `cols` x `rows` screen, each choice at its tallest answer.
pub(super) fn tallest(steps: &[Step], cols: u16, rows: u16, timing: &Timing) -> u16 {
    let heights = steps.iter().map(|step| height(step, cols, rows, timing));
    heights.fold(0, u16::saturating_add)
}

fn height(step: &Step, cols: u16, rows: u16, timing: &Timing) -> u16 {
    let width = Band::column(cols, timing).width;
    let pace = Pace::new(timing);
    let text_rows = |prose: &Prose, style: TextStyle, width| {
        Text::from_prose(prose, &pace).rows(width, style.spacing(timing))
    };
    match step {
        Step::Line { prose } => text_rows(prose, TextStyle::Body, width),
        Step::Reveal { lead, prose, .. } => {
            let mut text =
                lead.as_ref().map_or_else(Text::default, |lead| Text::from_prose(lead, &pace));
            text.glyphs.extend(Text::from_prose(prose, &pace).glyphs);
            text.rows(width, TextStyle::Body.spacing(timing))
        }
        Step::Heading { prose } => text_rows(prose, TextStyle::Heading, width),
        Step::Subtitle { prose } => text_rows(prose, TextStyle::Subtitle, width),
        Step::Boxed { prose, wrap } => Text::from_prose(prose, &pace)
            .wrapped_rows(*wrap, box_inner(width, timing), TextStyle::Body.spacing(timing))
            .saturating_add(2),
        Step::Quote {
            words, attribution, ..
        } => {
            let inner = quote_inner(width, timing);
            text_rows(words, TextStyle::Quote, inner).saturating_add(text_rows(
                attribution,
                TextStyle::Body,
                inner,
            ))
        }
        Step::Blank => 1,
        Step::Columns { columns, .. } => columns::height(columns),
        Step::Ticker { entries } => {
            u16::try_from(entries.len()).unwrap_or(u16::MAX).min(timing.ticker_rows)
        }
        Step::Choice { options } => {
            let thens = options.iter().map(|option| tallest(&option.then, cols, rows, timing));
            thens.max().unwrap_or(0).saturating_add(1)
        }
        // The game draws on a screen of its own.
        Step::Pause { .. }
        | Step::NewScreen
        | Step::Engulf { .. }
        | Step::WaitForKey
        | Step::Game { .. }
        | Step::Unknown
        | Step::Art { art: Art::Other } => 0,
        Step::Art { art: Art::Heading } if art_fits(HEADING_ART_COLS, cols, timing) => {
            HEADING_ART_ROWS
        }
        Step::Art { art: Art::Heading } => Text::plain(HEADING_ART_TEXT, Role::Plain)
            .rows(width, TextStyle::Heading.spacing(timing)),
        Step::Art { art: Art::Logo } => logo_size(cols, rows, timing).1,
    }
}

impl<'f> Placed<'f> {
    /// The item's rows; `age` gives a glyph's time since it appeared, `None` before. A run is
    /// glyphs side by side from one stretch of one piece's text.
    pub(super) fn rows(&self, age: impl Fn(Timed) -> Option<Duration>) -> Vec<RowView<'f>> {
        runs(&self.glyphs, age)
    }

    /// The cells of its bar that have appeared, by `age` as for [`Placed::rows`].
    pub(super) fn bar_shown(&self, age: impl Fn(Timed) -> Option<Duration>) -> Vec<Cell> {
        let shown = self.bar.iter().filter(|&&(_, when)| age(when).is_some());
        shown.map(|&(at, _)| at).collect()
    }
}

/// `glyphs` as rows of runs.
pub(super) fn runs<'f>(
    glyphs: &[PlacedGlyph<'f>],
    age: impl Fn(Timed) -> Option<Duration>,
) -> Vec<RowView<'f>> {
    let mut rows: Vec<RowView<'f>> = Vec::new();
    let mut last: Option<PlacedGlyph<'f>> = None;
    for placed in glyphs {
        let joined = last.is_some_and(|last| joins(last, *placed));
        last = Some(*placed);
        if rows.last().is_none_or(|row| row.row != placed.at.row) {
            rows.push(RowView {
                row: placed.at.row,
                runs: Vec::new(),
            });
        }
        let Some(row) = rows.last_mut() else {
            continue;
        };
        let shown = age(placed.when);
        match row.runs.last_mut() {
            Some(run) if joined => extend(run, placed, shown),
            _ => row.runs.push(start(placed, shown)),
        }
    }
    rows
}

/// Whether `next` continues the run that `last` ends.
fn joins(last: PlacedGlyph<'_>, next: PlacedGlyph<'_>) -> bool {
    let (Some((text, offset)), Some((next_text, next_offset))) =
        (last.glyph.source, next.glyph.source)
    else {
        return false;
    };
    last.at.row == next.at.row
        && last.at.col.saturating_add(last.glyph.width) == next.at.col
        && last.role == next.role
        && last.glyph.piece == next.glyph.piece
        && std::ptr::eq(text, next_text)
        && offset + last.glyph.symbol.len() == next_offset
}

fn start<'f>(placed: &PlacedGlyph<'f>, age: Option<Duration>) -> RunView<'f> {
    RunView {
        col: placed.at.col,
        text: placed.glyph.symbol,
        role: placed.role,
        piece: placed.glyph.piece,
        shown: u16::from(age.is_some()),
        ages: age.into_iter().collect(),
    }
}

fn extend<'f>(run: &mut RunView<'f>, placed: &PlacedGlyph<'f>, age: Option<Duration>) {
    if let Some((text, offset)) = placed.glyph.source {
        let start = offset.saturating_sub(run.text.len());
        let end = offset + placed.glyph.symbol.len();
        run.text = text.get(start..end).unwrap_or(run.text);
    }
    // A run's glyphs appear in order, so `shown` counts a prefix.
    if let Some(age) = age.filter(|_| usize::from(run.shown) == run.ages.len()) {
        run.shown = run.shown.saturating_add(1);
        run.ages.push(age);
    }
}
