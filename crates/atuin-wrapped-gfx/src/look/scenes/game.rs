//! The typing game as her film draws it: the status line, her box with the keys and the rest of
//! the target, the big type in her block font, the time bar and the failures flood (design 14).
//!
//! Positions are the reel's: the graphemes' cells, the box's and the bar's cells, the status
//! line's first cell and the big type's top row. The big type is centred on the grid as hers is
//! (W/player/game/draw.rs:283-319).

use std::time::Duration;

use atuin_wrapped_film::wire::Role;
use unicode_segmentation::UnicodeSegmentation as _;

use crate::look::Cx;
use crate::look::build::{GlyphRange, LayerBuilder};
use crate::look::motion::{in_out_sine, out_quad, progress};
use crate::look::text::{self, CellStyle, CellText, OnCells, place_cells};
use crate::reel::view::{Cell, CellRect, GamePhase, GameView, Stroke};
use crate::spec::{FloodFill, Glyph, Lin, Rect, Shape};

/// Her box frame: a hairline in the frame colour, as the generic stage draws a `Boxed` item's.
const FRAME_STROKE_PX: f32 = 1.5;
const FRAME_CORNER_EM: f32 = 0.5;
/// A typed or struck glyph fades in, or into its stroke's colour, over this long.
const FADE_S: f32 = 0.075;
/// The row of her block font the marks sit on, above the shadow (her `ART_BASELINE`).
const ART_BASELINE: u16 = 4;

