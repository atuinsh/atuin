//! The Oklab color space, in which the distance between two colors follows how different they
//! look, and the contrast between two sRGB colors.
//!
//! See <https://bottosson.github.io/posts/oklab/> for the space and its matrices, and
//! <https://www.w3.org/TR/WCAG22/#dfn-contrast-ratio> for the contrast ratio.

/// The matrix that takes linear sRGB to the cone responses of Oklab.
const TO_LMS: [[f64; 3]; 3] = [
    [0.412_221_470_8, 0.536_332_536_3, 0.051_445_992_9],
    [0.211_903_498_2, 0.680_699_545_1, 0.107_396_956_6],
    [0.088_302_461_9, 0.281_718_837_6, 0.629_978_700_5],
];

/// The matrix that takes the cube roots of the cone responses to Oklab.
const TO_LAB: [[f64; 3]; 3] = [
    [0.210_454_255_3, 0.793_617_785_0, -0.004_072_046_8],
    [1.977_998_495_1, -2.428_592_205_0, 0.450_593_709_9],
    [0.025_904_037_1, 0.782_771_766_2, -0.808_675_766_0],
];

/// The matrix that takes Oklab back to the cube roots of the cone responses.
const FROM_LAB: [[f64; 3]; 3] = [
    [1.0, 0.396_337_777_4, 0.215_803_757_3],
    [1.0, -0.105_561_345_8, -0.063_854_172_8],
    [1.0, -0.089_484_177_5, -1.291_485_548_0],
];

/// The matrix that takes the cone responses of Oklab back to linear sRGB.
const FROM_LMS: [[f64; 3]; 3] = [
    [4.076_741_662_1, -3.307_711_591_3, 0.230_969_929_2],
    [-1.268_438_004_6, 2.609_757_401_1, -0.341_319_396_5],
    [-0.004_196_086_3, -0.703_418_614_7, 1.707_614_701_0],
];

/// How far past 0 or 1 a channel of linear light can be and still count as inside sRGB. The slack
/// absorbs the rounding of the matrices.
const GAMUT_SLACK: f64 = 1e-6;

/// How many times a search halves the range of lightness or chroma that it searches. Twenty
/// halvings take the search well below one step of an sRGB channel.
const SEARCH_STEPS: u32 = 20;

/// A color in Oklab: its lightness, and its position on the green-red and blue-yellow axes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Oklab([f64; 3]);

impl Oklab {
    /// The Oklab color of an sRGB color.
    #[must_use]
    pub fn from_srgb(rgb: [u8; 3]) -> Self {
        let lms = product(&TO_LMS, rgb.map(linear));
        Self(product(&TO_LAB, lms.map(f64::cbrt)))
    }

    /// The lightness, from 0 for black to 1 for white.
    #[must_use]
    pub const fn lightness(self) -> f64 {
        self.0[0]
    }

    /// The hue, as an angle in degrees from the red end of the green-red axis.
    #[must_use]
    pub fn hue(self) -> f64 {
        self.0[2].atan2(self.0[1]).to_degrees()
    }

    /// The chroma, which is the distance from the gray of the same lightness.
    #[must_use]
    pub fn chroma(self) -> f64 {
        self.0[1].hypot(self.0[2])
    }

    /// The squared distance between two colors.
    #[must_use]
    pub fn distance(self, other: Self) -> f64 {
        self.0.iter().zip(other.0).map(|(a, b)| (a - b).powi(2)).sum()
    }

    /// The sRGB color with this lightness and hue, and with as much of this chroma as sRGB can
    /// show.
    fn to_srgb(self) -> [u8; 3] {
        let [lightness, a, b] = self.0;
        let lightness = lightness.clamp(0.0, 1.0);
        let with_chroma = |share: f64| Self([lightness, a * share, b * share]);
        let shown = if with_chroma(1.0).in_gamut() {
            with_chroma(1.0)
        } else {
            // The gray of any lightness from 0 to 1 is inside sRGB.
            with_chroma(bisect(1.0, 0.0, |share| with_chroma(share).in_gamut()))
        };
        shown.linear_srgb().map(encode)
    }

