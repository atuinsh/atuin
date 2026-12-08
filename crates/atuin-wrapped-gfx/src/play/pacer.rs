//! The pacer: when to render, what fits in flight, and the quality ladder (08-pacing.md §8.1-§8.7).
//!
//! Pure: every decision takes `Instant`s as arguments, so tests run on a fake clock. The tick
//! grid runs at the rung's frame rate and never bursts after a late wake; `depth` bounds the
//! frames in flight; the governor moves along one ladder per backend from skip events and the
//! cost of answered frames and the time `Film::render` takes. The governor's constants are
//! judgement calls (08 §8.7, design 09 §9.4) that the timing log tunes.

use std::collections::VecDeque;
use std::num::{NonZeroU8, NonZeroU32};
use std::time::{Duration, Instant};

use super::fence::Done;
use super::report::{Rung, StepReason};
use super::{Fps, MIN_FPS};
use crate::gpu::MAX_TEXTURE_DIMENSION;
use crate::look::AmbientRate;
use crate::sixel::Dither;
use crate::term::{Backend, FenceKind, KittyMedium, Route, Transient, Zlib};

/// Changed ticks the skip window covers.
const SKIP_WINDOW_TICKS: usize = 30;
/// Skip events within the window that step down: one stall is one event, three is a trend.
const SKIP_EVENTS_TO_STEP_DOWN: usize = 3;
/// EWMA weight of the newest frame's cost: about the last 5 frames dominate.
const COST_ALPHA: f64 = 0.2;
/// Cost average above this share of `interval * depth` is falling behind the tick grid.
const COST_OVER_SHARE: f64 = 0.9;
/// Answered frames in a row over that share that step down: half a second at 30 fps.
const COST_OVER_FRAMES: u32 = 15;
/// EWMA weight of the newest render time (design 09 §9.4).
const RENDER_ALPHA: f64 = 0.2;
/// Render average above this share of `interval` leaves too little for the encoder and the
/// terminal; render cost scales with pixels, so the next rung down is the answer.
const RENDER_OVER_SHARE: f64 = 0.5;
/// Rendered frames in a row over that share that step down.
const RENDER_OVER_FRAMES: u32 = 15;
/// Cost average under this share of `interval` leaves room for the next rung's bigger frames.
const HEADROOM_SHARE: f64 = 0.4;
/// Changed ticks in a row without a skip event before stepping up: 3 s at 30 fps.
const CLEAN_TICKS_TO_STEP_UP: u32 = 90;
/// No step up this soon after a step down, so a borderline rung isn't retried at once.
const STEP_UP_AFTER_DOWN: Duration = Duration::from_secs(5);
/// Step-downs from one rung that make it the ceiling: stops oscillating near the edge.
const DOWNS_FOR_CEILING: u8 = 2;
/// Our side's share of the interval at the session's kitty box. The timed frame is the film's
/// opening, and the film's busy frames cost about 1.5 times the median at native size (5.9 ms
/// p95, 4.0 ms p50 at 3800x2032 on an M5 Pro), so this leaves room for them and the terminal.
const BOX_SHARE: f64 = 0.4;
/// The rate a kitty box is sized for: a GPU too slow for the window at a faster rung drops to
/// this rate, as the governor would anyway, before the box shrinks.
const BOX_FPS: Fps = Fps::THIRTY;
/// Bytes a sixel frame through tmux may have: tmux drops DCS strings over 1 MiB silently.
pub const TMUX_DCS_MAX_BYTES: usize = 1_000_000;
/// Frames in flight off a remote route: the terminal parses frame n+1 while it reads n.
const LOCAL_DEPTH: NonZeroU32 = NonZeroU32::MIN.saturating_add(1);
/// The deepest remote pipeline: more only adds latency to keys (detect.md §6.5).
const MAX_REMOTE_DEPTH: u32 = 4;

const SIXTY: Fps = Fps::SIXTY;
const TWENTY: Fps = Fps(NonZeroU8::MIN.saturating_add(19));
const FIFTEEN: Fps = Fps(NonZeroU8::MIN.saturating_add(14));

const fn rung(pixels: u32, dither: Dither, fps: Fps) -> Rung {
    Rung {
        pixels,
        dither,
        fps,
        still: false,
    }
}

const fn still(pixels: u32, dither: Dither) -> Rung {
    Rung {
        pixels,
        dither,
        fps: FIFTEEN,
        still: true,
    }
}

