//! Drawing the typing game.

use std::time::Duration;

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use tachyonfx::Interpolation;
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use super::target::{Glyph, glyphs, size, typed_glyph, wrap_glyphs};
use super::{GamePhase, GameState, Stroke, TypingGame};
use crate::command::client::wrapped::content::game_art::{GO, POINT};
use crate::command::client::wrapped::content::heading_art::digit_art;
use crate::command::client::wrapped::player::compose::{BOX_BORDER, box_inner, column_width};
use crate::command::client::wrapped::player::draw::draw_frame;
use crate::command::client::wrapped::player::effects::{flood, land};
use crate::command::client::wrapped::player::palette::Palette;
use crate::command::client::wrapped::player::prose::Role;
use crate::command::client::wrapped::player::timing::{
    CHAR, GAME_ALARM_LEFT, GAME_BAR_FILL, GAME_BAR_HEIGHT, GAME_COUNT_LAND, GAME_WARN_LEFT,
    HEADING_SPACING, LAND,
};

/// The line that asks the viewer to get ready, which types out before the countdown.
const GET_READY: &str = "Get ready to type!";
/// The line for a viewer who ran out of time or gave up, which shows in spaced capitals.
const OUT_OF_TIME: &str = "OUT OF TIME";
/// The line for a viewer who typed the command in time.
const SUCCESS: &str = "You actually did it. Show-off.";
/// What follows the seconds left, in ordinary type.
const SECONDS: &str = "s";

/// The rows of the block font.
const ART_HEIGHT: u16 = 6;
/// The row of the block font that the bottoms of its marks sit on, above the shadow.
const ART_BASELINE: u16 = 4;
/// A whole cell of the time bar.
const BAR_FULL: &str = "█";
/// The cells that end the time bar after its whole cells, by the eighths that they fill.
const BAR_EIGHTHS: [&str; 8] = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉"];

/// Draws the game as of its state, over the whole of `area`. The bottom line of `area` stays
/// free for the prompt.
pub fn draw_game(
    state: &GameState,
    game: &TypingGame,
    palette: &Palette,
    area: Rect,
    buf: &mut Buffer,
) {
    let area = area.intersection(buf.area);
    let layout = Layout::new(&game.target, area);
    let phase = state.phase();
    draw_status(state, phase, layout.status, palette, buf);
    draw_target(state, phase, &game.target, &layout, palette, buf);
    draw_big(state, phase, layout.big, palette, buf);
    draw_bar(state, phase, layout.bar, palette, buf);
    if phase == GamePhase::OutOfTime {
        flood(area, palette.floods.out_of_time).process(state.in_phase(), buf, area);
    }
}

/// Where the parts of the game sit on a screen, which stays the same for the whole game.
struct Layout {
    /// The line above the target, for "Get ready to type!" and the game's ending.
    status: Rect,
    /// The box around the target.
    frame: Rect,
    /// Where the target's first grapheme sits.
    text: Position,
    /// The columns that the text in the box wraps to: the width of the target's widest row.
    wrap: u16,
    /// The rows of the target that show, which cut a target too tall for the screen.
    rows: u16,
    /// The rows of the countdown and of the seconds left.
    big: Rect,
    bar: Rect,
}

impl Layout {
    /// Stacks the parts of the game in the middle of `area`, above its bottom line, with the time
    /// bar in the bottom third if there's room. A tall target takes the gaps between the parts,
    /// and then the rows that don't fit are cut.
    fn new(target: &str, area: Rect) -> Self {
        let room = Rect {
            height: area.height.saturating_sub(1),
            ..area
        };
        let column = column_width(area.width);
        let size = size(target, box_inner(column));
        // The status line, the box's borders, the big type and the bar.
        let fixed = 3 + ART_HEIGHT + GAME_BAR_HEIGHT;
        let gaps = 3;
        let gap = u16::from(fixed + size.rows + gaps <= room.height);
        let rows = size.rows.min(room.height.saturating_sub(fixed + gaps * gap));
        let height = fixed + rows + gaps * gap;

        let centered = |width: u16| area.x + area.width.saturating_sub(width) / 2;
        let mut y = room.y + room.height.saturating_sub(height) / 2;
        let status = Rect::new(centered(column), y, column, 1);
        y += 1 + gap;
        let frame_width = size.width + 2 * BOX_BORDER;
        let frame = Rect::new(centered(frame_width), y, frame_width, rows + 2);
        y += frame.height + gap;
        let big = Rect::new(area.x, y, area.width, ART_HEIGHT);
        y += ART_HEIGHT + gap;
        let third = area.bottom().saturating_sub(area.height / 3);
        let lowest = room.bottom().saturating_sub(GAME_BAR_HEIGHT);
        let bar = Rect::new(area.x, y.max(third.min(lowest)), area.width, GAME_BAR_HEIGHT);
        Self {
            status,
            frame,
            text: Position::new(frame.x + BOX_BORDER, frame.y + 1),
            wrap: size.width,
            rows,
            big,
            bar,
        }
    }
}