/// Her block font: "GO!", the decimal point and the digits (`W/content/game_art.rs`,
/// `W/content/heading_art.rs:40-51`). Only `█` draws; her box-drawing shadow becomes a flat
/// offset copy.
type Art = [&'static str; 6];

const GO: Art = [
    " ██████╗  ██████╗ ██╗",
    "██╔════╝ ██╔═══██╗██║",
    "██║  ███╗██║   ██║██║",
    "██║   ██║██║   ██║╚═╝",
    "╚██████╔╝╚██████╔╝██╗",
    " ╚═════╝  ╚═════╝ ╚═╝",
];
const POINT: Art = ["   ", "   ", "   ", "   ", "██╗", "╚═╝"];
const DIGITS: [Art; 10] = [
    [" ██████╗ ", "██╔═████╗", "██║██╔██║", "████╔╝██║", "╚██████╔╝", " ╚═════╝ "],
    [" ██╗", "███║", "╚██║", " ██║", " ██║", " ╚═╝"],
    ["██████╗ ", "╚════██╗", " █████╔╝", "██╔═══╝ ", "███████╗", "╚══════╝"],
    ["██████╗ ", "╚════██╗", " █████╔╝", " ╚═══██╗", "██████╔╝", "╚═════╝ "],
    ["██╗  ██╗", "██║  ██║", "███████║", "╚════██║", "     ██║", "     ╚═╝"],
    ["███████╗", "██╔════╝", "███████╗", "╚════██║", "███████║", "╚══════╝"],
    [" ██████╗ ", "██╔════╝ ", "███████╗ ", "██╔═══██╗", "╚██████╔╝", " ╚═════╝ "],
    ["███████╗", "╚════██║", "    ██╔╝", "   ██╔╝ ", "   ██║  ", "   ╚═╝  "],
    [" █████╗ ", "██╔══██╗", "╚█████╔╝", "██╔══██╗", "╚█████╔╝", " ╚════╝ "],
    [" █████╗ ", "██╔══██╗", "╚██████║", " ╚═══██║", " █████╔╝", " ╚════╝ "],
];

fn secs(ms: u32) -> f32 {
    ms as f32 / 1000.0
}

/// The game, whatever the scene: drawn whenever `ScreenView.game` is `Some`. The GPU recolours
/// what the failures flood passes.
pub(crate) fn draw(cx: &Cx<'_>, game: &GameView<'_>, out: &mut LayerBuilder) {
    let in_phase = game.since_phase.as_secs_f32();
    flood(cx, game, in_phase, out);
    status(cx, game, in_phase, out);
    target(cx, game, out);
    big(cx, game, in_phase, out);
    bar(cx, game, in_phase, out);
}

/// Her failures flood sweeping over a game that ran out of time, if it did.
fn flood(cx: &Cx<'_>, game: &GameView<'_>, in_phase: f32, out: &mut LayerBuilder) {
    let in_phase = match game.phase {
        GamePhase::Lost { .. } => in_phase,
        GamePhase::Done if !all_right(game) => f32::MAX,
        GamePhase::GetReady
        | GamePhase::Countdown
        | GamePhase::Go
        | GamePhase::Typing
        | GamePhase::Won
        | GamePhase::Done => return,
    };
    let flood = cx.data.palette.failures_flood;
    out.flood(FloodFill {
        progress: in_out_sine(progress(in_phase, 0.0, secs(cx.data.timing.flood_ms))),
        background: Lin::from_srgb(flood.background),
        foreground: Lin::from_srgb(flood.foreground),
    });
}

/// Whether every grapheme was typed right: a finished game that was won.
fn all_right(game: &GameView<'_>) -> bool {
    !game.graphemes.is_empty()
        && game.graphemes.iter().all(|grapheme| grapheme.stroke == Stroke::Right)
}

/// A flat `color` fill of `rect` at `opacity`.
fn fill_rect(out: &mut LayerBuilder, rect: Rect, color: Lin, opacity: f32) {
    out.shape(Shape::round_box(rect, 0.0, color).opacity(opacity));
}

/// Her status line in emphasis: "Get ready to type!" typing out, then the ending landing, out of
/// time letter-spaced.
fn status(cx: &Cx<'_>, game: &GameView<'_>, in_phase: f32, out: &mut LayerBuilder) {
    let Some((text, start)) = game.message else {
        return;
    };
    let timing = &cx.data.timing;
    let char_s = secs(timing.char_ms).max(1e-3);
    let land_s = secs(timing.land_ms);
    let spacing = if text == cx.data.strings.game_out_of_time {
        timing.heading_spacing
    } else {
        0
    };
    let style = CellStyle::of(Role::Emphasis, cx.palette);
    let typing = game.phase == GamePhase::GetReady;
    let mut col = start.col;
    for (index, grapheme) in (0_u16..).zip(text.graphemes(true)) {
        // Her typing shows `in_phase / CHAR` graphemes, so the first appears one `CHAR` in.
        let appears = f32::from(index.saturating_add(1)) * char_s;
        if typing && in_phase < appears {
            break;
        }
        let cell = CellText {
            text: grapheme,
            shown: 1,
            start: Cell { col, ..start },
        };
        col = col.saturating_add(text::width(grapheme)).saturating_add(spacing);
        let finish = |_: OnCells, glyph: Glyph| match game.phase {
            GamePhase::GetReady => glyph.opacity(progress(in_phase, appears, FADE_S)),
            GamePhase::Won | GamePhase::Lost { .. } => {
                let (opacity, settle) = text::landing(in_phase, land_s, u32::from(index));
                glyph.opacity(opacity).offset(settle)
            }
            GamePhase::Countdown | GamePhase::Go | GamePhase::Typing | GamePhase::Done => glyph,
        };
        place_cells(out, cx, cell, style, |_| true, finish);
    }
}

/// Her box with the typed keys and the rest of the target: right in the text colour, wrong in
/// the error colour (a wrong space a flat error cell), untyped muted; a struck key blends into its
/// colour. The cursor is her reversed cell.
fn target(cx: &Cx<'_>, game: &GameView<'_>, out: &mut LayerBuilder) {
    if game.frame.cols == 0 || game.frame.rows == 0 {
        return;
    }
    let rect = cx.stage.border_rect(game.frame);
    let corner = (FRAME_CORNER_EM * cx.stage.em).min(rect.height() / 2.0);
    out.shape(Shape::frame(rect, corner, FRAME_STROKE_PX, cx.palette.frame));
    let first = out.glyph_count();
    for grapheme in &game.graphemes {
        let struck =
            grapheme.since_stroke.map_or(1.0, |age| progress(age.as_secs_f32(), 0.0, FADE_S));
        let color = match grapheme.stroke {
            Stroke::Untyped => cx.palette.muted,
            Stroke::Right => cx.palette.muted.mix(cx.palette.text, struck),
            Stroke::Wrong => cx.palette.muted.mix(cx.palette.error, struck),
        };
        let text = CellText {
            text: &grapheme.text,
            shown: usize::MAX,
            start: grapheme.at,
        };
        let style = CellStyle {
            color,
            ..CellStyle::of(Role::Plain, cx.palette)
        };
        let (_, cols) = place_cells(out, cx, text, style, |_| true, |_, glyph| glyph);
        if grapheme.stroke == Stroke::Wrong && grapheme.text.trim().is_empty() {
            let space = cell_rect(cx, grapheme.at, cols.max(1));
            fill_rect(out, space, cx.palette.error, struck);
        }
    }
    let Some(at) = game.cursor.filter(|_| matches!(game.phase, GamePhase::Go | GamePhase::Typing))
    else {
        return;
    };
    // Her reversed cell takes the colour of what it covers: the next untyped grapheme, or the
    // terminal's text once every grapheme is typed.
    let covered = game.graphemes.iter().any(|grapheme| grapheme.at == at);
    let color = if covered {
        cx.palette.muted
    } else {
        cx.palette.text
    };
    let block = cell_rect(cx, at, 1);
    out.shape(Shape::round_box(block, 0.0, color));
    let end = out.glyph_count();
    for glyph in out.glyphs_mut(GlyphRange { start: first, end }) {
        if block.contains(center(glyph)) {
            *glyph = glyph.color(cx.palette.stage);
        }
    }
}

/// `cols` cells from `at` on one row, snapped to whole px so neighbours meet without a seam.
fn cell_rect(cx: &Cx<'_>, at: Cell, cols: u16) -> Rect {
    let rect = cx.stage.cell_rect(CellRect { at, cols, rows: 1 });
    Rect::new(rect.x0.round(), rect.y0.round(), rect.x1.round(), rect.y1.round())
}

const fn center(glyph: &Glyph) -> [f32; 2] {
    let [x0, y0, x1, y1] = glyph.dst;
    [f32::midpoint(x0, x1), f32::midpoint(y0, y1)]
}

/// Her big type in her block font: the count in emphasis and GO! in value, each landing, then the
/// seconds left in the bar's colour with "s" after them.
fn big(cx: &Cx<'_>, game: &GameView<'_>, in_phase: f32, out: &mut LayerBuilder) {
    let timing = &cx.data.timing.game;
    let land_s = secs(timing.count_land_ms);
    let row = game.number_at.row;
    match game.phase {
        GamePhase::GetReady => {}
        GamePhase::Countdown => {
            let Some(digit) = game.count.and_then(|count| DIGITS.get(usize::from(count))) else {
                return;
            };
            // Whether the reel restarts `since_phase` per number or not, this is the number's age.
            let local = in_phase % secs(timing.count_ms).max(1e-3);
            let art = BigArt {
                pieces: &[*digit],
                after: "",
                color: cx.palette.emphasis,
            };
            block_art(cx, row, &art, |seed| text::landing(local, land_s, seed).0, out);
        }
        GamePhase::Go => {
            let art = BigArt {
                pieces: &[GO],
                after: "",
                color: cx.palette.value,
            };
            block_art(cx, row, &art, |seed| text::landing(in_phase, land_s, seed).0, out);
        }
        GamePhase::Typing | GamePhase::Won | GamePhase::Lost { .. } | GamePhase::Done => {
            let art = BigArt {
                pieces: &seconds_art(game.left),
                after: &cx.data.strings.game_seconds,
                color: bar_color(cx, left_share(game)),
            };
            block_art(cx, row, &art, |_| 1.0, out);
        }
    }
}

/// Pieces of her block font side by side, then `after` in ordinary type on their baseline.
struct BigArt<'a> {
    pieces: &'a [Art],
    after: &'a str,
    color: Lin,
}

