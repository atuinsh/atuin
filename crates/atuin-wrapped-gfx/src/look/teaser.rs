//! The colours of a prompt on the stage that leads to a flood: the flood's background, lifted
//! in Oklab as little as it takes to read on the stage (W/player/palette.rs `teaser`,
//! W/player/oklab.rs).

use atuin_wrapped_film::wire::Rgb;

/// The least WCAG contrast between the stage and the prompt.
const TEASER_CONTRAST: f64 = 3.0;
/// How far the shine takes the prompt's colour toward white, in sRGB.
const TEASER_SHINE_LIFT: f64 = 0.5;
/// How far past 0 or 1 a linear channel can be and still count as inside sRGB: the matrices'
/// rounding.
const GAMUT_SLACK: f64 = 1e-6;
/// Halvings of a search: twenty take it well below one step of an sRGB channel.
const SEARCH_STEPS: u32 = 20;

const TO_LMS: [[f64; 3]; 3] = [
    [0.412_221_470_8, 0.536_332_536_3, 0.051_445_992_9],
    [0.211_903_498_2, 0.680_699_545_1, 0.107_396_956_6],
    [0.088_302_461_9, 0.281_718_837_6, 0.629_978_700_5],
];
const TO_LAB: [[f64; 3]; 3] = [
    [0.210_454_255_3, 0.793_617_785_0, -0.004_072_046_8],
    [1.977_998_495_1, -2.428_592_205_0, 0.450_593_709_9],
    [0.025_904_037_1, 0.782_771_766_2, -0.808_675_766_0],
];
const FROM_LAB: [[f64; 3]; 3] = [
    [1.0, 0.396_337_777_4, 0.215_803_757_3],
    [1.0, -0.105_561_345_8, -0.063_854_172_8],
    [1.0, -0.089_484_177_5, -1.291_485_548_0],
];
const FROM_LMS: [[f64; 3]; 3] = [
    [4.076_741_662_1, -3.307_711_591_3, 0.230_969_929_2],
    [-1.268_438_004_6, 2.609_757_401_1, -0.341_319_396_5],
    [-0.004_196_086_3, -0.703_418_614_7, 1.707_614_701_0],
];

/// A prompt's colour on `stage` leading to a flood of `background`, and its colour under the
/// shine.
pub(crate) fn teaser(background: Rgb, stage: Rgb) -> (Rgb, Rgb) {
    let reads = |rgb: [u8; 3]| contrast(rgb, stage.0) >= TEASER_CONTRAST;
    let text = lighten_until(background.0, reads);
    let shine = text.map(|c| {
        let lifted = f64::from(c) + (255.0 - f64::from(c)) * TEASER_SHINE_LIFT;
        encode_byte(lifted / 255.0)
    });
    (Rgb(text), Rgb(shine))
}

/// The WCAG contrast ratio of two sRGB colours, 1 to 21.
fn contrast(a: [u8; 3], b: [u8; 3]) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn luminance(rgb: [u8; 3]) -> f64 {
    let [r, g, b] = rgb.map(linear);
    0.0722f64.mul_add(b, 0.2126f64.mul_add(r, 0.7152 * g))
}

/// `rgb` lightened in Oklab as little as it takes to meet `condition`, keeping its hue and as
/// much chroma as sRGB shows; white if nothing lighter does.
fn lighten_until(rgb: [u8; 3], condition: impl Fn([u8; 3]) -> bool) -> [u8; 3] {
    if condition(rgb) {
        return rgb;
    }
    let [lightness, a, b] = product(&TO_LAB, product(&TO_LMS, rgb.map(linear)).map(f64::cbrt));
    let at = |lightness: f64| to_srgb([lightness, a, b]);
    at(bisect(lightness, 1.0, |lightness| condition(at(lightness))))
}

/// The sRGB colour with `lab`'s lightness and hue, and as much of its chroma as sRGB shows.
fn to_srgb([lightness, a, b]: [f64; 3]) -> [u8; 3] {
    let lightness = lightness.clamp(0.0, 1.0);
    let with_chroma = |share: f64| [lightness, a * share, b * share];
    let shown = if in_gamut(with_chroma(1.0)) {
        with_chroma(1.0)
    } else {
        // The grey of any lightness is inside sRGB.
        with_chroma(bisect(1.0, 0.0, |share| in_gamut(with_chroma(share))))
    };
    linear_srgb(shown).map(encode_byte_linear)
}

fn in_gamut(lab: [f64; 3]) -> bool {
    let inside = -GAMUT_SLACK..=1.0 + GAMUT_SLACK;
    linear_srgb(lab).iter().all(|channel| inside.contains(channel))
}

fn linear_srgb(lab: [f64; 3]) -> [f64; 3] {
    product(&FROM_LMS, product(&FROM_LAB, lab).map(|root| root.powi(3)))
}

/// A value between `fails` and `passes` close to where `test` starts to pass, passing if
/// `passes` does.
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

fn product(matrix: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    matrix.map(|row| row[0].mul_add(v[0], row[1].mul_add(v[1], row[2] * v[2])))
}

fn linear(channel: u8) -> f64 {
    let c = f64::from(channel) / 255.0;
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// The sRGB byte of `linear` light, clamped to 0 to 1.
fn encode_byte_linear(linear: f64) -> u8 {
    let linear = linear.clamp(0.0, 1.0);
    let c = if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055f64.mul_add(linear.powf(1.0 / 2.4), -0.055)
    };
    encode_byte(c)
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to 0..=255 first"
)]
fn encode_byte(c: f64) -> u8 {
    (c.clamp(0.0, 1.0) * 255.0).round() as u8
}
