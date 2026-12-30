//! The band encoder: palette indices to one sixel DCS string (06-sixel.md §6.4, §6.5).
//!
//! Each six-row band is scattered into one byte of sixel bits per column per colour. The band's
//! most common colour goes first as one full-width run, then every other colour paints over it
//! from its first column to its last, so every pixel is painted and the terminal's background
//! never shows.

use super::palette::percent;
use crate::pixels::Rgb;

/// The shortest run worth `!n`: below it the repeated bytes are no longer.
const MIN_REPEAT: usize = 4;

/// Scratch reused across frames.
#[derive(Debug, Default)]
pub struct Bands {
    width: usize,
    /// `strips[colour * width + x]`: the band's sixel bits for `colour` in column `x`.
    strips: Vec<u8>,
    extents: Vec<Extent>,
    /// The colours in the current band, in order of first sight.
    present: Vec<u8>,
}

/// Where one colour appears in the current band, and how often.
#[derive(Debug, Clone, Copy, Default)]
struct Extent {
    seen: bool,
    first: usize,
    last: usize,
    count: u32,
}

impl Bands {
    fn reset(&mut self, width: usize) {
        self.width = width;
        self.strips.clear();
        self.strips.resize(256 * width, 0);
        self.extents.clear();
        self.extents.resize(256, Extent::default());
        self.present.clear();
    }

    /// Appends one band of `rows` (whole rows of `self.width` indices, 1 to 6 of them).
    fn band(&mut self, out: &mut Vec<u8>, rows: &[u8]) {
        let width = self.width;
        let height = rows.len() / width;
        // Column by column, so a colour's first sight is its first column.
        for x in 0..width {
            for r in 0..height {
                let color = rows[r * width + x];
                let extent = &mut self.extents[usize::from(color)];
                if !extent.seen {
                    *extent = Extent {
                        seen: true,
                        first: x,
                        last: x,
                        count: 0,
                    };
                    self.present.push(color);
                }
                extent.last = x;
                extent.count += 1;
                self.strips[usize::from(color) * width + x] |= 1 << r;
            }
        }
        let present = std::mem::take(&mut self.present);
        let Some(dominant) =
            present.iter().copied().max_by_key(|&color| self.extents[usize::from(color)].count)
        else {
            return;
        };
        let full = b'?' + ((1_u8 << height) - 1);
        out.push(b'#');
        push_num(out, usize::from(dominant));
        push_run(out, full, width);
        self.clear(dominant);
        for &color in present.iter().filter(|&&color| color != dominant) {
            out.extend_from_slice(b"$#");
            push_num(out, usize::from(color));
            let Extent { first, last, .. } = self.extents[usize::from(color)];
            push_run(out, b'?', first);
            let strip = &self.strips[usize::from(color) * width..][first..=last];
            push_strip(out, strip);
            self.clear(color);
        }
        self.present = present;
        self.present.clear();
    }

    fn clear(&mut self, color: u8) {
        let extent = &mut self.extents[usize::from(color)];
        let start = usize::from(color) * self.width;
        self.strips[start + extent.first..=start + extent.last].fill(0);
        extent.seen = false;
    }
}

/// `strip`'s columns as sixel bytes, runs of 4 or more as `!n`.
fn push_strip(out: &mut Vec<u8>, strip: &[u8]) {
    for run in strip.chunk_by(|a, b| a == b) {
        push_run(out, run[0] + b'?', run.len());
    }
}

fn push_run(out: &mut Vec<u8>, byte: u8, n: usize) {
    if n >= MIN_REPEAT {
        out.push(b'!');
        push_num(out, n);
        out.push(byte);
    } else {
        out.extend(std::iter::repeat_n(byte, n));
    }
}

fn push_num(out: &mut Vec<u8>, n: usize) {
    let mut digits = [0_u8; 20];
    let mut rest = n;
    let mut start = digits.len();
    loop {
        start -= 1;
        digits[start] = b'0' + u8::try_from(rest % 10).unwrap_or(0);
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    out.extend_from_slice(&digits[start..]);
}

/// Appends `DCS 0;0;0q "1;1;<W>;<H>`, every entry as `#i;2;r;g;b`, the bands and `ST`.
/// `indices` holds `width * height` entries below `entries.len()`.
pub fn image(out: &mut Vec<u8>, indices: &[u8], width: usize, entries: &[Rgb], bands: &mut Bands) {
    let height = indices.len() / width.max(1);
    out.extend_from_slice(b"\x1bP0;0;0q\"1;1;");
    push_num(out, width);
    out.push(b';');
    push_num(out, height);
    for (index, color) in entries.iter().enumerate() {
        out.push(b'#');
        push_num(out, index);
        out.extend_from_slice(b";2;");
        push_num(out, usize::from(percent(color.0)));
        out.push(b';');
        push_num(out, usize::from(percent(color.1)));
        out.push(b';');
        push_num(out, usize::from(percent(color.2)));
    }
    bands.reset(width);
    for (band, rows) in indices.chunks(width.max(1) * 6).enumerate() {
        if band > 0 {
            out.push(b'-');
        }
        bands.band(out, rows);
    }
    out.extend_from_slice(b"\x1b\\");
}