/// `time` in her block font with one decimal that rounds up, so it shows zero only once the time
/// is out (her `seconds_art`).
fn seconds_art(time: Duration) -> Vec<Art> {
    let tenths = time.as_millis().div_ceil(100);
    let digit = |number: u128| DIGITS[usize::try_from(number % 10).unwrap_or_default()];
    let whole = tenths / 10;
    let tens = (whole >= 10).then(|| digit(whole / 10));
    tens.into_iter().chain([digit(whole), POINT, digit(tenths)]).collect()
}

/// `art` centred on the grid from `row` (her `draw_art`): each run of `█` a flat block, over a
/// flat copy in the muted colour offset down and right, each at the opacity `fade` gives its seed.
fn block_art(
    cx: &Cx<'_>,
    row: u16,
    art: &BigArt<'_>,
    fade: impl Fn(u32) -> f32,
    out: &mut LayerBuilder,
) {
    /// The shadow's offset right and down, against a cell's width.
    const SHADOW_CELLS: f32 = 0.5;
    let piece_width = |piece: &Art| text::width(piece[0]);
    let art_width = art.pieces.iter().map(piece_width).fold(0_u16, u16::saturating_add);
    let after = if art.after.is_empty() {
        0
    } else {
        text::width(art.after).saturating_add(1)
    };
    let left = cx.stage.grid.cols.get().saturating_sub(art_width.saturating_add(after)) / 2;
    let mut blocks = Vec::new();
    let mut col = left;
    for piece in art.pieces {
        for (line, down) in piece.iter().zip(0_u16..) {
            blocks.extend(runs(line).into_iter().map(|(start, cols)| {
                let at = Cell {
                    col: col.saturating_add(start),
                    row: row.saturating_add(down),
                };
                (at, cols)
            }));
        }
        col = col.saturating_add(piece_width(piece));
    }
    let offset = (SHADOW_CELLS * cx.stage.cell[0]).round();
    for ((at, cols), seed) in blocks.iter().zip(0_u32..) {
        let rect = cell_rect(cx, *at, *cols);
        let shadow =
            Rect::new(rect.x0 + offset, rect.y0 + offset, rect.x1 + offset, rect.y1 + offset);
        // The shadow keeps its muted colour under the failures flood: in the flood's foreground
        // it would merge with the faces into one blob.
        let shape = Shape::round_box(shadow, 0.0, cx.palette.muted).opacity(fade(seed));
        out.shape(shape.unflooded());
    }
    for ((at, cols), seed) in blocks.iter().zip(0_u32..) {
        fill_rect(out, cell_rect(cx, *at, *cols), art.color, fade(seed));
    }
    if art.after.is_empty() {
        return;
    }
    let text = CellText {
        text: art.after,
        shown: usize::MAX,
        start: Cell {
            col: col.saturating_add(1),
            row: row.saturating_add(ART_BASELINE),
        },
    };
    let style = CellStyle {
        color: art.color,
        ..CellStyle::of(Role::Value, cx.palette)
    };
    place_cells(out, cx, text, style, |_| true, |_, glyph| glyph);
}

