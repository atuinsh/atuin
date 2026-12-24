//! Sixel: per-scene palettes, the quantizer and the band encoder (06-sixel.md).

mod encode;
mod palette;
pub mod quantize;

use std::fmt::Write as _;
use std::num::NonZeroU16;

pub(crate) use palette::PaletteDecl;

use crate::outgoing::{FrameNo, Outgoing, Segment};
use crate::pixels::{Pixels, Rgb};
use crate::size::{FrameBox, Grid};

/// Taylor's stage, behind the frame and in the margins.
const STAGE: Rgb = Rgb(0x0f, 0x0c, 0x18);

/// Bayer dither strength (06-sixel.md §6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Dither {
    #[default]
    Full,
    Half,
    Off,
}

impl Dither {
    /// 8, 4 or 0, in 0..255 colour units.
    #[must_use]
    pub const fn strength(self) -> u8 {
        match self {
            Self::Full => 8,
            Self::Half => 4,
            Self::Off => 0,
        }
    }
}

/// A scene's palette: entries snapped to sixel percentages, the exact-colour table and the
/// 64x64x64 nearest-entry table.
#[derive(Debug, Clone)]
pub struct ScenePalette {
    /// The colours the terminal shows: at most 256, and at least one.
    entries: Vec<Rgb>,
    exact: quantize::Exact,
    nearest: quantize::Nearest,
}

impl ScenePalette {
    /// Declared colours first, then a median-cut fill from `samples` (06-sixel.md §6.2).
    #[must_use]
    pub fn build(decl: &PaletteDecl, registers: NonZeroU16, samples: &[Pixels<'_>]) -> Self {
        let registers = usize::from(registers.get()).min(palette::MAX_REGISTERS);
        let declared = palette::declared(decl, registers);
        let exact = quantize::Exact::new(&declared);
        let free = registers.saturating_sub(declared.len());
        let fill = palette::fill(samples, |color| exact.get(color).is_some(), free);
        let mut entries: Vec<Rgb> = declared.into_iter().map(palette::snap).collect();
        for color in fill.into_iter().map(palette::snap) {
            if !entries.contains(&color) {
                entries.push(color);
            }
        }
        if entries.is_empty() {
            // Nothing declared or sampled: one register keeps every index defined.
            entries.push(palette::snap(STAGE));
        }
        let nearest = quantize::Nearest::new(&entries);
        Self {
            entries,
            exact,
            nearest,
        }
    }
}

/// Quantizes and encodes sixel frames, keeping its buffers between frames.
#[derive(Debug, Default)]
pub struct SixelEncoder {
    indices: Vec<u8>,
    bands: encode::Bands,
    /// The previous frame's length, to size the next one's buffer.
    last_len: usize,
}

impl SixelEncoder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Frame `frame` at `frame_box`'s origin (06-sixel.md §6.5), `synced_from` 0.
    pub fn encode(
        &mut self,
        frame: FrameNo,
        pixels: Pixels<'_>,
        palette: &ScenePalette,
        dither: Dither,
        frame_box: FrameBox,
    ) -> Outgoing {
        quantize::quantize(pixels, palette, dither, &mut self.indices);
        let width = usize::from(pixels.size().width().get());
        let mut sixel = Vec::with_capacity(self.last_len + self.last_len / 8);
        encode::image(&mut sixel, &self.indices, width, &palette.entries, &mut self.bands);
        self.last_len = sixel.len();
        let cursor = format!("\x1b[{};{}H", frame_box.row, frame_box.col);
        Outgoing {
            frame,
            segments: vec![Segment::plain(cursor.into_bytes()), Segment::string(sixel)],
            synced_from: 0,
            name: None,
        }
    }
}

/// The stage-coloured spaces painted after every clear (06-sixel.md §6.1): every cell but the
/// bottom-right one.
#[must_use]
pub fn margins(grid: Grid) -> Segment {
    let Rgb(r, g, b) = STAGE;
    let (cols, rows) = (usize::from(grid.cols.get()), grid.rows.get());
    let mut out = format!("\x1b[48;2;{r};{g};{b}m");
    out.reserve(usize::from(rows) * (cols + 10));
    for row in 1..=rows {
        let _ = write!(out, "\x1b[{row};1H");
        let spaces = if row == rows {
            cols - 1
        } else {
            cols
        };
        out.extend(std::iter::repeat_n(' ', spaces));
    }
    out.push_str("\x1b[0m");
    Segment::plain(out.into_bytes())
}
