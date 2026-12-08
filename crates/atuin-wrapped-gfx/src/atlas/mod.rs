//! The SDF atlas: glyphs of both weights, the logo's and the turtle's paths, and the collage's
//! cut lines (design 07 §7.3, design 15).
//!
//! A glyph's box is in em from its pen (left, baseline), y down; a logo or turtle path's box is
//! in view-box units from the view box's top left, so every path of a drawing shares one pen. A
//! cut line is one entry for all its paths, its box in its image's pixels. The collage's photos
//! decode beside the atlas, on its thread.

mod pack;
mod sdf;

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::Arc;

use crate::deflated::InflateError;
use crate::look::collage::assets::{self, Element, PhotoError, Photos};
use crate::vector::Affine;
use crate::vector::font::{FontError, Fonts, Weight};
use crate::vector::svg::{self, Svg, SvgError};

pub(crate) const ATLAS_WIDTH: u32 = 2048;
pub(crate) const ATLAS_MAX_HEIGHT: u32 = 4096;
/// Texels per em of a glyph.
pub(crate) const PX_PER_EM: f32 = 64.0;
/// Distance in texels that maps to the 0..1 range around the 0.5 edge.
pub(crate) const SPREAD: f32 = 8.0;
/// Texels across the whole logo's view box.
pub(crate) const LOGO_PX: f32 = 1024.0;
/// Texels across the whole turtle's view box: it is drawn smaller than the logo.
pub(crate) const TURTLE_PX: f32 = 512.0;
/// Texels per image px of a cut line: its SDF reaches `SPREAD / CUT_TEXELS_PER_PX` image px
/// out, room for a torn edge and a shadow.
pub(crate) const CUT_TEXELS_PER_PX: f32 = 0.5;
/// The atlas height is a multiple of this many rows.
const HEIGHT_STEP: u32 = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum GlyphKey {
    Char {
        c: char,
        weight: Weight,
    },
    Logo(u8),
    Turtle(u8),
    Cut(Element),
}

/// Where a key's distances are, and its box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct AtlasEntry {
    /// Texels, including the spread margin.
    pub uv: [u32; 4],
    /// The texel box in em (glyphs) or view-box units (paths), relative to the pen (paths: the
    /// view box's top left), y down.
    pub bounds: [f32; 4],
    pub advance: f32,
    /// `Logo`, `Turtle`: the path's fill; `Cut` has none.
    pub fill: Option<atuin_wrapped_film::wire::Rgb>,
}

/// The atlas without its texels: all the look needs.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AtlasLayout {
    pub width: u32,
    pub height: u32,
    pub entries: HashMap<GlyphKey, AtlasEntry>,
    /// `Logo(i)` for `i` below this.
    pub logo_paths: u8,
    pub turtle_paths: u8,
    /// The logo's view box, `[min x, min y, width, height]`, for placing its paths.
    pub logo_box: [f32; 4],
}

