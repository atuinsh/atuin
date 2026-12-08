//! Drawing a composition onto a buffer as of a playhead.

use std::time::Duration;

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, BorderType, Widget as _};
use unicode_width::UnicodeWidthStr as _;

use super::compose::{Appearance, Blocker, Composition, Playhead, TimedCell, TypingRun};
use super::palette::{ColorDepth, Palette};
use super::playback::{Prompt, PromptPlace};
use super::timing::{BLINK_MIN_PAUSE, CURSOR_BLINK};
use crate::command::client::wrapped::content::painted_art::PaintedArt;

/// Whether a block cursor follows the typing.
pub const SHOW_CURSOR: bool = true;
/// Whether the cursor blinks during a pause in the typing of at least [`BLINK_MIN_PAUSE`].
pub const BLINK_IN_PAUSES: bool = true;

/// The prompt that waits for a key between screens.
pub const PROMPT_CONTINUE: &str = "press space to continue";
/// The prompt at the end of a screen before an engulf that reveals
/// [`Reveals::Archetype`](super::script::Reveals::Archetype).
pub const PROMPT_REVEAL_ARCHETYPE: &str = "press space to reveal your archetype";
/// The prompt at the end of a screen before an engulf that reveals
/// [`Reveals::SleepSchedule`](super::script::Reveals::SleepSchedule).
pub const PROMPT_REVEAL_SLEEP: &str = "press space to reveal your sleep schedule";
/// The prompt at the end of a screen before an engulf that reveals
/// [`Reveals::TerminalAge`](super::script::Reveals::TerminalAge).
pub const PROMPT_REVEAL_AGE: &str = "press space to reveal your terminal age";
/// The prompt at a choice. Only enter and the numbers of the options pick an option.
pub const PROMPT_CHOOSE: &str = "press enter to choose";
/// The prompt of the intro.
pub const PROMPT_START: &str = "press space to start";
/// The prompt of the final card.
pub const PROMPT_FINAL: &str = "press c to copy, q to quit";
/// The notice that replaces the prompt once the final card has been copied.
pub const NOTICE_COPIED: &str = "Copied!";
/// The notice that replaces the prompt if the final card failed to copy.
pub const NOTICE_COPY_FAILED: &str = "Couldn't copy";
/// The prompt while the viewer plays a game again, which escape gives up.
pub const PROMPT_SKIP: &str = "press esc to skip";
/// The note that asks for a terminal of at least `MIN_WIDTH` × `MIN_HEIGHT`.
pub const SIZE_NOTE: &str = "Make your terminal at least 80×24";
/// The note that shows if the viewer goes past the intro before the facts are ready.
pub const COUNTING: &str = "Counting your commands…";

/// Fills `area` with the stage.
pub fn draw_stage(palette: &Palette, area: Rect, buf: &mut Buffer) {
    let style = palette.stage_style();
    for position in area.intersection(buf.area).positions() {
        if let Some(cell) = buf.cell_mut(position) {
            cell.reset();
            cell.set_style(style);
        }
    }
}

/// Draws everything in `c` that has appeared by `at`, and the cursor after the last grapheme
/// that has appeared in the current segment while that segment is still typing.
///
/// Only the foreground of the text is set, so that the background underneath, which the stage or
/// an effect painted, shows through. The logotype sets its own backgrounds.
pub fn draw_composition(c: &Composition, at: &Playhead, palette: &Palette, buf: &mut Buffer) {
    for frame in c.frames.iter().filter(|frame| has_appeared(at, frame.segment, frame.at)) {
        draw_frame(frame.rect, palette, buf);
    }

    for cell in c.cells.iter().filter(|cell| has_appeared(at, cell.segment, cell.at)) {
        draw_cell(cell, palette, buf);
    }

    if let Some(art) = c.logotype.filter(|art| has_appeared(at, art.segment, art.at)) {
        draw_painted_art(art.art, art.rect, palette, buf);
    }

    if SHOW_CURSOR {
        draw_cursor(c, at, buf);
        for run in &c.typing_runs {
            draw_run_cursor(c, run, at, buf);
        }
    }
}

