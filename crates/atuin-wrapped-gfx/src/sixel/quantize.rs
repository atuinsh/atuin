//! The quantizer: exact declared colours, else a Bayer 8x8 offset and the nearest-entry table
//! (06-sixel.md §6.3). No error diffusion, so a pixel's index depends only on its colour and
//! `(x & 7, y & 7)`.

use super::{Dither, ScenePalette};
use crate::num::usize_from;
use crate::pixels::{Pixels, Rgb};

/// 8x8 Bayer matrix, values 0..64.
const BAYER8: [[u8; 8]; 8] = [
    [0, 32, 8, 40, 2, 34, 10, 42],
    [48, 16, 56, 24, 50, 18, 58, 26],
    [12, 44, 4, 36, 14, 46, 6, 38],
    [60, 28, 52, 20, 62, 30, 54, 22],
    [3, 35, 11, 43, 1, 33, 9, 41],
    [51, 19, 59, 27, 49, 17, 57, 25],
    [15, 47, 7, 39, 13, 45, 5, 37],
    [63, 31, 55, 23, 61, 29, 53, 21],
];

/// Declared colours (before snapping) to their palette index, in 4096 open-addressed slots.
#[derive(Debug, Clone)]
pub struct Exact {
    slots: Vec<Option<(Rgb, u8)>>,
}

impl Exact {
    const SLOTS: usize = 4096;

    /// `colors[i]` maps to `i`; colours past index 255 are left out.
    pub fn new(colors: &[Rgb]) -> Self {
        let mut slots = vec![None; Self::SLOTS];
        for (index, &color) in (0..=u8::MAX).zip(colors) {
            // At most 256 colours in 4096 slots, so a free slot is always found.
            if let Some(slot) = probe(color).find(|&slot| slots[slot].is_none()) {
                slots[slot] = Some((color, index));
            }
        }
        Self { slots }
    }

    pub fn get(&self, color: Rgb) -> Option<u8> {
        for slot in probe(color) {
            match self.slots[slot] {
                None => return None,
                Some((found, index)) if found == color => return Some(index),
                Some(_) => {}
            }
        }
        None
    }
}

/// Every slot, starting at `color`'s hash.
fn probe(color: Rgb) -> impl Iterator<Item = usize> {
    let key = u32::from(color.0) << 16 | u32::from(color.1) << 8 | u32::from(color.2);
    let start = usize_from(key.wrapping_mul(0x9E37_79B1) >> 20);
    (0..Exact::SLOTS).map(move |step| (start + step) % Exact::SLOTS)
}

/// The nearest palette entry for each 6-bit-per-channel colour cell (262,144 bytes).
#[derive(Debug, Clone)]
pub struct Nearest {
    table: Vec<u8>,
}

impl Nearest {
    const SIDE: usize = 64;

    /// `entries` holds at most 256 colours; the first of equally near entries wins.
    pub fn new(entries: &[Rgb]) -> Self {
        let channel = |pick: fn(&Rgb) -> u8| -> Vec<u32> {
            entries.iter().take(256).map(|color| u32::from(pick(color))).collect()
        };
        let (reds, greens, blues) = (channel(|c| c.0), channel(|c| c.1), channel(|c| c.2));
        let table = (0..Self::SIDE * Self::SIDE * Self::SIDE)
            .map(|key| {
                let center =
                    |shift: usize| u32::try_from((key >> shift & 63) << 2 | 2).unwrap_or(0);
                let (r, g, b) = (center(12), center(6), center(0));
                // A distance (at most 3 * 255^2, under 2^18) above the index in the low byte, so
                // one integer min finds the nearest entry and the loop vectorizes.
                let nearest = reds
                    .iter()
                    .zip(&greens)
                    .zip(&blues)
                    .zip(0_u32..)
                    .map(|(((&er, &eg), &eb), index)| {
                        let (dr, dg, db) = (er.abs_diff(r), eg.abs_diff(g), eb.abs_diff(b));
                        (dr * dr + dg * dg + db * db) << 8 | index
                    })
                    .min()
                    .unwrap_or(0);
                u8::try_from(nearest & 0xff).unwrap_or(0)
            })
            .collect();
        Self { table }
    }

    pub fn get(&self, r: u8, g: u8, b: u8) -> u8 {
        let key = usize::from(r >> 2) << 12 | usize::from(g >> 2) << 6 | usize::from(b >> 2);
        self.table.get(key).copied().unwrap_or(0)
    }
}

/// Per `[y & 7][x & 7]`, the dither offset in colour units: `((BAYER8 + 0.5) / 64 - 0.5) * strength`.
fn offsets(dither: Dither) -> [[f32; 8]; 8] {
    let strength = f32::from(dither.strength());
    BAYER8.map(|row| row.map(|level| ((f32::from(level) + 0.5) / 64.0 - 0.5) * strength))
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to 0..=255 first, and truncation is the rounding the table was measured with"
)]
fn offset(v: u8, d: f32) -> u8 {
    (f32::from(v) + d).clamp(0.0, 255.0) as u8
}

/// `pixels` as palette indices, row by row, into `out`.
pub fn quantize(pixels: Pixels<'_>, palette: &ScenePalette, dither: Dither, out: &mut Vec<u8>) {
    let width = usize::from(pixels.size().width().get());
    let offsets = offsets(dither);
    out.clear();
    out.reserve(pixels.rgba().len() / 4);
    // Flat areas repeat one colour, so the last exact hit skips most hash lookups.
    let mut last: Option<(Rgb, u8)> = None;
    for (y, row) in pixels.rgba().chunks_exact(width * 4).enumerate() {
        let row_offsets = &offsets[y & 7];
        for (x, &[r, g, b, _]) in row.as_chunks::<4>().0.iter().enumerate() {
            let color = Rgb(r, g, b);
            let exact = match last {
                Some((seen, index)) if seen == color => Some(index),
                Some(_) | None => palette.exact.get(color),
            };
            if let Some(index) = exact {
                last = Some((color, index));
                out.push(index);
                continue;
            }
            let d = row_offsets[x & 7];
            out.push(palette.nearest.get(offset(r, d), offset(g, d), offset(b, d)));
        }
    }
}