/// Draws "Get ready to type!" as it types out and during the countdown, and the game's ending
/// once the typing has ended.
fn draw_status(
    state: &GameState,
    phase: GamePhase,
    line: Rect,
    palette: &Palette,
    buf: &mut Buffer,
) {
    let style = palette.role(Role::Emphasis);
    match phase {
        GamePhase::GetReady => {
            let typed = state.in_phase().as_nanos() / CHAR.as_nanos().max(1);
            let typed = usize::try_from(typed).unwrap_or(usize::MAX);
            draw_line(GET_READY, typed, 0, line, style, buf);
        }
        GamePhase::Count(_) => {
            draw_line(GET_READY, usize::MAX, 0, line, style, buf);
        }
        GamePhase::Go | GamePhase::Typing => {}
        GamePhase::OutOfTime => {
            let text = draw_line(OUT_OF_TIME, usize::MAX, HEADING_SPACING, line, style, buf);
            land(text, LAND).process(state.in_phase(), buf, text);
        }
        GamePhase::Done => {
            let text = draw_line(SUCCESS, usize::MAX, 0, line, style, buf);
            land(text, LAND).process(state.in_phase(), buf, text);
        }
    }
}

/// Draws the first `shown` graphemes of `text` where the whole of `text` sits centered on `line`,
/// with `spacing` blank columns after each grapheme, and returns where the whole of `text` sits.
fn draw_line(
    text: &str,
    shown: usize,
    spacing: u16,
    line: Rect,
    style: Style,
    buf: &mut Buffer,
) -> Rect {
    let advance = |grapheme: &str| {
        u16::try_from(grapheme.width()).unwrap_or(u16::MAX).saturating_add(spacing)
    };
    let width = text.graphemes(true).map(advance).fold(0, u16::saturating_add);
    let width = width.saturating_sub(spacing).min(line.width);
    let start = line.x + (line.width - width) / 2;
    let mut x = start;
    for grapheme in text.graphemes(true).take(shown) {
        if let Some(cell) = buf.cell_mut((x, line.y)) {
            cell.set_symbol(grapheme).set_style(style);
        }
        x = x.saturating_add(advance(grapheme));
    }
    Rect::new(start, line.y, width, 1)
}

/// Draws the keys that the viewer typed in the box, each in the color of its keystroke, and then
/// the rest of the target. The cursor sits on the next grapheme when the viewer can type.
///
/// A key can be wider or narrower than the grapheme of the target that it stands for, so the rest
/// of the target moves with the keys. Anything that doesn't fit in the box is cut.
fn draw_target(
    state: &GameState,
    phase: GamePhase,
    target: &str,
    layout: &Layout,
    palette: &Palette,
    buf: &mut Buffer,
) {
    draw_frame(layout.frame, palette, buf);
    let strokes = state.strokes();
    let typed = glyphs(target)
        .zip(state.wrong_keys())
        .map(|(glyph, wrong)| wrong.map_or(glyph, typed_glyph));
    let shown = typed.chain(glyphs(target).skip(strokes.len()));
    let cursor = matches!(phase, GamePhase::Go | GamePhase::Typing).then_some(strokes.len());
    let border = layout.frame.right().saturating_sub(1);
    let mut end = layout.text;
    let mut count = 0;
    for (index, placed) in wrap_glyphs(shown, layout.wrap).enumerate() {
        if placed.y >= layout.rows {
            break;
        }
        count = index + 1;
        let glyph = placed.glyph;
        let at = Position::new(layout.text.x + placed.x, layout.text.y + placed.y);
        let right = at.x.saturating_add(glyph.width);
        if right > border {
            continue;
        }
        let style = match strokes.get(index) {
            Some(Stroke::Right) => Style::new().fg(palette.text),
            // A wrong space shows as a red block, because a red space wouldn't show.
            Some(Stroke::Wrong) if glyph.is_space() => {
                Style::new().fg(palette.error).bg(palette.error)
            }
            Some(Stroke::Wrong) => Style::new().fg(palette.error),
            None => Style::new().fg(palette.muted),
        };
        draw_glyph(glyph, at, style, buf);
        if cursor == Some(index) {
            reverse(at, buf);
        }
        end = Position::new(right, at.y);
    }
    // Once every grapheme has a keystroke, the cursor sits after the last one, which is inside
    // the box's padding at the latest.
    if cursor == Some(count) {
        let inside = layout.frame.right().saturating_sub(2);
        reverse(Position::new(end.x.min(inside), end.y), buf);
    }
}

