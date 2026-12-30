//! What one frame draws, as plain-old-data the renderer uploads as is (design 14).
//!
//! Every GPU-visible struct is `#[repr(C)]` and made only of `[f32; 4]` and `[u32; 4]` fields,
//! so the WGSL structs of `gpu/shaders/fx/globals.wgsl`, `shapes.wgsl` and `text.wgsl` can't
//! drift from them: the field names and order match, and a test compares them with naga's
//! layout.

use std::time::Duration;

use atuin_wrapped_film::wire::Rgb;
use bytemuck::{Pod, Zeroable};

pub(crate) const MAX_SHAPES: usize = 4096;
pub(crate) const MAX_GLYPHS: usize = 8192;
/// An archetype card has three to five cut-outs (design 15); the rest is headroom.
pub(crate) const MAX_PIECES: usize = 32;

const _: () = assert!(size_of::<Globals>() == 240);
const _: () = assert!(size_of::<Shape>() == 64);
const _: () = assert!(size_of::<Glyph>() == 80);
const _: () = assert!(size_of::<Piece>() == 128);

/// A frame: the stage, the current screen and, during a leave, the screen that is leaving.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FrameSpec {
    pub globals: Globals,
    pub current: Layer,
    pub leaving: Option<Layer>,
}

/// One screen's marks and its flood.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Layer {
    pub flood: Option<FloodFill>,
    pub shapes: Vec<Shape>,
    pub glyphs: Vec<Glyph>,
    /// The archetype card's collage, under the shapes and glyphs.
    pub pieces: Vec<Piece>,
    /// Where no piece draws: her text and her prompt, each grown by two cells.
    pub clear: [Rect; CLEAR_RECTS],
}

/// Rects per layer that pieces keep out of.
pub(crate) const CLEAR_RECTS: usize = 2;

/// Taylor's flood: a flat colour swept in from the left, the text it passes in her foreground.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FloodFill {
    /// Her eased sweep, 0 to 1.
    pub progress: f32,
    pub background: Lin,
    pub foreground: Lin,
}

/// The frame's uniforms. Index 0 of the per-layer arrays is the current layer, 1 the leaving.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub(crate) struct Globals {
    /// Render width and height in px, media time in s, ambient time in s.
    pub size_time: [f32; 4],
    /// Cell width and height in px, grid columns and rows.
    pub cell: [f32; 4],
    /// The stage's linear rgb, and 0.
    pub stage: [f32; 4],
    /// `Transition`, progress 0..1, the sweep's soft edge in px, the engulf's fade in px.
    pub transition: [f32; 4],
    /// The front's x in px, its feather in px, 1 when the layer floods (else 0), and 0.
    pub floods: [[f32; 4]; 2],
    /// The flood's linear rgb, and 0.
    pub flood_background: [[f32; 4]; 2],
    /// The flood's text colour in linear rgb, and 0.
    pub flood_foreground: [[f32; 4]; 2],
    /// The current layer's shapes, glyphs and pieces, which come first in their buffers; 0.
    pub counts: [u32; 4],
    /// x0, y0, x1, y1 in px: the current layer's clear rects, then the leaving layer's.
    pub clear: [[f32; 4]; CLEAR_RECTS * 2],
}

/// A flat SDF shape, one instanced quad.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub(crate) struct Shape {
    /// Centre x, y and half width, height in px; a segment: a.x, a.y, b.x, b.y.
    pub rect: [f32; 4],
    /// `ShapeKind`, corner px, stroke px (a frame's width, a segment's half width), and 1 to
    /// keep its colour under a flood.
    pub params: [f32; 4],
    /// Linear rgb and opacity.
    pub color: [f32; 4],
    /// Her shimmer: where it starts in px, its span in px (0: none), its time in s, 0.
    pub shimmer: [f32; 4],
}

/// One glyph of the SDF atlas, one instanced quad.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub(crate) struct Glyph {
    /// x0, y0, x1, y1 in px.
    pub dst: [f32; 4],
    /// u0, v0, u1, v1 in the atlas.
    pub uv: [f32; 4],
    /// Linear rgb and opacity.
    pub color: [f32; 4],
    /// px per atlas texel, embolden px, the edge's ramp in px (1 is crisp), and 1 to keep its
    /// colour under a flood.
    pub style: [f32; 4],
    /// Her shimmer: where it starts in px, its span in px (0: none), its time in s; then the
    /// glyph's slant in px right per px up (0: upright).
    pub shimmer: [f32; 4],
}