/// The runs of `█` in one line of her block font, each its first column and length; every
/// character of the font is one column wide.
fn runs(line: &str) -> Vec<(u16, u16)> {
    let marks: Vec<bool> = line.chars().map(|c| c == '█').collect();
    let mut col = 0_u16;
    marks
        .chunk_by(|a, b| a == b)
        .filter_map(|group| {
            let (start, cols) = (col, u16::try_from(group.len()).unwrap_or(u16::MAX));
            col = col.saturating_add(cols);
            (group.first() == Some(&true)).then_some((start, cols))
        })
        .collect()
}

/// The share of time left, 0 to 1.
fn left_share(game: &GameView<'_>) -> f32 {
    if game.allowed.is_zero() {
        return 0.0;
    }
    (game.left.as_secs_f32() / game.allowed.as_secs_f32()).clamp(0.0, 1.0)
}

/// Her bar colours: value above `warn_left`, warning above `alarm_left`, error below.
fn bar_color(cx: &Cx<'_>, left: f32) -> Lin {
    let timing = &cx.data.timing.game;
    if left > timing.warn_left {
        cx.palette.value
    } else if left > timing.alarm_left {
        cx.palette.warning
    } else {
        cx.palette.error
    }
}

/// Her time bar, flat and exact: filling over get-ready, full through the count, then shrinking
/// with the time left.
fn bar(cx: &Cx<'_>, game: &GameView<'_>, in_phase: f32, out: &mut LayerBuilder) {
    let left = left_share(game);
    let fill = match game.phase {
        GamePhase::GetReady => {
            out_quad(progress(in_phase, 0.0, secs(cx.data.timing.game.bar_fill_ms)))
        }
        GamePhase::Countdown => 1.0,
        GamePhase::Go
        | GamePhase::Typing
        | GamePhase::Won
        | GamePhase::Lost { .. }
        | GamePhase::Done => left,
    };
    let rect = cx.stage.cell_rect(game.bar);
    if fill <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let filled =
        Rect::new(rect.x0, rect.y0.round(), rect.x0 + fill * rect.width(), rect.y1.round());
    fill_rect(out, filled, bar_color(cx, left), 1.0);
}