/// Draws a grapheme and the columns that it covers.
fn draw_glyph(glyph: Glyph<'_>, at: Position, style: Style, buf: &mut Buffer) {
    if let Some(cell) = buf.cell_mut(at) {
        cell.set_symbol(glyph.symbol).set_style(style);
    }
    for x in at.x.saturating_add(1)..at.x.saturating_add(glyph.width) {
        if let Some(cell) = buf.cell_mut((x, at.y)) {
            cell.set_symbol("").set_style(style);
        }
    }
}

fn reverse(at: Position, buf: &mut Buffer) {
    if let Some(cell) = buf.cell_mut(at) {
        cell.set_style(Style::new().add_modifier(Modifier::REVERSED));
    }
}

/// Draws the countdown's number, "GO!", or the seconds left, in the block font.
fn draw_big(state: &GameState, phase: GamePhase, rect: Rect, palette: &Palette, buf: &mut Buffer) {
    let landing = match phase {
        GamePhase::GetReady => return,
        GamePhase::Count(number) => {
            draw_art([digit_art(number)], "", rect, palette.role(Role::Emphasis), buf)
        }
        GamePhase::Go => draw_art([GO], "", rect, palette.role(Role::Value), buf),
        GamePhase::Typing | GamePhase::OutOfTime | GamePhase::Done => {
            let style = Style::new()
                .fg(bar_color(state.fraction_left(), palette))
                .add_modifier(Modifier::BOLD);
            draw_art(seconds_art(state.time_left()), SECONDS, rect, style, buf);
            return;
        }
    };
    land(landing, GAME_COUNT_LAND).process(state.in_phase(), buf, landing);
}

/// The pieces of the block font that show `time` in seconds, with one decimal place that rounds
/// up, so that the seconds show zero only once the time is out.
fn seconds_art(time: Duration) -> impl Iterator<Item = [&'static str; 6]> + Clone {
    let tenths = time.as_millis().div_ceil(100);
    let digit = |number: u128| digit_art(u8::try_from(number % 10).unwrap_or_default());
    let whole = tenths / 10;
    let tens = (whole >= 10).then(|| digit(whole / 10));
    tens.into_iter().chain([digit(whole), POINT, digit(tenths)])
}

/// Draws `pieces` of the block font side by side, followed by `after` in ordinary type on the
/// baseline, all centered in `rect`, and returns where the pieces sit.
fn draw_art(
    pieces: impl IntoIterator<Item = [&'static str; 6]> + Clone,
    after: &str,
    rect: Rect,
    style: Style,
    buf: &mut Buffer,
) -> Rect {
    let piece_width = |piece: &[&str; 6]| u16::try_from(piece[0].width()).unwrap_or(u16::MAX);
    let art_width =
        pieces.clone().into_iter().map(|piece| piece_width(&piece)).fold(0, u16::saturating_add);
    let after_width = u16::try_from(after.width()).unwrap_or(u16::MAX);
    let width = art_width.saturating_add(if after.is_empty() {
        0
    } else {
        1 + after_width
    });
    let left = rect.x + rect.width.saturating_sub(width) / 2;
    let mut x = left;
    for piece in pieces {
        for (y, row) in (rect.y..).zip(piece) {
            for (column, mark) in (x..).zip(row.chars()) {
                if mark != ' '
                    && let Some(cell) = buf.cell_mut((column, y))
                {
                    cell.set_symbol(mark.encode_utf8(&mut [0; 4])).set_style(style);
                }
            }
        }
        x = x.saturating_add(piece_width(&piece));
    }
    if !after.is_empty()
        && let Some(cell) = buf.cell_mut((x.saturating_add(1), rect.y + ART_BASELINE))
    {
        cell.set_symbol(after).set_style(style);
    }
    Rect::new(left, rect.y, art_width, ART_HEIGHT).intersection(rect)
}

/// Draws the time bar, which fills up as the game gets ready and then shrinks with the time
/// left.
fn draw_bar(state: &GameState, phase: GamePhase, rect: Rect, palette: &Palette, buf: &mut Buffer) {
    let fill = match phase {
        GamePhase::GetReady => {
            let filled = state.in_phase().as_secs_f32() / GAME_BAR_FILL.as_secs_f32();
            f64::from(Interpolation::QuadOut.alpha(filled.min(1.0)))
        }
        GamePhase::Count(_) => 1.0,
        GamePhase::Go | GamePhase::Typing | GamePhase::OutOfTime | GamePhase::Done => {
            state.fraction_left()
        }
    };
    let eighths = eighths(fill, rect.width);
    let whole = u16::try_from(eighths / 8).unwrap_or(u16::MAX);
    let style = Style::new().fg(bar_color(state.fraction_left(), palette));
    for y in rect.top()..rect.bottom() {
        for x in rect.x..rect.x.saturating_add(whole) {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_symbol(BAR_FULL).set_style(style);
            }
        }
        let partial = BAR_EIGHTHS[usize::try_from(eighths % 8).unwrap_or_default()];
        if !partial.is_empty()
            && let Some(cell) = buf.cell_mut((rect.x.saturating_add(whole), y))
        {
            cell.set_symbol(partial).set_style(style);
        }
    }
}

