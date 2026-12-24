//! Taylor's stage drawn as is: every scene's text, boxes, art, choices and game (design 14).
//!
//! Glyphs draw over shapes (the renderer's order), so the selected option's block or the cursor
//! sits under its text. The flood recolours what it passes per pixel, on the GPU.

use std::time::Duration;

use atuin_wrapped_film::wire::{Art, Rgb, Role};

use super::build::{GlyphRange, LayerBuilder};
use super::text::{self, CellStyle, CellText, OnCells, place_cells, place_run};
use super::{Cx, motion, scenes};
use crate::atlas::{GlyphKey, SPREAD};
use crate::reel::view::{
    Cell, CellRect, ChoiceView, CursorView, FloodView, Item, ItemKind, Note, PromptPlace,
    PromptView, ScreenView, Shine, TickerView,
};
use crate::spec::{FloodFill, Glyph, Lin, Rect, Shape, Shimmer};
use crate::vector::font::Weight;

/// Taylor's box frame as a hairline: its stroke, and its corner as a share of a cell's width.
const FRAME_STROKE_PX: f32 = 1.25;
const FRAME_CORNER_CELLS: f32 = 0.5;
/// Her quotation bar, `▎`: the left quarter of its cells.
const QUOTE_BAR_CELLS: f32 = 0.25;
/// The logo fades in over this rather than popping (design 14).
pub(super) const LOGO_FADE_S: f32 = 0.3;
/// The logo's shadow: its opacity, and how far below the logo it falls as a share of its
/// softness.
const LOGO_SHADOW_OPACITY: f32 = 0.35;
const LOGO_SHADOW_DROP: f32 = 0.5;
/// How much of the atlas spread the logo's shadow ramps over: all of it but a margin.
const LOGO_SHADOW_SPREAD: f32 = 0.9;
/// Her ANSI Shadow letters' flat shadow, in cells right and down.
const ART_SHADOW_CELLS: [f32; 2] = [0.5, 0.25];
const ART_SHADOW_OPACITY: f32 = 0.5;
/// The selected option's block: a reversed cell with its corners eased this share of a cell.
pub(super) const OPTION_CORNER_CELLS: f32 = 0.15;
/// Taylor's shine: a band this many cells wide (W/player/timing.rs:71), and the bold it lends.
const SHINE_BAND_CELLS: f32 = 4.0;
const SHINE_BOLD_PX: f32 = 0.5;
/// The cursor's blink eases its opacity over this instead of toggling (design 14).
const BLINK_EASE_S: f32 = 0.12;
/// The flood front's feather, in cells.
pub(crate) const FLOOD_FEATHER_CELLS: f32 = 1.0;

/// Taylor's stage for `cx.screen`: prose, boxes, art, choices, prompt, cursor, notes, flood, game.
pub(crate) fn draw(cx: &Cx<'_>, out: &mut LayerBuilder) {
    let first = out.glyph_count();
    for (item_at, item) in (0_u16..).zip(&cx.screen.items) {
        draw_item(cx, out, item_at, item);
    }
    for ticker in &cx.screen.tickers {
        draw_ticker(cx, out, ticker);
    }
    if let Some(choice) = &cx.screen.choice {
        draw_choice(cx, out, choice);
    }
    // The prompt and the note belong to the view; the leaving layer keeps only a prompt in its
    // content, which leaves with it.
    let prompt = if cx.is_current() {
        cx.view.prompt.as_ref()
    } else {
        cx.view.leaving.as_ref().and_then(|leaving| leaving.prompt.as_ref())
    };
    if let Some(prompt) = prompt {
        draw_prompt(cx, out, prompt);
    }
    if let Some(note) = cx.view.note.as_ref().filter(|_| cx.is_current()) {
        draw_note(cx, out, note);
    }
    if let Some(flood) = &cx.screen.flood {
        out.flood(flood_fill(flood));
    }
    for &cursor in &cx.screen.cursors {
        draw_cursor(cx, out, cursor, first);
    }
    if let Some(game) = &cx.screen.game {
        scenes::game::draw(cx, game, out);
    }
}

/// Her flood as the GPU sweeps it.
pub(crate) fn flood_fill(flood: &FloodView) -> FloodFill {
    FloodFill {
        progress: flood.progress,
        background: Lin::from_srgb(flood.background),
        foreground: Lin::from_srgb(flood.foreground),
    }
}