/// The largest frame the renderer draws: `geometry::place` gives a kitty box the window's own
/// pixels, up to [`MAX_TEXTURE_DIMENSION`] a side.
const NATIVE: u32 = MAX_TEXTURE_DIMENSION * MAX_TEXTURE_DIMENSION;

/// A kitty ladder: every rung draws `pixels`, so a step changes the frame rate only and the box
/// keeps its size for the session. A box that changed size would move the film's layout with it.
const fn kitty_rungs(pixels: u32) -> [Rung; 5] {
    [
        rung(pixels, Dither::Off, SIXTY),
        rung(pixels, Dither::Off, Fps::THIRTY),
        rung(pixels, Dither::Off, TWENTY),
        rung(pixels, Dither::Off, FIFTEEN),
        still(pixels, Dither::Off),
    ]
}

/// Kitty shared memory or temp files with `N=1`: the window's own pixels, which [`affordable`]
/// shrinks on a machine too slow for them.
const KITTY_NATIVE: [Rung; 5] = kitty_rungs(NATIVE);
/// Without `N=1`, kitty writes every frame to its disk cache (05-kitty.md §5.1).
const KITTY_DISK_CACHE: [Rung; 5] = kitty_rungs(1_024_000);
/// Kitty direct frames cross the tty as base64: kitty took 960x540 at 66 fps and 1280x720 at
/// 37.6 fps (05-kitty.md §5.1).
const KITTY_DIRECT_LOCAL: [Rung; 5] = kitty_rungs(518_400);
const KITTY_DIRECT_REMOTE: [Rung; 5] = kitty_rungs(230_400);

const SIXEL: [Rung; 9] = [
    rung(1_024_000, Dither::Full, Fps::THIRTY),
    rung(614_400, Dither::Full, Fps::THIRTY),
    rung(614_400, Dither::Half, Fps::THIRTY),
    rung(614_400, Dither::Off, Fps::THIRTY),
    rung(345_600, Dither::Off, Fps::THIRTY),
    rung(204_800, Dither::Off, Fps::THIRTY),
    rung(204_800, Dither::Off, TWENTY),
    rung(204_800, Dither::Off, FIFTEEN),
    still(204_800, Dither::Off),
];

/// One backend's rungs, best first, with the route's start rung and the best rung allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ladder {
    rungs: &'static [Rung],
    start: usize,
    cap: usize,
}

impl Ladder {
    /// The ladder for `backend` on `route` with `fence` (08-pacing.md §8.6, design 09 §9.2).
    ///
    /// Kitty plays at 60 fps only from shared memory on a local route with DA1 fences, else at
    /// 30, and never climbs above its start. Kitty direct gets a 230,400 px box whenever the
    /// route is not local, zlib or not, since a remote link without zlib carries even more bytes.
    #[must_use]
    pub const fn new(backend: &Backend, route: Route, fence: FenceKind) -> Self {
        let local = matches!(route, Route::Local);
        let shm_60 = local && matches!(fence, FenceKind::Da1);
        let (rungs, start, cap): (&'static [Rung], usize, usize) = match backend {
            Backend::Kitty {
                medium: KittyMedium::SharedMemory,
                transient: Transient::Supported,
                ..
            } if shm_60 => (&KITTY_NATIVE, 0, 0),
            Backend::Kitty {
                medium: KittyMedium::SharedMemory,
                transient: Transient::Unsupported,
                ..
            } if shm_60 => (&KITTY_DISK_CACHE, 0, 0),
            Backend::Kitty {
                medium: KittyMedium::SharedMemory | KittyMedium::TempFile,
                transient: Transient::Supported,
                ..
            } => (&KITTY_NATIVE, 1, 1),
            Backend::Kitty {
                medium: KittyMedium::SharedMemory | KittyMedium::TempFile,
                transient: Transient::Unsupported,
                ..
            } => (&KITTY_DISK_CACHE, 1, 1),
            Backend::Kitty {
                medium: KittyMedium::Direct { .. },
                ..
            } if local => (&KITTY_DIRECT_LOCAL, 1, 1),
            Backend::Kitty {
                medium: KittyMedium::Direct { .. },
                ..
            } => (&KITTY_DIRECT_REMOTE, 1, 1),
            Backend::Sixel { .. } if local => (&SIXEL, 1, 0),
            Backend::Sixel { .. } => (&SIXEL, 4, 0),
        };
        Self { rungs, start, cap }
    }

