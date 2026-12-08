//! The layout and the motion of a ticker: which of its lines show in which rows as time passes,
//! and how the lines fade in and out.

use std::cmp::Ordering;
use std::time::Duration;

use atuin_common::string::Measure;
use atuin_common::string::align::Alignment;
use atuin_common::string::ellipsis::{EllipsizeExt as _, Indicator, Pos};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect, Size};
use ratatui::style::{Color, Style};
use tachyonfx::{ColorSpace, Interpolation};

use super::compose::Playhead;
use super::palette::Palette;
use super::script::TickerEntry;
use super::timing::{TICKER_FADE, TICKER_STEP};

/// The most rows that a ticker shows at once.
pub const TICKER_ROWS: u16 = 5;
/// The columns of the field in which the label of a ticker's entry is right-aligned.
pub const TICKER_LABEL: u16 = 7;
/// The blank columns between the label and the code of a ticker's entry.
pub const TICKER_GAP: u16 = 2;
/// The widest that the code of a ticker's entry shows, in columns. Longer code is cut with an
/// ellipsis.
pub const TICKER_COMMAND_WIDTH: u16 = 36;

/// A ticker in its final layout, with the times at which it starts and at which it cycles.
///
/// Every [`TICKER_STEP`], a new line fades in on the bottom row and the lines above it move up a
/// row, so the line on the top row fades out and leaves. The ticker fills up from its first line
/// like that, and then holds full until the rest of its segment has played. From then on, the
/// lines move on and loop. A ticker with fewer lines than [`TICKER_ROWS`] shows them all and then
/// holds still.
///
/// The ticker holds full, from its first line, in the segments after its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimedTicker {
    /// The cells that the ticker's rows cover. The rows below the rect are cut off.
    pub rect: Rect,
    pub lines: Vec<TickerLine>,
    pub segment: usize,
    /// When the first line starts to fade in, relative to the start of its segment.
    pub at: Duration,
    /// When the lines start to move on from the full ticker, relative to the start of its
    /// segment. This is the end of the segment, so a screen that shows complete shows the ticker
    /// full, from its first line.
    pub cycles_from: Duration,
}

/// One line of a ticker, cut to fit the ticker's rect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TickerLine {
    /// The label, right-aligned with spaces in a field [`TICKER_LABEL`] columns wide.
    pub label: String,
    pub code: String,
}

/// A line of a ticker on one of the ticker's rows.
struct Shown {
    /// The row, counted from the top of the ticker.
    row: u16,
    line: usize,
    /// How far the line has faded in, from 0 for the stage's color to 1 for its own colors.
    alpha: f32,
}

/// The rows that a ticker with `lines` lines takes up.
pub fn ticker_rows(lines: usize) -> u16 {
    u16::try_from(lines).unwrap_or(u16::MAX).min(TICKER_ROWS)
}

/// The size of a ticker with `lines` lines in a text column `column_width` columns wide.
///
/// The width is the same for any lines, so that a centered ticker keeps its place.
pub fn ticker_size(lines: usize, column_width: u16) -> Size {
    let width = TICKER_LABEL + TICKER_GAP + TICKER_COMMAND_WIDTH;
    Size::new(width.min(column_width), ticker_rows(lines))
}

/// The lines of a ticker `width` columns wide that shows `entries`, each with its label
/// right-aligned and its code cut to fit beside the label.
pub fn ticker_lines<'e>(
    entries: impl IntoIterator<Item = &'e TickerEntry>,
    width: u16,
) -> impl Iterator<Item = TickerLine> {
    let label_width = Measure::Columns(usize::from(TICKER_LABEL));
    let code_width = Measure::Columns(usize::from(width.saturating_sub(TICKER_LABEL + TICKER_GAP)));
    entries.into_iter().map(move |entry| TickerLine {
        label: entry
            .label
            .pad_ellipsize(label_width, Pos::End, Indicator::UNICODE, Alignment::End)
            .into_owned(),
        code: entry.code.ellipsize(code_width, Pos::End, Indicator::UNICODE).to_string(),
    })
}

impl TimedTicker {
    /// The time from the ticker's start until every row shows a line in its full colors.
    pub fn fill_time(&self) -> Duration {
        let steps = self.rows().saturating_sub(1);
        TICKER_STEP.saturating_mul(u32::from(steps)).saturating_add(TICKER_FADE)
    }

