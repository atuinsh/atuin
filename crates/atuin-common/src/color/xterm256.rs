//! The xterm-256 palette: the nearest of its colors to an RGB color, and the RGB colors of its
//! cube and gray ramp.

use std::array;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU32, Ordering};

use super::oklab::Oklab;

/// The levels of each channel in the 6×6×6 color cube of xterm-256.
const CUBE_LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
/// The index of the first color of the cube, and of the first gray of the ramp.
pub const CUBE_START: u8 = 16;
const GRAY_START: u8 = 232;

/// The xterm-256 colors that can be chosen from, in Oklab, from index [`CUBE_START`] on: the
/// color cube and the gray ramp. The 16 colors before them are the terminal theme's.
static CANDIDATES: LazyLock<[Oklab; 240]> = LazyLock::new(|| {
    array::from_fn(|offset| {
        let index = usize::from(CUBE_START) + offset;
        let index = u8::try_from(index).expect("the candidates are bytes");
        Oklab::from_srgb(rgb(index).expect("the candidates start at the cube"))
    })
});

/// The xterm-256 color that looks the nearest to `rgb`. The 16 colors that the terminal theme
/// defines are never chosen.
#[must_use]
pub fn nearest([r, g, b]: [u8; 3]) -> u8 {
    static MEMO: Memo = Memo::new();
    let rgb = u32::from_be_bytes([0, r, g, b]);
    MEMO.get(rgb).unwrap_or_else(|| {
        let index = search([r, g, b]);
        MEMO.set(rgb, index);
        index
    })
}

/// The xterm-256 color that looks the nearest to `rgb`, from a search of every candidate.
fn search(rgb: [u8; 3]) -> u8 {
    let color = Oklab::from_srgb(rgb);
    let distances = CANDIDATES.iter().map(|&candidate| color.distance(candidate));
    let nearest = (CUBE_START..=u8::MAX)
        .zip(distances)
        .min_by(|(_, a), (_, b)| a.total_cmp(b))
        .expect("there are candidates");
    nearest.0
}

/// The xterm-256 colors that were found for recent RGB colors, so that the many cells of a fade
/// that share a color cost one search.
///
/// Each RGB color has one slot, which it shares with other RGB colors. A slot holds the color
/// that was stored in it last, as `rgb << 8 | index`. A slot that holds 0 is empty, because every
/// index is at least [`CUBE_START`].
struct Memo([AtomicU32; MEMO_SLOTS]);

/// How many colors the memo holds.
const MEMO_SLOTS: usize = 1024;

impl Memo {
    const fn new() -> Self {
        Self([const { AtomicU32::new(0) }; MEMO_SLOTS])
    }

    /// The index that was stored for `rgb`, unless another color has taken its slot since.
    fn get(&self, rgb: u32) -> Option<u8> {
        let entry = self.slot(rgb).load(Ordering::Relaxed);
        let [index, ..] = entry.to_le_bytes();
        (entry != 0 && entry >> 8 == rgb).then_some(index)
    }

    fn set(&self, rgb: u32, index: u8) {
        self.slot(rgb).store(rgb << 8 | u32::from(index), Ordering::Relaxed);
    }

    /// The slot of `rgb`, from the top bits of its Fibonacci hash.
    fn slot(&self, rgb: u32) -> &AtomicU32 {
        let hash = rgb.wrapping_mul(0x9e37_79b9) >> (u32::BITS - MEMO_SLOTS.ilog2());
        &self.0[usize::try_from(hash).expect("a slot number fits in usize")]
    }
}

/// The RGB color of an xterm-256 color from the cube or the gray ramp, or `None` for the 16 colors
/// before [`CUBE_START`], which the terminal theme defines.
#[must_use]
pub fn rgb(index: u8) -> Option<[u8; 3]> {
    if index >= GRAY_START {
        return Some([8 + 10 * (index - GRAY_START); 3]);
    }
    let cube = usize::from(index.checked_sub(CUBE_START)?);
    Some([cube / 36, cube / 6 % 6, cube % 6].map(|level| CUBE_LEVELS[level]))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;

    use super::{Memo, nearest, rgb, search};

    /// The 16 theme colors have no fixed RGB color, and the cube and the gray ramp do.
    #[rstest]
    #[case::first_theme_color(0, None)]
    #[case::last_theme_color(15, None)]
    #[case::cube_start(16, Some([0, 0, 0]))]
    #[case::cube_corner(67, Some([95, 135, 175]))]
    #[case::cube_end(231, Some([255, 255, 255]))]
    #[case::gray_start(232, Some([8, 8, 8]))]
    #[case::gray_end(255, Some([238, 238, 238]))]
    fn rgb_cases(#[case] index: u8, #[case] expected: Option<[u8; 3]>) {
        assert_eq!(rgb(index), expected);
    }

    #[rstest]
    #[case::black(0, 0, 0, 16)]
    #[case::white(255, 255, 255, 231)]
    #[case::red(255, 0, 0, 196)]
    #[case::cube_corner(95, 135, 175, 67)]
    #[case::dark_gray(8, 8, 8, 232)]
    #[case::mid_gray(128, 128, 128, 244)]
    #[case::light_gray(238, 238, 238, 255)]
    fn nearest_cases(#[case] r: u8, #[case] g: u8, #[case] b: u8, #[case] index: u8) {
        assert_eq!(nearest([r, g, b]), index);
    }

    proptest! {
        /// Colors that the memo has seen, and colors that it hasn't, get the color of a search.
        #[test]
        fn memo_agrees_with_the_search(first: [u8; 3], second: [u8; 3]) {
            for [r, g, b] in [first, second, first, second] {
                prop_assert_eq!(nearest([r, g, b]), search([r, g, b]));
            }
        }
    }

    /// A color never gets the match of another color that shares its slot of the memo.
    #[rstest]
    fn colors_that_share_a_slot_keep_their_own_matches() {
        let memo = Memo::new();
        let first = u32::from_be_bytes([0, 0x0f, 0x0c, 0x18]);
        let slot = memo.slot(first);
        let second = (0..1 << 24)
            .find(|&rgb| rgb != first && std::ptr::eq(memo.slot(rgb), slot))
            .expect("another color in the slot");
        memo.set(first, 233);
        assert_eq!(memo.get(first), Some(233));
        memo.set(second, 17);
        assert_eq!(memo.get(first), None);
        assert_eq!(memo.get(second), Some(17));
    }

    #[rstest]
    fn black_is_remembered() {
        let memo = Memo::new();
        assert_eq!(memo.get(0), None);
        memo.set(0, 16);
        assert_eq!(memo.get(0), Some(16));
    }
}