/// One cut-out of an archetype card's collage, one instanced quad (design 15).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub(crate) struct Piece {
    /// Centre x, y in px, its turn in radians clockwise, and px per image px.
    pub place: [f32; 4],
    /// The image's width and height in image px, its photo's layer (negative: paper only), and
    /// its `Mask`.
    pub image: [f32; 4],
    /// The cut line's atlas entry: u0, v0, u1, v1, normalised.
    pub cut_uv: [f32; 4],
    /// The cut line's entry box in image px: x0, y0, x1, y1.
    pub cut_box: [f32; 4],
    /// The ink's linear rgb, and how much of the tone is a halftone screen (0 to 1).
    pub ink: [f32; 4],
    /// The paper's linear rgb, and the photo's contrast (1 as shot).
    pub paper: [f32; 4],
    /// The tear's seed, the tear's depth in px, the shadow's opacity, and the opacity.
    pub style: [f32; 4],
    /// The dot screen's period in px, the photo's brightness offset, the fibre rim in px, 0.
    pub screen: [f32; 4],
}

/// What cuts a piece out of its image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum Mask {
    /// The SDF of its cut line in the atlas.
    Cut = 0,
    /// Its photo's dark lines: an engraving on white keeps only its ink.
    #[cfg_attr(unix, expect(dead_code, reason = "no element is an engraving yet"))]
    Luma = 1,
}

impl Mask {
    pub const fn id(self) -> u32 {
        self as u32
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum ShapeKind {
    RoundBox = 0,
    Frame = 1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum Transition {
    None = 0,
    Dissolve = 1,
    Sweep = 2,
    Engulf = 3,
}

impl ShapeKind {
    pub const fn id(self) -> u32 {
        self as u32
    }
}

impl Transition {
    pub const fn id(self) -> u32 {
        self as u32
    }
}

/// Her shimmer across a run of cells, from the middle of its first cell to the middle of its
/// last, as she counts columns (W/player/effects.rs:233-257).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Shimmer {
    pub left: f32,
    pub span: f32,
    /// Seconds since the shimmer started, which sets where its colours have flowed to.
    pub elapsed_s: f32,
}

impl Shimmer {
    /// Across `rect` of `cell_px` wide cells, `elapsed` since it started.
    pub fn across(rect: Rect, cell_px: f32, elapsed: Duration) -> Self {
        Self {
            left: rect.x0 + cell_px / 2.0,
            span: (rect.width() - cell_px).max(cell_px),
            elapsed_s: elapsed.as_secs_f32(),
        }
    }

    const fn packed(self) -> [f32; 4] {
        [self.left, self.span, self.elapsed_s, 0.0]
    }
}

/// A rectangle in pixels, y down.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct Rect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Rect {
    pub const fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    pub const fn width(self) -> f32 {
        self.x1 - self.x0
    }

    pub const fn height(self) -> f32 {
        self.y1 - self.y0
    }

    pub const fn center(self) -> [f32; 2] {
        [f32::midpoint(self.x0, self.x1), f32::midpoint(self.y0, self.y1)]
    }

    /// Moves it by `d` px.
    #[must_use]
    pub const fn offset(self, d: [f32; 2]) -> Self {
        Self::new(self.x0 + d[0], self.y0 + d[1], self.x1 + d[0], self.y1 + d[1])
    }

    /// Its edges on whole pixels, so shapes that share an edge meet with no seam.
    #[must_use]
    pub const fn snapped(self) -> Self {
        Self::new(self.x0.round(), self.y0.round(), self.x1.round(), self.y1.round())
    }

    /// Whether `p` is inside, edges included.
    pub const fn contains(self, p: [f32; 2]) -> bool {
        p[0] >= self.x0 && p[0] <= self.x1 && p[1] >= self.y0 && p[1] <= self.y1
    }

    /// Grows every side by `d`.
    #[must_use]
    pub const fn grown(self, d: [f32; 2]) -> Self {
        Self::new(self.x0 - d[0], self.y0 - d[1], self.x1 + d[0], self.y1 + d[1])
    }

    /// The smallest rect holding both; an empty rect (no area) holds nothing.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self::new(
            self.x0.min(other.x0),
            self.y0.min(other.y0),
            self.x1.max(other.x1),
            self.y1.max(other.y1),
        )
    }

    pub const fn is_empty(self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    pub const fn packed(self) -> [f32; 4] {
        [self.x0, self.y0, self.x1, self.y1]
    }

    const fn center_half(self) -> [f32; 4] {
        let [cx, cy] = self.center();
        [cx, cy, self.width() * 0.5, self.height() * 0.5]
    }
}

/// A linear-light colour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Lin(pub [f32; 3]);

impl Lin {
    pub fn from_srgb(rgb: Rgb) -> Self {
        Self(rgb.0.map(|c| srgb_to_linear(f32::from(c) / 255.0)))
    }

    pub const fn with(self, a: f32) -> [f32; 4] {
        let [r, g, b] = self.0;
        [r, g, b, a]
    }