/// Draws the rounded frame of a box that covers `rect`.
pub fn draw_frame(rect: Rect, palette: &Palette, buf: &mut Buffer) {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(palette.frame))
        .render(rect.intersection(buf.area), buf);
}

/// Highlights option `selected` of the choice that holds the playback at `at`.
///
/// The option turns into a block of the emphasis color, which a flood recolors but keeps.
pub fn draw_selection(
    c: &Composition,
    at: &Playhead,
    selected: usize,
    palette: &Palette,
    buf: &mut Buffer,
) {
    let Some(Blocker::Choice { options, .. }) = c.segments.get(at.segment).map(|s| &s.blocker)
    else {
        return;
    };
    let Some(&option) = options.get(selected) else {
        return;
    };
    let highlight =
        Style::new().fg(palette.emphasis).add_modifier(Modifier::REVERSED | Modifier::BOLD);
    buf.set_style(option.intersection(buf.area), highlight);
}

/// The rect of the logo image in `c`, if the logo has appeared by `at`.
pub fn shown_logo(c: &Composition, at: &Playhead) -> Option<Rect> {
    let logo = c.logo.filter(|logo| has_appeared(at, logo.segment, logo.at))?;
    Some(logo.rect)
}

/// Draws `prompt` on a screen of `area`, in the prompt's colors before its effects.
pub fn draw_prompt(prompt: &Prompt, area: Rect, palette: &Palette, buf: &mut Buffer) {
    let color = match prompt.place {
        PromptPlace::Bottom => palette.muted,
        PromptPlace::Content { flood, .. } => palette.teaser(flood).text,
    };
    let rect = prompt_rect(prompt, area).intersection(buf.area);
    Line::styled(prompt.text, Style::new().fg(color)).render(rect, buf);
}

/// The cells that the text of `prompt` covers on a screen of `area`.
pub fn prompt_rect(prompt: &Prompt, area: Rect) -> Rect {
    match prompt.place {
        PromptPlace::Bottom => centered_on(prompt_line(area), prompt.text),
        PromptPlace::Content { rect, .. } => rect,
    }
}

/// Draws `text` centered on the middle line of `area`, and returns the cells that the text takes
/// up.
pub fn draw_note(text: &str, area: Rect, palette: &Palette, buf: &mut Buffer) -> Rect {
    let line = Rect {
        y: area.y.saturating_add(area.height / 2),
        height: 1,
        ..area
    };
    Line::styled(text, Style::new().fg(palette.muted)).centered().render(line, buf);
    centered_on(line, text)
}

/// The cells that `text` takes up when it's drawn centered on `line`.
pub fn centered_on(line: Rect, text: &str) -> Rect {
    let width = u16::try_from(text.width()).unwrap_or(u16::MAX).min(line.width);
    Rect {
        x: line.x.saturating_add((line.width - width) / 2),
        width,
        ..line
    }
}

/// The bottom line of `area`, which holds the prompt.
pub const fn prompt_line(area: Rect) -> Rect {
    Rect {
        y: area.bottom().saturating_sub(1),
        height: 1,
        ..area
    }
}

/// Whether something in `segment` that appears at `time` has appeared by the playhead.
fn has_appeared(at: &Playhead, segment: usize, time: Duration) -> bool {
    segment < at.segment || (segment == at.segment && time <= at.elapsed)
}

fn draw_cell(cell: &TimedCell, palette: &Palette, buf: &mut Buffer) {
    if let Some(target) = buf.cell_mut((cell.x, cell.y)) {
        target.set_symbol(&cell.symbol).set_style(palette.role(cell.role));
    }
}

