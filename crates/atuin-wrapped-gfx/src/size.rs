//! Sizes in pixels and in terminal cells.

use std::num::{NonZeroU8, NonZeroU16};

/// A width and height in pixels, each 1 to 8192. `Display` gives `1920x1080`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, derive_more::Display)]
#[display("{width}x{height}")]
pub struct PixelSize {
    width: NonZeroU16,
    height: NonZeroU16,
}

impl PixelSize {
    /// The largest side: vello sizes are `u16`, and kitty refuses sides over 10000 px.
    pub const MAX_SIDE: u16 = 8192;

    /// # Errors
    /// [`SizeError`] when a side is 0 or above 8192.
    pub const fn new(width: u16, height: u16) -> Result<Self, SizeError> {
        let error = SizeError { width, height };
        if width > Self::MAX_SIDE || height > Self::MAX_SIDE {
            return Err(error);
        }
        let (Some(w), Some(h)) = (NonZeroU16::new(width), NonZeroU16::new(height)) else {
            return Err(error);
        };
        Ok(Self {
            width: w,
            height: h,
        })
    }

    #[must_use]
    pub const fn width(self) -> NonZeroU16 {
        self.width
    }

    #[must_use]
    pub const fn height(self) -> NonZeroU16 {
        self.height
    }

    /// The byte length of an RGBA8 frame of this size.
    #[must_use]
    pub const fn rgba_len(self) -> usize {
        self.width.get() as usize * self.height.get() as usize * 4
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{width}x{height} px is outside 1..=8192 per side")]
pub struct SizeError {
    pub width: u16,
    pub height: u16,
}

/// A terminal's size in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grid {
    pub cols: NonZeroU16,
    pub rows: NonZeroU16,
}

/// One cell's size in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellSize {
    pub width: NonZeroU16,
    pub height: NonZeroU16,
}

/// Device pixels per reported pixel: 1 everywhere except iTerm2 on a Retina display (2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelScale(NonZeroU8);

impl PixelScale {
    pub const ONE: Self = Self(NonZeroU8::MIN);

    /// iTerm2's reported backing scale, rounded and clamped to 1..=3; NaN gives 1.
    #[must_use]
    pub fn from_reported(scale: f32) -> Self {
        let rounded = crate::num::round_u16(f64::from(scale).clamp(1.0, 3.0));
        u8::try_from(rounded).ok().and_then(NonZeroU8::new).map_or(Self::ONE, Self)
    }

    #[must_use]
    pub const fn get(self) -> NonZeroU8 {
        self.0
    }
}

/// Where a frame goes on screen: its top-left cell, 1-based, and the cells it covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameBox {
    pub row: NonZeroU16,
    pub col: NonZeroU16,
    pub cells: Grid,
}
