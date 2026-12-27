//! Direct transmission (`t=d`): the frame's pixels inline, base64 in 4096-byte chunks (05-kitty.md
//! §5.4).

use std::io::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use flate2::Compression;
use flate2::write::ZlibEncoder;

use crate::term::Zlib;

/// Raw bytes per chunk: 4096 base64 bytes, the most one command may carry
/// (graphics-protocol.rst:475-492), and a multiple of 4 so only the last chunk is padded.
const RAW_CHUNK: usize = 3072;

/// Where a chunk sits in its transmission, which decides its `m` key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Piece {
    /// The whole payload: the keys and no `m`.
    Only,
    /// The keys and `m=1`.
    First,
    /// `m=1` alone.
    Middle,
    /// `m=0` alone.
    Last,
}

/// `rgba`'s RGB bytes (`f=24`), zlib-compressed with `Zlib::On`.
pub fn pack(rgba: &[u8], zlib: Zlib) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(rgba.len() / 4 * 3);
    for pixel in rgba.as_chunks::<4>().0 {
        rgb.extend_from_slice(&pixel[..3]);
    }
    match zlib {
        Zlib::Off => rgb,
        Zlib::On => compress(&rgb),
    }
}

#[expect(clippy::expect_used, reason = "writing to a Vec never fails")]
fn compress(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::with_capacity(bytes.len() / 4), Compression::fast());
    encoder.write_all(bytes).expect("a Vec takes every byte");
    encoder.finish().expect("a Vec takes every byte")
}

/// The chunks of `data` and their places; an empty payload is one empty `Only` chunk.
pub fn pieces(data: &[u8]) -> impl Iterator<Item = (&[u8], Piece)> {
    let count = data.len().div_ceil(RAW_CHUNK).max(1);
    data.chunks(RAW_CHUNK).chain(data.is_empty().then_some(data)).enumerate().map(
        move |(index, chunk)| {
            let piece = match (index == 0, index + 1 == count) {
                (true, true) => Piece::Only,
                (true, false) => Piece::First,
                (false, false) => Piece::Middle,
                (false, true) => Piece::Last,
            };
            (chunk, piece)
        },
    )
}

/// Appends `APC G <keys> ; <base64 chunk> ST`, with the `m` key `piece` asks for.
pub fn push_chunk(out: &mut String, keys: &str, chunk: &[u8], piece: Piece) {
    out.push_str("\x1b_G");
    match piece {
        Piece::Only => out.push_str(keys),
        Piece::First => {
            out.push_str(keys);
            out.push_str(",m=1");
        }
        Piece::Middle => out.push_str("m=1"),
        Piece::Last => out.push_str("m=0"),
    }
    out.push(';');
    STANDARD.encode_string(chunk, out);
    out.push_str("\x1b\\");
}

/// Every chunk of `data` as one byte string: the transmit of a frame outside tmux.
pub fn transmit(keys: &str, data: &[u8]) -> Vec<u8> {
    let chunks = data.len().div_ceil(RAW_CHUNK).max(1);
    let mut out = String::with_capacity(data.len() / 3 * 4 + chunks * 16 + keys.len() + 8);
    for (chunk, piece) in pieces(data) {
        push_chunk(&mut out, keys, chunk, piece);
    }
    out.into_bytes()
}
