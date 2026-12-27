//! Building one layer of a frame: shapes, glyphs and pieces under the caps, and its flood.

use crate::spec::{
    CLEAR_RECTS, FloodFill, Glyph, Layer, MAX_GLYPHS, MAX_PIECES, MAX_SHAPES, Piece, Rect, Shape,
};

/// Glyphs `start..end` of a layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct GlyphRange {
    pub start: u32,
    pub end: u32,
}

/// One layer under construction; the caps refuse what the GPU buffers can't hold.
#[derive(Default)]
pub(crate) struct LayerBuilder {
    layer: Layer,
    /// A cap refused something this frame, so the warning is logged once.
    capped: bool,
}

impl LayerBuilder {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// `None` past `MAX_SHAPES` (logged once per frame).
    pub(crate) fn shape(&mut self, shape: Shape) -> Option<usize> {
        let index = self.layer.shapes.len();
        if index >= MAX_SHAPES {
            self.refuse("shapes");
            return None;
        }
        self.layer.shapes.push(shape);
        Some(index)
    }

    /// `None` past `MAX_GLYPHS` (logged once per frame).
    pub(crate) fn glyph(&mut self, glyph: Glyph) -> Option<usize> {
        let index = self.layer.glyphs.len();
        if index >= MAX_GLYPHS {
            self.refuse("glyphs");
            return None;
        }
        self.layer.glyphs.push(glyph);
        Some(index)
    }

    /// `None` past `MAX_PIECES` (logged once per frame).
    pub(crate) fn piece(&mut self, piece: Piece) -> Option<usize> {
        let index = self.layer.pieces.len();
        if index >= MAX_PIECES {
            self.refuse("pieces");
            return None;
        }
        self.layer.pieces.push(piece);
        Some(index)
    }

    /// Keeps the layer's pieces out of `rects`.
    pub(crate) const fn clear(&mut self, rects: [Rect; CLEAR_RECTS]) {
        self.layer.clear = rects;
    }

    /// Sweeps `flood` in behind the layer.
    pub(crate) const fn flood(&mut self, flood: FloodFill) {
        self.layer.flood = Some(flood);
    }

    /// The glyphs of `range`; empty for a range past the layer's glyphs.
    pub(crate) fn glyphs_mut(&mut self, range: GlyphRange) -> &mut [Glyph] {
        let (start, end) = (range.start as usize, range.end as usize);
        self.layer.glyphs.get_mut(start..end).unwrap_or_default()
    }

    /// The next glyph's index, for a `GlyphRange` start.
    pub(crate) fn glyph_count(&self) -> u32 {
        u32::try_from(self.layer.glyphs.len()).unwrap_or(u32::MAX)
    }

    pub(crate) fn finish(self) -> Layer {
        self.layer
    }

    fn refuse(&mut self, what: &'static str) {
        if !self.capped {
            tracing::warn!(
                what,
                "a layer reached its cap; the rest of the frame's {what} are dropped"
            );
        }
        self.capped = true;
    }
}