fn draw_item(cx: &Cx<'_>, out: &mut LayerBuilder, item_at: u16, item: &Item<'_>) {
    match item.kind {
        ItemKind::Boxed => draw_frame(cx, out, item),
        ItemKind::Art(Art::Logo) => draw_logo(cx, out, item),
        ItemKind::Art(Art::Heading) => draw_block_letters(cx, out, item),
        ItemKind::Quote { accent } => draw_quote_bar(cx, out, item, accent),
        ItemKind::Line
        | ItemKind::Heading
        | ItemKind::Subtitle
        | ItemKind::Reveal
        | ItemKind::ColumnTitle { .. }
        | ItemKind::ColumnItem { .. }
        | ItemKind::Art(Art::Other) => {}
    }
    for row in &item.rows {
        for run in &row.runs {
            place_run(out, cx, item_at, row.row, run);
        }
    }
}

/// Taylor's box frame, fading in.
fn draw_frame(cx: &Cx<'_>, out: &mut LayerBuilder, item: &Item<'_>) {
    let Some(frame) = item.frame.filter(|frame| frame.progress > 0.0) else {
        return;
    };
    hairline(cx, out, frame.rect, motion::out_quad(frame.progress));
}

/// Her frame of `cells` as a hairline through the middle of its border cells.
pub(super) fn hairline(cx: &Cx<'_>, out: &mut LayerBuilder, cells: CellRect, opacity: f32) {
    let rect = cx.stage.border_rect(cells);
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let corner = (FRAME_CORNER_CELLS * cx.stage.cell[0]).min(rect.height() / 2.0);
    let shape = Shape::frame(rect, corner, FRAME_STROKE_PX, cx.palette.frame);
    out.shape(shape.opacity(opacity));
}

/// Her bar beside a quotation's words: one rounded bar in the accent down the rows shown so far.
fn draw_quote_bar(cx: &Cx<'_>, out: &mut LayerBuilder, item: &Item<'_>, accent: Rgb) {
    let (Some(&first), Some(&last)) = (item.bar.first(), item.bar.last()) else {
        return;
    };
    let cell = |at| {
        cx.stage.cell_rect(CellRect {
            at,
            cols: 1,
            rows: 1,
        })
    };
    let (top, bottom) = (cell(first), cell(last));
    let width = QUOTE_BAR_CELLS * cx.stage.cell[0];
    let rect = Rect::new(top.x0, top.y0, top.x0 + width, bottom.y1);
    out.shape(Shape::round_box(rect, width / 2.0, Lin::from_srgb(accent)));
}

/// The logo, fading in.
fn draw_logo(cx: &Cx<'_>, out: &mut LayerBuilder, item: &Item<'_>) {
    let Some(since) = item.since_shown else {
        return;
    };
    let shown = motion::out_quad(motion::progress(since.as_secs_f32(), 0.0, LOGO_FADE_S));
    logo(cx, out, item.rect, shown);
}

/// The logo's paths as large as they fit in the middle of `cells`, each in its own fill, over a
/// soft shadow.
pub(super) fn logo(cx: &Cx<'_>, out: &mut LayerBuilder, cells: CellRect, shown: f32) {
    let atlas = cx.atlas;
    let [x0, y0, width, height] = atlas.logo_box;
    if width <= 0.0 || height <= 0.0 {
        return;
    }
    let rect = cx.stage.cell_rect(cells);
    let scale = (rect.width() / width).min(rect.height() / height);
    let [x, y] = rect.center();
    let pen = [x - (x0 + width / 2.0) * scale, y - (y0 + height / 2.0) * scale];
    let paths: Vec<Glyph> = (0..atlas.logo_paths)
        .filter_map(|path| {
            let key = GlyphKey::Logo(path);
            let fill = atlas.get(key)?.fill.map_or(cx.palette.brand, Lin::from_srgb);
            text::glyph(atlas, key, pen, scale, fill)
        })
        .collect();
    for path in &paths {
        let soft = 2.0 * SPREAD * path.style[0] * LOGO_SHADOW_SPREAD;
        let shadow = path.color(Lin([0.0; 3])).soft(soft).offset([0.0, soft * LOGO_SHADOW_DROP]);
        out.glyph(shadow.opacity(LOGO_SHADOW_OPACITY * shown).unflooded());
    }
    for path in paths {
        out.glyph(path.opacity(shown));
    }
}