    fn in_gamut(self) -> bool {
        let inside = -GAMUT_SLACK..=1.0 + GAMUT_SLACK;
        self.linear_srgb().iter().all(|channel| inside.contains(channel))
    }

    /// The linear light of each channel of the sRGB color, which is outside 0 to 1 for a color
    /// that sRGB can't show.
    fn linear_srgb(self) -> [f64; 3] {
        product(&FROM_LMS, product(&FROM_LAB, self.0).map(|root| root.powi(3)))
    }
}

/// The WCAG contrast ratio between two sRGB colors, from 1 for two colors that are equally light
/// to 21 for black and white.
#[must_use]
pub fn contrast(a: [u8; 3], b: [u8; 3]) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `rgb`, lightened in Oklab as little as it takes to meet `condition`, or white if no lightness
/// meets `condition`.
///
/// The lightened color keeps the hue of `rgb`, and as much of the chroma of `rgb` as sRGB can
/// show. A color that already meets `condition` stays as it is. The search assumes that
/// `condition` holds from some lightness up, which is true of a least contrast with a darker
/// color.
#[must_use]
pub fn lighten_until(rgb: [u8; 3], condition: impl Fn([u8; 3]) -> bool) -> [u8; 3] {
    if condition(rgb) {
        return rgb;
    }
    let Oklab([lightness, a, b]) = Oklab::from_srgb(rgb);
    let at = |lightness: f64| Oklab([lightness, a, b]).to_srgb();
    at(bisect(lightness, 1.0, |lightness| condition(at(lightness))))
}

/// A value between `fails` and `passes` that is close to where `test` starts to pass, and that
/// passes `test` if `passes` does.
fn bisect(mut fails: f64, mut passes: f64, test: impl Fn(f64) -> bool) -> f64 {
    for _ in 0..SEARCH_STEPS {
        let middle = f64::midpoint(fails, passes);
        if test(middle) {
            passes = middle;
        } else {
            fails = middle;
        }
    }
    passes
}

/// The relative luminance of an sRGB color, from 0 for black to 1 for white.
fn luminance(rgb: [u8; 3]) -> f64 {
    let [r, g, b] = rgb.map(linear);
    0.0722f64.mul_add(b, 0.2126f64.mul_add(r, 0.7152 * g))
}

/// The linear light of an sRGB channel, from 0 to 1.
fn linear(channel: u8) -> f64 {
    let encoded = f64::from(channel) / 255.0;
    if encoded <= 0.040_45 {
        encoded / 12.92
    } else {
        ((encoded + 0.055) / 1.055).powf(2.4)
    }
}

/// The sRGB channel of `linear` light, which is clamped to 0 to 1.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the channel is rounded from 0 to 255"
)]
fn encode(linear: f64) -> u8 {
    let linear = linear.clamp(0.0, 1.0);
    let encoded = if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055f64.mul_add(linear.powf(1.0 / 2.4), -0.055)
    };
    (encoded * 255.0).round() as u8
}

