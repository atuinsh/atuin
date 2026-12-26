//! Taylor's ticker (W/player/ticker.rs): which of its lines show on which rows as time passes,
//! and how far each has faded in.
//!
//! Every `ticker_step_ms`, a new line fades in on the bottom row and the lines above it move up
//! a row, so the line on the top row fades out and leaves. The ticker fills up from its first
//! line like that, holds full until the rest of its segment has played, and then loops. A
//! ticker with fewer lines than `ticker_rows` shows them all and holds still. In the segments
//! after its own it holds full, from its first line.

use std::cmp::Ordering;
use std::f32::consts::PI;
use std::time::Duration;

use atuin_wrapped_film::wire::{TickerEntry, Timing};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use super::clock::ms;
use super::compose::Playhead;
use super::layout::{Align, Band};
use super::view::{Cell, CellRect, TickerLineView, TickerView};

const ELLIPSIS: &str = "…";

/// A ticker in its final layout, with when it starts and when it starts to loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TimedTicker {
    /// The cells its rows cover; rows below the grid are cut off.
    pub rect: CellRect,
    /// The rows it takes before any are cut off.
    pub rows: u16,
    /// Whether it has enough lines to loop through: at least `ticker_rows`.
    pub loops: bool,
    pub lines: Vec<TickerLine>,
    pub segment: usize,
    /// When the first line starts to fade in, from the start of its segment.
    pub at: Duration,
    /// When the full ticker starts to move on: the end of its segment.
    pub cycles_from: Duration,
}

/// One line, cut to fit the ticker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TickerLine {
    /// Right-aligned with spaces in a field `ticker_label_cols` wide.
    pub label: String,
    pub code: String,
}

/// A line on one of the ticker's rows.
struct Shown {
    /// From the top of the ticker.
    row: u16,
    line: usize,
    /// 0 for the stage, 1 for its own colours.
    alpha: f32,
}

impl TimedTicker {
    /// `entries` from row `row` down, centred in `column`, starting `at` into `segment`; `None`
    /// for a ticker without entries, which takes no rows.
    pub(super) fn new(
        entries: &[TickerEntry],
        column: Band,
        row: u16,
        (segment, at): (usize, Duration),
        timing: &Timing,
    ) -> Option<Self> {
        let rows = u16::try_from(entries.len()).unwrap_or(u16::MAX).min(timing.ticker_rows);
        if rows == 0 {
            return None;
        }
        let label_and_gap = timing.ticker_label_cols.saturating_add(timing.ticker_gap);
        // The same width for any lines, so a centred ticker keeps its place.
        let width = label_and_gap.saturating_add(timing.ticker_code_cols).min(column.width);
        let code_room = width.saturating_sub(label_and_gap);
        let lines = entries.iter().map(|entry| TickerLine {
            label: right_aligned(&entry.label, timing.ticker_label_cols),
            code: ellipsized(&entry.code, code_room),
        });
        Some(Self {
            rect: CellRect {
                at: Cell {
                    col: column.align(width, Align::Center),
                    row,
                },
                cols: width,
                rows,
            },
            rows,
            loops: entries.len() >= usize::from(timing.ticker_rows),
            lines: lines.collect(),
            segment,
            at,
            // The composer sets this once the segment's length is known.
            cycles_from: Duration::MAX,
        })
    }

    /// The time from its start until every row shows a line in full colour.
    pub(super) fn fill_time(&self, timing: &Timing) -> Duration {
        let steps = u32::from(self.rows.saturating_sub(1));
        ms(timing.ticker_step_ms).saturating_mul(steps).saturating_add(ms(timing.ticker_fade_ms))
    }

    /// Whether it loops at `at`: once its segment has played, while the playhead stays in it.
    pub(super) fn cycles_at(&self, at: Playhead) -> bool {
        self.loops && at.segment == self.segment && at.elapsed >= self.cycles_from
    }

