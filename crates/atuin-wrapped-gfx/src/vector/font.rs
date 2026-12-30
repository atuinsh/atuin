//! The bundled faces: glyph outlines and advances in em units, as build.rs baked them.

use super::{Path, Seg};
use crate::deflated::{Deflated, InflateError, deflated};

/// build.rs's records of `assets/fonts/AtuinDemoMono-{Regular,Bold}.subset.ttf`.
static REGULAR: Deflated = deflated!("glyphs/regular");
static BOLD: Deflated = deflated!("glyphs/bold");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Weight {
    Regular,
    Bold,
}

/// One glyph's outline in em units (y up, baseline 0) and its advance.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Outline {
    pub path: Path,
    pub advance: f32,
}

/// The bundled faces (assets/fonts/): each char of `COVERAGE` they map, in order.
pub(crate) struct Fonts {
    regular: Vec<(char, Outline)>,
    bold: Vec<(char, Outline)>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum FontError {
    #[error(transparent)]
    Inflate(#[from] InflateError),
    #[error("the baked {weight:?} glyphs are malformed at byte {at}")]
    Malformed {
        weight: Weight,
        at: usize,
    },
}

impl Fonts {
    /// # Errors
    /// A baked face does not inflate or decode.
    pub(crate) fn bundled() -> Result<Self, FontError> {
        Ok(Self {
            regular: glyphs(Weight::Regular, REGULAR)?,
            bold: glyphs(Weight::Bold, BOLD)?,
        })
    }

    fn face(&self, weight: Weight) -> &[(char, Outline)] {
        match weight {
            Weight::Regular => &self.regular,
            Weight::Bold => &self.bold,
        }
    }

    /// `None` when the face has no glyph for `c` in `COVERAGE`; a space's path is empty.
    pub(crate) fn outline(&self, c: char, weight: Weight) -> Option<&Outline> {
        self.face(weight).iter().find_map(|(glyph, outline)| (*glyph == c).then_some(outline))
    }

    /// Every char the face maps in the ranges of design 07 §7.3.
    pub(crate) fn coverage(&self, weight: Weight) -> Vec<char> {
        self.face(weight).iter().map(|&(c, _)| c).collect()
    }
}

fn glyphs(weight: Weight, baked: Deflated) -> Result<Vec<(char, Outline)>, FontError> {
    decode(&baked.inflate()?).map_err(|at| FontError::Malformed { weight, at })
}

/// A face's records, laid out as build.rs's module doc says; `Err` is the byte they break at.
fn decode(bytes: &[u8]) -> Result<Vec<(char, Outline)>, usize> {
    let mut records = Records { bytes, at: 0 };
    let units = f32::from(records.u16().ok_or(records.at)?);
    let mut glyphs = Vec::new();
    while records.at < bytes.len() {
        glyphs.push(records.glyph(units).ok_or(records.at)?);
    }
    Ok(glyphs)
}

/// A cursor over a face's records.
struct Records<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Records<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let field = self.bytes.get(self.at..self.at.checked_add(len)?)?;
        self.at += len;
        Some(field)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn u16(&mut self) -> Option<u16> {
        self.array().map(u16::from_le_bytes)
    }

    fn i16(&mut self) -> Option<i16> {
        self.array().map(i16::from_le_bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_le_bytes)
    }

    /// The next glyph, scaled from the face's `units` per em to em.
    fn glyph(&mut self, units: f32) -> Option<(char, Outline)> {
        let c = char::from_u32(self.u32()?)?;
        let advance = f32::from(self.u16()?) / units;
        let count = self.u16()?;
        let verbs = self.take(usize::from(count))?;
        let per_unit = units.recip();
        let mut half = [0_i16; 2];
        let mut point = || {
            half = [half[0].checked_add(self.i16()?)?, half[1].checked_add(self.i16()?)?];
            // Halving is exact, so these are skrifa's own em values (`baked_matches_the_ttfs`).
            Some(half.map(|value| f32::from(value) / 2.0 * per_unit))
        };
        let segs = verbs.iter().map(|verb| match verb {
            b'M' => Some(Seg::MoveTo(point()?)),
            b'L' => Some(Seg::LineTo(point()?)),
            b'Q' => Some(Seg::QuadTo(point()?, point()?)),
            b'Z' => Some(Seg::Close),
            _ => None,
        });
        let path = Path {
            segs: segs.collect::<Option<_>>()?,
        };
        Some((c, Outline { path, advance }))
    }
}