/// The product of `matrix` and `vector`.
fn product(matrix: &[[f64; 3]; 3], vector: [f64; 3]) -> [f64; 3] {
    matrix.map(|row| row.iter().zip(vector).map(|(a, b)| a * b).sum())
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;

    use super::{Oklab, contrast, lighten_until};

    const STAGE: [u8; 3] = [0x0f, 0x0c, 0x18];
    const NAVY: [u8; 3] = [0x1f, 0x2a, 0x8a];
    const VIOLET: [u8; 3] = [0x6c, 0x3c, 0xff];

    /// The signed turn from the hue of `from` to the hue of `to`, in degrees.
    fn turn(from: Oklab, to: Oklab) -> f64 {
        (to.hue() - from.hue() + 180.0).rem_euclid(360.0) - 180.0
    }

    #[rstest]
    #[case::black_on_white([0, 0, 0], [255, 255, 255], 21.0)]
    #[case::white_on_black([255, 255, 255], [0, 0, 0], 21.0)]
    #[case::gray_on_white([0x77, 0x77, 0x77], [255, 255, 255], 4.48)]
    #[case::equal([10, 20, 30], [10, 20, 30], 1.0)]
    fn contrast_cases(#[case] a: [u8; 3], #[case] b: [u8; 3], #[case] expected: f64) {
        let ratio = contrast(a, b);
        assert!((ratio - expected).abs() < 0.01, "{ratio}");
    }

    proptest! {
        #[test]
        fn srgb_round_trips(rgb in any::<[u8; 3]>()) {
            prop_assert_eq!(Oklab::from_srgb(rgb).to_srgb(), rgb);
        }

        /// A lighter color satisfies the condition, unless the color already did and stays as it
        /// is.
        #[test]
        fn lightening_meets_the_condition(
            rgb in any::<[u8; 3]>(),
            against in any::<[u8; 3]>().prop_map(|rgb| rgb.map(|channel| channel % 40)),
            ratio in 1.0..12.0f64,
        ) {
            let lifted = lighten_until(rgb, |lifted| contrast(lifted, against) >= ratio);
            prop_assert!(contrast(lifted, against) >= ratio);
            if contrast(rgb, against) >= ratio {
                prop_assert_eq!(lifted, rgb);
            } else {
                prop_assert!(Oklab::from_srgb(lifted).lightness() > Oklab::from_srgb(rgb).lightness());
            }
        }
    }

    /// A color that sRGB can't show comes back with its lightness and hue, and with less
    /// chroma, on the edge of sRGB.
    #[rstest]
    #[case::vivid_violet(Oklab([0.6, 0.1, -0.35]))]
    #[case::vivid_green(Oklab([0.8, -0.3, 0.2]))]
    #[case::light_blue(Oklab([0.9, -0.05, -0.2]))]
    fn to_srgb_keeps_the_lightness_and_hue(#[case] color: Oklab) {
        let rgb = color.to_srgb();
        assert!(rgb.iter().any(|&channel| channel == 0 || channel == 255), "{rgb:?}");
        let shown = Oklab::from_srgb(rgb);
        assert!((shown.lightness() - color.lightness()).abs() < 0.005, "{shown:?}");
        assert!(turn(color, shown).abs() < 1.0, "{shown:?}");
        assert!(shown.chroma() < color.chroma(), "{shown:?}");
    }

    /// Raising the lightness goes no further than the condition needs, and keeps the hue.
    #[rstest]
    #[case::navy(NAVY)]
    #[case::violet(VIOLET)]
    fn lightening_is_least_and_keeps_the_hue(#[case] rgb: [u8; 3]) {
        let lifted = lighten_until(rgb, |lifted| contrast(lifted, STAGE) >= 4.0);
        let ratio = contrast(lifted, STAGE);
        assert!((4.0..4.1).contains(&ratio), "{lifted:?} has a contrast of {ratio:.3}");
        let turned = turn(Oklab::from_srgb(rgb), Oklab::from_srgb(lifted));
        assert!(turned.abs() < 1.0, "{lifted:?} turns the hue by {turned:.2}°");
    }

    /// A condition that no lightness meets gives white.
    #[rstest]
    fn lightening_ends_at_white() {
        assert_eq!(lighten_until(NAVY, |_| false), [255, 255, 255]);
    }

    /// The Oklab values from the reference implementation, to three decimals.
    #[rstest]
    #[case::white([255, 255, 255], [1.0, 0.0, 0.0])]
    #[case::black([0, 0, 0], [0.0, 0.0, 0.0])]
    #[case::red([255, 0, 0], [0.628, 0.225, 0.126])]
    #[case::green([0, 255, 0], [0.866, -0.234, 0.179])]
    #[case::blue([0, 0, 255], [0.452, -0.032, -0.312])]
    fn reference_colors(#[case] rgb: [u8; 3], #[case] expected: [f64; 3]) {
        let Oklab(lab) = Oklab::from_srgb(rgb);
        for (value, expected) in lab.into_iter().zip(expected) {
            assert!((value - expected).abs() < 1e-3, "{lab:?}");
        }
    }
}
