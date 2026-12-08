//! Glyphs from the atlas: the view's runs on their cells.

use atuin_wrapped_film::wire::{Art, Role};
use unicode_normalization::UnicodeNormalization as _;
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use super::build::{GlyphRange, LayerBuilder};
use super::palette::LookPalette;
use super::{Cx, motion};
use crate::atlas::{AtlasEntry, AtlasLayout, GlyphKey, PX_PER_EM};
use crate::reel::view::{Cell, CellRect, ItemKind, RunView};
use crate::spec::{Glyph, Lin, Rect, Shimmer};
use crate::vector::font::Weight;

/// Drawn in the cells of a grapheme the atlas has no glyph for.
const MISSING: char = '·';
/// Extra stroke on Bold text under `EMBOLDEN_BELOW_PX`, so small bold strokes keep their weight.
const EMBOLDEN_PX: f32 = 0.25;
const EMBOLDEN_BELOW_PX: f32 = 14.0;
/// A typed glyph fades in over this instead of popping (design 14: 60 to 90 ms).
const TYPE_FADE_S: f32 = 0.075;
/// In her land a glyph fades in over this share of the land, from a random start before it.
const LAND_FADE_SHARE: f32 = 0.4;
/// How far below its rest a landing glyph starts, settling up into place.
const LAND_SETTLE_PX: f32 = 3.0;
/// Her italics, which the bundled faces lack, as a lean in px right per px up: about 11°.
const ITALIC_SLANT: f32 = 0.2;

/// How text on the grid looks: weight, colour and slant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CellStyle {
    pub weight: Weight,
    pub color: Lin,
    /// Px right per px up; 0 is upright.
    pub slant: f32,
}

impl CellStyle {
    /// Taylor's style for `role` (design 07 §7.2).
    pub(crate) const fn of(role: Role, palette: &LookPalette) -> Self {
        Self {
            weight: LookPalette::weight(role),
            color: palette.role(role),
            slant: match role {
                Role::Quoted => ITALIC_SLANT,
                Role::Plain
                | Role::Emphasis
                | Role::Value
                | Role::Code
                | Role::Muted
                | Role::Brand
                | Role::Other => 0.0,
            },
        }
    }
}

/// Text on the grid: its first `shown` graphemes from cell `start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CellText<'t> {
    pub text: &'t str,
    pub shown: usize,
    pub start: Cell,
}

/// A grapheme as placed: its index in the text, its first cell and how many cells it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OnCells {
    pub index: usize,
    pub cell: Cell,
    pub cells: u16,
}

/// One glyph at `pen` (left, baseline) of size `em`; `None` when the atlas lacks `key`.
///
/// For a logo or turtle path, `pen` is the view box's top left and `em` the px per view-box unit.
pub(crate) fn glyph(
    atlas: &AtlasLayout,
    key: GlyphKey,
    pen: [f32; 2],
    em: f32,
    color: Lin,
) -> Option<Glyph> {
    let entry = atlas.get(key)?;
    let [x0, y0, x1, y1] = entry.bounds;
    let dst = Rect::new(pen[0] + x0 * em, pen[1] + y0 * em, pen[0] + x1 * em, pen[1] + y1 * em);
    let size = [atlas.width.max(1) as f32, atlas.height.max(1) as f32];
    let [u0, v0, u1, v1] = entry.uv.map(|texel| texel as f32);
    let uv = [u0 / size[0], v0 / size[1], u1 / size[0], v1 / size[1]];
    // The box's px over its texels: `em / PX_PER_EM` for a glyph, the drawing's own for a path.
    let texel_px = if u1 > u0 {
        dst.width() / (u1 - u0)
    } else {
        em / PX_PER_EM
    };
    Some(Glyph::new(dst, uv, texel_px, color))
}

/// The atlas entry in `weight` for a grapheme's first char once composed (NFC), so `e` + U+0301
/// draws `é`; else for its first char as written; else for `·`.
fn lookup(atlas: &AtlasLayout, grapheme: &str, weight: Weight) -> Option<(GlyphKey, AtlasEntry)> {
    let first = grapheme.chars().next()?;
    let composed = grapheme.nfc().next();
    composed.into_iter().chain([first, MISSING]).find_map(|c| {
        let key = GlyphKey::Char { c, weight };
        atlas.get(key).map(|entry| (key, *entry))
    })
}

/// The cells `text` takes, as Taylor's layout measures them.
pub(crate) fn width(text: &str) -> u16 {
    u16::try_from(text.width()).unwrap_or(u16::MAX)
}

fn blank(grapheme: &str) -> bool {
    grapheme.chars().all(char::is_whitespace)
}

const fn embolden(glyph: Glyph, weight: Weight, em: f32) -> Glyph {
    match weight {
        Weight::Bold if em < EMBOLDEN_BELOW_PX => glyph.embolden(EMBOLDEN_PX),
        Weight::Bold | Weight::Regular => glyph,
    }
}

/// Taylor's box-drawing and block characters: her block-letter art, drawn as shapes.
pub(crate) fn is_block(grapheme: &str) -> bool {
    grapheme.chars().next().is_some_and(|c| ('\u{2500}'..='\u{259F}').contains(&c))
}

