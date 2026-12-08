//! Checked conversions between float pixel math and integer sizes.

/// `v` rounded half away from zero and clamped to `0..=u16::MAX`; NaN gives 0.
#[must_use]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to the target's range first"
)]
pub fn round_u16(v: f64) -> u16 {
    if v.is_nan() {
        return 0;
    }
    v.round().clamp(0.0, f64::from(u16::MAX)) as u16
}

/// `v` rounded toward negative infinity and clamped to `0..=u32::MAX`; NaN gives 0.
#[must_use]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to the target's range first"
)]
pub fn floor_u32(v: f64) -> u32 {
    if v.is_nan() {
        return 0;
    }
    v.floor().clamp(0.0, f64::from(u32::MAX)) as u32
}

/// `v` as `usize`, saturating (for indexing with a `u32` on 16-bit targets).
#[must_use]
pub fn usize_from(v: u32) -> usize {
    usize::try_from(v).unwrap_or(usize::MAX)
}