/// Her ANSI Shadow letters (`█`) as blocks on whole pixels, so they merge with no seam, each
/// landing on its own, over a flat offset shadow in her muted colour; the blocks carry her
/// shimmer. Her box-drawing shadow characters are what the flat shadow draws.
fn draw_block_letters(cx: &Cx<'_>, out: &mut LayerBuilder, item: &Item<'_>) {
    let blocks = blocks(cx, item);
    let [cell_w, cell_h] = cx.stage.cell;
    let shadow = [ART_SHADOW_CELLS[0] * cell_w, ART_SHADOW_CELLS[1] * cell_h].map(f32::round);
    let since = item.since_shown.unwrap_or_default();
    let shimmer = Shimmer::across(cx.stage.cell_rect(item.rect), cell_w, since);
    let over = cx.data.timing.art_land_ms as f32 / 1000.0;
    // Shown at once (after a skip or a revisit), it is already in place.
    let age = match item.land {
        Some(land) if land < 1.0 => item.since_shown.map_or(0.0, |since| since.as_secs_f32()),
        Some(_) | None => f32::MAX,
    };
    let landed: Vec<(Rect, f32, [f32; 2])> = blocks
        .iter()
        .map(|&(rect, seed)| {
            let (opacity, settle) = text::landing(age, over, seed);
            (rect, opacity, settle)
        })
        .filter(|&(_, opacity, _)| opacity > 0.0)
        .collect();
    for &(rect, opacity, settle) in &landed {
        let at = rect.offset(shadow).offset(settle);
        out.shape(
            Shape::round_box(at, 0.0, cx.palette.muted).opacity(ART_SHADOW_OPACITY * opacity),
        );
    }
    for &(rect, opacity, settle) in &landed {
        let face = Shape::round_box(rect.offset(settle), 0.0, cx.palette.emphasis);
        out.shape(face.shimmer(shimmer).opacity(opacity));
    }
}

/// Her `WRAPPED` in the ANSI Shadow font (`W/content/heading_art.rs` `HEADING`); the reel places
/// its cells and leaves the drawing to the look.
pub(super) const HEADING: [&str; 6] = [
    "██╗    ██╗██████╗  █████╗ ██████╗ ██████╗ ███████╗██████╗ ",
    "██║    ██║██╔══██╗██╔══██╗██╔══██╗██╔══██╗██╔════╝██╔══██╗",
    "██║ █╗ ██║██████╔╝███████║██████╔╝██████╔╝█████╗  ██║  ██║",
    "██║███╗██║██╔══██╗██╔══██║██╔═══╝ ██╔═══╝ ██╔══╝  ██║  ██║",
    "╚███╔███╔╝██║  ██║██║  ██║██║     ██║     ███████╗██████╔╝",
    " ╚══╝╚══╝ ╚═╝  ╚═╝╚═╝  ╚═╝╚═╝     ╚═╝     ╚══════╝╚═════╝ ",
];

/// The heading's `█` cells on whole pixels, each with a seed for its land; none before it shows
/// or where the reel set it as spaced letters instead.
fn blocks(cx: &Cx<'_>, item: &Item<'_>) -> Vec<(Rect, u32)> {
    if item.since_shown.is_none() || !item.rows.is_empty() {
        return Vec::new();
    }
    let rows = (item.rect.at.row..).zip(HEADING);
    let cells = rows.flat_map(|(row, line)| {
        (item.rect.at.col..).zip(line.chars()).map(move |(col, c)| (Cell { col, row }, c))
    });
    cells
        .filter(|&(_, c)| c == '█')
        .map(|(at, _)| {
            let rect = cx.stage.cell_rect(CellRect {
                at,
                cols: 1,
                rows: 1,
            });
            (rect.snapped(), u32::from(at.col) | u32::from(at.row) << 16)
        })
        .collect()
}