    /// Whether the ticker is cycling at `at`. A ticker with enough lines to loop cycles once its
    /// segment has played, for as long as the playhead stays in the segment.
    pub fn cycles_at(&self, at: &Playhead) -> bool {
        self.cycles() && at.segment == self.segment && at.elapsed >= self.cycles_from
    }

    /// Draws the lines that show at `at`, each in its colors as it fades in or out.
    pub fn draw(&self, at: &Playhead, palette: &Palette, buf: &mut Buffer) {
        let Some(time) = self.time_at(at) else {
            return;
        };
        let code_x = self.rect.x.saturating_add(TICKER_LABEL + TICKER_GAP);
        let code_room = usize::from(self.rect.right().saturating_sub(code_x));
        let faded = |color: Color, alpha| {
            palette.depth.quantize(ColorSpace::Rgb.lerp(&palette.stage, &color, alpha))
        };
        let stage = palette.depth.quantize(palette.stage);
        for shown in self.shown(time).filter(|shown| shown.row < self.rect.height) {
            let y = self.rect.y.saturating_add(shown.row);
            if !buf.area.contains(Position::new(self.rect.x, y)) {
                continue;
            }
            let line = &self.lines[shown.line];
            // Text in the stage's color isn't drawn, because a terminal with a translucent
            // background shows it as an opaque shape.
            let label = faded(palette.muted, shown.alpha);
            if label != stage {
                let label = Style::new().fg(label);
                buf.set_stringn(self.rect.x, y, &line.label, usize::from(TICKER_LABEL), label);
            }
            let code = faded(palette.dim_code, shown.alpha);
            if code != stage {
                buf.set_stringn(code_x, y, &line.code, code_room, Style::new().fg(code));
            }
        }
    }

    fn rows(&self) -> u16 {
        ticker_rows(self.lines.len())
    }

    /// Whether the ticker has enough lines to loop through.
    fn cycles(&self) -> bool {
        self.lines.len() >= usize::from(TICKER_ROWS)
    }

    /// The time into the ticker's motion at `at`, or `None` if the ticker hasn't started. The time
    /// stays at the fill time from then until the ticker cycles.
    fn time_at(&self, at: &Playhead) -> Option<Duration> {
        let full = self.fill_time();
        match at.segment.cmp(&self.segment) {
            Ordering::Less => None,
            Ordering::Equal if at.elapsed >= self.cycles_from => {
                Some(full.saturating_add(at.elapsed.saturating_sub(self.cycles_from)))
            }
            Ordering::Equal => at.elapsed.checked_sub(self.at).map(|filling| filling.min(full)),
            Ordering::Greater => Some(full),
        }
    }

    /// The lines that show `time` into the ticker, on their rows.
    fn shown(&self, time: Duration) -> impl Iterator<Item = Shown> {
        let rows = self.rows();
        let cycles = self.cycles();
        let time = if cycles {
            time
        } else {
            time.min(self.fill_time())
        };
        let step_nanos = TICKER_STEP.as_nanos().max(1);
        // The number of lines that have appeared, less one, which counts on as the lines loop.
        let newest = time.as_nanos() / step_nanos;
        let into_step = Duration::from_nanos(
            u64::try_from(time.as_nanos() % step_nanos).expect("a step is shorter than 584 years"),
        );
        let lines = self.lines.len();
        (0..rows).filter_map(move |row| {
            let from_bottom = u128::from(rows - 1 - row);
            let index = newest.checked_sub(from_bottom)?;
            let line = usize::try_from(index % lines as u128).expect("the line is a line's index");
            let alpha = if cycles && row == 0 {
                fade(TICKER_STEP.saturating_sub(into_step))
            } else if row == rows - 1 {
                fade(into_step)
            } else {
                1.0
            };
            Some(Shown { row, line, alpha })
        })
    }
}

/// How far a line has faded in `elapsed` into a fade of [`TICKER_FADE`], from 0 to 1.
fn fade(elapsed: Duration) -> f32 {
    let fraction = elapsed.as_secs_f32() / TICKER_FADE.as_secs_f32().max(f32::EPSILON);
    Interpolation::SineInOut.alpha(fraction.min(1.0))
}