/// Draws the cells of `art` that fall inside `rect`, from the rect's top left corner, in the colors
/// of the palette's depth.
pub fn draw_painted_art(art: &PaintedArt, rect: Rect, palette: &Palette, buf: &mut Buffer) {
    let painting = match palette.depth {
        ColorDepth::TrueColor => art.truecolor,
        ColorDepth::Ansi256 => art.ansi256,
    };
    let inside = |column: u16, row: u16| column < rect.width && row < rect.height;
    for cell in painting.cells().filter(|cell| inside(cell.column, cell.row)) {
        let position = Position::new(rect.x + cell.column, rect.y + cell.row);
        if let Some(target) = buf.cell_mut(position) {
            let style = Style::new()
                .fg(cell.style.fg.unwrap_or(palette.stage))
                .bg(cell.style.bg.unwrap_or(palette.stage));
            target.set_char(cell.glyph).set_style(style);
        }
    }
}

/// Reverses the cell after the last grapheme that has appeared in the playhead's segment, if that
/// grapheme was typed, none of the logo image, the logotype and the tickers has appeared after it,
/// and the segment has more to show.
///
/// If [`BLINK_IN_PAUSES`] is on, the cursor blinks during a pause of at least
/// [`BLINK_MIN_PAUSE`], starting shown.
fn draw_cursor(c: &Composition, at: &Playhead, buf: &mut Buffer) {
    // The composition holds the cells in the order in which they appear.
    let mut in_segment = c.cells.iter().filter(|cell| cell.segment == at.segment).peekable();
    let mut last_revealed = None;
    while let Some(cell) = in_segment.next_if(|cell| has_appeared(at, cell.segment, cell.at)) {
        last_revealed = Some(cell);
    }
    let (Some(last), Some(next)) = (last_revealed, in_segment.peek()) else {
        return;
    };
    // The logo image and the logotype aren't made of timed cells. A logo that appears together
    // with the last cell came after that cell, because typed text appears a moment after the step
    // before the text.
    let after_last = |segment: usize, time: Duration| {
        segment == at.segment && time >= last.at && has_appeared(at, segment, time)
    };
    let logo_is_last = c.logo.is_some_and(|logo| after_last(logo.segment, logo.at))
        || c.logotype.is_some_and(|art| after_last(art.segment, art.at))
        || c.tickers.iter().any(|ticker| after_last(ticker.segment, ticker.at));
    if last.appearance != Appearance::Typed || logo_is_last {
        return;
    }
    let pause = next.at.saturating_sub(last.at);
    let paused = at.elapsed.saturating_sub(last.at);
    let blinked = (paused.as_nanos() / CURSOR_BLINK.as_nanos().max(1)) % 2 == 1;
    if BLINK_IN_PAUSES && pause >= BLINK_MIN_PAUSE && blinked {
        return;
    }
    if let Some(target) = buf.cell_mut((last.x.saturating_add(1), last.y)) {
        target.set_style(Style::new().add_modifier(Modifier::REVERSED));
    }
}