/// Her options: before an answer the selected one reversed in bold pink and the rest plain;
/// after it the picked label in emphasis and the rest muted.
fn draw_choice(cx: &Cx<'_>, out: &mut LayerBuilder, choice: &ChoiceView<'_>) {
    for (index, option) in (0_u8..).zip(&choice.options) {
        let cells = CellRect {
            at: Cell {
                col: option.col,
                row: choice.row,
            },
            cols: option.width,
            rows: 1,
        };
        let selected = index == choice.selected && choice.picked.is_none();
        if selected {
            let corner = OPTION_CORNER_CELLS * cx.stage.cell[0];
            let block = cx.stage.cell_rect(cells).snapped();
            out.shape(Shape::round_box(block, corner, cx.palette.emphasis).unflooded());
        }
        let style = match choice.picked {
            Some(picked) if picked == index => CellStyle::of(Role::Emphasis, cx.palette),
            Some(_) => CellStyle::of(Role::Muted, cx.palette),
            None if selected => CellStyle {
                weight: Weight::Bold,
                color: cx.palette.stage,
                ..CellStyle::of(Role::Plain, cx.palette)
            },
            None => CellStyle::of(Role::Plain, cx.palette),
        };
        let label = text::width(option.label);
        let start = Cell {
            col: option.col.saturating_add(option.width.saturating_sub(label) / 2),
            row: choice.row,
        };
        let label = CellText {
            text: option.label,
            shown: usize::MAX,
            start,
        };
        let finish = |_, glyph: Glyph| {
            if selected {
                glyph.unflooded()
            } else {
                glyph
            }
        };
        place_cells(out, cx, label, style, |_| true, finish);
    }
}

/// Her ticker: each line's label muted and its code dimmed, faded in or out as hers, the lines
/// gliding up into their rows at each step where hers jump.
fn draw_ticker(cx: &Cx<'_>, out: &mut LayerBuilder, ticker: &TickerView) {
    let below = (1.0 - ticker.rise) * cx.stage.cell[1];
    for line in ticker.lines.iter().filter(|line| line.alpha > 0.0) {
        let parts = [
            (line.label.as_str(), ticker.rect.at.col, cx.palette.muted),
            (line.code.as_str(), ticker.code_col, cx.palette.dim_code),
        ];
        for (text, col, color) in parts {
            let text = CellText {
                text,
                shown: usize::MAX,
                start: Cell { col, row: line.row },
            };
            let style = CellStyle {
                color,
                ..CellStyle::of(Role::Plain, cx.palette)
            };
            let finish = |_, glyph: Glyph| glyph.opacity(line.alpha).offset([0.0, below]);
            place_cells(out, cx, text, style, |_| true, finish);
        }
    }
}

/// Her prompt: on the bottom row muted, or after the content in a colour of the flood it leads
/// to; fades in after typed text, then shines if it sweeps.
fn draw_prompt(cx: &Cx<'_>, out: &mut LayerBuilder, prompt: &PromptView<'_>) {
    let timing = &cx.data.timing;
    let since = prompt.since_shown.as_secs_f32();
    let fade_s = seconds(timing.prompt_fade_ms);
    let (shown, shine_from) = if prompt.fade {
        (motion::in_out_sine(motion::progress(since, 0.0, fade_s)), fade_s)
    } else {
        (1.0, 0.0)
    };
    let band = match prompt.shine {
        Shine::Sweeps => shine_band(cx, since - shine_from, text::width(prompt.text)),
        Shine::Never => None,
    };
    let text = CellText {
        text: prompt.text,
        shown: usize::MAX,
        start: prompt.at,
    };
    // Hers turns bold under the shine on the bottom row, and only lighter in a flood's colour.
    let (style, highlight, bold) = match prompt.place {
        PromptPlace::Bottom => (CellStyle::of(Role::Muted, cx.palette), cx.palette.text, true),
        PromptPlace::Content { flood } => {
            let (text, shine) = cx.palette.teaser(flood);
            let style = CellStyle {
                color: text,
                ..CellStyle::of(Role::Muted, cx.palette)
            };
            (style, shine, false)
        }
    };
    let finish = |on: OnCells, glyph: Glyph| {
        shine(band, on, prompt.at, (style.color, highlight), bold, glyph).opacity(shown)
    };
    place_cells(out, cx, text, style, |_| true, finish);
}

/// Her counting note, plain, with the shine.
fn draw_note(cx: &Cx<'_>, out: &mut LayerBuilder, note: &Note<'_>) {
    let Note::Counting { text, at, since } = note;
    let band = shine_band(cx, since.as_secs_f32(), text::width(text));
    let style = CellStyle::of(Role::Plain, cx.palette);
    let text = CellText {
        text,
        shown: usize::MAX,
        start: *at,
    };
    let colors = (style.color, cx.palette.text);
    place_cells(
        out,
        cx,
        text,
        style,
        |_| true,
        |on, glyph| shine(band, on, *at, colors, true, glyph),
    );
}