    /// The rung playback starts at.
    #[must_use]
    pub const fn start(self) -> Rung {
        // `new` only picks indices of its own ladder.
        self.rungs[self.start]
    }

    /// The best rung the governor may step up to.
    #[must_use]
    pub const fn cap(self) -> Rung {
        self.rungs[self.cap]
    }
}

/// `clamp(ceil(round_trip / interval) + 1, 1, 4)` off a remote DA1 route, else 2
/// (08-pacing.md §8.3).
#[must_use]
pub fn depth(
    route: Route,
    fence: FenceKind,
    round_trip: Duration,
    interval: Duration,
) -> NonZeroU32 {
    if !matches!((route, fence), (Route::Remote, FenceKind::Da1)) {
        return LOCAL_DEPTH;
    }
    let trips = round_trip.as_micros().div_ceil(interval.as_micros().max(1));
    let depth = u32::try_from(trips.saturating_add(1)).unwrap_or(u32::MAX);
    NonZeroU32::new(depth.clamp(1, MAX_REMOTE_DEPTH)).unwrap_or(NonZeroU32::MIN)
}

/// How often ambient motion moves in a hold (design 09 §9.3). `backend` carries the medium in
/// use, which a medium change moves.
#[must_use]
pub(crate) const fn ambient_for(backend: &Backend, route: Route) -> AmbientRate {
    match backend {
        Backend::Sixel { .. }
        | Backend::Kitty {
            medium: KittyMedium::Direct { zlib: Zlib::On },
            ..
        } => AmbientRate::Fps2,
        Backend::Kitty {
            medium: KittyMedium::SharedMemory,
            ..
        } if matches!(route, Route::Local) => AmbientRate::Fps30,
        Backend::Kitty {
            medium:
                KittyMedium::SharedMemory
                | KittyMedium::TempFile
                | KittyMedium::Direct { zlib: Zlib::Off },
            ..
        } => AmbientRate::Fps10,
    }
}

/// Whether a sixel frame of `bytes` is too large to pass through tmux.
#[must_use]
pub const fn too_large_for_tmux(bytes: usize) -> bool {
    bytes > TMUX_DCS_MAX_BYTES
}

/// Frames the first-frames check times. The first answered frame isn't one: it also pays for
/// the terminal's setup.
const TRIAL_FRAMES: usize = 8;
/// Frames after which a terminal under half [`MIN_FPS`] fails at once, so a crawling one hands
/// over to the cell film well inside the parent's wait for the first frame.
const TRIAL_EARLY_FRAMES: usize = 3;

/// Times the terminal over the film's first frames, to tell whether it keeps [`MIN_FPS`].
///
/// A frame's time is the terminal's alone: from its submit or the previous frame's answer,
/// whichever is later, to its own answer, or to when we gave up on one it never answered. Neither
/// frames waiting in flight nor a film that holds still count against the terminal; the pace is
/// the frames over their total time, so one long wait isn't outvoted by quick ones.
#[derive(Debug, Clone, Default)]
pub struct Trial {
    last_answer: Option<Instant>,
    times: Vec<Duration>,
}

/// What the first frames showed, with the terminal's pace over them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TrialVerdict {
    Pending,
    Pass {
        fps: f64,
    },
    Fail {
        fps: f64,
    },
}

impl Trial {
    /// A frame submitted at `submitted` and answered, or given up on, at `answered`, in submit
    /// order.
    pub fn on_answer(&mut self, submitted: Instant, answered: Instant) -> TrialVerdict {
        let Some(last) = self.last_answer.replace(answered) else {
            return TrialVerdict::Pending;
        };
        self.times.push(answered.saturating_duration_since(submitted.max(last)));
        let fps = self.pace();
        match self.times.len() {
            n if n >= TRIAL_FRAMES => verdict(fps),
            n if n >= TRIAL_EARLY_FRAMES && fps < MIN_FPS / 2.0 => TrialVerdict::Fail { fps },
            _ => TrialVerdict::Pending,
        }
    }