/// The eighths of `width` cells that `fraction` of them fill.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the fraction is clamped to 0 to 1, so the eighths are between 0 and 8 × u16::MAX"
)]
fn eighths(fraction: f64, width: u16) -> u32 {
    (fraction.clamp(0.0, 1.0) * f64::from(width) * 8.0).round() as u32
}

/// The color of the time bar when `left` of the time is left: green, then yellow, then red.
fn bar_color(left: f64, palette: &Palette) -> Color {
    if left > GAME_WARN_LEFT {
        palette.value
    } else if left > GAME_ALARM_LEFT {
        palette.warning
    } else {
        palette.error
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use proptest::prelude::*;
    use ratatui::buffer::{Buffer, Cell};
    use ratatui::layout::{Position, Rect};
    use ratatui::style::{Color, Modifier};
    use rstest::{fixture, rstest};

    use super::draw_game;
    use crate::command::client::wrapped::content::game_art::{GO, POINT};
    use crate::command::client::wrapped::content::heading_art::digit_art;
    use crate::command::client::wrapped::player::draw::{draw_stage, prompt_line};
    use crate::command::client::wrapped::player::game::{GameState, TypingGame};
    use crate::command::client::wrapped::player::palette::{ColorDepth, Palette};
    use crate::command::client::wrapped::player::playback::Input;
    use crate::command::client::wrapped::player::timing::{
        FLOOD, GAME_BAR_HEIGHT, GAME_COUNT, GAME_COUNT_FROM, GAME_COUNT_LAND, GAME_GET_READY,
        GAME_GO, LAND,
    };

    const MILLI: Duration = Duration::from_millis(1);
    /// The symbol of a whole cell of the time bar.
    const FULL: &str = "█";

    #[fixture]
    fn area() -> Rect {
        Rect::new(0, 0, 80, 24)
    }

    #[fixture]
    fn palette() -> Palette {
        Palette::new(ColorDepth::TrueColor)
    }

    /// `ls -la /tmp`, with four seconds to type it.
    #[fixture]
    fn game() -> TypingGame {
        TypingGame {
            target: "ls -la /tmp".to_owned(),
            allowed: Duration::from_secs(4),
        }
    }

    /// The time from the start of a game to "GO!".
    fn go_at() -> Duration {
        GAME_GET_READY + GAME_COUNT * u32::from(GAME_COUNT_FROM)
    }

    /// `game` as of `elapsed` since it started, with `keys` typed as "GO!" shows.
    fn state(game: &TypingGame, keys: &str, elapsed: Duration) -> GameState {
        let mut state = GameState::new(game);
        state.tick(go_at().min(elapsed));
        for key in keys.chars() {
            state.input(Input::Char(key));
        }
        state.tick(elapsed.saturating_sub(go_at()));
        state
    }

    fn draw(state: &GameState, game: &TypingGame, palette: &Palette, area: Rect) -> Buffer {
        let mut buf = Buffer::empty(area);
        draw_stage(palette, area, &mut buf);
        draw_game(state, game, palette, area, &mut buf);
        buf
    }

    fn row(buf: &Buffer, y: u16) -> String {
        (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
    }

    fn screen(buf: &Buffer) -> String {
        let rows: Vec<String> = (0..buf.area.height).map(|y| row(buf, y)).collect();
        rows.join("\n")
    }

    /// Whether `buf` shows `art`, with its rows one below another from the same column.
    fn shows_art<S: AsRef<str>>(buf: &Buffer, art: &[S]) -> bool {
        let matches_at = |Position { x, y }: Position| {
            (y..).zip(art).all(|(y, line)| {
                (x..).zip(line.as_ref().chars()).all(|(x, mark)| {
                    let position = Position { x, y };
                    buf.area.contains(position) && buf[position].symbol() == mark.to_string()
                })
            })
        };
        buf.area.positions().any(matches_at)
    }

    /// The cells inside the target's box, inside its border, as `buf` shows it.
    fn inside_the_box(buf: &Buffer) -> Rect {
        let corner = buf.area.positions().find(|&p| buf[p].symbol() == "╭").expect("a box");
        let right = (corner.x + 1..buf.area.width)
            .find(|&x| buf[(x, corner.y)].symbol() == "╮")
            .expect("the box's right corner");
        let bottom = (corner.y + 1..buf.area.height)
            .find(|&y| buf[(corner.x, y)].symbol() == "╰")
            .expect("the box's bottom corner");
        Rect::new(corner.x + 1, corner.y + 1, right - corner.x - 1, bottom - corner.y - 1)
    }

    /// The cells inside the target's box, row by row.
    fn boxed(buf: &Buffer) -> Vec<Vec<&Cell>> {
        let inside = inside_the_box(buf);
        inside.rows().map(|row| row.positions().map(|position| &buf[position]).collect()).collect()
    }

    /// The graphemes in the target's box, without blanks.
    fn boxed_text(buf: &Buffer) -> String {
        let cells = boxed(buf).into_iter().flatten();
        cells.map(Cell::symbol).filter(|symbol| !symbol.trim().is_empty()).collect()
    }

    /// The cells of the target in the box, in order, from the first row.
    fn target_cells(buf: &Buffer) -> Vec<&Cell> {
        let rows = boxed(buf);
        // The text starts after the box's padding.
        rows[0][1..].to_vec()
    }

    /// The time bar's rows, as the number of whole cells in each.
    fn bar(buf: &Buffer) -> Vec<usize> {
        let starts_bar = |y: &u16| {
            let first = buf[(0, *y)].symbol();
            first == FULL || "▏▎▍▌▋▊▉".contains(first) && !first.trim().is_empty()
        };
        let whole = |y: u16| (0..buf.area.width).filter(|&x| buf[(x, y)].symbol() == FULL).count();
        (0..buf.area.height).filter(starts_bar).map(whole).collect()
    }

    #[rstest]
    fn get_ready_types_out(game: TypingGame, palette: Palette, area: Rect) {
        let early = draw(&state(&game, "", MILLI), &game, &palette, area);
        assert!(!screen(&early).contains("Get ready"), "{}", screen(&early));
        let cells = target_cells(&early);
        assert_eq!(cells[0].symbol(), "l");
        assert_eq!(cells[0].fg, palette.muted, "the target shows from the start");

        let ready =
            draw(&state(&game, "", GAME_GET_READY.saturating_sub(MILLI)), &game, &palette, area);
        assert!(screen(&ready).contains("Get ready to type!"), "{}", screen(&ready));
    }

    #[rstest]
    fn countdown_shows_big_numbers(game: TypingGame, palette: Palette, area: Rect) {
        for (step, number) in (0..).zip((1..=GAME_COUNT_FROM).rev()) {
            let at = GAME_GET_READY + GAME_COUNT * step + GAME_COUNT_LAND;
            let buf = draw(&state(&game, "", at), &game, &palette, area);
            let shown = screen(&buf);
            assert!(shows_art(&buf, &digit_art(number)), "{number}:\n{shown}");
            assert!(shown.contains("Get ready to type!"), "{shown}");
            assert_eq!(bar(&buf), vec![usize::from(area.width); usize::from(GAME_BAR_HEIGHT)]);
        }
    }

    #[rstest]
    fn go_shows_big(game: TypingGame, palette: Palette, area: Rect) {
        let buf = draw(&state(&game, "", go_at() + GAME_COUNT_LAND), &game, &palette, area);
        assert!(shows_art(&buf, &GO), "{}", screen(&buf));
        let cells = target_cells(&buf);
        assert!(cells[0].modifier.contains(Modifier::REVERSED), "the cursor waits at the start");
    }

    #[rstest]
    fn typed_graphemes_turn_bright_or_red(game: TypingGame, palette: Palette, area: Rect) {
        let buf = draw(&state(&game, "lx", go_at()), &game, &palette, area);
        let cells = target_cells(&buf);
        assert_eq!((cells[0].symbol(), cells[0].fg), ("l", palette.text));
        assert_eq!((cells[1].symbol(), cells[1].fg), ("x", palette.error));
        assert!(cells[2].modifier.contains(Modifier::REVERSED), "the cursor sits on the space");
        assert!(!cells[1].modifier.contains(Modifier::REVERSED));
        assert_eq!((cells[3].symbol(), cells[3].fg), ("-", palette.muted));
    }

    #[rstest]
    fn wrong_graphemes_show_what_was_typed(palette: Palette, area: Rect) {
        let game = TypingGame {
            target: "git status".to_owned(),
            allowed: Duration::from_secs(4),
        };
        let buf = draw(&state(&game, "gti", go_at()), &game, &palette, area);
        let cells = target_cells(&buf);
        let typed: Vec<(&str, Color)> = cells[..3].iter().map(|c| (c.symbol(), c.fg)).collect();
        assert_eq!(typed, [("g", palette.text), ("t", palette.error), ("i", palette.error)]);
        assert!(cells[3].modifier.contains(Modifier::REVERSED), "the cursor sits on the space");
        let rest: String = cells[4..10].iter().map(|cell| cell.symbol()).collect();
        assert_eq!(rest, "status");
        assert!(cells[3..10].iter().all(|cell| cell.fg == palette.muted));
    }

    #[rstest]
    fn wrong_space_shows_as_a_red_block(game: TypingGame, palette: Palette, area: Rect) {
        let buf = draw(&state(&game, "l ", go_at()), &game, &palette, area);
        let cells = target_cells(&buf);
        assert_eq!((cells[1].symbol(), cells[1].bg), (" ", palette.error));
    }

    #[rstest]
    fn typed_letter_over_a_space_shows_red(game: TypingGame, palette: Palette, area: Rect) {
        let buf = draw(&state(&game, "lsx", go_at()), &game, &palette, area);
        let cells = target_cells(&buf);
        assert_eq!((cells[2].symbol(), cells[2].fg), ("x", palette.error));
        assert_ne!(cells[2].bg, palette.error, "a typed letter shows as itself");
    }

    #[rstest]
    fn backspace_removes_the_shown_grapheme(game: TypingGame, palette: Palette, area: Rect) {
        let mut corrected = state(&game, "lx", go_at());
        corrected.input(Input::Backspace);
        let buf = draw(&corrected, &game, &palette, area);
        let cells = target_cells(&buf);
        assert_eq!((cells[1].symbol(), cells[1].fg), ("s", palette.muted));
        assert!(cells[1].modifier.contains(Modifier::REVERSED), "the cursor is back on the s");
        assert!(!boxed_text(&buf).contains('x'), "{}", screen(&buf));
    }

    #[rstest]
    fn decomposed_grapheme_shows_as_the_target_has_it(palette: Palette, area: Rect) {
        let game = TypingGame {
            target: "cafe\u{301}s".to_owned(),
            allowed: Duration::from_secs(4),
        };
        let buf = draw(&state(&game, "caf\u{e9}", go_at()), &game, &palette, area);
        let cells = target_cells(&buf);
        assert_eq!((cells[3].symbol(), cells[3].fg), ("e\u{301}", palette.text));
        assert_eq!((cells[4].symbol(), cells[4].fg), ("s", palette.muted));
        assert!(cells[4].modifier.contains(Modifier::REVERSED), "the cursor sits on the s");
    }

    #[rstest]
    fn wrong_key_over_a_decomposed_grapheme_shows_what_was_typed(palette: Palette, area: Rect) {
        let game = TypingGame {
            target: "e\u{301}x".to_owned(),
            allowed: Duration::from_secs(4),
        };
        let buf = draw(&state(&game, "e", go_at()), &game, &palette, area);
        let cells = target_cells(&buf);
        assert_eq!((cells[0].symbol(), cells[0].fg), ("e", palette.error));
        assert_eq!((cells[1].symbol(), cells[1].fg), ("x", palette.muted));
        assert!(cells[1].modifier.contains(Modifier::REVERSED), "the cursor sits on the x");
    }

    #[rstest]
    fn untypable_grapheme_is_typed_for_the_viewer(palette: Palette, area: Rect) {
        let game = TypingGame {
            target: "a\u{1f1ef}\u{1f1f5}b".to_owned(),
            allowed: Duration::from_secs(4),
        };
        let buf = draw(&state(&game, "a", go_at()), &game, &palette, area);
        let cells = target_cells(&buf);
        assert_eq!((cells[1].symbol(), cells[1].fg), ("\u{1f1ef}\u{1f1f5}", palette.text));
        assert!(cells[3].modifier.contains(Modifier::REVERSED), "the cursor sits on the b");
    }

    /// The first cell outside the inside of the box that typing `keys` changes, as of "GO!".
    fn changed_outside_the_box(
        game: &TypingGame,
        keys: &str,
        palette: &Palette,
        area: Rect,
    ) -> Option<Position> {
        let untyped = draw(&state(game, "", go_at()), game, palette, area);
        let typed = draw(&state(game, keys, go_at()), game, palette, area);
        let inside = inside_the_box(&untyped);
        area.positions().filter(|&p| !inside.contains(p)).find(|&p| typed[p] != untyped[p])
    }

    #[rstest]
    #[case::wide_over_narrow("ls -la /tmp", "日本語", "日本語-la/")]
    #[case::narrow_over_wide("日本語のテキスト", "abc", "abcのテキスト")]
    #[case::wide_over_a_narrow_box("a", "日", "日")]
    #[case::spaces_over_a_word("x".repeat(70), "   ", &"x".repeat(67))]
    fn typed_graphemes_of_other_widths_stay_inside_the_box(
        palette: Palette,
        area: Rect,
        #[case] target: String,
        #[case] keys: &str,
        #[case] shown: &str,
    ) {
        let game = TypingGame::new(target);
        let changed = changed_outside_the_box(&game, keys, &palette, area);
        let buf = draw(&state(&game, keys, go_at()), &game, &palette, area);
        assert_eq!(changed, None, "{}", screen(&buf));
        assert_eq!(boxed_text(&buf), shown, "{}", screen(&buf));
    }

    proptest! {
        /// Typing anything changes only the inside of the box. Each target starts with a grapheme
        /// that the keys don't include, so the game never ends early.
        #[test]
        fn typing_never_draws_outside_the_box(
            target in prop_oneof![
                Just("ls -la /tmp".to_owned()),
                Just("日本語のテキスト".to_owned()),
                Just("a".to_owned()),
                Just("x".repeat(70)),
            ],
            keys in "[b-k 本é.\\x{301}]{0,40}",
        ) {
            let game = TypingGame::new(target);
            let palette = Palette::new(ColorDepth::TrueColor);
            let changed = changed_outside_the_box(&game, &keys, &palette, Rect::new(0, 0, 80, 24));
            prop_assert_eq!(changed, None);
        }
    }

    #[rstest]
    fn bar_drains_with_the_time_left(game: TypingGame, palette: Palette, area: Rect) {
        let width = usize::from(area.width);
        let full = draw(&state(&game, "", go_at()), &game, &palette, area);
        assert_eq!(bar(&full), vec![width; usize::from(GAME_BAR_HEIGHT)]);

        let half = draw(&state(&game, "", go_at() + game.allowed / 2), &game, &palette, area);
        assert_eq!(bar(&half), vec![width / 2; usize::from(GAME_BAR_HEIGHT)]);

        let out = draw(&state(&game, "", go_at() + game.allowed), &game, &palette, area);
        assert!(bar(&out).is_empty());
    }

    #[rstest]
    fn bar_fills_as_the_game_gets_ready(game: TypingGame, palette: Palette, area: Rect) {
        let start = draw(&state(&game, "", Duration::ZERO), &game, &palette, area);
        assert!(bar(&start).is_empty());
        let filling = draw(&state(&game, "", GAME_GET_READY / 4), &game, &palette, area);
        let rows = bar(&filling);
        assert_eq!(rows.len(), usize::from(GAME_BAR_HEIGHT));
        assert!(rows.iter().all(|&whole| 0 < whole && whole < usize::from(area.width)), "{rows:?}");
    }

    #[rstest]
    #[case::plenty(0.2, |palette: &Palette| palette.value)]
    #[case::half_gone(0.6, |palette: &Palette| palette.warning)]
    #[case::nearly_out(0.9, |palette: &Palette| palette.error)]
    fn bar_runs_green_yellow_red(
        game: TypingGame,
        palette: Palette,
        area: Rect,
        #[case] used: f64,
        #[case] color: fn(&Palette) -> Color,
    ) {
        let elapsed = go_at() + game.allowed.mul_f64(used);
        let buf = draw(&state(&game, "", elapsed), &game, &palette, area);
        let y = (0..area.height).rev().find(|&y| buf[(0, y)].symbol() == FULL).expect("a bar");
        assert_eq!(buf[(0, y)].fg, color(&palette));
    }

    #[rstest]
    fn seconds_left_show_in_large_type(game: TypingGame, palette: Palette, area: Rect) {
        // 1.9 seconds are left.
        let elapsed = go_at() + Duration::from_millis(2_100);
        let buf = draw(&state(&game, "", elapsed), &game, &palette, area);
        let art: Vec<String> =
            (0..6).map(|row| [digit_art(1)[row], POINT[row], digit_art(9)[row]].concat()).collect();
        assert!(shows_art(&buf, &art), "{}", screen(&buf));
    }

    #[rstest]
    fn out_of_time_floods_the_screen(game: TypingGame, palette: Palette, area: Rect) {
        let elapsed = go_at() + game.allowed + FLOOD.max(LAND);
        let buf = draw(&state(&game, "ls", elapsed), &game, &palette, area);
        assert!(screen(&buf).contains("O U T   O F   T I M E"), "{}", screen(&buf));
        let flood = palette.floods.out_of_time;
        let flooded = |cell: &Cell| cell.bg == flood.background && cell.fg == flood.foreground;
        assert!(buf.content.iter().all(flooded));
        assert_eq!(boxed_text(&buf), "ls-la/tmp", "the target stays");
    }

    #[rstest]
    fn typing_the_target_shows_the_success_line(game: TypingGame, palette: Palette, area: Rect) {
        let elapsed = go_at() + GAME_GO + LAND;
        let buf = draw(&state(&game, &game.target, elapsed), &game, &palette, area);
        assert!(screen(&buf).contains("You actually did it. Show-off."), "{}", screen(&buf));
        assert!(buf.content.iter().any(|cell| cell.bg == palette.stage), "nothing floods");
    }

    /// A command of 280 graphemes, the longest that the facts pick, in words of `word`.
    fn longest_of(word: &str) -> String {
        let mut command = String::from("echo");
        while command.chars().count() + 1 + word.chars().count() <= 280 {
            command.push(' ');
            command.push_str(word);
        }
        command
    }

    #[rstest]
    #[case::words(longest_of("--verbose"))]
    #[case::wide_words(longest_of("日本語のテキスト"))]
    #[case::one_word("x".repeat(280))]
    #[case::one_wide_word("字".repeat(280))]
    fn long_targets_fit_the_screen(
        palette: Palette,
        #[case] target: String,
        #[values(Rect::new(0, 0, 80, 24), Rect::new(0, 0, 120, 40))] area: Rect,
    ) {
        let game = TypingGame::new(target);
        let buf = draw(&state(&game, "", go_at() + GAME_GO), &game, &palette, area);
        let shown = screen(&buf);
        let target: String = game.target.split_whitespace().collect();
        assert_eq!(boxed_text(&buf), target, "{shown}");
        assert_eq!(bar(&buf).len(), usize::from(GAME_BAR_HEIGHT), "{shown}");
        assert!(row(&buf, prompt_line(area).y).trim().is_empty(), "{shown}");
    }

    #[rstest]
    fn bar_sits_in_the_bottom_third(
        game: TypingGame,
        palette: Palette,
        #[values(Rect::new(0, 0, 80, 24), Rect::new(0, 0, 120, 40))] area: Rect,
    ) {
        let buf = draw(&state(&game, "", go_at()), &game, &palette, area);
        let top = (0..area.height).find(|&y| buf[(0, y)].symbol() == FULL).expect("a bar");
        assert!(top >= area.height - area.height / 3, "{top}\n{}", screen(&buf));
    }

    #[rstest]
    fn layout_holds_still_through_the_game(game: TypingGame, palette: Palette, area: Rect) {
        let corner = |elapsed| {
            let buf = draw(&state(&game, "", elapsed), &game, &palette, area);
            buf.area.positions().find(|&p| buf[p].symbol() == "╭")
        };
        let start = corner(Duration::ZERO);
        assert!(start.is_some());
        for elapsed in [GAME_GET_READY, go_at(), go_at() + GAME_GO, go_at() + game.allowed] {
            assert_eq!(corner(elapsed), start, "{elapsed:?}");
        }
    }
}
