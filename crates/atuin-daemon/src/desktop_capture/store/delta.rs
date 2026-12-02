//! Compresses encoded trees with zstd, alone or as a delta from an earlier tree.
//!
//! A delta compresses the new tree with the earlier tree as zstd's reference prefix, so the
//! parts that the two trees share cost almost nothing.

use std::cell::RefCell;

use zstd::zstd_safe::{CCtx, CParameter, DCtx, DParameter, ResetDirective, get_frame_content_size};

use super::model::StoreError;

const LEVEL: i32 = 3;

/// The smallest window that zstd accepts, as a power of two.
const MIN_WINDOW_LOG: u32 = 10;

/// The largest window that a decoder accepts by default, as a power of two.
///
/// A delta's window spans the base and the new tree, so that every part of the base stays in
/// reach. `MAX_WINDOW_LOG` bounds a delta's window at 128 MiB.
const MAX_WINDOW_LOG: u32 = 27;

/// The largest tree that [`expand`] decompresses, matching capture's 32 MiB cap. A larger size in
/// a frame means damage.
const MAX_TREE_BYTES: u64 = 32 * 1024 * 1024;

/// The largest compression scratch buffer kept on a thread between calls.
const KEPT_SCRATCH_BYTES: usize = 256 * 1024;

/// Little-endian `ZSTD_MAGIC_DICTIONARY` (`0xEC30A437`).
///
/// `ZSTD_decompress_usingDict` treats any buffer that doesn't start with this magic as a raw
/// content prefix, letting us reuse the thread-local [`DCtx`] for almost every delta.
const ZSTD_MAGIC_DICTIONARY: [u8; 4] = 0xEC30_A437_u32.to_le_bytes();

/// A compressed tree ready for [`expand`].
#[derive(Debug, Clone, Copy)]
pub enum Compressed<'a> {
    Whole(&'a [u8]),
    Delta {
        bytes: &'a [u8],
        base: &'a [u8],
    },
}

impl Compressed<'_> {
    const fn bytes(&self) -> &[u8] {
        match self {
            Self::Whole(bytes) | Self::Delta { bytes, .. } => bytes,
        }
    }
}

thread_local! {
    /// The context that compresses whole trees on this thread.
    ///
    /// A context that refers to a prefix borrows the prefix for the context's whole life, so
    /// only the contexts of whole trees outlive one call.
    static WHOLE_COMPRESSOR: RefCell<CCtx<'static>> = RefCell::new(CCtx::create());

    /// The context that expands whole trees and non-magic deltas on this thread.
    static EXPANDER: RefCell<DCtx<'static>> = RefCell::new(DCtx::create());

    /// Reusable output buffer for zstd compression on this thread.
    static COMPRESS_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Clears and bounds a thread-local scratch buffer when dropped.
struct ScratchGuard<'a>(&'a mut Vec<u8>);

impl Drop for ScratchGuard<'_> {
    fn drop(&mut self) {
        self.0.clear();
        if self.0.capacity() > KEPT_SCRATCH_BYTES {
            self.0.shrink_to(KEPT_SCRATCH_BYTES);
        }
    }
}

/// Compresses `tree`, either whole or as a delta from `base`, and passes the compressed bytes to
/// `use_bytes`.
///
/// Compression writes into a thread-local scratch buffer that is reused across calls and bounded
/// after oversized trees.
pub fn compress_with<R>(tree: &[u8], base: Option<&[u8]>, use_bytes: impl FnOnce(&[u8]) -> R) -> R {
    COMPRESS_SCRATCH.with_borrow_mut(|scratch| {
        let guard = ScratchGuard(scratch);
        match base {
            Some(base) => {
                let mut cctx = CCtx::create();
                cctx.set_parameter(CParameter::WindowLog(window_log(base.len() + tree.len())))
                    .expect("the window log is within zstd's bounds");
                cctx.ref_prefix(base).expect("zstd accepts any prefix");
                compress_into(&mut cctx, tree, guard.0);
            }
            None => WHOLE_COMPRESSOR.with_borrow_mut(|cctx| {
                cctx.reset(ResetDirective::SessionAndParameters)
                    .expect("no compression is in progress between calls");
                compress_into(cctx, tree, guard.0);
            }),
        }
        use_bytes(guard.0)
    })
}

