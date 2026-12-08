//! The start-up self-test: one small solid frame whose corners must be the CPU's sRGB encoding
//! (design 04 §4.2).

use bytemuck::Zeroable;

use super::{GpuError, Renderer};
use crate::pixels::Pixels;
use crate::size::PixelSize;
use crate::spec::{FrameSpec, Globals, Layer, Transition};

pub(super) const SELFTEST_SIZE: u16 = 64;
/// Per channel, in 8-bit steps: the GPU's sRGB encode rounds differently from the CPU.
pub(super) const SELFTEST_TOLERANCE: u8 = 4;
/// The background, in linear light.
pub(super) const SELFTEST_LINEAR: [f32; 3] = [0.2, 0.4, 0.6];

/// Renders the self-test frame and compares its four corners with `want`.
///
/// # Errors
/// `Failed` when the render fails, `SelfTest` with the first corner off by more than
/// [`SELFTEST_TOLERANCE`].
pub(super) fn run(renderer: &mut Renderer, want: [u8; 4]) -> Result<(), GpuError> {
    let size = PixelSize::new(SELFTEST_SIZE, SELFTEST_SIZE)
        .map_err(|err| GpuError::Failed(err.to_string()))?;
    let pixels = renderer
        .render(&solid(size, SELFTEST_LINEAR), size)
        .map_err(|err| GpuError::Failed(format!("the self-test: {err}")))?;
    let off = corners(pixels).into_iter().find(|&got| !close(got, want));
    off.map_or(Ok(()), |got| Err(GpuError::SelfTest { got, want }))
}

/// [`SELFTEST_LINEAR`] encoded to sRGB bytes, opaque.
pub(super) fn want() -> [u8; 4] {
    let [r, g, b] = SELFTEST_LINEAR.map(encode);
    [r, g, b, u8::MAX]
}

/// A frame of nothing but a stage of `linear`.
pub(super) fn solid(size: PixelSize, linear: [f32; 3]) -> FrameSpec {
    let (width, height) = (f32::from(size.width().get()), f32::from(size.height().get()));
    let [r, g, b] = linear;
    let globals = Globals {
        size_time: [width, height, 0.0, 0.0],
        cell: [8.0, 16.0, width / 8.0, height / 16.0],
        stage: [r, g, b, 0.0],
        transition: [Transition::None.id() as f32, 0.0, 0.0, 0.0],
        ..Globals::zeroed()
    };
    FrameSpec {
        globals,
        current: Layer::default(),
        leaving: None,
    }
}

fn corners(pixels: Pixels<'_>) -> [[u8; 4]; 4] {
    let width = usize::from(pixels.size().width().get());
    let height = usize::from(pixels.size().height().get());
    let at = |x: usize, y: usize| {
        let start = (y * width + x) * 4;
        pixels
            .rgba()
            .get(start..start + 4)
            .and_then(|texel| <[u8; 4]>::try_from(texel).ok())
            .unwrap_or_default()
    };
    [at(0, 0), at(width - 1, 0), at(0, height - 1), at(width - 1, height - 1)]
}

fn close(got: [u8; 4], want: [u8; 4]) -> bool {
    got.into_iter().zip(want).all(|(got, want)| got.abs_diff(want) <= SELFTEST_TOLERANCE)
}

/// One linear channel as an sRGB byte.
fn encode(linear: f32) -> u8 {
    let srgb = linear_to_srgb(linear.clamp(0.0, 1.0));
    u8::try_from(crate::num::round_u16(f64::from(srgb * 255.0))).unwrap_or(u8::MAX)
}

/// The sRGB transfer function, as the output target encodes.
fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}
