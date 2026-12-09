//! Playback: the player loop, the frame slot, fences and pacing (08, 11).

#[cfg(unix)]
pub mod event;
#[cfg(unix)]
pub mod fence;
#[cfg(unix)]
mod pacer;
#[cfg(unix)]
pub(crate) mod palettes;
mod player;
pub mod report;
#[cfg(unix)]
pub mod slot;

use std::io;
use std::num::{NonZeroU8, NonZeroU32};
use std::time::{Duration, Instant};

#[cfg(unix)]
pub(crate) use self::pacer::ambient_for;
#[cfg(unix)]
pub(crate) use self::player::Played;
use self::report::KittyReply;
use crate::gpu::RenderError;
use crate::term::ThreadRole;
use crate::term::geometry::Unfit;

/// The slowest the film plays: a terminal that takes its first frames slower than this gets the
/// cell film instead.
pub const MIN_FPS: f64 = 24.0;

#[derive(Debug, Clone)]
pub struct PlayOptions {
    /// The fastest the film plays; the pacer's ladder may play slower (design 09 §9.1).
    pub fps: Fps,
    pub acks: Acks,
    pub blur: Blur,
    /// End by itself after this much wall time (scripted runs).
    pub stop_after: Option<Duration>,
    /// When the process started, for `started.ms`.
    pub spawned: Instant,
    /// Taylor's `strings.size_note`, shown while the window is too small.
    pub size_note: String,
    pub first_frames: FirstFrames,
}

/// What the player checks before the viewer sees the first frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FirstFrames {
    /// Playback ends before the viewer sees the film if the first frames come slower than
    /// [`MIN_FPS`], or if the frame wouldn't look right in the window.
    #[default]
    Checked,
    /// The film plays at any pace and in any frame.
    Unchecked,
}

impl PlayOptions {
    /// Up to 60 fps, kitty errors only, focus ignored, no time limit, first frames checked.
    #[must_use]
    pub const fn new(spawned: Instant, size_note: String) -> Self {
        Self {
            fps: Fps::SIXTY,
            acks: Acks::Errors,
            blur: Blur::Ignore,
            stop_after: None,
            spawned,
            size_note,
            first_frames: FirstFrames::Checked,
        }
    }
}

/// Frames per second, 1 to 60.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fps(NonZeroU8);

impl Fps {
    pub const THIRTY: Self = Self(NonZeroU8::MIN.saturating_add(29));
    pub const SIXTY: Self = Self(NonZeroU8::MIN.saturating_add(59));
    const MAX: u8 = 60;

    /// # Errors
    /// [`FpsError`] when `fps` is 0 or above 60.
    pub const fn new(fps: u8) -> Result<Self, FpsError> {
        match NonZeroU8::new(fps) {
            Some(fps) if fps.get() <= Self::MAX => Ok(Self(fps)),
            _ => Err(FpsError(fps)),
        }
    }

    /// `Duration::from_micros(1_000_000 / fps)`; never `from_secs_f64` (clippy.toml bans it).
    #[must_use]
    pub const fn interval(self) -> Duration {
        Duration::from_micros(1_000_000 / self.0.get() as u64)
    }

    #[must_use]
    pub const fn get(self) -> NonZeroU8 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{0} fps is outside 1..=60")]
pub struct FpsError(pub u8);

/// Which kitty replies to ask for. `All` makes every transmit and place answer `OK`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Acks {
    #[default]
    Errors,
    All,
}

/// What losing window focus does. `Pause` turns on focus reports (mode 1004).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Blur {
    #[default]
    Ignore,
    Pause,
}

#[derive(Debug, thiserror::Error)]
pub enum PlayError {
    #[error("failed to write a frame: {0}")]
    Write(#[source] io::Error),
    #[error("the terminal refused {count} frames in a row; last reply: {last}")]
    Refused {
        count: NonZeroU32,
        last: KittyReply,
    },
    #[error("the {role} thread panicked")]
    Panicked {
        role: ThreadRole,
    },
    #[error("another thread panicked, so playback stopped")]
    Interrupted,
    #[error("failed to start the {role} thread: {source}")]
    Spawn {
        role: ThreadRole,
        #[source]
        source: io::Error,
    },
    #[error("failed to render a frame: {0}")]
    Render(#[source] RenderError),
    #[error("the terminal took the first frames at {fps:.1} fps; the film needs {}", MIN_FPS)]
    TooSlow {
        fps: f64,
    },
    #[error(transparent)]
    Unfit(#[from] Unfit),
}
