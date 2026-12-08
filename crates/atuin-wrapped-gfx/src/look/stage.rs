//! Taylor's cell grid mapped onto the render (design 07 §7.1).

use crate::reel::view::{Cell, CellRect};
use crate::size::{Grid, PixelSize};
use crate::spec::Rect;

/// A glyph's advance in em, as the bundled faces have it.
pub(crate) const ADVANCE_EM: f32 = 0.6;
/// A line's height in em.
const LINE_EM: f32 = 1.25;
/// The baseline sits this many em below the cell's middle, doubled: caps centre in the cell.
const BASELINE_EM: f32 = 0.75;

/// Taylor's cell grid mapped onto the render (design 07 §7.1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Stage {
    pub size: PixelSize,
    pub grid: Grid,
    /// One cell's width and height in px.
    pub cell: [f32; 2],
    /// The font size in px: a glyph is 0.6 em wide and a line 1.25 em tall.
    pub em: f32,
}

impl Stage {
    pub(crate) fn new(size: PixelSize, grid: Grid) -> Self {
        let cell = [
            f32::from(size.width().get()) / f32::from(grid.cols.get()),
            f32::from(size.height().get()) / f32::from(grid.rows.get()),
        ];
        Self {
            size,
            grid,
            cell,
            em: (cell[0] / ADVANCE_EM).min(cell[1] / LINE_EM),
        }
    }

    pub(crate) fn cell_rect(&self, rect: CellRect) -> Rect {
        let [x0, y0] = self.origin(rect.at);
        Rect::new(
            x0,
            y0,
            x0 + f32::from(rect.cols) * self.cell[0],
            y0 + f32::from(rect.rows) * self.cell[1],
        )
    }

    /// The line through the middle of `rect`'s border cells, where Taylor's box frame is drawn.
    pub(crate) fn border_rect(&self, rect: CellRect) -> Rect {
        let outer = self.cell_rect(rect);
        let [half_w, half_h] = self.cell.map(|side| side / 2.0);
        Rect::new(outer.x0 + half_w, outer.y0 + half_h, outer.x1 - half_w, outer.y1 - half_h)
    }

    /// The top left of cell `at`, in px.
    pub(crate) fn origin(&self, at: Cell) -> [f32; 2] {
        [f32::from(at.col) * self.cell[0], f32::from(at.row) * self.cell[1]]
    }

    /// The pen of a glyph `advance` em wide centred on `cells` cells from `at`: a double-width
    /// grapheme takes two.
    pub(crate) fn pen_across(&self, at: Cell, cells: u16, advance: f32) -> [f32; 2] {
        let [x, y] = self.origin(at);
        [
            x + (f32::from(cells) * self.cell[0] - advance * self.em) / 2.0,
            y + f32::midpoint(self.cell[1], BASELINE_EM * self.em),
        ]
    }
}