fn compress_into(cctx: &mut CCtx<'_>, tree: &[u8], out: &mut Vec<u8>) {
    cctx.set_parameter(CParameter::CompressionLevel(LEVEL))
        .expect("zstd accepts compression level 3");
    out.clear();
    out.reserve(zstd::zstd_safe::compress_bound(tree.len()));
    cctx.compress2(out, tree).expect("the output has room for the compression bound");
}

/// The window, as a power of two, that covers `len` bytes.
fn window_log(len: usize) -> u32 {
    let log = usize::BITS - len.saturating_sub(1).leading_zeros();
    log.clamp(MIN_WINDOW_LOG, MAX_WINDOW_LOG)
}

/// Decompresses `compressed` into `out`.
///
/// `out` loses what it held before, and keeps its allocation when the allocation is large
/// enough.
pub fn expand(compressed: Compressed<'_>, out: &mut Vec<u8>) -> Result<(), StoreError> {
    let size = get_frame_content_size(compressed.bytes())
        .ok()
        .flatten()
        .filter(|&size| size <= MAX_TREE_BYTES)
        .and_then(|size| usize::try_from(size).ok())
        .ok_or(StoreError::Corrupt("a content has no valid size"))?;
    match compressed {
        Compressed::Whole(bytes) => EXPANDER.with_borrow_mut(|dctx| {
            dctx.reset(ResetDirective::SessionAndParameters)
                .expect("no decompression is in progress between calls");
            decompress(dctx, bytes, size, out)
        }),
        Compressed::Delta { bytes, base } if !base.starts_with(&ZSTD_MAGIC_DICTIONARY) => EXPANDER
            .with_borrow_mut(|dctx| {
                dctx.reset(ResetDirective::SessionAndParameters)
                    .expect("no decompression is in progress between calls");
                decompress_using_dict(dctx, bytes, base, size, out)
            }),
        Compressed::Delta { bytes, base } => {
            let mut dctx = DCtx::create();
            dctx.ref_prefix(base).expect("zstd accepts any prefix");
            decompress(&mut dctx, bytes, size, out)
        }
    }
}

fn prepare_output(dctx: &mut DCtx<'_>, size: usize, out: &mut Vec<u8>) -> Result<(), StoreError> {
    dctx.set_parameter(DParameter::WindowLogMax(MAX_WINDOW_LOG))
        .expect("zstd accepts its default window limit");
    out.clear();
    out.try_reserve(size).map_err(|_| StoreError::Corrupt("a content is too large to allocate"))?;
    Ok(())
}

fn decompress(
    dctx: &mut DCtx<'_>,
    bytes: &[u8],
    size: usize,
    out: &mut Vec<u8>,
) -> Result<(), StoreError> {
    prepare_output(dctx, size, out)?;
    dctx.decompress(out, bytes)
        .map_err(|_| StoreError::Corrupt("a content does not decompress"))?;
    Ok(())
}