    /// The verdict at `now` for a film that ran out of time to time more frames, counting the
    /// oldest unanswered frame, submitted at `waiting`, as taking until `now`; none timed passes.
    pub fn expire(&mut self, now: Instant, waiting: Option<Instant>) -> TrialVerdict {
        if let Some(submitted) = waiting {
            let since = self.last_answer.map_or(submitted, |last| submitted.max(last));
            self.times.push(now.saturating_duration_since(since));
        }
        verdict(self.pace())
    }

    /// Frames per second over the frames timed; infinite before any.
    fn pace(&self) -> f64 {
        let total: Duration = self.times.iter().sum();
        if total.is_zero() {
            return f64::INFINITY;
        }
        self.times.len() as f64 / total.as_secs_f64()
    }
}

fn verdict(fps: f64) -> TrialVerdict {
    if fps >= MIN_FPS {
        TrialVerdict::Pass { fps }
    } else {
        TrialVerdict::Fail { fps }
    }
}

/// What an answered frame cost: the larger of its fence latency (from submit) and its write
/// time, since a blocking write only returns once the terminal has read most of the frame.
#[must_use]
pub fn cost(done: &Done) -> Option<Duration> {
    let latency = done.answered?.saturating_duration_since(done.submitted);
    let write = done
        .write_end
        .map_or(Duration::ZERO, |end| end.saturating_duration_since(done.write_start));
    Some(latency.max(write))
}

/// The pixels a kitty frame may have on our side, from one of `pixels` that took `took`: as many
/// as fit [`BOX_SHARE`] of `interval`, or of [`BOX_FPS`]'s if that is longer, taking the cost to
/// grow with the pixels. Not capped at `pixels`, so a window that grows gets a bigger box.
#[must_use]
pub fn affordable(pixels: u32, took: Duration, interval: Duration) -> u32 {
    let allowed = BOX_SHARE * interval.max(BOX_FPS.interval()).as_secs_f64();
    let took = took.as_secs_f64();
    if took <= 0.0 {
        return u32::MAX;
    }
    crate::num::floor_u32(f64::from(pixels) * allowed / took)
}

/// A tick that is due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Due {
    /// Ticks that came due before it during a late wake; only the latest runs.
    pub missed: u32,
}

/// Whether a changed tick may draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Room {
    Draw,
    /// `in_flight >= depth`: nothing drawn, and a frame is owed.
    Skip,
}

/// A move along the ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step {
    pub from: Rung,
    pub to: Rung,
    pub why: StepReason,
}

/// What the pacer needs to know about the session.
#[derive(Debug, Clone, Copy)]
pub struct PaceSetup {
    pub route: Route,
    pub fence: FenceKind,
    pub round_trip: Duration,
    /// `PlayOptions::fps`: no rung plays faster.
    pub max_fps: Fps,
    pub ladder: Ladder,
}

/// The tick grid, frames in flight and the governor.
#[derive(Debug, Clone)]
pub struct Pacer {
    setup: PaceSetup,
    next_due: Instant,
    owed: bool,
    governor: Governor,
}

impl Pacer {
    /// The first tick is due at `now`.
    #[must_use]
    pub fn new(setup: PaceSetup, now: Instant) -> Self {
        Self {
            setup,
            next_due: now,
            owed: false,
            governor: Governor::new(setup.ladder),
        }
    }

    #[must_use]
    pub const fn rung(&self) -> Rung {
        self.governor.rung()
    }

    #[must_use]
    pub const fn ladder(&self) -> Ladder {
        self.setup.ladder
    }

    /// How often ambient motion moves on `backend` at this rung: never once a hold settles, on
    /// the still rung.
    #[must_use]
    pub const fn ambient(&self, backend: &Backend) -> AmbientRate {
        if self.rung().still {
            return AmbientRate::Still;
        }
        ambient_for(backend, self.setup.route)
    }

    /// Moves to another ladder's start rung: the kitty medium changed family.
    pub fn set_ladder(&mut self, ladder: Ladder) {
        let frozen = self.governor.frozen;
        self.setup.ladder = ladder;
        self.governor = Governor::new(ladder);
        self.governor.frozen = frozen;
    }

    /// The slower of the rung's frame rate and `PlayOptions::fps`.
    #[must_use]
    pub const fn fps(&self) -> Fps {
        let rung = self.rung().fps;
        if rung.get().get() < self.setup.max_fps.get().get() {
            rung
        } else {
            self.setup.max_fps
        }
    }

    #[must_use]
    pub const fn interval(&self) -> Duration {
        self.fps().interval()
    }

