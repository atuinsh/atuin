//! PNG encoding of rendered frames, for stills and recordings.

use std::io::{self, Write as _};

use flate2::write::ZlibEncoder;
use flate2::{Compression, Crc};

use crate::pixels::Pixels;

const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Encodes an opaque RGBA8 frame as an 8-bit RGBA PNG.
#[must_use]
pub fn encode_png(pixels: Pixels<'_>) -> Vec<u8> {
    let size = pixels.size();
    let width = size.width().get();
    let height = size.height().get();
    let mut header = [0_u8; 13];
    header[..4].copy_from_slice(&u32::from(width).to_be_bytes());
    header[4..8].copy_from_slice(&u32::from(height).to_be_bytes());
    // Bit depth 8, colour type 6 (RGBA); compression, filter and interlace 0.
    header[8] = 8;
    header[9] = 6;
    #[expect(clippy::expect_used, reason = "writing into a Vec can't fail")]
    let data = scanlines(pixels, usize::from(width)).expect("writing into a Vec can't fail");
    let mut png = Vec::with_capacity(SIGNATURE.len() + 3 * 12 + header.len() + data.len());
    png.extend_from_slice(SIGNATURE);
    chunk(&mut png, *b"IHDR", &header);
    chunk(&mut png, *b"IDAT", &data);
    chunk(&mut png, *b"IEND", &[]);
    png
}

/// Every row with filter byte 0 (none) in front, deflated.
fn scanlines(pixels: Pixels<'_>, width: usize) -> io::Result<Vec<u8>> {
    let rgba = pixels.rgba();
    let mut encoder = ZlibEncoder::new(Vec::with_capacity(rgba.len() / 4), Compression::fast());
    for row in rgba.chunks_exact(width * 4) {
        encoder.write_all(&[0])?;
        encoder.write_all(row)?;
    }
    encoder.finish()
}

fn chunk(png: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    // An IDAT of a frame at most 8192x8192 deflates to well under 4 GiB.
    let len = u32::try_from(data.len()).unwrap_or(u32::MAX);
    png.extend_from_slice(&len.to_be_bytes());
    png.extend_from_slice(&kind);
    png.extend_from_slice(data);
    let mut crc = Crc::new();
    crc.update(&kind);
    crc.update(data);
    png.extend_from_slice(&crc.sum().to_be_bytes());
}