fn decompress_using_dict(
    dctx: &mut DCtx<'_>,
    bytes: &[u8],
    base: &[u8],
    size: usize,
    out: &mut Vec<u8>,
) -> Result<(), StoreError> {
    prepare_output(dctx, size, out)?;
    dctx.decompress_using_dict(out, bytes, base)
        .map_err(|_| StoreError::Corrupt("a content does not decompress"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use atuin_desktop_capture::encoding::encode;
    use proptest::prelude::*;
    use proptest::test_runner::TestRunner;
    use rstest::rstest;

    use super::*;
    use crate::desktop_capture::testing::records::page;

    fn whole(tree: &[u8]) -> Vec<u8> {
        compress_with(tree, None, |bytes| bytes.to_vec())
    }

    fn delta(tree: &[u8], base: &[u8]) -> Vec<u8> {
        compress_with(tree, Some(base), |bytes| bytes.to_vec())
    }

    /// The encoded tree of a page of `lines`.
    fn tree<'a>(lines: impl IntoIterator<Item = &'a str>) -> Vec<u8> {
        encode(&page(lines.into_iter().map(str::to_owned)))
    }

    /// The tree that `compressed` expands to, in a buffer that held another tree before.
    fn expanded(compressed: Compressed<'_>) -> Result<Vec<u8>, StoreError> {
        let mut out = b"an earlier tree".to_vec();
        expand(compressed, &mut out).map(|()| out)
    }

    fn lines() -> impl Strategy<Value = Vec<String>> {
        proptest::collection::vec(".{0,40}", 0..60)
    }

    #[rstest]
    fn round_trip() {
        let trees = (lines(), lines(), lines()).prop_map(|(common, a_tail, b_tail)| {
            let a = tree(common.iter().chain(&a_tail).map(String::as_str));
            let b = tree(common.iter().chain(&b_tail).map(String::as_str));
            [a, b]
        });
        TestRunner::default()
            .run(&trees, |[a, b]| {
                for _ in 0..2 {
                    prop_assert_eq!(
                        expanded(Compressed::Delta {
                            bytes: &delta(&b, &a),
                            base: &a,
                        })
                        .unwrap(),
                        b.clone()
                    );
                    prop_assert_eq!(expanded(Compressed::Whole(&whole(&a))).unwrap(), a.clone());
                }
                Ok(())
            })
            .unwrap();
    }

    /// A delta of a tree of several hundred kilobytes stays small and expands back.
    #[rstest]
    #[case::grows_by_one_line(8_000, 8_001)]
    #[case::drops_its_first_lines(8_000, 7_900)]
    fn round_trip_of_large_trees(#[case] base_lines: usize, #[case] tree_lines: usize) {
        let line = |i: usize| format!("{i} Compiling crate-{i} v0.1.{i} (/build/crates/c{i})");
        let base_text: Vec<String> = (0..base_lines).map(line).collect();
        let first = base_lines.saturating_sub(tree_lines);
        let tree_text: Vec<String> = (first..first + tree_lines).map(line).collect();
        let base = tree(base_text.iter().map(String::as_str));
        let new = tree(tree_text.iter().map(String::as_str));
        assert!(base.len() > 400_000, "the base takes {} bytes", base.len());

        let compressed = delta(&new, &base);
        assert!(compressed.len() < 2_000, "the delta takes {} bytes", compressed.len());
        assert_eq!(
            expanded(Compressed::Delta {
                bytes: &compressed,
                base: &base,
            })
            .unwrap(),
            new
        );
    }

    /// A base whose bytes start with zstd's dictionary magic still round-trips as a raw prefix.
    #[rstest]
    fn a_base_starting_with_dictionary_magic_round_trips() {
        let mut base = ZSTD_MAGIC_DICTIONARY.to_vec();
        base.extend_from_slice(b" shared prefix payload for delta compression");
        let mut new = base.clone();
        new.extend_from_slice(b" with a small suffix");

        let compressed = delta(&new, &base);
        assert_eq!(
            expanded(Compressed::Delta {
                bytes: &compressed,
                base: &base,
            })
            .unwrap(),
            new
        );
    }

    /// A zstd frame that claims an uncompressed size above [`MAX_TREE_BYTES`] is rejected as
    /// corrupt before any allocation happens.
    #[rstest]
    fn an_oversized_frame_is_rejected() {
        // Zstd frame header: magic (4 bytes), descriptor (FCS_Field_Size = 2 -> 4-byte FCS,
        // Single_Segment = 1 -> no window descriptor), followed by a 4-byte little-endian FCS
        // larger than 32 MiB.
        let mut header = Vec::new();
        header.extend_from_slice(&0xFD2F_B528_u32.to_le_bytes());
        header.push(0b1010_0000);
        header.extend_from_slice(&(u32::try_from(MAX_TREE_BYTES).unwrap() + 1).to_le_bytes());

        let err = expanded(Compressed::Whole(&header)).expect_err("oversized frame must fail");
        assert!(matches!(err, StoreError::Corrupt(_)), "{err:?}");
    }

    /// A damaged frame leaves the thread-local context usable for later whole and delta reads.
    #[rstest]
    fn a_damaged_frame_leaves_the_context_usable() {
        let a = tree(["a"]);
        let b = tree(["a", "b"]);
        let mut damaged = whole(&a);
        let last = damaged.len() - 1;
        damaged[last] ^= 0xff;
        damaged.truncate(last - 2);
        assert!(expanded(Compressed::Whole(&damaged)).is_err());
        assert!(
            expanded(Compressed::Delta {
                bytes: &damaged,
                base: &a,
            })
            .is_err()
        );

        assert_eq!(expanded(Compressed::Whole(&whole(&a))).unwrap(), a);
        assert_eq!(
            expanded(Compressed::Delta {
                bytes: &delta(&b, &a),
                base: &a,
            })
            .unwrap(),
            b
        );
    }
}