    #[must_use]
    pub fn depth(&self) -> NonZeroU32 {
        depth(self.setup.route, self.setup.fence, self.setup.round_trip, self.interval())
    }

    #[must_use]
    pub const fn next_due(&self) -> Instant {
        self.next_due
    }

    /// The tick due at `now`, if any. A late wake runs only the latest due tick, and the grid
    /// stays on `start + k * interval`.
    pub fn tick(&mut self, now: Instant) -> Option<Due> {
        if now < self.next_due {
            return None;
        }
        let interval = self.interval();
        let late = now.duration_since(self.next_due).as_micros();
        let missed = late / interval.as_micros().max(1);
        let ticks = u32::try_from(missed.saturating_add(1)).unwrap_or(u32::MAX);
        self.next_due = self
            .next_due
            .checked_add(interval.saturating_mul(ticks))
            .unwrap_or_else(|| now.checked_add(interval).unwrap_or(now));
        Some(Due {
            missed: u32::try_from(missed).unwrap_or(u32::MAX),
        })
    }

    /// Moves the grid so the next tick is one interval after `now` (a key drew at once).
    pub fn restart(&mut self, now: Instant) {
        self.next_due = now.checked_add(self.interval()).unwrap_or(now);
    }

    /// A tick whose display list changed, after `missed` changed ticks that never ran.
    pub fn changed(&mut self, now: Instant, missed: u32, in_flight: u32) -> (Room, Option<Step>) {
        let interval = self.interval();
        let mut step = None;
        for _ in 0..missed.min(u32::try_from(SKIP_WINDOW_TICKS).unwrap_or(u32::MAX)) {
            step = step.or_else(|| self.governor.on_tick(now, Room::Skip, interval));
        }
        let room = if in_flight >= self.depth().get() {
            Room::Skip
        } else {
            Room::Draw
        };
        self.owed = room == Room::Skip;
        step = step.or_else(|| self.governor.on_tick(now, room, interval));
        (room, step)
    }

    /// An `Event::Answered`: whether the owed frame draws now instead of at the next tick.
    pub fn take_owed(&mut self, in_flight: u32) -> bool {
        if !self.owed || in_flight >= self.depth().get() {
            return false;
        }
        self.owed = false;
        true
    }

    /// An answered frame's cost: `max(fence latency, write time)`.
    pub fn on_cost(&mut self, now: Instant, cost: Duration) -> Option<Step> {
        let budget = self.interval().saturating_mul(self.depth().get());
        self.governor.on_cost(now, cost, budget)
    }

    /// The time one `Film::render` took.
    pub fn on_render(&mut self, now: Instant, took: Duration) -> Option<Step> {
        let budget = self.interval();
        self.governor.on_render(now, took, budget)
    }

    /// A kitty error on a direct frame.
    pub fn on_kitty_error(&mut self, now: Instant) -> Option<Step> {
        self.governor.step_down(now, StepReason::KittyError)
    }

    /// A sixel frame through tmux over [`TMUX_DCS_MAX_BYTES`].
    pub fn on_too_large(&mut self, now: Instant) -> Option<Step> {
        self.governor.step_down(now, StepReason::TooLarge)
    }

    /// Paused, stalled or suspended: skips and costs don't count.
    pub const fn set_frozen(&mut self, frozen: bool) {
        self.governor.frozen = frozen;
    }
}

/// Walks one ladder from skip events and frame costs (08-pacing.md §8.7).
#[derive(Debug, Clone)]
struct Governor {
    rungs: &'static [Rung],
    current: usize,
    /// The best rung allowed: the route's cap, then any rung stepped down from twice.
    ceiling: usize,
    /// Step-downs from each rung.
    downs: Vec<u8>,
    last_down: Option<Instant>,
    /// The last changed ticks, newest last: whether each started a skip event.
    window: VecDeque<bool>,
    in_skip_run: bool,
    clean_ticks: u32,
    /// EWMA of answered frames' cost, in microseconds.
    cost_us: Option<f64>,
    over_frames: u32,
    /// EWMA of render times, in microseconds.
    render_us: Option<f64>,
    render_over: u32,
    frozen: bool,
}

