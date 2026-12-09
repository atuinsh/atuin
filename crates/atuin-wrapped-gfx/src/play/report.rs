//! What playback reports when it ends (03-api.md §3.5, 08-pacing.md §8.8).

use std::fmt;
use std::time::Duration;

use super::Fps;
use crate::sixel::Dither;
use crate::term::{Caps, KittyMedium};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    /// A key at the end of the last screen.
    Finished,
    /// q, Esc or Ctrl-\.
    Quit,
    /// Ctrl-C.
    Interrupted,
    /// The parent sent `stop`, or went away.
    Stopped,
    TimeLimit,
    Signal(Signal),
    TerminalGone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Interrupt,
    Terminate,
    Quit,
    Hangup,
}

/// What happened during playback: enough to judge whether it worked.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Report {
    pub caps: Caps,
    pub elapsed: Duration,
    /// Probe start to the answer of the first frame on screen.
    pub first_frame: Duration,
    /// Ticks whose display list changed.
    pub ticks_changed: u64,
    pub frames_sent: u64,
    /// Changed ticks with no room.
    pub ticks_skipped: u64,
    pub ticks_unchanged: u64,
    /// Submit to answer: p50, p95, max.
    pub fence_latency: Latency,
    /// First byte to last byte.
    pub write_time: Latency,
    /// One `Film::render`, readback included.
    pub render_time: Latency,
    pub fence_timeouts: u32,
    pub abandoned_frames: u32,
    /// DA1 answers with nothing outstanding.
    pub stray_answers: u32,
    pub quality_steps: Vec<QualityStep>,
    /// The rate playback ended at: the last rung's, at most `PlayOptions::fps`.
    pub fps: Fps,
    /// `Some` only with `Acks::All`.
    pub kitty_oks: Option<u64>,
    pub kitty_errors: Vec<KittyReply>,
    pub medium_changes: Vec<MediumChange>,
    /// Per scene: frames sent, achieved fps.
    pub scenes: Vec<SceneReport>,
    /// One per sent frame (08-pacing.md §8.8).
    pub frames: Vec<FrameTiming>,
}

impl Report {
    /// A report with nothing counted yet, playing at `fps`.
    pub(crate) const fn new(caps: Caps, fps: Fps) -> Self {
        Self {
            caps,
            elapsed: Duration::ZERO,
            first_frame: Duration::ZERO,
            ticks_changed: 0,
            frames_sent: 0,
            ticks_skipped: 0,
            ticks_unchanged: 0,
            fence_latency: Latency::ZERO,
            write_time: Latency::ZERO,
            render_time: Latency::ZERO,
            fence_timeouts: 0,
            abandoned_frames: 0,
            stray_answers: 0,
            quality_steps: Vec::new(),
            fps,
            kitty_oks: None,
            kitty_errors: Vec::new(),
            medium_changes: Vec::new(),
            scenes: Vec::new(),
            frames: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Latency {
    pub p50: Duration,
    pub p95: Duration,
    pub max: Duration,
}

impl Latency {
    /// Nothing measured.
    const ZERO: Self = Self {
        p50: Duration::ZERO,
        p95: Duration::ZERO,
        max: Duration::ZERO,
    };
}

/// `p50 3.1ms p95 5.2ms max 9.0ms`.
impl fmt::Display for Latency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "p50 {:.1?} p95 {:.1?} max {:.1?}", self.p50, self.p95, self.max)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualityStep {
    pub at: Duration,
    pub from: Rung,
    pub to: Rung,
    pub why: StepReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rung {
    pub pixels: u32,
    pub dither: Dither,
    pub fps: Fps,
    /// Ambient motion stops once a hold settles.
    pub still: bool,
}

/// `2304000 px at 60 fps`, then the dither when there is any and `still` on the still rung.
impl fmt::Display for Rung {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} px at {} fps", self.pixels, self.fps.get())?;
        match self.dither {
            Dither::Off => {}
            Dither::Half | Dither::Full => write!(f, ", dither {:?}", self.dither)?,
        }
        if self.still {
            f.write_str(", still")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepReason {
    Skips,
    Latency,
    /// `Film::render` averaged over half the frame interval (design 09 §9.4).
    RenderTime,
    KittyError,
    TooLarge,
    Headroom,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KittyReply {
    pub image: u32,
    pub code: String,
    pub message: String,
}

impl fmt::Display for KittyReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "i={}: {}: {}", self.image, self.code, self.message)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediumChange {
    pub at: Duration,
    pub from: KittyMedium,
    pub to: KittyMedium,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneReport {
    /// The scene's name.
    pub scene: String,
    pub frames_sent: u32,
    pub ticks_changed: u32,
    pub played: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameTiming {
    pub frame: u32,
    pub bytes: u32,
    pub submitted: Duration,
    pub write_start: Duration,
    pub write_end: Duration,
    /// `None`: abandoned or clock-paced.
    pub answered: Option<Duration>,
}
