//! Her summary card that ends the film (W/summary.rs): her frame, logo and runs of text on her
//! cells, crisp, fading in where hers pops.

use std::time::Duration;

use atuin_wrapped_film::wire::{CardLook, CardRun, Role};

use super::build::LayerBuilder;
use super::generic::{OPTION_CORNER_CELLS, hairline, logo};
use super::text::{self, CellStyle, CellText, place_cells};
use super::{Cx, motion};
use crate::reel::view::{CardView, Cell, CellRect};
use crate::spec::{Glyph, Lin, Shape, Shimmer};
use crate::vector::font::Weight;

/// The card fades in over this, as the logo does.
pub(super) const FADE_S: f32 = super::generic::LOGO_FADE_S;

/// The card the view shows, on the current layer only: it never leaves with a screen.
pub(crate) fn draw(cx: &Cx<'_>, out: &mut LayerBuilder) {
    let Some(card) = cx.view.card.as_ref().filter(|_| cx.is_current()) else {
        return;
    };
    let shown = motion::out_quad(motion::progress(card.since_shown.as_secs_f32(), 0.0, FADE_S));
    let frame = CellRect {
        at: card.at,
        cols: card.card.cols,
        rows: card.card.rows,
    };
    hairline(cx, out, frame, shown);
    if let Some(cells) = card.logo {
        logo(cx, out, cells, shown);
    }
    for run in &card.card.runs {
        draw_run(cx, out, card, run, shown);
    }
}

/// One run of her text: in its role's style, as an archetype's name on its flood, or as her
/// title in the heading's colours, which hold still on the card.
fn draw_run(cx: &Cx<'_>, out: &mut LayerBuilder, card: &CardView<'_>, run: &CardRun, shown: f32) {
    let start = Cell {
        col: card.at.col.saturating_add(run.col),
        row: card.at.row.saturating_add(run.row),
    };
    let text = CellText {
        text: &run.text,
        shown: usize::MAX,
        start,
    };
    let cells = CellRect {
        at: start,
        cols: text::width(&run.text),
        rows: 1,
    };
    match run.look {
        CardLook::Role { role } => {
            let style = CellStyle::of(role, cx.palette);
            place_cells(out, cx, text, style, |_| true, |_, glyph| glyph.opacity(shown));
        }
        CardLook::Flood { flood } => {
            let corner = OPTION_CORNER_CELLS * cx.stage.cell[0];
            let block = cx.stage.cell_rect(cells).snapped();
            let background = Lin::from_srgb(flood.background);
            out.shape(Shape::round_box(block, corner, background).opacity(shown).unflooded());
            let style = CellStyle {
                weight: Weight::Bold,
                color: Lin::from_srgb(flood.foreground),
                ..CellStyle::of(Role::Plain, cx.palette)
            };
            let finish = |_, glyph: Glyph| glyph.opacity(shown).unflooded();
            place_cells(out, cx, text, style, |_| true, finish);
        }
        CardLook::Heading => {
            let style = CellStyle {
                weight: Weight::Bold,
                ..CellStyle::of(Role::Emphasis, cx.palette)
            };
            let across = cx.stage.cell_rect(cells);
            let shimmer = Shimmer::across(across, cx.stage.cell[0], Duration::ZERO);
            let finish = |_, glyph: Glyph| glyph.shimmer(shimmer).opacity(shown);
            place_cells(out, cx, text, style, |_| true, finish);
        }
        CardLook::Other => {
            let style = CellStyle::of(Role::Plain, cx.palette);
            place_cells(out, cx, text, style, |_| true, |_, glyph| glyph.opacity(shown));
        }
    }
}
