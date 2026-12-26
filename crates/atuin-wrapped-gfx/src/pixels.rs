//! Frames as the encoders take them, and opaque colours.

use crate::size::PixelSize;

/// An opaque colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {}

/// An opaque RGBA8 frame: `rgba.len() == size.rgba_len()`.
#[derive(Debug, Clone, Copy)]
pub struct Pixels<'a> {
    size: PixelSize,
    rgba: &'a [u8],
}

impl<'a> Pixels<'a> {
    /// `None` when the length doesn't match the size.
    #[must_use]
    pub const fn new(size: PixelSize, rgba: &'a [u8]) -> Option<Self> {
        if rgba.len() != size.rgba_len() {
            return None;
        }
        Some(Self { size, rgba })
    }

    #[must_use]
    pub const fn size(self) -> PixelSize {
        self.size
    }

    #[must_use]
    pub const fn rgba(self) -> &'a [u8] {
        self.rgba
    }
}