impl Governor {
    fn new(ladder: Ladder) -> Self {
        Self {
            rungs: ladder.rungs,
            current: ladder.start,
            ceiling: ladder.cap,
            downs: vec![0; ladder.rungs.len()],
            last_down: None,
            window: VecDeque::with_capacity(SKIP_WINDOW_TICKS),
            in_skip_run: false,
            clean_ticks: 0,
            cost_us: None,
            over_frames: 0,
            render_us: None,
            render_over: 0,
            frozen: false,
        }
    }

    const fn rung(&self) -> Rung {
        // `current` starts at a ladder's start rung and only moves to indices checked by `get`.
        self.rungs[self.current]
    }

    fn on_tick(&mut self, now: Instant, room: Room, interval: Duration) -> Option<Step> {
        if self.frozen {
            return None;
        }
        let skipped = room == Room::Skip;
        let event = skipped && !self.in_skip_run;
        self.in_skip_run = skipped;
        if self.window.len() == SKIP_WINDOW_TICKS {
            self.window.pop_front();
        }
        self.window.push_back(event);
        self.clean_ticks = if skipped {
            0
        } else {
            self.clean_ticks.saturating_add(1)
        };
        if self.window.iter().filter(|&&event| event).count() >= SKIP_EVENTS_TO_STEP_DOWN {
            return self.step_down(now, StepReason::Skips);
        }
        if self.has_headroom(now, interval) {
            return self.step_up();
        }
        None
    }

    fn has_headroom(&self, now: Instant, interval: Duration) -> bool {
        let rested = self
            .last_down
            .is_none_or(|down| now.saturating_duration_since(down) >= STEP_UP_AFTER_DOWN);
        let cheap =
            self.cost_us.is_some_and(|cost| cost < HEADROOM_SHARE * interval.as_micros() as f64);
        self.clean_ticks >= CLEAN_TICKS_TO_STEP_UP && cheap && rested && self.current > self.ceiling
    }

    fn on_cost(&mut self, now: Instant, cost: Duration, budget: Duration) -> Option<Step> {
        if self.frozen {
            return None;
        }
        let sample = cost.as_micros() as f64;
        let average = self
            .cost_us
            .map_or(sample, |average| COST_ALPHA * sample + (1.0 - COST_ALPHA) * average);
        self.cost_us = Some(average);
        self.over_frames = if average > COST_OVER_SHARE * budget.as_micros() as f64 {
            self.over_frames.saturating_add(1)
        } else {
            0
        };
        if self.over_frames >= COST_OVER_FRAMES {
            return self.step_down(now, StepReason::Latency);
        }
        None
    }

    /// Counts while frozen too: a render costs the same paused or not.
    fn on_render(&mut self, now: Instant, took: Duration, interval: Duration) -> Option<Step> {
        let sample = took.as_micros() as f64;
        let average = self
            .render_us
            .map_or(sample, |average| RENDER_ALPHA * sample + (1.0 - RENDER_ALPHA) * average);
        self.render_us = Some(average);
        self.render_over = if average > RENDER_OVER_SHARE * interval.as_micros() as f64 {
            self.render_over.saturating_add(1)
        } else {
            0
        };
        if self.render_over >= RENDER_OVER_FRAMES {
            return self.step_down(now, StepReason::RenderTime);
        }
        None
    }

    fn step_down(&mut self, now: Instant, why: StepReason) -> Option<Step> {
        let below = self.current.checked_add(1).filter(|&below| below < self.rungs.len())?;
        let from = self.rung();
        if let Some(downs) = self.downs.get_mut(self.current) {
            *downs = downs.saturating_add(1);
            if *downs >= DOWNS_FOR_CEILING {
                self.ceiling = self.ceiling.max(self.current);
            }
        }
        self.current = below;
        self.last_down = Some(now);
        self.start_over();
        Some(Step {
            from,
            to: self.rung(),
            why,
        })
    }

    fn step_up(&mut self) -> Option<Step> {
        let above = self.current.checked_sub(1).filter(|&above| above >= self.ceiling)?;
        let from = self.rung();
        self.current = above;
        self.start_over();
        Some(Step {
            from,
            to: self.rung(),
            why: StepReason::Headroom,
        })
    }

    /// After any step the skip window and the cost average start empty, so the same skips
    /// can't trigger a second step on the next tick.
    fn start_over(&mut self) {
        self.window.clear();
        self.in_skip_run = false;
        self.clean_ticks = 0;
        self.cost_us = None;
        self.over_frames = 0;
        self.render_us = None;
        self.render_over = 0;
    }
}