    /// Mixes in `OKLab`, as Taylor's palette does (W/player/oklab.rs).
    #[must_use]
    pub fn mix(self, other: Self, t: f32) -> Self {
        let a = linear_to_oklab(self.0);
        let b = linear_to_oklab(other.0);
        let lab = [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t);
        Self(oklab_to_linear(lab))
    }
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[allow(
    clippy::unreadable_literal,
    clippy::many_single_char_names,
    clippy::excessive_precision,
    reason = "the OKLab matrices and names as published"
)]
fn linear_to_oklab([r, g, b]: [f32; 3]) -> [f32; 3] {
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).max(0.0).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).max(0.0).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).max(0.0).cbrt();
    [
        0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s,
    ]
}

#[allow(
    clippy::unreadable_literal,
    clippy::many_single_char_names,
    clippy::excessive_precision,
    reason = "the OKLab matrices and names as published"
)]
fn oklab_to_linear([l, a, b]: [f32; 3]) -> [f32; 3] {
    let l_ = (l + 0.3963377774 * a + 0.2158037573 * b).powi(3);
    let m_ = (l - 0.1055613458 * a - 0.0638541728 * b).powi(3);
    let s_ = (l - 0.0894841775 * a - 1.2914855480 * b).powi(3);
    [
        4.0767416621 * l_ - 3.3077115913 * m_ + 0.2309699292 * s_,
        -1.2684380046 * l_ + 2.6097574011 * m_ - 0.3413193965 * s_,
        -0.0041960863 * l_ - 0.7034186147 * m_ + 1.7076147010 * s_,
    ]
}

/// Shapes start opaque, take the flood, and don't shimmer.
impl Shape {
    const fn of(kind: ShapeKind, rect: [f32; 4], corner: f32, stroke: f32, color: Lin) -> Self {
        Self {
            rect,
            params: [kind.id() as f32, corner, stroke, 0.0],
            color: color.with(1.0),
            shimmer: [0.0; 4],
        }
    }

    pub const fn round_box(rect: Rect, corner: f32, color: Lin) -> Self {
        Self::of(ShapeKind::RoundBox, rect.center_half(), corner, 0.0, color)
    }

    /// Taylor's box frame: a hairline rounded rectangle `stroke` px wide centred on `rect`.
    pub const fn frame(rect: Rect, corner: f32, stroke: f32, color: Lin) -> Self {
        Self::of(ShapeKind::Frame, rect.center_half(), corner, stroke, color)
    }

    #[must_use]
    pub const fn opacity(mut self, a: f32) -> Self {
        self.color[3] = a;
        self
    }

    #[must_use]
    pub const fn shimmer(mut self, shimmer: Shimmer) -> Self {
        self.shimmer = shimmer.packed();
        self
    }

    /// Keeps its colour under a flood: a mark on the flood rather than text it passes.
    #[must_use]
    pub const fn unflooded(mut self) -> Self {
        self.params[3] = 1.0;
        self
    }
}

/// Glyphs start opaque and crisp, take the flood, and don't shimmer.
impl Glyph {
    /// A glyph drawn into `dst` from the atlas texels `uv`, at `texel_px` px per texel.
    pub const fn new(dst: Rect, uv: [f32; 4], texel_px: f32, color: Lin) -> Self {
        Self {
            dst: [dst.x0, dst.y0, dst.x1, dst.y1],
            uv,
            color: color.with(1.0),
            style: [texel_px, 0.0, 1.0, 0.0],
            shimmer: [0.0; 4],
        }
    }

    #[must_use]
    pub const fn shimmer(mut self, shimmer: Shimmer) -> Self {
        let slant = self.shimmer[3];
        self.shimmer = shimmer.packed();
        self.shimmer[3] = slant;
        self
    }

    #[must_use]
    pub const fn no_shimmer(mut self) -> Self {
        self.shimmer = [0.0, 0.0, 0.0, self.shimmer[3]];
        self
    }

    /// Leans the glyph `slant` px right per px up, about its middle: italics the faces lack.
    #[must_use]
    pub const fn slant(mut self, slant: f32) -> Self {
        self.shimmer[3] = slant;
        self
    }

    #[must_use]
    pub const fn opacity(mut self, a: f32) -> Self {
        self.color[3] = a;
        self
    }

    #[must_use]
    pub const fn embolden(mut self, px: f32) -> Self {
        self.style[1] = px;
        self
    }

    /// Ramps its edge over `px` instead of one: a soft shadow, as far as the atlas spread goes.
    #[must_use]
    pub const fn soft(mut self, px: f32) -> Self {
        self.style[2] = px;
        self
    }

    #[must_use]
    pub const fn color(mut self, color: Lin) -> Self {
        self.color = color.with(self.color[3]);
        self
    }

    /// Keeps its colour under a flood: a mark on the flood rather than text it passes.
    #[must_use]
    pub const fn unflooded(mut self) -> Self {
        self.style[3] = 1.0;
        self
    }

    /// Moves the glyph by `d` px.
    #[must_use]
    pub const fn offset(mut self, d: [f32; 2]) -> Self {
        self.dst = [self.dst[0] + d[0], self.dst[1] + d[1], self.dst[2] + d[0], self.dst[3] + d[1]];
        self
    }
}
