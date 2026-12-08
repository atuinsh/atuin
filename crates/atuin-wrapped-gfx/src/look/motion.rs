//! Easing primitives, pure in their parameters: every one clamps its input to 0..1.

use std::f32::consts::PI;

/// `clamp((t - start) / len, 0, 1)`; with `len <= 0`, 1 from `start` on and 0 before.
pub(crate) fn progress(t: f32, start: f32, len: f32) -> f32 {
    if len <= 0.0 {
        return if t >= start {
            1.0
        } else {
            0.0
        };
    }
    ((t - start) / len).clamp(0.0, 1.0)
}

pub(crate) const fn linear(x: f32) -> f32 {
    x.clamp(0.0, 1.0)
}

/// Taylor's land and coalesce.
pub(crate) fn out_quad(x: f32) -> f32 {
    1.0 - (1.0 - linear(x)).powi(2)
}

/// Taylor's flood sweep.
pub(crate) fn in_out_sine(x: f32) -> f32 {
    -((PI * linear(x)).cos() - 1.0) / 2.0
}

pub(crate) fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// A hash of `seed` in 0..1, the same on every run: where a mark's own moment falls.
pub(crate) fn unit_hash(seed: u32) -> f32 {
    let mut x = seed.wrapping_mul(0x2c1b_3c6d) ^ 0x297a_2d39;
    x ^= x >> 15;
    x = x.wrapping_mul(0x297a_2d39);
    x ^= x >> 13;
    (x >> 8) as f32 / (1 << 24) as f32
}