#[cfg(test)]
mod tests {
    use std::iter;
    use std::time::Duration;

    use ratatui::buffer::{Buffer, Cell};
    use ratatui::layout::Rect;
    use ratatui::style::{Color, Modifier};
    use rstest::{fixture, rstest};
    use unicode_width::UnicodeWidthStr as _;

    use super::{
        TICKER_COMMAND_WIDTH, TICKER_GAP, TICKER_LABEL, TICKER_ROWS, TickerLine, TimedTicker,
    };
    use crate::command::client::wrapped::player::compose::{Composition, Playhead, compose};
    use crate::command::client::wrapped::player::draw::{draw_composition, draw_stage};
    use crate::command::client::wrapped::player::effects::apply_effects;
    use crate::command::client::wrapped::player::palette::{ColorDepth, Floods, Palette};
    use crate::command::client::wrapped::player::playback::{Input, Player, Transition, View};
    use crate::command::client::wrapped::player::prose::prose;
    use crate::command::client::wrapped::player::script::{
        Ending, Engulf, Reveals, Scene, Step, Ticker, TickerEntry,
    };
    use crate::command::client::wrapped::player::timing::{
        COLUMN_MAX_WIDTH, TICKER_FADE, TICKER_STEP,
    };

    /// Longer than any screen of these tests takes to play.
    const LONG: Duration = Duration::from_secs(60);

    #[fixture]
    fn area() -> Rect {
        Rect::new(0, 0, 80, 24)
    }

    #[fixture]
    fn palette() -> Palette {
        Palette::new(ColorDepth::TrueColor)
    }

    /// A ticker of `count` entries, whose codes are `cmd-0`, `cmd-1` and so on.
    fn ticker(count: usize) -> Step {
        let entry = |n| TickerEntry {
            label: format!("{n}:00am"),
            code: code(n),
        };
        Step::Ticker(Ticker {
            entries: (0..count).map(entry).collect(),
        })
    }

    fn code(n: usize) -> String {
        format!("cmd-{n}")
    }

    /// A line above a ticker of `count` entries.
    fn screen(count: usize) -> Vec<Step> {
        vec![Step::Line(prose!("Commands")), Step::Blank, ticker(count)]
    }