/// The middle of the shine's band in cells from the text's start, `elapsed` s after the first
/// sweep began; `None` while it rests (W/player/effects.rs:80-108).
fn shine_band(cx: &Cx<'_>, elapsed: f32, cells: u16) -> Option<f32> {
    let timing = &cx.data.timing;
    let sweep = seconds(timing.shine_sweep_ms);
    let cycle = sweep + seconds(timing.shine_rest_ms);
    if elapsed < 0.0 || sweep <= 0.0 {
        return None;
    }
    let into = elapsed.rem_euclid(cycle);
    if into >= sweep {
        return None;
    }
    let start = (into / sweep) * (f32::from(cells) + SHINE_BAND_CELLS) - SHINE_BAND_CELLS;
    Some(start + SHINE_BAND_CELLS / 2.0)
}

/// `glyph` brightened toward the highlight, and emboldened if `bold`, by how far inside the band
/// its cell's middle is: a soft band, full across its middle cells.
fn shine(
    band: Option<f32>,
    on: OnCells,
    start: Cell,
    (base, highlight): (Lin, Lin),
    bold: bool,
    glyph: Glyph,
) -> Glyph {
    let Some(middle) = band else {
        return glyph;
    };
    let column = f32::from(on.cell.col.saturating_sub(start.col)) + 0.5;
    let half = SHINE_BAND_CELLS / 2.0;
    let lit = 1.0 - motion::in_out_sine(motion::progress((column - middle).abs(), half - 1.0, 1.0));
    if lit <= 0.0 {
        return glyph;
    }
    let lit_glyph = glyph.color(base.mix(highlight, lit));
    if !bold {
        return lit_glyph;
    }
    lit_glyph.embolden(glyph.style[1] + SHINE_BOLD_PX * lit)
}

/// Her reversed cursor block on the cursor's cell with the glyph under it in the stage colour;
/// in a long pause its blink eases rather than toggling.
fn draw_cursor(cx: &Cx<'_>, out: &mut LayerBuilder, cursor: CursorView, first: u32) {
    let shown = blink(cx, cursor);
    if shown <= 0.0 {
        return;
    }
    let block = cx.stage.cell_rect(CellRect {
        at: cursor.at,
        cols: 1,
        rows: 1,
    });
    out.shape(Shape::round_box(block.snapped(), 0.0, cx.palette.text).opacity(shown));
    let end = out.glyph_count();
    for glyph in out.glyphs_mut(GlyphRange { start: first, end }) {
        if block.contains(center(glyph)) {
            let [r, g, b, _] = glyph.color;
            let under = Lin([r, g, b]);
            *glyph = glyph.color(under.mix(cx.palette.stage, shown)).no_shimmer().unflooded();
        }
    }
}

/// The cursor's opacity. The reel hides it for the off half of each blink; the fade out and
/// back in both happen inside that half, so the cursor is never seen where hers is hidden.
fn blink(cx: &Cx<'_>, cursor: CursorView) -> f32 {
    if cursor.visible {
        return 1.0;
    }
    let half = seconds(cx.data.timing.cursor_blink_ms);
    let Some(paused) = newest_age(cx.screen) else {
        return 0.0;
    };
    let into = paused.as_secs_f32().rem_euclid(half);
    let out = motion::progress(into, 0.0, BLINK_EASE_S);
    let back = motion::progress(into, half - BLINK_EASE_S, BLINK_EASE_S);
    1.0 - motion::in_out_sine(out) + motion::in_out_sine(back)
}

/// How long ago the screen's newest glyph appeared.
fn newest_age(screen: &ScreenView<'_>) -> Option<Duration> {
    let runs = screen.items.iter().flat_map(|item| &item.rows).flat_map(|row| &row.runs);
    runs.flat_map(|run| run.ages.iter().take(usize::from(run.shown))).min().copied()
}

const fn center(glyph: &Glyph) -> [f32; 2] {
    let [x0, y0, x1, y1] = glyph.dst;
    [f32::midpoint(x0, x1), f32::midpoint(y0, y1)]
}

fn seconds(ms: u32) -> f32 {
    ms as f32 / 1000.0
}