    /// The lines that show at `at`, or `None` before it starts.
    pub(super) fn view(&self, at: Playhead, timing: &Timing) -> Option<TickerView> {
        let time = self.time_at(at, timing)?;
        let time = if self.loops {
            time
        } else {
            time.min(self.fill_time(timing))
        };
        let step = ms(timing.ticker_step_ms);
        let step_nanos = step.as_nanos().max(1);
        // Below a step, which is u32 ms, so it fits.
        let into_step =
            u64::try_from(time.as_nanos() % step_nanos).map_or(step, Duration::from_nanos);
        let fade = ms(timing.ticker_fade_ms);
        let newest = time.as_nanos() / step_nanos;
        let label_and_gap = timing.ticker_label_cols.saturating_add(timing.ticker_gap);
        let shown = self.shown(newest, (into_step, step.saturating_sub(into_step)), fade);
        let lines = shown.filter_map(|shown| {
            let line = self.lines.get(shown.line)?;
            Some(TickerLineView {
                row: self.rect.at.row.saturating_add(shown.row),
                label: line.label.clone(),
                code: line.code.clone(),
                alpha: shown.alpha,
            })
        });
        Some(TickerView {
            rect: self.rect,
            code_col: self.rect.at.col.saturating_add(label_and_gap),
            lines: lines.collect(),
            rise: eased(into_step, fade),
            cycling: self.cycles_at(at),
        })
    }

    /// The time into its motion at `at`, `None` before it starts; held at the fill time until
    /// it loops.
    fn time_at(&self, at: Playhead, timing: &Timing) -> Option<Duration> {
        let full = self.fill_time(timing);
        match at.segment.cmp(&self.segment) {
            Ordering::Less => None,
            Ordering::Equal if at.elapsed >= self.cycles_from => {
                Some(full.saturating_add(at.elapsed.saturating_sub(self.cycles_from)))
            }
            Ordering::Equal => at.elapsed.checked_sub(self.at).map(|filling| filling.min(full)),
            Ordering::Greater => Some(full),
        }
    }

    /// The lines on their rows once `newest` lines have appeared after the first, with the time
    /// into and left of the newest's step; rows below the rect are cut off.
    fn shown(
        &self,
        newest: u128,
        (into_step, step_left): (Duration, Duration),
        fade: Duration,
    ) -> impl Iterator<Item = Shown> {
        let (rows, loops) = (self.rows, self.loops);
        let lines = u128::try_from(self.lines.len()).unwrap_or(u128::MAX).max(1);
        (0..rows.min(self.rect.rows)).filter_map(move |row| {
            let from_bottom = u128::from(rows - 1 - row);
            let index = newest.checked_sub(from_bottom)?;
            let line = usize::try_from(index % lines).ok()?;
            let alpha = if loops && row == 0 {
                eased(step_left, fade)
            } else if row == rows - 1 {
                eased(into_step, fade)
            } else {
                1.0
            };
            Some(Shown { row, line, alpha })
        })
    }
}

/// How far a fade of `over` has gone `elapsed` in, sine in and out, 0 to 1.
fn eased(elapsed: Duration, over: Duration) -> f32 {
    let t = (elapsed.as_secs_f32() / over.as_secs_f32().max(f32::EPSILON)).min(1.0);
    -((PI * t).cos() - 1.0) / 2.0
}

/// `text` right-aligned in `cols` columns, cut with `…` if wider.
fn right_aligned(text: &str, cols: u16) -> String {
    let shown = ellipsized(text, cols);
    let pad = usize::from(cols).saturating_sub(shown.width());
    format!("{}{shown}", " ".repeat(pad))
}

/// `text` cut to `cols` columns with `…`, whitespace before the `…` trimmed (her
/// `ellipsize(Measure::Columns(cols), Pos::End, Indicator::UNICODE)`).
fn ellipsized(text: &str, cols: u16) -> String {
    let cols = usize::from(cols);
    if text.width() <= cols {
        return text.to_owned();
    }
    let room = cols.saturating_sub(ELLIPSIS.width());
    let mut used = 0;
    let head: String = text
        .graphemes(true)
        .take_while(|grapheme| {
            used += grapheme.width();
            used <= room
        })
        .collect();
    if cols < ELLIPSIS.width() {
        return head;
    }
    format!("{}{ELLIPSIS}", head.trim_end())
}