    fn view(composition: &Composition, playhead: Playhead) -> View<'_> {
        View {
            composition,
            playhead,
            selection: None,
            prompt: None,
            leaving: None,
            waiting: false,
            game: None,
            final_card: false,
        }
    }

    /// The playhead `t` into `ticker`.
    fn into(ticker: &TimedTicker, t: Duration) -> Playhead {
        Playhead {
            segment: ticker.segment,
            elapsed: ticker.at + t,
        }
    }

    /// Draws `view` as the film does: the stage, the screen or the screen that is leaving, and
    /// the effects.
    fn frame(view: &View<'_>, palette: &Palette, area: Rect) -> Buffer {
        let mut buf = Buffer::empty(area);
        draw_stage(palette, area, &mut buf);
        match &view.leaving {
            Some(leaving) => {
                draw_composition(leaving.composition, &Playhead::COMPLETE, palette, &mut buf);
            }
            None => draw_composition(view.composition, &view.playhead, palette, &mut buf),
        }
        apply_effects(view, palette, area, &mut buf);
        buf
    }

    /// `composition` drawn `t` into its first ticker.
    fn frame_into(composition: &Composition, t: Duration, palette: &Palette, area: Rect) -> Buffer {
        frame(&view(composition, into(&composition.tickers[0], t)), palette, area)
    }

    /// The code on each row of `ticker` in `buf`, or `None` for an empty row.
    fn codes(buf: &Buffer, ticker: &TimedTicker) -> Vec<Option<String>> {
        let left = ticker.rect.x + TICKER_LABEL + TICKER_GAP;
        let row = |y| {
            let text: String = (left..ticker.rect.right()).map(|x| buf[(x, y)].symbol()).collect();
            let text = text.trim_end();
            (!text.is_empty()).then(|| text.to_owned())
        };
        (ticker.rect.top()..ticker.rect.bottom()).map(row).collect()
    }

    /// The codes of a ticker of `count` entries whose rows show the entries up to `newest`, which
    /// is on the bottom row. `newest` counts on past the last entry as the entries loop.
    fn rows_up_to(newest: usize, rows: usize, count: usize) -> Vec<Option<String>> {
        let entry = |row: usize| (newest + row).checked_sub(rows - 1).map(|n| code(n % count));
        (0..rows).map(entry).collect()
    }

    /// The colors of a row's label and code.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct RowColors {
        label: Color,
        code: Color,
    }

    impl RowColors {
        /// The colors of the row's text, or `stage` for text that the row doesn't draw.
        fn of(buf: &Buffer, ticker: &TimedTicker, row: u16, stage: Color) -> Self {
            let y = ticker.rect.y + row;
            let label = &buf[(ticker.rect.x + TICKER_LABEL - 1, y)];
            let code = &buf[(ticker.rect.x + TICKER_LABEL + TICKER_GAP, y)];
            assert_eq!(label.modifier | code.modifier, Modifier::empty(), "row {row}");
            let shown = |cell: &Cell| {
                if cell.symbol() == " " {
                    stage
                } else {
                    cell.fg
                }
            };
            Self {
                label: shown(label),
                code: shown(code),
            }
        }

        const fn uniform(color: Color) -> Self {
            Self {
                label: color,
                code: color,
            }
        }
    }

    /// Five rows show at once. Every `TICKER_STEP`, a new entry appears on the bottom row and the
    /// other entries move up a row, so the entry on the top row leaves.
    #[rstest]
    fn ticker_shows_five_rows_and_moves_up(area: Rect, palette: Palette) {
        let composition = compose(&screen(8), &[], area);
        let ticker = &composition.tickers[0];
        assert_eq!(ticker.rect.height, TICKER_ROWS);
        let rows = usize::from(TICKER_ROWS);
        let codes_at = |t| codes(&frame_into(&composition, t, &palette, area), ticker);

        for step in 0..20 {
            let middle = TICKER_STEP * step + TICKER_STEP / 2;
            let newest = usize::try_from(step).unwrap();
            assert_eq!(codes_at(middle), rows_up_to(newest, rows, 8), "step {step}");
        }
        for step in 1..20 {
            let before = codes_at((TICKER_STEP * step).saturating_sub(Duration::from_millis(1)));
            // The new entry has only the stage's color until it starts to fade in.
            let after = codes_at(TICKER_STEP * step + TICKER_FADE);
            let newest = usize::try_from(step).unwrap();
            assert_eq!(after.last(), Some(&Some(code(newest % 8))), "step {step}");
            assert_eq!(after[..rows - 1], before[1..], "step {step}");
        }
    }

    /// The new entry on the bottom row fades in from the stage to its colors, and the entry that
    /// leaves the top row fades out to the stage. The rows between hold their colors.
    #[rstest]
    fn ticker_fades_in_and_out_at_the_ends(
        area: Rect,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let palette = Palette::new(depth);
        let composition = compose(&screen(8), &[], area);
        let ticker = &composition.tickers[0];
        let colors_at = |t, row| {
            RowColors::of(&frame_into(&composition, t, &palette, area), ticker, row, palette.stage)
        };
        let full = RowColors {
            label: palette.muted,
            code: palette.dim_code,
        };
        let stage = RowColors::uniform(palette.stage);
        let (top, bottom) = (0, TICKER_ROWS - 1);
        let step = TICKER_STEP * 6;

        assert_eq!(colors_at(step, bottom), stage);
        let fading_in = colors_at(step + TICKER_FADE / 2, bottom);
        assert!(fading_in != stage && fading_in != full, "{fading_in:?}");
        assert_eq!(colors_at(step + TICKER_FADE, bottom), full);

        let next = step + TICKER_STEP;
        assert_eq!(colors_at(next.saturating_sub(TICKER_FADE), top), full);
        let fading_out = colors_at(next.saturating_sub(TICKER_FADE / 2), top);
        assert!(fading_out != stage && fading_out != full, "{fading_out:?}");
        assert_eq!(colors_at(next.saturating_sub(Duration::from_millis(1)), top), stage);

        for millis in (0..TICKER_STEP.as_millis()).step_by(25) {
            let t = step + Duration::from_millis(u64::try_from(millis).unwrap());
            for row in top + 1..bottom {
                assert_eq!(colors_at(t, row), full, "row {row} at {t:?}");
            }
        }
    }

    /// The dimmed code color is a third of the way from the code color to the stage.
    #[rstest]
    fn dim_code_is_a_third_toward_the_stage(palette: Palette) {
        let rgb = |color| match color {
            Color::Rgb(r, g, b) => [r, g, b].map(i16::from),
            other => panic!("{other:?} isn't an RGB color"),
        };
        let [code, stage, dim] = [palette.code, palette.stage, palette.dim_code].map(rgb);
        for channel in 0..3 {
            let third = code[channel] + (stage[channel] - code[channel]) / 3;
            assert!((dim[channel] - third).abs() <= 1, "{dim:?}");
        }
    }

    /// Once full, the ticker shows the same rows in the same colors again each time that it has
    /// shown every entry.
    #[rstest]
    fn ticker_loops(area: Rect, palette: Palette) {
        let composition = compose(&screen(8), &[], area);
        let ticker = &composition.tickers[0];
        let full = ticker.fill_time();
        assert!(full >= TICKER_STEP * u32::from(TICKER_ROWS - 1), "{full:?}");
        let frame_at = |t| frame_into(&composition, t, &palette, area);

        for millis in (0..8 * TICKER_STEP.as_millis()).step_by(75) {
            let t = full + Duration::from_millis(u64::try_from(millis).unwrap());
            assert_eq!(frame_at(t), frame_at(t + TICKER_STEP * 8), "{t:?}");
            assert_eq!(frame_at(t), frame_at(t + TICKER_STEP * 16), "{t:?}");
        }
    }

    /// A ticker with fewer entries than rows has a row for each entry. It fills up one entry at
    /// a time, and then shows every entry and holds still.
    #[rstest]
    fn ticker_with_few_commands_holds_still(
        area: Rect,
        palette: Palette,
        #[values(1, 2, 4)] count: usize,
    ) {
        let composition = compose(&screen(count), &[], area);
        let ticker = &composition.tickers[0];
        assert_eq!(usize::from(ticker.rect.height), count);
        let frame_at = |t| frame_into(&composition, t, &palette, area);

        for step in 0..count {
            let middle = TICKER_STEP * u32::try_from(step).unwrap() + TICKER_STEP / 2;
            assert_eq!(codes(&frame_at(middle), ticker), rows_up_to(step, count, count));
        }
        let full = frame_at(ticker.fill_time());
        assert_eq!(codes(&full, ticker), rows_up_to(count - 1, count, count));
        for later in [TICKER_STEP / 2, TICKER_STEP * 3, LONG] {
            assert_eq!(frame_at(ticker.fill_time() + later), full, "{later:?}");
        }
        assert!(!ticker.cycles_at(&into(ticker, ticker.fill_time() + TICKER_STEP)));
    }

    /// A ticker without entries takes up no rows and shows nothing.
    #[rstest]
    fn an_empty_ticker_shows_nothing(area: Rect) {
        let with_ticker = compose(&[Step::Line(prose!("Commands")), ticker(0)], &[], area);
        let without = compose(&[Step::Line(prose!("Commands"))], &[], area);
        assert_eq!(with_ticker, without);
    }

    /// How the viewer gets to see a screen complete.
    #[derive(Debug, Clone, Copy)]
    enum Shortcut {
        /// The viewer skips the typing.
        Skip,
        /// The viewer goes on to the next screen and comes back.
        GoBack,
    }

    /// A screen that shows complete shows the ticker full, from its first entry, and the ticker
    /// cycles from there. The ticker does so even if lines follow it in its segment.
    #[rstest]
    fn revisited_ticker_starts_full(
        area: Rect,
        palette: Palette,
        #[values(Shortcut::Skip, Shortcut::GoBack)] shortcut: Shortcut,
        #[values(0, 2)] lines_after: usize,
    ) {
        let mut steps = screen(8);
        steps.extend(iter::repeat_n(Step::Line(prose!("After the ticker")), lines_after));
        steps.extend([Step::NewScreen, Step::Line(prose!("Next"))]);
        let scene = Scene {
            name: "ticker",
            steps,
            ending: Ending::WaitForKey,
        };
        let mut player = Player::new(vec![scene], area);
        match shortcut {
            Shortcut::Skip => {
                player.tick(Duration::from_millis(50));
                player.input(Input::Next);
            }
            Shortcut::GoBack => {
                player.tick(LONG);
                player.input(Input::Next);
                player.tick(LONG);
                player.input(Input::Left);
            }
        }
        let ticker = player.view().composition.tickers[0].clone();
        let rows = usize::from(TICKER_ROWS);
        let full = RowColors {
            label: palette.muted,
            code: palette.dim_code,
        };

        let buf = frame(&player.view(), &palette, area);
        assert_eq!(codes(&buf, &ticker), rows_up_to(rows - 1, rows, 8));
        for row in 0..TICKER_ROWS {
            assert_eq!(RowColors::of(&buf, &ticker, row, palette.stage), full, "row {row}");
        }
        player.tick(TICKER_STEP);
        let buf = frame(&player.view(), &palette, area);
        assert_eq!(codes(&buf, &ticker), rows_up_to(rows, rows, 8));
    }

    /// A ticker that more steps follow in its segment fills up, and then holds full until those
    /// steps have played. The ticker then cycles.
    #[rstest]
    fn ticker_holds_full_until_its_segment_has_played(area: Rect, palette: Palette) {
        let mut steps = screen(8);
        steps.extend([Step::Pause(TICKER_STEP * 2), Step::Line(prose!("After the ticker"))]);
        let composition = compose(&steps, &[], area);
        let ticker = &composition.tickers[0];
        let played = composition.segments[0].duration.saturating_sub(ticker.at);
        assert!(played > ticker.fill_time() + TICKER_STEP, "{played:?}");
        let rows = usize::from(TICKER_ROWS);
        let codes_at = |t| codes(&frame_into(&composition, t, &palette, area), ticker);

        let full = rows_up_to(rows - 1, rows, 8);
        for t in [ticker.fill_time(), played.saturating_sub(Duration::from_millis(1))] {
            assert_eq!(codes_at(t), full, "{t:?}");
            assert!(!ticker.cycles_at(&into(ticker, t)), "{t:?}");
        }
        assert!(ticker.cycles_at(&into(ticker, played)));
        assert_eq!(codes_at(played + TICKER_STEP), rows_up_to(rows, rows, 8));
    }

    /// The ticker keeps cycling as the next screen's flood engulfs it.
    #[rstest]
    fn ticker_cycles_as_the_screen_leaves(area: Rect, palette: Palette) {
        let mut steps = screen(8);
        steps.extend([
            Step::Engulf(Engulf {
                flood: Floods::full_color().sleep,
                reveals: Reveals::SleepSchedule,
            }),
            Step::Line(prose!("Revealed")),
        ]);
        let scene = Scene {
            name: "ticker",
            steps,
            ending: Ending::WaitForKey,
        };
        let mut player = Player::new(vec![scene], area);
        player.tick(LONG);
        let ticker = player.view().composition.tickers[0].clone();
        player.input(Input::Next);
        let leaving = player.view().leaving.map(|leaving| leaving.transition);
        assert!(matches!(leaving, Some(Transition::Engulf(_))), "{leaving:?}");

        // The engulf blanks the text that it has covered, and the prompt's fade blanks the text
        // under the prompt's rect. The ticker's rows show as the screen leaves, as of the time
        // that the leave has reached, without these two.
        let codes_now = |player: &Player| {
            let mut view = player.view();
            if let Some(leaving) = &mut view.leaving {
                leaving.prompt = None;
                leaving.left_at.elapsed += leaving.elapsed;
                leaving.elapsed = Duration::ZERO;
            }
            codes(&frame(&view, &palette, area), &ticker)
        };
        let before = codes_now(&player);
        assert!(before.iter().all(Option::is_some), "{before:?}");
        player.tick(TICKER_STEP);
        assert!(player.view().leaving.is_some(), "the flood is still growing");
        let after = codes_now(&player);
        assert_eq!(after[..usize::from(TICKER_ROWS) - 1], before[1..]);
    }

    /// The typing cursor doesn't stand beside the line above a ticker as the ticker fills up, and
    /// the step after the ticker starts once the ticker is full.
    #[rstest]
    fn cursor_never_shows_beside_a_ticker(area: Rect, palette: Palette) {
        let mut steps = screen(8);
        steps.push(Step::Line(prose!("After")));
        let composition = compose(&steps, &[], area);
        let ticker = &composition.tickers[0];
        let after = composition.cells.iter().find(|cell| cell.symbol == "A").expect("\"After\"");
        let filling = after.at.saturating_sub(ticker.at);
        let to_fill = TICKER_STEP * u32::from(TICKER_ROWS - 1);
        assert!(filling >= ticker.fill_time() && filling >= to_fill, "{filling:?}");

        for millis in (0..filling.as_millis()).step_by(20) {
            let t = Duration::from_millis(u64::try_from(millis).unwrap());
            let buf = frame_into(&composition, t, &palette, area);
            let reversed =
                buf.content.iter().any(|cell| cell.modifier.contains(Modifier::REVERSED));
            assert!(!reversed, "the cursor shows {t:?} into the ticker");
        }
    }

    /// A ticker of entries with the codes `codes`, labeled `9:14am`, `9:15am` and so on.
    fn ticker_of(codes: &[&str]) -> Step {
        let entry = |(minute, code): (usize, &&str)| TickerEntry {
            label: format!("9:{}am", 14 + minute),
            code: (*code).to_owned(),
        };
        Step::Ticker(Ticker {
            entries: codes.iter().enumerate().map(entry).collect(),
        })
    }

    /// Each label is right-aligned in its field, and each code is cut with an ellipsis to
    /// [`TICKER_COMMAND_WIDTH`] columns.
    #[rstest]
    #[case::short("git pull", "git pull")]
    #[case::at_the_width(&"x".repeat(36), &"x".repeat(36))]
    #[case::long(&"x".repeat(100), &format!("{}…", "x".repeat(35)))]
    fn ticker_lines_fit_the_width(area: Rect, #[case] command: &str, #[case] shown: &str) {
        let steps = [Step::Ticker(Ticker {
            entries: vec![
                TickerEntry {
                    label: "9:14am".to_owned(),
                    code: "ls".to_owned(),
                },
                TickerEntry {
                    label: "11:02pm".to_owned(),
                    code: command.to_owned(),
                },
            ],
        })];
        let composition = compose(&steps, &[], area);

        let line = |label: &str, code: &str| TickerLine {
            label: label.to_owned(),
            code: code.to_owned(),
        };
        assert_eq!(composition.tickers[0].lines, [line(" 9:14am", "ls"), line("11:02pm", shown)]);
    }

    /// The ticker is as wide as a label, the gap and [`TICKER_COMMAND_WIDTH`], centered in the
    /// column, so that a long command doesn't move it.
    #[rstest]
    fn ticker_stays_centered_with_a_long_command(area: Rect) {
        let long = "x".repeat(200);
        let short = compose(&[ticker_of(&["git pull", "ls", "make"])], &[], area);
        let with_long = compose(&[ticker_of(&["git pull", &long, "make"])], &[], area);

        let width = TICKER_LABEL + TICKER_GAP + TICKER_COMMAND_WIDTH;
        let column_x = (area.width - COLUMN_MAX_WIDTH) / 2;
        let centered = Rect::new(column_x + (COLUMN_MAX_WIDTH - width) / 2, 0, width, 3);
        for composition in [&short, &with_long] {
            let rect = composition.tickers[0].rect;
            assert_eq!(Rect { y: 0, ..rect }, centered);
        }
        assert_eq!(with_long.tickers[0].lines[1].code.width(), usize::from(TICKER_COMMAND_WIDTH));
    }

    /// A line that is fading in shows nothing until its text has a color other than the stage's,
    /// so that every glyph that shows has another color.
    #[rstest]
    fn fading_lines_show_no_text_in_the_stage_color(
        area: Rect,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let palette = Palette::new(depth);
        let composition = compose(&screen(8), &[], area);
        let ticker = &composition.tickers[0];
        let stage = depth.quantize(palette.stage);
        for millis in (0..=ticker.fill_time().as_millis()).step_by(10) {
            let t = Duration::from_millis(u64::try_from(millis).unwrap());
            let buf = frame_into(&composition, t, &palette, area);
            for position in ticker.rect.positions() {
                let cell = &buf[position];
                assert!(cell.symbol() == " " || cell.fg != stage, "{position:?} at {t:?}");
            }
        }
    }
}