/// Places `text` on the grid in `style`, each glyph through `finish`; blank, zero-width and
/// not-`draws` graphemes take their cells and draw nothing. Returns the glyphs and the cells
/// used.
pub(crate) fn place_cells(
    out: &mut LayerBuilder,
    cx: &Cx<'_>,
    text: CellText<'_>,
    style: CellStyle,
    draws: impl Fn(&str) -> bool,
    mut finish: impl FnMut(OnCells, Glyph) -> Glyph,
) -> (GlyphRange, u16) {
    let start = out.glyph_count();
    let mut col = text.start.col;
    for (index, grapheme) in text.text.graphemes(true).take(text.shown).enumerate() {
        let cells = width(grapheme);
        let on = OnCells {
            index,
            cell: Cell {
                col,
                row: text.start.row,
            },
            cells,
        };
        col = col.saturating_add(cells);
        if cells == 0 || blank(grapheme) || !draws(grapheme) {
            continue;
        }
        let Some((key, entry)) = lookup(cx.atlas, grapheme, style.weight) else {
            continue;
        };
        let pen = cx.stage.pen_across(on.cell, cells, entry.advance);
        if let Some(made) = glyph(cx.atlas, key, pen, cx.stage.em, style.color) {
            let made = embolden(made, style.weight, cx.stage.em).slant(style.slant);
            out.glyph(finish(on, made));
        }
    }
    let glyphs = GlyphRange {
        start,
        end: out.glyph_count(),
    };
    (glyphs, col.saturating_sub(text.start.col))
}

/// How a run of an item of `kind` looks: headings bold, column titles muted bold.
pub(crate) const fn run_style(
    kind: Option<ItemKind>,
    role: Role,
    palette: &LookPalette,
) -> CellStyle {
    let style = CellStyle::of(role, palette);
    match kind {
        Some(ItemKind::Heading | ItemKind::Art(Art::Heading)) => CellStyle {
            weight: Weight::Bold,
            ..style
        },
        Some(ItemKind::ColumnTitle { .. }) => CellStyle {
            weight: Weight::Bold,
            ..CellStyle::of(Role::Muted, palette)
        },
        Some(
            ItemKind::Line
            | ItemKind::Subtitle
            | ItemKind::Boxed
            | ItemKind::Reveal
            | ItemKind::ColumnItem { .. }
            | ItemKind::Quote { .. }
            | ItemKind::Art(Art::Logo | Art::Other),
        )
        | None => style,
    }
}

/// Taylor's land (her coalesce, W/player/effects.rs:155-160) as a fade: mark `index` fades in
/// from its own random start inside `over` s, settling up `LAND_SETTLE_PX` as it does, and is
/// exactly in place at the end. Returns its opacity and its offset.
pub(crate) fn landing(age: f32, over: f32, index: u32) -> (f32, [f32; 2]) {
    let fade = over * LAND_FADE_SHARE;
    let start = motion::unit_hash(index) * (over - fade);
    let k = motion::out_quad(motion::progress(age, start, fade));
    (k, [0.0, LAND_SETTLE_PX * (1.0 - k)])
}

/// A typed glyph `age` s after it appeared: fading in rather than popping.
pub(crate) fn typed(glyph: Glyph, age: f32) -> Glyph {
    glyph.opacity(motion::out_quad(motion::progress(age, 0.0, TYPE_FADE_S)))
}

/// The shown graphemes of `run`, on row `row` of item `item`, on their cells. Returns how many
/// cells they take.
pub(crate) fn place_run(
    out: &mut LayerBuilder,
    cx: &Cx<'_>,
    item: u16,
    row: u16,
    run: &RunView<'_>,
) -> u16 {
    let item = cx.screen.items.get(usize::from(item));
    let kind = item.map(|item| item.kind);
    let rect = item.map_or_else(CellRect::default, |item| item.rect);
    let timing = &cx.data.timing;
    let text = CellText {
        text: run.text,
        shown: usize::from(run.shown),
        start: Cell { col: run.col, row },
    };
    let style = run_style(kind, run.role, cx.palette);
    let art_heading = kind == Some(ItemKind::Art(Art::Heading));
    let draws = |grapheme: &str| !(art_heading && is_block(grapheme));
    // Her shimmer starts as the heading shows (W/player/compose/composer.rs:205-213).
    let since = item.and_then(|item| item.since_shown).unwrap_or_default();
    let shimmer = Shimmer::across(cx.stage.cell_rect(rect), cx.stage.cell[0], since);
    let land = |glyph: Glyph, on: OnCells, over_ms: u32| {
        let age = run.ages.get(on.index).map_or(f32::MAX, std::time::Duration::as_secs_f32);
        let seed = u32::from(on.cell.col) | u32::from(on.cell.row) << 16;
        let (opacity, settle) = landing(age, over_ms as f32 / 1000.0, seed);
        glyph.opacity(opacity).offset(settle)
    };
    let finish = |on: OnCells, glyph: Glyph| match kind {
        Some(ItemKind::Art(Art::Heading)) => land(glyph.shimmer(shimmer), on, timing.art_land_ms),
        Some(ItemKind::Reveal) => land(glyph, on, timing.land_ms),
        Some(
            ItemKind::Line
            | ItemKind::Heading
            | ItemKind::Subtitle
            | ItemKind::Boxed
            | ItemKind::ColumnTitle { .. }
            | ItemKind::ColumnItem { .. }
            | ItemKind::Quote { .. }
            | ItemKind::Art(Art::Logo | Art::Other),
        )
        | None => {
            let age = run.ages.get(on.index).map_or(f32::MAX, std::time::Duration::as_secs_f32);
            typed(glyph, age)
        }
    };
    place_cells(out, cx, text, style, draws, finish).1
}