pub(crate) struct Atlas {
    pub layout: Arc<AtlasLayout>,
    pub texels: Vec<u8>,
    pub photos: Photos,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum AtlasError {
    #[error(transparent)]
    Font(#[from] FontError),
    #[error(transparent)]
    Svg(#[from] SvgError),
    #[error(transparent)]
    Inflate(#[from] InflateError),
    #[error(transparent)]
    Photo(#[from] PhotoError),
    #[error("the atlas needs {0} rows, more than {ATLAS_MAX_HEIGHT}")]
    Overflow(u32),
}

impl AtlasLayout {
    pub(crate) fn get(&self, key: GlyphKey) -> Option<&AtlasEntry> {
        self.entries.get(&key)
    }
}

/// Builds the atlas on `threads` threads.
///
/// # Errors
/// A bundled face or SVG does not inflate or parse, or the keys overflow `ATLAS_MAX_HEIGHT`.
pub(crate) fn build(threads: NonZeroUsize) -> Result<Atlas, AtlasError> {
    let fonts = Fonts::bundled()?;
    let logo = svg::parse(&svg::LOGO.text()?)?;
    let turtle = svg::parse(&svg::TURTLE.text()?)?;
    let mut shapes = glyph_shapes(&fonts);
    let logo_paths = drawing_shapes(&logo, LOGO_PX, GlyphKey::Logo);
    let turtle_paths = drawing_shapes(&turtle, TURTLE_PX, GlyphKey::Turtle);
    let counts = [&logo, &turtle].map(|svg| u8::try_from(svg.paths.len()).unwrap_or(u8::MAX));
    shapes.extend(logo_paths.into_iter().chain(turtle_paths).chain(cut_shapes()?));
    let sizes: Vec<[u32; 2]> = shapes.iter().map(|shape| shape.size).collect();
    let (places, used) = pack::pack(&sizes, ATLAS_WIDTH).map_err(AtlasError::Overflow)?;
    let height = used.next_multiple_of(HEIGHT_STEP).max(HEIGHT_STEP);
    let mut entries = HashMap::with_capacity(shapes.len());
    let mut jobs = Vec::with_capacity(shapes.len());
    for (shape, [x, y]) in shapes.into_iter().zip(places) {
        let [w, h] = shape.size;
        let entry = AtlasEntry {
            uv: [x, y, x + w, y + h],
            bounds: shape.bounds,
            advance: shape.advance,
            fill: shape.fill,
        };
        entries.insert(shape.key, entry);
        jobs.push(sdf::Job {
            rect: [x, y, w, h],
            lines: shape.lines,
        });
    }
    let texels = sdf::render(&jobs, ATLAS_WIDTH, height, threads);
    let layout = AtlasLayout {
        width: ATLAS_WIDTH,
        height,
        entries,
        logo_paths: counts[0],
        turtle_paths: counts[1],
        logo_box: logo.view_box,
    };
    Ok(Atlas {
        layout: Arc::new(layout),
        texels,
        photos: assets::photos()?,
    })
}

/// One key's lines in its own texel box, before packing.
struct KeyShape {
    key: GlyphKey,
    /// Width and height in texels, the spread included.
    size: [u32; 2],
    /// Relative to the box's top left, y down.
    lines: Vec<[[f32; 2]; 2]>,
    bounds: [f32; 4],
    advance: f32,
    fill: Option<atuin_wrapped_film::wire::Rgb>,
}

/// Every covered char of both weights that draws something; a space has nothing to draw.
fn glyph_shapes(fonts: &Fonts) -> Vec<KeyShape> {
    let keys = [Weight::Regular, Weight::Bold]
        .into_iter()
        .flat_map(|weight| fonts.coverage(weight).into_iter().map(move |c| (c, weight)));
    keys.filter_map(|(c, weight)| {
        let outline = fonts.outline(c, weight)?;
        let lines = outline.path.flatten(Affine::scale(PX_PER_EM, -PX_PER_EM));
        let (size, origin, lines) = texel_box(lines)?;
        Some(KeyShape {
            key: GlyphKey::Char { c, weight },
            size,
            bounds: box_in(origin, size, PX_PER_EM),
            lines,
            advance: outline.advance,
            fill: None,
        })
    })
    .collect()
}

/// Each path of `svg` with the whole view box `across` texels wide.
fn drawing_shapes(svg: &Svg, across: f32, key: fn(u8) -> GlyphKey) -> Vec<KeyShape> {
    let [x, y, width, _] = svg.view_box;
    let scale = across / width;
    let to_texels = Affine::translate(-x, -y).then(Affine::scale(scale, scale));
    (0_u8..)
        .zip(&svg.paths)
        .filter_map(|(index, path)| {
            let lines = path.path.flatten(path.transform.then(to_texels));
            let (size, origin, lines) = texel_box(lines)?;
            Some(KeyShape {
                key: key(index),
                size,
                bounds: box_in(origin, size, scale),
                lines,
                advance: 0.0,
                fill: path.fill,
            })
        })
        .collect()
}

/// Every element's cut line as one entry, at `CUT_TEXELS_PER_PX`.
fn cut_shapes() -> Result<Vec<KeyShape>, AtlasError> {
    let mut shapes = Vec::with_capacity(Element::ALL.len());
    for element in Element::ALL {
        let cut = svg::parse(&element.asset().cut.text()?)?;
        let [x, y, ..] = cut.view_box;
        let to_texels =
            Affine::translate(-x, -y).then(Affine::scale(CUT_TEXELS_PER_PX, CUT_TEXELS_PER_PX));
        let lines =
            cut.paths.iter().flat_map(|path| path.path.flatten(path.transform.then(to_texels)));
        let Some((size, origin, lines)) = texel_box(lines.collect()) else {
            continue;
        };
        shapes.push(KeyShape {
            key: GlyphKey::Cut(element),
            size,
            bounds: box_in(origin, size, CUT_TEXELS_PER_PX),
            lines,
            advance: 0.0,
            fill: None,
        });
    }
    Ok(shapes)
}

/// Lines moved into their whole-texel box grown by `SPREAD`.
type Boxed = ([u32; 2], [f32; 2], Vec<[[f32; 2]; 2]>);

/// The whole-texel box around `lines` grown by `SPREAD`: its size, its top left, and the lines
/// moved into it. `None` for no lines or a box wider or taller than `ATLAS_WIDTH`.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a finite span in 1..=ATLAS_WIDTH, checked first"
)]
fn texel_box(lines: Vec<[[f32; 2]; 2]>) -> Option<Boxed> {
    let [x0, y0, x1, y1] =
        lines.iter().flatten().fold(None, |acc: Option<[f32; 4]>, &[x, y]| {
            let [x0, y0, x1, y1] = acc.unwrap_or([x, y, x, y]);
            Some([x0.min(x), y0.min(y), x1.max(x), y1.max(y)])
        })?;
    let origin = [(x0 - SPREAD).floor(), (y0 - SPREAD).floor()];
    let span = [(x1 + SPREAD).ceil() - origin[0], (y1 + SPREAD).ceil() - origin[1]];
    let fits = span.iter().all(|&s| s.is_finite() && (1.0..=ATLAS_WIDTH as f32).contains(&s));
    if !fits {
        return None;
    }
    let moved =
        lines.into_iter().map(|line| line.map(|[x, y]| [x - origin[0], y - origin[1]])).collect();
    Some((span.map(|s| s as u32), origin, moved))
}

/// A texel box in the units that `per_unit` texels make.
fn box_in(origin: [f32; 2], size: [u32; 2], per_unit: f32) -> [f32; 4] {
    let [x, y] = origin;
    let [w, h] = size.map(|s| s as f32);
    [x / per_unit, y / per_unit, (x + w) / per_unit, (y + h) / per_unit]
}