/// Reverses the cell after the last grapheme of `run` that has appeared, or the first cell of
/// the run if none has, from the start of the run until its last grapheme appears.
fn draw_run_cursor(c: &Composition, run: &TypingRun, at: &Playhead, buf: &mut Buffer) {
    if !has_appeared(at, run.segment, run.start) {
        return;
    }
    let in_run = |cell: &&TimedCell| {
        cell.segment == run.segment
            && cell.appearance == Appearance::Parallel
            && cell.y == run.rect.y
            && (run.rect.x..run.rect.right()).contains(&cell.x)
    };
    let mut cells = c.cells.iter().filter(in_run);
    let mut last_revealed = None;
    let mut waiting = false;
    for cell in cells.by_ref() {
        if has_appeared(at, cell.segment, cell.at) {
            last_revealed = Some(cell);
        } else {
            waiting = true;
            break;
        }
    }
    if !waiting && last_revealed.is_some() {
        return;
    }
    let x = last_revealed.map_or(run.rect.x, |last| last.x.saturating_add(1));
    if let Some(target) = buf.cell_mut((x, run.rect.y)) {
        target.set_style(Style::new().add_modifier(Modifier::REVERSED));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ratatui::buffer::Buffer;
    use ratatui::layout::{Position, Rect};
    use ratatui::style::Modifier;
    use rstest::{fixture, rstest};

    use super::{
        BLINK_IN_PAUSES, SHOW_CURSOR, centered_on, draw_composition, draw_prompt, draw_stage,
        prompt_line, shown_logo,
    };
    use crate::command::client::wrapped::player::compose::{Composition, Playhead, compose};
    use crate::command::client::wrapped::player::palette::{ColorDepth, Palette};
    use crate::command::client::wrapped::player::playback::{Prompt, PromptPlace, Shine};
    use crate::command::client::wrapped::player::prose::prose;
    use crate::command::client::wrapped::player::script::{
        Art, Columns, Cue, ItemId, ListColumn, ListItem, ListPart, LogoForm, Step, Wrap,
    };
    use crate::command::client::wrapped::player::timing::{BEAT_LONG, BEAT_SHORT, CURSOR_BLINK};

    #[fixture]
    fn area() -> Rect {
        Rect::new(0, 0, 80, 24)
    }

    #[fixture]
    fn palette() -> Palette {
        Palette::new(ColorDepth::TrueColor)
    }

    /// The text of row `y`, without trailing blanks.
    fn row(buf: &Buffer, y: u16) -> String {
        let mut text = String::new();
        for x in 0..buf.area.width {
            text.push_str(buf[(x, y)].symbol());
        }
        text.trim_end().to_owned()
    }

    fn at(segment: usize, millis: u64) -> Playhead {
        Playhead {
            segment,
            elapsed: Duration::from_millis(millis),
        }
    }

    #[rstest]
    fn stage_fills_every_cell(area: Rect, palette: Palette) {
        let mut buf = Buffer::empty(area);
        draw_stage(&palette, area, &mut buf);
        assert!(buf.content.iter().all(|cell| cell.bg == palette.stage && cell.symbol() == " "));
    }

    #[rstest]
    fn draws_only_revealed_cells(area: Rect, palette: Palette) {
        let composition = compose(&[Step::Line(prose!("hello world"))], &[], area);
        let cells = &composition.cells;
        let (first, second) = (&cells[0], &cells[1]);
        let mut buf = Buffer::empty(area);
        draw_stage(&palette, area, &mut buf);
        draw_composition(
            &composition,
            &Playhead {
                segment: 0,
                elapsed: first.at,
            },
            &palette,
            &mut buf,
        );
        assert_eq!(buf[(first.x, first.y)].symbol(), first.symbol);
        assert_eq!(buf[(second.x, second.y)].symbol(), " ");
        let last = cells.last().unwrap();
        assert_eq!(buf[(last.x, last.y)].symbol(), " ");
    }

    #[rstest]
    fn earlier_segments_draw_complete(area: Rect, palette: Palette) {
        let steps = [Step::Line(prose!("one")), Step::WaitForKey, Step::Line(prose!("two"))];
        let composition = compose(&steps, &[], area);
        assert_eq!(composition.segments.len(), 2);
        let mut buf = Buffer::empty(area);
        draw_composition(&composition, &at(1, 0), &palette, &mut buf);
        let text: String = (0..area.height).map(|y| row(&buf, y)).collect();
        assert!(text.contains("one"), "{text:?}");
        assert!(!text.contains("two"), "{text:?}");

        let mut buf = Buffer::empty(area);
        draw_composition(&composition, &at(1, 60_000), &palette, &mut buf);
        let text: String = (0..area.height).map(|y| row(&buf, y)).collect();
        assert!(text.contains("one") && text.contains("two"), "{text:?}");
    }

    #[rstest]
    fn cursor_follows_reveal(area: Rect, palette: Palette) {
        if !SHOW_CURSOR {
            return;
        }
        let composition = compose(&[Step::Line(prose!("hello"))], &[], area);
        let cells = &composition.cells;
        let cursor_at = |buf: &Buffer| {
            let found: Vec<_> = (0..area.height)
                .flat_map(|y| (0..area.width).map(move |x| (x, y)))
                .filter(|&pos| buf[pos].modifier.contains(Modifier::REVERSED))
                .collect();
            found
        };

        let mut buf = Buffer::empty(area);
        draw_composition(
            &composition,
            &Playhead {
                segment: 0,
                elapsed: cells[2].at,
            },
            &palette,
            &mut buf,
        );
        assert_eq!(cursor_at(&buf), [(cells[2].x + 1, cells[2].y)]);

        let mut buf = Buffer::empty(area);
        let last = composition.cells.last().unwrap();
        draw_composition(
            &composition,
            &Playhead {
                segment: 0,
                elapsed: last.at,
            },
            &palette,
            &mut buf,
        );
        assert!(cursor_at(&buf).is_empty());
    }

    /// The cells that the cursor reverses in `composition` at `elapsed` into its first segment.
    fn cursor_at(composition: &Composition, elapsed: Duration, area: Rect) -> Vec<Position> {
        let mut buf = Buffer::empty(area);
        let palette = Palette::new(ColorDepth::TrueColor);
        draw_composition(composition, &at_elapsed(elapsed), &palette, &mut buf);
        area.positions().filter(|&p| buf[p].modifier.contains(Modifier::REVERSED)).collect()
    }

    fn at_elapsed(elapsed: Duration) -> Playhead {
        Playhead {
            segment: 0,
            elapsed,
        }
    }

    /// Each case types "Wait", pauses, and then types "now", so the pause comes after the fourth
    /// cell.
    #[rstest]
    #[case::long_beat(vec![Step::Line(prose!("Wait||now"))], true)]
    #[case::long_pause(
        vec![Step::Line(prose!("Wait")), Step::Pause(BEAT_LONG), Step::Line(prose!("now"))],
        true
    )]
    #[case::short_beat(vec![Step::Line(prose!("Wait|now"))], false)]
    fn cursor_blinks_during_long_pauses(
        area: Rect,
        #[case] steps: Vec<Step>,
        #[case] blinks: bool,
    ) {
        if !SHOW_CURSOR || !BLINK_IN_PAUSES {
            return;
        }
        let composition = compose(&steps, &[], area);
        let (before, after) = (&composition.cells[3], &composition.cells[4]);
        assert_eq!((before.symbol.as_str(), after.symbol.as_str()), ("t", "n"));
        let waiting = [Position::new(before.x + 1, before.y)];
        let typing = [Position::new(after.x + 1, after.y)];

        assert_eq!(cursor_at(&composition, before.at, area), waiting);
        let one_blink = before.at + CURSOR_BLINK + Duration::from_millis(1);
        if blinks || one_blink < after.at {
            let hidden = cursor_at(&composition, one_blink, area).is_empty();
            assert_eq!(hidden, blinks);
        }
        // The cursor shows again before the typing resumes.
        let two_blinks = before.at + 2 * CURSOR_BLINK + Duration::from_millis(1);
        if two_blinks < after.at {
            assert_eq!(cursor_at(&composition, two_blinks, area), waiting);
        }
        assert_eq!(cursor_at(&composition, after.at, area), typing);

        if !blinks {
            let pause = after.at.saturating_sub(before.at).as_millis();
            for millis in (0..pause).step_by(10) {
                let elapsed = before.at + Duration::from_millis(u64::try_from(millis).unwrap());
                assert_eq!(cursor_at(&composition, elapsed, area), waiting, "{elapsed:?}");
            }
        }
    }

    /// The cursor leaves the text above the logo, as an image or as the logotype, once the logo
    /// appears, and returns when the typing resumes.
    #[rstest]
    fn cursor_waits_out_the_logo(
        area: Rect,
        #[values(LogoForm::IMAGE, LogoForm::Text)] form: LogoForm,
    ) {
        if !SHOW_CURSOR {
            return;
        }
        let steps = [
            Step::Line(prose!("Wait")),
            Step::Art(Art::Logo(form)),
            Step::Pause(BEAT_LONG),
            Step::Line(prose!("now")),
        ];
        let composition = compose(&steps, &[], area);
        let image = composition.logo.map(|logo| logo.at);
        let logo_at = image.or_else(|| composition.logotype.map(|art| art.at)).expect("the logo");
        let (before, after) = (&composition.cells[3], &composition.cells[4]);
        assert_eq!((before.symbol.as_str(), after.symbol.as_str()), ("t", "n"));
        assert!(before.at <= logo_at && logo_at < after.at);

        let pause = after.at.saturating_sub(logo_at).as_millis();
        for millis in (0..pause).step_by(10) {
            let elapsed = logo_at + Duration::from_millis(u64::try_from(millis).unwrap());
            assert_eq!(cursor_at(&composition, elapsed, area), [], "{elapsed:?}");
        }
        let typing = [Position::new(after.x + 1, after.y)];
        assert_eq!(cursor_at(&composition, after.at, area), typing);
    }

    /// The cursor follows the parts of a list that type, and leaves the parts that show whole.
    #[rstest]
    fn cursor_follows_only_the_typed_parts_of_a_list(area: Rect) {
        if !SHOW_CURSOR {
            return;
        }
        let item = |list, item| ItemId { list, item };
        let columns = Columns {
            lists: vec![ListColumn {
                title: prose!("Top"),
                items: vec![
                    ListItem {
                        label: prose!("~1.~ "),
                        entry: prose!("`git`"),
                    },
                    ListItem {
                        label: prose!("~2.~ "),
                        entry: prose!("`vim`"),
                    },
                ],
            }],
            cues: vec![
                Cue::Type(ListPart::Title { list: 0 }),
                Cue::Pause(BEAT_SHORT),
                Cue::Show(ListPart::Label(item(0, 0))),
                Cue::Show(ListPart::Label(item(0, 1))),
                Cue::Pause(BEAT_SHORT),
                Cue::Type(ListPart::Entry(item(0, 0))),
                Cue::Pause(BEAT_SHORT),
                Cue::Show(ListPart::Entry(item(0, 1))),
            ],
        };
        let steps = [Step::Columns(columns), Step::Line(prose!("Done"))];
        let composition = compose(&steps, &[], area);
        let cells = &composition.cells;
        let symbols: String = cells.iter().map(|cell| cell.symbol.as_str()).collect();
        assert_eq!(symbols, "Top1. 2. gitvimDone");
        let after = |index: usize| [Position::new(cells[index].x + 1, cells[index].y)];
        let none = |from: usize, to: usize| {
            let quiet = cells[to].at.saturating_sub(cells[from].at).as_millis();
            for millis in (0..quiet).step_by(10) {
                let elapsed =
                    cells[from].at + Duration::from_millis(u64::try_from(millis).unwrap());
                assert_eq!(cursor_at(&composition, elapsed, area), [], "{elapsed:?}");
            }
        };

        // The title types, and the cursor waits beside it until the ranks show.
        assert_eq!(cursor_at(&composition, cells[1].at, area), after(1));
        let before_ranks = cells[3].at.saturating_sub(Duration::from_millis(1));
        assert_eq!(cursor_at(&composition, before_ranks, area), after(2));
        none(3, 9);
        // The first entry types, and the cursor waits beside it until the second entry shows.
        assert_eq!(cursor_at(&composition, cells[9].at, area), after(9));
        let before_shown = cells[12].at.saturating_sub(Duration::from_millis(1));
        assert_eq!(cursor_at(&composition, before_shown, area), after(11));
        assert!(cells[12..15].iter().all(|cell| cell.at == cells[12].at));
        none(12, 15);
        assert_eq!(cursor_at(&composition, cells[15].at, area), after(15));
    }

    #[rstest]
    #[case::ascii("git push")]
    #[case::cjk("日本語")]
    #[case::emoji("🐢🐢")]
    fn box_fits_wide_text(area: Rect, palette: Palette, #[case] text: &str) {
        let composition = compose(
            &[Step::Boxed {
                prose: prose!("{t}", t = text),
                wrap: Wrap::Words,
            }],
            &[],
            area,
        );
        let [frame] = composition.frames.as_slice() else {
            panic!("one frame")
        };
        let rect = frame.rect;
        let mut buf = Buffer::empty(area);
        draw_stage(&palette, area, &mut buf);
        draw_composition(&composition, &at(0, 60_000), &palette, &mut buf);
        let middle = row(&buf, rect.y + 1);
        let inside: String = (rect.x + 2..rect.right() - 2)
            .map(|x| buf[(x, rect.y + 1)].symbol().to_owned())
            .collect();
        assert_eq!(inside.trim(), text, "{middle:?}");
        assert_eq!(buf[(rect.x, rect.y)].symbol(), "╭");
        assert_eq!(buf[(rect.right() - 1, rect.y)].symbol(), "╮");
        assert_eq!(buf[(rect.x, rect.bottom() - 1)].symbol(), "╰");
        assert_eq!(buf[(rect.right() - 1, rect.bottom() - 1)].symbol(), "╯");
        assert_eq!(buf[(rect.right() - 1, rect.y + 1)].symbol(), "│");
    }

    #[rstest]
    #[case::earlier_segment(0, 60_000, "")]
    #[case::own_segment(1, 60_000, "╭")]
    fn frame_waits_for_its_segment(
        area: Rect,
        palette: Palette,
        #[case] segment: usize,
        #[case] millis: u64,
        #[case] corner: &str,
    ) {
        let steps = [Step::Line(prose!("one")), Step::WaitForKey, Step::Boxed {
            prose: prose!("hi"),
            wrap: Wrap::Words,
        }];
        let composition = compose(&steps, &[], area);
        let rect = composition.frames[0].rect;
        let mut buf = Buffer::empty(area);
        draw_composition(&composition, &at(segment, millis), &palette, &mut buf);
        let drawn = buf[(rect.x, rect.y)].symbol() == "╭";
        assert_eq!(drawn, corner == "╭");
    }

    #[rstest]
    fn logo_waits_for_its_time(area: Rect) {
        let steps = [Step::Line(prose!("first")), Step::Art(Art::Logo(LogoForm::IMAGE))];
        let composition = compose(&steps, &[], area);
        let logo = composition.logo.expect("the screen shows the logo");
        let before = logo.at.checked_sub(Duration::from_millis(1)).unwrap();
        let shown = |elapsed| {
            let at = Playhead {
                segment: 0,
                elapsed,
            };
            shown_logo(&composition, &at)
        };
        assert_eq!(shown(before), None);
        assert_eq!(shown(logo.at), Some(logo.rect));
        assert_eq!(shown_logo(&composition, &Playhead::COMPLETE), Some(logo.rect));
    }

    #[rstest]
    fn prompt_sits_on_the_bottom_line(area: Rect, palette: Palette) {
        let mut buf = Buffer::empty(area);
        let prompt = Prompt {
            text: "press space to continue",
            place: PromptPlace::Bottom,
            shown: Duration::ZERO,
            shine: Shine::Sweeps,
        };
        draw_prompt(&prompt, area, &palette, &mut buf);
        assert_eq!(
            row(&buf, area.height - 1),
            format!("{}press space to continue", " ".repeat(28))
        );
        assert_eq!(buf[(28, area.height - 1)].fg, palette.muted);
        let text = centered_on(prompt_line(area), "press space to continue");
        assert_eq!(text, Rect::new(28, area.height - 1, 23, 1));
    }
}
