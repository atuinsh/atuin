//! The player: the loop on the caller's thread (design 03 §3.5, D/08, D/11).
//!
//! `Session::play_film` starts the writer and the input thread, then sleeps in `recv_timeout`
//! until the next tick or event. Each tick asks the film for its spec at that instant; an equal
//! spec costs nothing, a full pipeline (`in_flight >= depth`) skips and owes a frame, anything
//! else is rendered, encoded and submitted. A key or a parent's message that moves the film draws
//! at once, replacing a frame the writer hasn't taken, so a keystroke in the game shows within one
//! render and one round trip.
//!
//! Full redraws (the first sixel frame, the first kitty frame in a box short of the window, resize,
//! recovery from a stall, resume, an area step) and the too-small notice are submitted as one
//! frame, the clear first. Submitting replaces a frame the writer hasn't taken yet: as a control
//! message the redraw would go out before that frame, and the stale frame, placed for the old
//! geometry, would be drawn over the new layout.
//!
//! An option with an action (design 08 §8.3) draws the pick and then nothing until the parent
//! reports: the parent may write to the same terminal (OSC 52), and bytes inside a half-written
//! kitty APC would be swallowed. `Parent::act` waits until every frame in flight is answered, at
//! most the fence timeout, and in any case until the writer is between jobs; the slot is lent to
//! the parent from then until its report, so the writer starts nothing but a suspend or the
//! teardown.
//!
//! The film's media clock stops while the window is too small, a fence stalls, the job is
//! suspended or, with `Blur::Pause`, the window lost focus; it runs again once none holds.
//!
//! Every exit drops `Running` before returning, so the terminal is restored first: the writer's
//! teardown and final fence, then the input thread, then the session's guards
//! (02-architecture.md §2.4).

use super::report::{EndReason, Report};
#[cfg(unix)]
use super::{Fps, PlayError, PlayOptions, event::EventChannel};
#[cfg(unix)]
use crate::film::{Film, Parent};
#[cfg(unix)]
use crate::size::PixelSize;
#[cfg(unix)]
use crate::term::Session;

/// How playback ended, with the film handed back for `ended`.
pub(crate) struct Played<F> {
    pub reason: EndReason,
    pub report: Report,
    pub film: F,
}

/// What playback starts at: the start rung's rate and render size.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Start {
    /// At most `PlayOptions::fps`.
    pub fps: Fps,
    /// `None` while the window is too small.
    pub render: Option<PixelSize>,
}

#[cfg(unix)]
impl Session {
    /// What playback with `options` starts at on this terminal, as [`Session::play_film`]
    /// starts it.
    pub(crate) fn start(&self, options: &PlayOptions) -> Start {
        unix::start(&self.live.caps, self.live.setup.fit, options.fps)
    }

    /// Plays `film` until it finishes, the viewer quits, the parent stops it or a signal ends
    /// it, then gives the terminal back.
    ///
    /// # Errors
    /// The terminal stopped taking writes, refused every way of sending a frame, a frame failed
    /// to render, or a thread panicked or couldn't start. The terminal is restored before any
    /// error returns.
    pub(crate) fn play_film<F: Film>(
        self,
        film: F,
        options: &PlayOptions,
        parent: &dyn Parent,
        events: EventChannel,
    ) -> Result<Played<F>, PlayError> {
        let running = unix::Running::start(self.live, events)?;
        let mut player = unix::Player::new(&running, film, options, parent);
        let result = player.run();
        let (report, film) = player.finish();
        drop(running);
        log_report(&report, &result);
        result.map(|reason| Played {
            reason,
            report,
            film,
        })
    }
}

/// The play report at info, as `--report` writes it, without the per-frame timings.
#[cfg(unix)]
fn log_report(report: &Report, result: &Result<EndReason, PlayError>) {
    tracing::info!(
        reason = result.as_ref().ok().map(tracing::field::debug),
        error = result.as_ref().err().map(tracing::field::display),
        elapsed = ?report.elapsed,
        first_frame = ?report.first_frame,
        fps = report.fps.get().get(),
        frames = report.frames_sent,
        changed = report.ticks_changed,
        skipped = report.ticks_skipped,
        unchanged = report.ticks_unchanged,
        fence = %report.fence_latency,
        write = %report.write_time,
        render = %report.render_time,
        fence_timeouts = report.fence_timeouts,
        abandoned = report.abandoned_frames,
        stray = report.stray_answers,
        steps = report.quality_steps.len(),
        kitty_errors = report.kitty_errors.len(),
        medium_changes = report.medium_changes.len(),
        "playback ended"
    );
}

#[cfg(unix)]
mod unix {
    use std::num::NonZeroU16;
    use std::os::fd::AsFd as _;
    use std::sync::{Arc, mpsc};
    use std::time::{Duration, Instant};

    use atuin_wrapped_film::wire::{ActionId, ToSidecar};
    use unicode_width::UnicodeWidthChar as _;

    use super::Start;
    use crate::film::{Film, FilmAction, FrameGeometry, Parent};
    use crate::kitty::{ImageIds, KittyConfig, KittyEncoder, ReplyAction};
    use crate::outgoing::{FrameNo, Outgoing, Segment};
    use crate::pixels::Rgb;
    use crate::play::event::{Event, EventChannel};
    use crate::play::fence::{Done, FenceLedger};
    use crate::play::pacer::{self, Ladder, PaceSetup, Pacer, Room, Step};
    use crate::play::palettes::Palettes;
    use crate::play::report::{
        EndReason, FrameTiming, KittyReply, Latency, MediumChange, QualityStep, Report, SceneReport,
    };
    use crate::play::slot::{Control, Slot};
    use crate::play::{Acks, Blur, FirstFrames, Fps, PlayError, PlayOptions};
    use crate::sixel::{self, SixelEncoder};
    use crate::size::{CellSize, FrameBox, Grid, PixelScale};
    use crate::term::geometry::{self, Fit, Placement, Unfit};
    use crate::term::input::InputHandle;
    use crate::term::parse::{Focus, Key, KittyAnswer};
    use crate::term::restore::{RestoreState, Stop};
    use crate::term::tty::window_size;
    use crate::term::writer::{WriterHandle, WriterSetup};
    use crate::term::{
        Backend, Caps, FenceKind, KittyMedium, Live, ResizeReports, Route, SixelRegisters,
        SyncOutput, WindowSize,
    };

    /// The oldest outstanding frame older than this is a fence timeout. kitty can lag 128-288 ms
    /// behind tmux and its own 2026 timeout is 2 s, so 1 s only fires when something is wrong.
    const FENCE_TIMEOUT: Duration = Duration::from_secs(1);
    /// A remote link's round trips are longer and burstier.
    const REMOTE_FENCE_TIMEOUT: Duration = Duration::from_secs(3);
    /// How long after the first frame the first-frames check decides on the frames it timed.
    const TRIAL_WAIT: Duration = Duration::from_secs(2);
    /// How long the writer waits for the final DA1 at teardown (11-session-input.md §11.9).
    const FINAL_WAIT: Duration = Duration::from_millis(250);
    const REMOTE_FINAL_WAIT: Duration = Duration::from_millis(1000);
    /// Wait this long after the last resize event, so a window dragged across the screen
    /// redraws once.
    const RESIZE_SETTLE: Duration = Duration::from_millis(100);
    /// While stalled: another `CSI 5n`, or another retry frame, this often.
    const STALL_RETRY: Duration = Duration::from_secs(1);
    /// How long a suspend waits for the writer's teardown bytes: the writer's own deadline.
    const SUSPEND_WAIT: Duration = Duration::from_secs(2);
    /// How long drawing stays off for an action the parent hasn't reported: Taylor's player
    /// waits as long before it plays the option's steps anyway (design 08 §8.3).
    const REPORT_WAIT: Duration = Duration::from_secs(10);
    /// The longest sleep, so a time limit or a panicked thread is noticed within a tenth of a
    /// second even when no tick is due.
    const MAX_WAIT: Duration = Duration::from_millis(100);
    const CLEAR: &[u8] = b"\x1b[2J";
    const FOCUS_ON: &[u8] = b"\x1b[?1004h";
    /// The size note's colours: Taylor's text on her stage.
    const NOTE_INK: Rgb = Rgb(0xec, 0xe8, 0xf4);
    const NOTE_STAGE: Rgb = Rgb(0x0f, 0x0c, 0x18);

    /// The threads of one playback, declared in teardown order: Rust drops fields top to bottom
    /// (02-architecture.md §2.4).
    pub struct Running {
        _writer: WriterHandle,
        _input: InputHandle,
        live: Live,
        slot: Arc<Slot>,
        events: mpsc::Receiver<Event>,
    }

    impl Running {
        /// Starts the writer and the input thread, both sending into `events`. A thread that
        /// fails to start drops the ones before it and the session, which restores the terminal.
        pub fn start(live: Live, events: EventChannel) -> Result<Self, PlayError> {
            let EventChannel { sender, receiver } = events;
            let caps = &live.caps;
            let slot = Arc::new(Slot::new(FenceLedger::new(caps.fence, fence_timeout(caps.route))));
            let restore = Arc::clone(live.restore.state());
            let writer = WriterHandle::spawn(
                Arc::clone(&live.tty_out),
                Arc::clone(&slot),
                Arc::clone(&restore),
                sender.clone(),
                writer_setup(caps.fence, caps.sync, caps.route),
            )?;
            let input = InputHandle::spawn(
                Arc::clone(&live.tty_in),
                live.signals,
                Arc::clone(&slot),
                restore,
                sender,
            )?;
            Ok(Self {
                _writer: writer,
                _input: input,
                live,
                slot,
                events: receiver,
            })
        }
    }

    /// `Unsupported` under tmux whatever DECRQM said: tmux synchronizes its own redraws
    /// (05-kitty.md §5.5, 06-sixel.md §6.6).
    const fn writer_setup(fence: FenceKind, sync: SyncOutput, route: Route) -> WriterSetup {
        let (sync, final_wait) = match route {
            Route::Local => (sync, FINAL_WAIT),
            Route::Remote => (sync, REMOTE_FINAL_WAIT),
            Route::Tmux => (SyncOutput::Unsupported, FINAL_WAIT),
        };
        WriterSetup {
            fence,
            sync,
            final_wait,
        }
    }

    const fn fence_timeout(route: Route) -> Duration {
        match route {
            Route::Remote => REMOTE_FENCE_TIMEOUT,
            Route::Local | Route::Tmux => FENCE_TIMEOUT,
        }
    }

    /// The pacer for a terminal with `caps`, at its ladder's start rung.
    fn pacer(caps: &Caps, max_fps: Fps, now: Instant) -> Pacer {
        let setup = PaceSetup {
            route: caps.route,
            fence: caps.fence,
            round_trip: caps.round_trip,
            max_fps,
            ladder: Ladder::new(&caps.backend, caps.route, caps.fence),
        };
        Pacer::new(setup, now)
    }

    /// What playback at most `max_fps` starts at on a terminal with `caps` and `fit`: the
    /// player's first pacer and placement.
    pub(super) fn start(caps: &Caps, fit: Fit, max_fps: Fps) -> Start {
        let pacer = pacer(caps, max_fps, Instant::now());
        let placement = geometry::place(fit, caps.grid, caps.cell, caps.scale, pacer.rung().pixels);
        Start {
            fps: pacer.fps(),
            render: placement.map(|placement| placement.render),
        }
    }

    enum Encoder {
        Kitty(KittyEncoder),
        Sixel {
            encoder: SixelEncoder,
            palettes: Palettes,
        },
    }

    /// Whether a draw clears first.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Paint {
        Frame,
        /// Clear, then the margins or the tmux layout text, then the frame.
        Full,
    }

    /// A resize waiting for the window to settle.
    #[derive(Debug, Clone, Copy)]
    struct Resize {
        at: Instant,
        /// The in-band report when one came; `None` re-reads `TIOCGWINSZ`.
        size: Option<WindowSize>,
    }

    /// An action between the pick and the parent's report: nothing new is drawn.
    #[derive(Debug, Clone, Copy)]
    enum Quiet {
        /// The pick is drawn; `Parent::act` waits for every frame in flight, at most until
        /// `until`, then for the writer to finish the job it is in.
        Draining {
            id: ActionId,
            until: Instant,
        },
        /// The parent performs the action; drawing resumes at its report, or at `until`.
        Performing {
            until: Instant,
        },
    }

    impl Quiet {
        const fn until(self) -> Instant {
            match self {
                Self::Draining { until, .. } | Self::Performing { until } => until,
            }
        }
    }

    #[expect(
        clippy::struct_excessive_bools,
        reason = "independent facts about one loop's state, each read in a different place"
    )]
    pub struct Player<'r, F: Film> {
        running: &'r Running,
        film: F,
        options: &'r PlayOptions,
        parent: &'r dyn Parent,
        /// When playback started, for `PlayOptions::stop_after`.
        started: Instant,
        pacer: Pacer,
        encoder: Encoder,
        /// The probe's backend with the kitty medium in use, which a medium change moves.
        backend: Backend,
        grid: Grid,
        cell: CellSize,
        /// The most pixels a kitty box may have this session, picked before the first frame by
        /// [`Player::budget`]; `None` for sixel, whose rungs move the box.
        kitty_budget: Option<u32>,
        placement: Option<Placement>,
        last_spec: Option<F::Spec>,
        next_frame: FrameNo,
        /// The last frame submitted, which the writer may not have taken yet.
        last_submit: LastSubmit,
        /// The next draw clears and paints the margins or the layout text first.
        needs_clear: bool,
        first_sent: bool,
        first_answer: Option<Instant>,
        /// Times the first frames; the parent hears the film started once they keep the pace.
        /// `None` once they have, and with clock fences, which time nothing.
        trial: Option<pacer::Trial>,
        /// The pace of first frames that didn't keep it: playback ends at the next upkeep.
        too_slow: Option<f64>,
        /// Why the box placed before the first frame wouldn't look right: playback ends at the
        /// next upkeep.
        unfit: Option<Unfit>,
        focus_reports: bool,
        resize: Option<Resize>,
        /// While stalled: when the next barrier or retry frame goes out.
        stall_retry: Option<Instant>,
        suspended: bool,
        too_small: bool,
        /// Focus out with `Blur::Pause`.
        blurred: bool,
        /// The film is suspended because one of the holds above is on.
        film_paused: bool,
        quiet: Option<Quiet>,
        scene: usize,
        last_wake: Instant,
        report: Report,
        latencies: Vec<Duration>,
        writes: Vec<Duration>,
        renders: Vec<Duration>,
    }

    impl<'r, F: Film> Player<'r, F> {
        pub fn new(
            running: &'r Running,
            film: F,
            options: &'r PlayOptions,
            parent: &'r dyn Parent,
        ) -> Self {
            let now = Instant::now();
            let caps = &running.live.caps;
            let pacer = pacer(caps, options.fps, now);
            let mut report = Report::new(caps.clone(), pacer.fps());
            let is_kitty = matches!(caps.backend, Backend::Kitty { .. });
            report.kitty_oks = (is_kitty && options.acks == Acks::All).then_some(0);
            let mut player = Self {
                running,
                film,
                options,
                parent,
                started: now,
                pacer,
                encoder: encoder(&running.live, options.acks),
                backend: caps.backend.clone(),
                grid: caps.grid,
                cell: caps.cell,
                kitty_budget: None,
                placement: None,
                last_spec: None,
                next_frame: FrameNo(0),
                last_submit: LastSubmit {
                    scene: None,
                    cleared: false,
                },
                needs_clear: !is_kitty,
                first_sent: false,
                first_answer: None,
                trial: (caps.fence != FenceKind::Clock
                    && options.first_frames == FirstFrames::Checked)
                    .then(pacer::Trial::default),
                too_slow: None,
                unfit: None,
                focus_reports: false,
                resize: None,
                stall_retry: None,
                suspended: false,
                too_small: false,
                blurred: false,
                film_paused: false,
                quiet: None,
                scene: 0,
                last_wake: now,
                report,
                latencies: Vec::new(),
                writes: Vec::new(),
                renders: Vec::new(),
            };
            player.film.set_ambient(player.pacer.ambient(&player.backend));
            player.log_ladder();
            player.reflow(now);
            player
        }

        /// The pixels a frame may have: the rung's, and for kitty no more than our side affords,
        /// which the first call with room for a frame learns by timing one.
        fn budget(&mut self, now: Instant) -> u32 {
            let rung = self.pacer.rung().pixels;
            if let Some(budget) = self.kitty_budget {
                return budget.min(rung);
            }
            let live = self.live();
            let (fit, scale) = (live.setup.fit, live.caps.scale);
            let placement = match self.encoder {
                Encoder::Kitty(_) => geometry::place(fit, self.grid, self.cell, scale, rung),
                Encoder::Sixel { .. } => None,
            };
            let Some(placement) = placement else {
                return rung;
            };
            let budget = self.time_box(fit, placement, now);
            self.kitty_budget = Some(budget);
            budget.min(rung)
        }

        /// Times our side of a kitty frame in `placement` (render, readback and the frame's
        /// medium) and gives the pixels [`pacer::affordable`] allows for it. Best effort: a
        /// failure keeps the box, and the first draw meets it again.
        fn time_box(&mut self, fit: Fit, placement: Placement, now: Instant) -> u32 {
            // The fastest of three: the first also makes the GPU's targets for the size.
            const SAMPLES: usize = 3;
            let render = placement.render;
            let pixels = u32::from(render.width().get()) * u32::from(render.height().get());
            let Encoder::Kitty(kitty) = &self.encoder else {
                return pixels;
            };
            let at = FrameGeometry {
                grid: geometry::layout_grid(fit, self.grid, placement),
                render,
            };
            let spec = self.film.spec(now, at);
            let mut fastest = Duration::MAX;
            for _ in 0..SAMPLES {
                let timing = Instant::now();
                let rendered = match self.film.render(&spec, render) {
                    Ok(rendered) => rendered,
                    Err(err) => {
                        tracing::warn!(%err, "failed to time a frame; the box stays");
                        return pixels;
                    }
                };
                // Dropping the frame unlinks its shared memory object or temp file.
                if let Err(err) = kitty.encode(self.next_frame, rendered, placement.frame_box) {
                    tracing::warn!(%err, "failed to time a frame; the box stays");
                    return pixels;
                }
                fastest = fastest.min(timing.elapsed());
            }
            let budget = pacer::affordable(pixels, fastest, self.pacer.interval());
            tracing::info!(took = ?fastest, %render, budget, "timed a frame");
            budget
        }

        /// The loop, until something ends playback.
        pub fn run(&mut self) -> Result<EndReason, PlayError> {
            loop {
                let now = Instant::now();
                if let Some(stop) = self.restore().stopped() {
                    return Err(stopped(stop));
                }
                if let Some(reason) = self.end(now) {
                    return Ok(reason);
                }
                self.account(now);
                self.upkeep(now)?;
                self.pacer.set_frozen(self.is_frozen());
                if let Some(due) = self.pacer.tick(now)
                    && self.can_draw()
                {
                    self.tick(now, due.missed)?;
                }
                let wait = self.wait(now);
                match self.running.events.recv_timeout(wait) {
                    Ok(event) => {
                        if let Some(reason) = self.on_event(event, Instant::now())? {
                            return Ok(reason);
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    // Every thread that sends events is gone without a word.
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        let stop = self.restore().stopped();
                        return stop.map_or(Ok(EndReason::TerminalGone), |stop| Err(stopped(stop)));
                    }
                }
            }
        }

        /// The report, with every frame answered or abandoned so far, and the film.
        pub fn finish(mut self) -> (Report, F) {
            let now = Instant::now();
            let done = self.slot().ledger(FenceLedger::take_done);
            self.on_done(done, now);
            let (sent, stray) = self.slot().ledger(|ledger| (ledger.sent(), ledger.stray()));
            let mut report = self.report;
            report.elapsed = now.saturating_duration_since(self.running.live.started);
            report.fps = self.pacer.fps();
            report.frames_sent = sent;
            report.stray_answers = stray;
            report.fence_latency = latency(self.latencies);
            report.write_time = latency(self.writes);
            report.render_time = latency(self.renders);
            (report, self.film)
        }

        fn slot(&self) -> &'r Slot {
            &self.running.slot
        }

        const fn live(&self) -> &'r Live {
            &self.running.live
        }

        fn restore(&self) -> &'r RestoreState {
            self.running.live.restore.state()
        }

        fn since_start(&self, at: Instant) -> Duration {
            at.saturating_duration_since(self.running.live.started)
        }

        fn end(&self, now: Instant) -> Option<EndReason> {
            if self.film.finished() {
                return Some(EndReason::Finished);
            }
            let limit = self.options.stop_after?;
            (now.saturating_duration_since(self.started) >= limit).then_some(EndReason::TimeLimit)
        }

        const fn can_draw(&self) -> bool {
            !self.suspended
                && !self.too_small
                && self.stall_retry.is_none()
                && self.placement.is_some()
                && self.quiet.is_none()
        }

        fn is_frozen(&self) -> bool {
            self.film_paused || self.quiet.is_some() || self.film.frozen()
        }

        fn geometry(&self) -> Option<FrameGeometry> {
            let fit = self.live().setup.fit;
            self.placement.map(|placement| FrameGeometry {
                grid: geometry::layout_grid(fit, self.grid, placement),
                render: placement.render,
            })
        }

        fn wait(&self, now: Instant) -> Duration {
            let deadlines = [
                Some(self.pacer.next_due()),
                self.resize.map(|resize| resize.at),
                self.stall_retry,
                // Past it, a drain waits on the writer, which wakes nobody: `MAX_WAIT` polls.
                self.quiet.map(Quiet::until).filter(|&until| until > now),
            ];
            let until = deadlines.into_iter().flatten().min().unwrap_or(now);
            until.saturating_duration_since(now).min(MAX_WAIT)
        }

        /// Wall time per scene while the film runs, for achieved fps.
        fn account(&mut self, now: Instant) {
            let elapsed = now.saturating_duration_since(self.last_wake);
            self.last_wake = now;
            if self.is_frozen() {
                return;
            }
            if let Some(scene) = self.scene_report(self.scene) {
                scene.played = scene.played.saturating_add(elapsed);
            }
        }

        /// Scene `index`'s report, adding the scenes the film learned of since.
        fn scene_report(&mut self, index: usize) -> Option<&mut SceneReport> {
            let known = self.report.scenes.len();
            let wanted = self.film.scene_count().min(index.saturating_add(1));
            let film = &self.film;
            self.report.scenes.extend((known..wanted).map(|index| SceneReport {
                scene: film.scene_name(index).unwrap_or_default().to_owned(),
                frames_sent: 0,
                ticks_changed: 0,
                played: Duration::ZERO,
            }));
            self.report.scenes.get_mut(index)
        }

        /// Fences, stalls, a settled resize and an action's drain.
        fn upkeep(&mut self, now: Instant) -> Result<(), PlayError> {
            let (stall, stalled, done) = self.slot().ledger(|ledger| {
                ledger.poll_files(now);
                (ledger.check_timeout(now), ledger.is_stalled(), ledger.take_done())
            });
            self.on_done(done, now);
            self.expire_trial(now);
            if let Some(fps) = self.too_slow.take() {
                tracing::info!(fps, "the terminal is too slow for the film");
                return Err(PlayError::TooSlow { fps });
            }
            if let Some(unfit) = self.unfit.take() {
                tracing::info!(%unfit, "the frame wouldn't look right");
                return Err(PlayError::Unfit(unfit));
            }
            match (stall, self.stall_retry) {
                (Some(_), _) => self.on_stall(now),
                (None, Some(_)) if !stalled => self.on_recovered(now)?,
                (None, Some(retry)) if now >= retry => self.retry_stalled(now)?,
                (None, Some(_) | None) => {}
            }
            if let Some(resize) = self.resize
                && now >= resize.at
            {
                self.resize = None;
                self.apply_resize(resize.size, now)?;
            }
            self.upkeep_quiet(now)
        }

        /// Tells the parent once nothing is in flight, and draws again when the parent takes too
        /// long to report.
        fn upkeep_quiet(&mut self, now: Instant) -> Result<(), PlayError> {
            match self.quiet {
                Some(Quiet::Draining { id, until }) => {
                    let in_flight = self.slot().in_flight();
                    if in_flight > 0 && now < until {
                        return Ok(());
                    }
                    // A writer stuck on a slow terminal may be inside a kitty or sixel string even
                    // after a fence timeout abandoned its frame; the parent's bytes would land in it.
                    if !self.slot().lend() {
                        return Ok(());
                    }
                    if in_flight > 0 {
                        tracing::warn!(in_flight, "acting before every frame was answered");
                    }
                    self.parent.act(id);
                    let until = now.checked_add(REPORT_WAIT).unwrap_or(now);
                    self.quiet = Some(Quiet::Performing { until });
                    Ok(())
                }
                Some(Quiet::Performing { until }) if now >= until => {
                    tracing::warn!("the parent didn't report an action in time; drawing again");
                    self.end_quiet(now)
                }
                Some(Quiet::Performing { .. }) | None => Ok(()),
            }
        }

        fn end_quiet(&mut self, now: Instant) -> Result<(), PlayError> {
            self.slot().reclaim();
            self.quiet = None;
            self.last_spec = None;
            self.moved(now)
        }

        fn on_event(&mut self, event: Event, now: Instant) -> Result<Option<EndReason>, PlayError> {
            match event {
                Event::Key(key) => return self.on_key(key, now),
                Event::Parent(message) => return self.on_parent(message, now),
                Event::Answered => {
                    self.upkeep(now)?;
                    if self.can_draw() && self.pacer.take_owed(self.slot().in_flight()) {
                        self.draw(now, Paint::Frame)?;
                    }
                }
                Event::KittyReply(answer) => self.on_kitty_reply(&answer, now)?,
                Event::Resized(size) => self.queue_resize(size, now),
                Event::Focus(focus) => self.on_focus(focus, now)?,
                Event::Signal(signal) => return Ok(Some(EndReason::Signal(signal))),
                Event::Continue => self.on_continue(now)?,
                Event::TerminalGone => return Ok(Some(EndReason::TerminalGone)),
                Event::WriteFailed(err) => return Err(PlayError::Write(err)),
                Event::ParentGone => return Ok(Some(EndReason::Stopped)),
            }
            Ok(None)
        }

        fn on_key(&mut self, key: Key, now: Instant) -> Result<Option<EndReason>, PlayError> {
            let action = if self.too_small {
                paused_action(key)
            } else {
                self.film.on_key(key, now)
            };
            self.on_action(action, now)
        }

        fn on_parent(
            &mut self,
            message: ToSidecar,
            now: Instant,
        ) -> Result<Option<EndReason>, PlayError> {
            let is_report = matches!(message, ToSidecar::Report(_));
            let action = self.film.on_parent(message, now);
            if is_report && matches!(self.quiet, Some(Quiet::Performing { .. })) {
                self.end_quiet(now)?;
            }
            self.on_action(action, now)
        }

        fn on_action(
            &mut self,
            action: FilmAction,
            now: Instant,
        ) -> Result<Option<EndReason>, PlayError> {
            match action {
                FilmAction::Moved => self.moved(now)?,
                FilmAction::Quit => return Ok(Some(EndReason::Quit)),
                FilmAction::Interrupt => return Ok(Some(EndReason::Interrupted)),
                FilmAction::Suspend => self.suspend(now)?,
                FilmAction::Act(id) => self.act(id, now)?,
                FilmAction::Stop => return Ok(Some(EndReason::Stopped)),
                FilmAction::Ignored => {}
            }
            Ok(self.film.finished().then_some(EndReason::Finished))
        }

        /// Draws the pick, then goes quiet until the parent reports (design 08 §8.3).
        fn act(&mut self, id: ActionId, now: Instant) -> Result<(), PlayError> {
            if self.quiet.is_some() {
                tracing::warn!(id = id.0, "an action while another one is pending; ignored");
                return Ok(());
            }
            self.moved(now)?;
            let until = now.checked_add(fence_timeout(self.live().caps.route)).unwrap_or(now);
            self.quiet = Some(Quiet::Draining { id, until });
            self.upkeep_quiet(now)
        }

        /// The film moved: draw at once, replacing a frame the writer hasn't taken whatever is
        /// in flight, and move the tick grid.
        fn moved(&mut self, now: Instant) -> Result<(), PlayError> {
            self.pacer.set_frozen(self.is_frozen());
            self.pacer.restart(now);
            if !self.can_draw() {
                return Ok(());
            }
            let Some(at) = self.geometry() else {
                return Ok(());
            };
            let spec = self.film.spec(now, at);
            self.scene = self.film.scene();
            if !self.needs_clear && self.last_spec.as_ref() == Some(&spec) {
                return Ok(());
            }
            self.draw_spec(now, Paint::Frame, spec)
        }

        /// One tick: skip an equal spec, skip and owe a frame when the pipeline is full, else
        /// draw.
        fn tick(&mut self, now: Instant, missed: u32) -> Result<(), PlayError> {
            let Some(at) = self.geometry() else {
                return Ok(());
            };
            let spec = self.film.spec(now, at);
            self.scene = self.film.scene();
            if !self.needs_clear && self.last_spec.as_ref() == Some(&spec) {
                self.report.ticks_unchanged = self.report.ticks_unchanged.saturating_add(1);
                self.prefetch_palette();
                return Ok(());
            }
            let ticks = u64::from(missed).saturating_add(1);
            self.report.ticks_changed = self.report.ticks_changed.saturating_add(ticks);
            self.report.ticks_skipped = self.report.ticks_skipped.saturating_add(u64::from(missed));
            if let Some(scene) = self.scene_report(self.scene) {
                scene.ticks_changed = scene.ticks_changed.saturating_add(missed.saturating_add(1));
            }
            let (room, step) = self.pacer.changed(now, missed, self.slot().in_flight());
            let stepped = step.is_some();
            if let Some(step) = step {
                self.apply_step(step, now);
            }
            match room {
                Room::Skip => {
                    self.report.ticks_skipped = self.report.ticks_skipped.saturating_add(1);
                    Ok(())
                }
                // The spec was for the rung before the step.
                Room::Draw if stepped => self.draw(now, Paint::Frame),
                Room::Draw => self.draw_spec(now, Paint::Frame, spec),
            }
        }

        /// A tick in a hold builds the next scene's sixel palette, so a scene change never waits
        /// (design 09 §9.5).
        fn prefetch_palette(&mut self) {
            if let Encoder::Sixel { palettes, .. } = &mut self.encoder {
                palettes.prefetch(&mut self.film, self.scene);
            }
        }

        fn draw(&mut self, now: Instant, paint: Paint) -> Result<(), PlayError> {
            let Some(at) = self.geometry() else {
                return Ok(());
            };
            let spec = self.film.spec(now, at);
            self.scene = self.film.scene();
            self.draw_spec(now, paint, spec)
        }

        /// Renders, encodes and submits `spec`. A step down, a sixel frame too large for tmux, or
        /// a kitty medium that failed on our side encodes the frame again at the new rung or
        /// medium.
        fn draw_spec(
            &mut self,
            now: Instant,
            paint: Paint,
            spec: F::Spec,
        ) -> Result<(), PlayError> {
            // Bounds the retries: no ladder has more rungs, and no terminal more media.
            const ATTEMPTS: usize = 16;
            let mut spec = spec;
            for _ in 0..ATTEMPTS {
                // A step down can leave the window too small for the new rung.
                if self.too_small {
                    return Ok(());
                }
                let Some(placement) = self.placement else {
                    return Ok(());
                };
                self.withdraw();
                match self.encode(&spec, placement, now)? {
                    Encoded::Frame(frame) => {
                        let paint = if self.needs_clear {
                            Paint::Full
                        } else {
                            paint
                        };
                        self.send(frame, paint, placement, now);
                        self.last_spec = Some(spec);
                        return Ok(());
                    }
                    Encoded::Again => {
                        let Some(at) = self.geometry() else {
                            return Ok(());
                        };
                        spec = self.film.spec(now, at);
                    }
                    Encoded::Nothing => return Ok(()),
                }
            }
            tracing::warn!("gave up encoding a frame after {ATTEMPTS} attempts");
            Ok(())
        }

        /// The render time is measured here because `Film` has no timing of its own; a sixel
        /// palette built on the way is left out of it.
        fn encode(
            &mut self,
            spec: &F::Spec,
            placement: Placement,
            now: Instant,
        ) -> Result<Encoded, PlayError> {
            let at = self.since_start(now);
            let rung = self.pacer.rung();
            let (frame, scene) = (self.next_frame, self.scene);
            let (encoded, took) = match &mut self.encoder {
                Encoder::Kitty(kitty) => {
                    let rendering = Instant::now();
                    let pixels =
                        self.film.render(spec, placement.render).map_err(PlayError::Render)?;
                    let took = rendering.elapsed();
                    let encoded = kitty.encode(frame, pixels, placement.frame_box).map_err(|err| {
                        tracing::warn!(%err, "failed to write a kitty frame to its medium");
                        kitty.on_medium_error(at)
                    });
                    (encoded, took)
                }
                Encoder::Sixel { encoder, palettes } => {
                    let palette = palettes.get(&mut self.film, scene);
                    let rendering = Instant::now();
                    let pixels =
                        self.film.render(spec, placement.render).map_err(PlayError::Render)?;
                    let took = rendering.elapsed();
                    let frame =
                        encoder.encode(frame, pixels, palette, rung.dither, placement.frame_box);
                    (Ok(frame), took)
                }
            };
            self.renders.push(took);
            let step = self.pacer.on_render(now, took);
            let frame = match encoded {
                Ok(frame) => frame,
                // A new ladder starts afresh, so a render step on the old one is moot.
                Err(Some(change)) => {
                    self.report.medium_changes.push(change);
                    self.on_medium_change(change.to, now);
                    return Ok(Encoded::Again);
                }
                Err(None) => return Ok(Encoded::Nothing),
            };
            if let Some(step) = step {
                self.apply_step(step, now);
                return Ok(Encoded::Again);
            }
            if self.is_too_large(&frame) {
                // At the bottom rung the frame goes out anyway.
                let Some(step) = self.pacer.on_too_large(now) else {
                    return Ok(Encoded::Frame(frame));
                };
                self.apply_step(step, now);
                return Ok(Encoded::Again);
            }
            Ok(Encoded::Frame(frame))
        }

        /// A sixel frame through tmux over the DCS limit, which tmux would drop silently.
        fn is_too_large(&self, frame: &Outgoing) -> bool {
            matches!(self.encoder, Encoder::Sixel { .. })
                && self.live().caps.route == Route::Tmux
                && pacer::too_large_for_tmux(frame.len())
        }

        fn send(&mut self, frame: Outgoing, paint: Paint, placement: Placement, now: Instant) {
            let cleared = matches!(paint, Paint::Full);
            let frame = match paint {
                Paint::Full => {
                    self.needs_clear = false;
                    after_clear(frame, self.clear(placement))
                }
                Paint::Frame => {
                    if !self.first_sent
                        && let Encoder::Kitty(kitty) = &self.encoder
                        && let Some(layout) = kitty.layout_text(placement.frame_box)
                    {
                        self.slot().control(Control::Write(vec![layout]));
                    }
                    frame
                }
            };
            self.first_sent = true;
            self.next_frame = self.next_frame.next();
            self.slot().submit(frame, now);
            self.last_submit = LastSubmit {
                scene: Some(self.scene),
                cleared,
            };
            if let Some(scene) = self.scene_report(self.scene) {
                scene.frames_sent = scene.frames_sent.saturating_add(1);
            }
        }

        /// Takes back the frame the writer hasn't taken, so the next frame reuses its number:
        /// a kitty frame's image id follows from its number, and a frame must never load into
        /// the id on screen (05-kitty.md §5.4).
        fn withdraw(&mut self) {
            let Some(frame) = self.slot().withdraw() else {
                return;
            };
            self.next_frame = frame.frame;
            let LastSubmit { scene, cleared } = self.last_submit;
            if let Some(scene) = scene.and_then(|i| self.report.scenes.get_mut(i)) {
                scene.frames_sent = scene.frames_sent.saturating_sub(1);
            }
            // Its clear went with it.
            self.needs_clear |= cleared;
        }

        /// `CSI 2J`, then the margins, then the tmux layout text (06-sixel.md §6.1, 05-kitty.md
        /// §5.5).
        fn clear(&self, placement: Placement) -> Vec<Segment> {
            let mut clear = vec![Segment::plain(CLEAR.to_vec()), sixel::margins(self.grid)];
            if let Encoder::Kitty(kitty) = &self.encoder {
                clear.extend(kitty.layout_text(placement.frame_box));
            }
            clear
        }

        fn apply_step(&mut self, step: Step, now: Instant) {
            self.report.quality_steps.push(QualityStep {
                at: self.since_start(now),
                from: step.from,
                to: step.to,
                why: step.why,
            });
            self.film.set_ambient(self.pacer.ambient(&self.backend));
            self.last_spec = None;
            if step.to.pixels != step.from.pixels {
                self.reflow(now);
            }
            tracing::info!(
                from = %step.from,
                to = %step.to,
                why = ?step.why,
                render = self.placement.map(|placement| tracing::field::display(placement.render)),
                "quality step"
            );
        }

        /// The ladder's start and cap.
        fn log_ladder(&self) {
            let ladder = self.pacer.ladder();
            tracing::info!(start = %ladder.start(), cap = %ladder.cap(), "quality ladder");
        }

        /// Places the frame for the current grid and rung; below the minimum, the size note
        /// (design 08 §8.5). Before the first frame, a box that wouldn't look right ends playback
        /// so the parent plays the cell film.
        fn reflow(&mut self, now: Instant) {
            let budget = self.budget(now);
            let live = self.live();
            let fit = live.setup.fit;
            let placement = if geometry::too_small(fit, self.grid, self.cell) {
                None
            } else {
                geometry::place(fit, self.grid, self.cell, live.caps.scale, budget)
            };
            let Some(placement) = placement else {
                self.enter_too_small(now);
                return;
            };
            if !self.first_sent
                && self.options.first_frames == FirstFrames::Checked
                && let Err(unfit) = geometry::check_fit(fit, self.grid, placement, budget)
            {
                log_placement(placement, self.grid, self.cell, live.caps.scale);
                self.unfit = Some(unfit);
                return;
            }
            // A box short of the grid needs the margins painted around it.
            let fills = placement.frame_box.cells == self.grid;
            if self.too_small
                || self.placement.map_or(!fills, |old| old.frame_box != placement.frame_box)
            {
                self.needs_clear = true;
            }
            if self.placement != Some(placement) {
                log_placement(placement, self.grid, self.cell, live.caps.scale);
            }
            self.too_small = false;
            self.placement = Some(placement);
            self.last_spec = None;
            self.sync_pause(now);
        }

        /// Deletes the picture, writes the size note and pauses the film until the window fits
        /// again.
        fn enter_too_small(&mut self, now: Instant) {
            self.too_small = true;
            self.sync_pause(now);
            self.needs_clear = true;
            self.last_spec = None;
            self.withdraw();
            let delete = self.live().setup.kitty.as_ref().map(|kitty| kitty.ids.delete_all());
            let mut segments: Vec<Segment> = delete.into_iter().collect();
            segments.push(Segment::plain(too_small_notice(self.grid, &self.options.size_note)));
            let notice = Outgoing {
                frame: self.next_frame,
                segments,
                synced_from: 0,
                name: None,
            };
            self.next_frame = self.next_frame.next();
            self.slot().submit(notice, now);
            self.last_submit = LastSubmit {
                scene: None,
                cleared: true,
            };
        }

        /// Stops the film's media clock while anything holds playback, and starts it after.
        fn sync_pause(&mut self, now: Instant) {
            let paused =
                self.suspended || self.too_small || self.stall_retry.is_some() || self.blurred;
            if paused == self.film_paused {
                return;
            }
            self.film_paused = paused;
            if paused {
                self.film.suspend(now);
            } else {
                self.film.resume(now);
            }
        }

        /// With `Blur::Pause`, focus out pauses the film and focus in plays it again.
        fn on_focus(&mut self, focus: Focus, now: Instant) -> Result<(), PlayError> {
            if !self.focus_reports {
                return Ok(());
            }
            self.blurred = focus == Focus::Out;
            self.sync_pause(now);
            self.moved(now)
        }

        fn queue_resize(&mut self, size: Option<WindowSize>, now: Instant) {
            // SIGWINCH and the in-band report both arrive with mode 2048; keep the pixels.
            let size = size.or_else(|| self.resize.and_then(|resize| resize.size));
            let at = now.checked_add(RESIZE_SETTLE).unwrap_or(now);
            self.resize = Some(Resize { at, size });
        }

        fn apply_resize(
            &mut self,
            size: Option<WindowSize>,
            now: Instant,
        ) -> Result<(), PlayError> {
            (self.grid, self.cell) = self.measure(size);
            self.reflow(now);
            if self.too_small {
                return Ok(());
            }
            self.needs_clear = true;
            if self.can_draw() {
                self.draw(now, Paint::Full)?;
            }
            Ok(())
        }

        /// The new grid and cell size: the in-band report, or `TIOCGWINSZ`, keeping the cell
        /// size when the pixel fields are 0 or hold tmux's made-up cell.
        fn measure(&self, size: Option<WindowSize>) -> (Grid, CellSize) {
            let size = size.or_else(|| {
                window_size(self.live().tty_in.as_fd())
                    .inspect_err(|err| tracing::warn!(%err, "failed to read the window size"))
                    .ok()
                    .flatten()
            });
            let tmux = self.live().caps.route == Route::Tmux;
            size.map_or((self.grid, self.cell), |size| {
                (size.grid, geometry::pane_cell(size, tmux).unwrap_or(self.cell))
            })
        }

        /// A fence timeout (08-pacing.md §8.5): the media clock holds and, with DA1, the
        /// `CSI 5n` barrier goes out.
        fn on_stall(&mut self, now: Instant) {
            self.report.fence_timeouts = self.report.fence_timeouts.saturating_add(1);
            self.stall_retry = Some(now.checked_add(STALL_RETRY).unwrap_or(now));
            self.sync_pause(now);
            if self.live().caps.fence == FenceKind::Da1 {
                self.slot().control(Control::Barrier);
            }
        }

        /// Each second while stalled: another barrier, or a retry frame whose read ends the
        /// stall.
        fn retry_stalled(&mut self, now: Instant) -> Result<(), PlayError> {
            self.stall_retry = Some(now.checked_add(STALL_RETRY).unwrap_or(now));
            match self.live().caps.fence {
                FenceKind::Da1 => self.slot().control(Control::Barrier),
                FenceKind::FileRead
                    if !self.suspended && !self.too_small && self.quiet.is_none() =>
                {
                    self.needs_clear = true;
                    self.draw(now, Paint::Full)?;
                }
                FenceKind::FileRead | FenceKind::Clock => {}
            }
            Ok(())
        }

        /// The stall ended. With DA1 a full redraw follows; with `FileRead` the retry frame that
        /// was read already was one.
        fn on_recovered(&mut self, now: Instant) -> Result<(), PlayError> {
            self.stall_retry = None;
            self.sync_pause(now);
            if self.live().caps.fence != FenceKind::Da1 {
                return Ok(());
            }
            self.needs_clear = true;
            self.last_spec = None;
            if self.can_draw() {
                self.draw(now, Paint::Full)?;
            }
            Ok(())
        }

        fn on_kitty_reply(&mut self, answer: &KittyAnswer, now: Instant) -> Result<(), PlayError> {
            let at = self.since_start(now);
            let Encoder::Kitty(kitty) = &mut self.encoder else {
                return Ok(());
            };
            let action = kitty.on_reply(answer, at);
            if let Err(error) = &answer.reply
                && action != ReplyAction::Ignore
            {
                self.report.kitty_errors.push(KittyReply {
                    image: answer.id,
                    code: error.code.clone(),
                    message: error.message.clone(),
                });
            }
            match action {
                ReplyAction::Ignore => {}
                ReplyAction::Ok => {
                    if let Some(oks) = &mut self.report.kitty_oks {
                        *oks = oks.saturating_add(1);
                    }
                }
                ReplyAction::ChangeMedium { from, to } => {
                    self.report.medium_changes.push(MediumChange { at, from, to });
                    self.on_medium_change(to, now);
                    self.resend(now)?;
                }
                ReplyAction::StepDown => {
                    if let Some(step) = self.pacer.on_kitty_error(now) {
                        self.apply_step(step, now);
                    }
                    self.resend(now)?;
                }
                ReplyAction::Refused { count, last } => {
                    return Err(PlayError::Refused { count, last });
                }
            }
            Ok(())
        }

        /// The current frame again, after the medium or the rung changed.
        fn resend(&mut self, now: Instant) -> Result<(), PlayError> {
            self.last_spec = None;
            if self.can_draw() {
                self.draw(now, Paint::Frame)?;
            }
            Ok(())
        }

        /// A new medium changes the film's ambient rate, and a move between kitty media families
        /// switches ladders (08-pacing.md §8.6, design 09 §9.3).
        fn on_medium_change(&mut self, to: KittyMedium, now: Instant) {
            let Backend::Kitty {
                medium: from,
                placement,
                transient,
            } = self.backend
            else {
                return;
            };
            tracing::info!(?from, ?to, "kitty medium changed");
            self.backend = Backend::Kitty {
                medium: to,
                placement,
                transient,
            };
            let caps = &self.live().caps;
            self.last_spec = None;
            let ladder = Ladder::new(&self.backend, caps.route, caps.fence);
            if ladder != self.pacer.ladder() {
                self.pacer.set_ladder(ladder);
                self.reflow(now);
                self.log_ladder();
            }
            self.film.set_ambient(self.pacer.ambient(&self.backend));
        }

        /// Ctrl-Z (11-session-input.md §11.5): the writer's teardown bytes, the saved terminal
        /// settings, then the whole job stops.
        fn suspend(&mut self, now: Instant) -> Result<(), PlayError> {
            self.suspended = true;
            self.sync_pause(now);
            let (done, finished) = mpsc::sync_channel(1);
            self.slot().suspend(done);
            if finished.recv_timeout(SUSPEND_WAIT).is_err() {
                tracing::warn!("the writer didn't write the suspend bytes in time");
            }
            let live = self.live();
            if let Err(err) = live.raw.restore() {
                tracing::warn!(%err, "failed to restore the terminal settings before suspending");
            }
            if let Err(err) = live.env.job.suspend() {
                tracing::warn!(%err, "failed to suspend; resuming");
            }
            // The stop takes effect before `kill` returns, so by now the job was continued, or
            // never stopped: an orphaned process group (no job-control shell) discards SIGTSTP
            // and no SIGCONT follows. The SIGCONT event, if any, then finds nothing to do.
            self.on_continue(Instant::now())
        }

        /// SIGCONT: in the foreground, raw mode and our modes again, then a full redraw, and the
        /// film plays on.
        fn on_continue(&mut self, now: Instant) -> Result<(), PlayError> {
            if !self.suspended {
                return Ok(());
            }
            let live = self.live();
            match live.env.job.is_foreground(live.tty_in.as_fd()) {
                Ok(true) => {}
                // Continued with `bg`: a tcsetattr now would stop us with SIGTTOU, and `fg`
                // sends another SIGCONT.
                Ok(false) => return Ok(()),
                Err(err) => tracing::warn!(%err, "failed to check the foreground job; resuming"),
            }
            if let Err(err) = live.raw.reenter() {
                tracing::warn!(%err, "failed to switch the terminal to raw mode again");
            }
            let setup = &live.setup;
            let modes = resume_modes(self.focus_reports, setup.resize_reports, setup.registers);
            self.slot().control(Control::Write(vec![Segment::plain(modes)]));
            self.slot().resume();
            self.suspended = false;
            self.sync_pause(now);
            self.needs_clear = true;
            self.apply_resize(None, now)
        }

        /// Frames that left the ledger: the timing log, latencies, the first answer and the
        /// governor's costs.
        fn on_done(&mut self, done: Vec<Done>, now: Instant) {
            let started = self.live().started;
            let clock = self.live().caps.fence == FenceKind::Clock;
            for done in done {
                self.report.frames.push(timing(&done, started, clock));
                if let Some(end) = done.write_end {
                    self.writes.push(end.saturating_duration_since(done.write_start));
                }
                let Some(answered) = done.answered else {
                    self.report.abandoned_frames = self.report.abandoned_frames.saturating_add(1);
                    self.on_abandoned(done.submitted, now);
                    continue;
                };
                self.latencies.push(answered.saturating_duration_since(done.submitted));
                if !done.rejected {
                    self.on_shown(done.submitted, answered);
                }
                if let Some(cost) = pacer::cost(&done)
                    && let Some(step) = self.pacer.on_cost(now, cost)
                {
                    self.apply_step(step, now);
                }
            }
        }

        /// A frame the terminal took without a kitty error: the first frames time the terminal,
        /// and any ends a run of kitty errors. A rejected frame's answer does neither, or a
        /// terminal that takes the probe's pixel but no frame would leave a blank film retrying
        /// forever.
        fn on_shown(&mut self, submitted: Instant, answered: Instant) {
            self.on_first_answer(answered);
            if let Some(trial) = &mut self.trial {
                let verdict = trial.on_answer(submitted, answered);
                self.on_verdict(verdict);
            }
            if let Encoder::Kitty(kitty) = &mut self.encoder {
                kitty.on_answered();
            }
        }

        /// A frame the fence timed out on counts against the first frames as taking until `now`,
        /// so a terminal that stops answering fails them.
        fn on_abandoned(&mut self, submitted: Instant, now: Instant) {
            let Some(trial) = &mut self.trial else {
                return;
            };
            let verdict = trial.on_answer(submitted, now);
            self.on_verdict(verdict);
        }

        /// Decides on the frames timed so far once the first frame has been up for
        /// [`TRIAL_WAIT`], so a film that sends few frames still starts, and one whose terminal
        /// sits on a frame doesn't.
        fn expire_trial(&mut self, now: Instant) {
            let Some(first) = self.first_answer else {
                return;
            };
            if self.trial.is_none() || now.saturating_duration_since(first) < TRIAL_WAIT {
                return;
            }
            let waiting = self.slot().ledger(|ledger| ledger.oldest_submitted());
            let Some(trial) = &mut self.trial else {
                return;
            };
            let verdict = trial.expire(now, waiting);
            self.on_verdict(verdict);
        }

        /// Tells the parent the film started once the first frames keep the pace, or ends
        /// playback when they don't, before the parent heard, so it plays the cell film.
        fn on_verdict(&mut self, verdict: pacer::TrialVerdict) {
            match verdict {
                pacer::TrialVerdict::Pending => {}
                pacer::TrialVerdict::Pass { fps } => {
                    self.trial = None;
                    tracing::info!(fps, "the terminal keeps the film's pace");
                    self.tell_started();
                }
                pacer::TrialVerdict::Fail { fps } => {
                    self.trial = None;
                    self.too_slow = Some(fps);
                }
            }
        }

        fn tell_started(&self) {
            if let Some(first) = self.first_answer {
                self.parent.started(first.saturating_duration_since(self.options.spawned));
            }
        }

        /// `Report::first_frame`, `Parent::started` without a trial, and focus reports with
        /// `Blur::Pause`: some terminals report the current focus as soon as the mode is on, so
        /// it waits for a frame on screen.
        fn on_first_answer(&mut self, answered: Instant) {
            if self.first_answer.is_some() {
                return;
            }
            self.first_answer = Some(answered);
            self.report.first_frame = self.since_start(answered);
            if self.trial.is_none() {
                self.tell_started();
            }
            if self.options.blur == Blur::Pause {
                self.slot().control(Control::Write(vec![Segment::plain(FOCUS_ON.to_vec())]));
                self.focus_reports = true;
            }
        }
    }

    /// What [`Player::withdraw`] undoes when it takes a frame back.
    #[derive(Debug, Clone, Copy)]
    struct LastSubmit {
        /// The scene whose `frames_sent` counted it; `None` for the size note.
        scene: Option<usize>,
        /// It cleared the screen first.
        cleared: bool,
    }

    enum Encoded {
        Frame(Outgoing),
        /// The rung or the medium changed: encode again.
        Again,
        /// Nothing can carry the frame; it is dropped.
        Nothing,
    }

    /// A new frame box at info: its cells and where they start, the device pixels they cover, and
    /// the frame drawn into them, which equal those pixels for kitty.
    fn log_placement(placement: Placement, grid: Grid, cell: CellSize, scale: PixelScale) {
        let FrameBox { row, col, cells } = placement.frame_box;
        let s = u32::from(scale.get().get());
        let device = |cells: NonZeroU16, cell: NonZeroU16| {
            u32::from(cells.get()) * u32::from(cell.get()) * s
        };
        tracing::info!(
            grid = %format_args!("{}x{}", grid.cols, grid.rows),
            cells = %format_args!("{}x{}", cells.cols, cells.rows),
            at = %format_args!("{row};{col}"),
            device = %format_args!(
                "{}x{}",
                device(cells.cols, cell.width),
                device(cells.rows, cell.height)
            ),
            render = %placement.render,
            scale = scale.get().get(),
            "frame placed"
        );
    }

    fn encoder(live: &Live, acks: Acks) -> Encoder {
        match live.caps.backend {
            Backend::Kitty {
                medium,
                placement,
                transient,
            } => {
                let (ids, fallbacks) = live.setup.kitty.as_ref().map_or_else(
                    || {
                        tracing::warn!("the probe found kitty graphics but no image ids");
                        (ImageIds::random(u64::from(std::process::id()), placement), Vec::new())
                    },
                    |kitty| (kitty.ids, kitty.fallbacks.clone()),
                );
                let config = KittyConfig {
                    ids,
                    medium,
                    transient,
                    acks,
                    names: live.setup.names.clone(),
                    temp_base: live.env.temp_base.clone(),
                };
                Encoder::Kitty(KittyEncoder::new(config, fallbacks))
            }
            Backend::Sixel { registers, .. } => Encoder::Sixel {
                encoder: SixelEncoder::new(),
                palettes: Palettes::new(registers),
            },
        }
    }

    const fn stopped(stop: Stop) -> PlayError {
        match stop {
            Stop::Panicked(role) => PlayError::Panicked { role },
            Stop::Interrupted => PlayError::Interrupted,
        }
    }

    /// What a key does while the film is paused for a small window: only Quit, Interrupt and
    /// Suspend act (design 08 §8.5).
    const fn paused_action(key: Key) -> FilmAction {
        match key {
            Key::Char('q') | Key::Escape | Key::Ctrl(b'\\') => FilmAction::Quit,
            Key::Ctrl(b'c') => FilmAction::Interrupt,
            Key::Ctrl(b'z') => FilmAction::Suspend,
            Key::Char(_)
            | Key::Enter
            | Key::Backspace
            | Key::Left
            | Key::Right
            | Key::Up
            | Key::Down
            | Key::Ctrl(_) => FilmAction::Ignored,
        }
    }

    /// `clear`, then `frame`, all in one synchronized update (08-pacing.md §8.5).
    ///
    /// The clear goes before kitty's transmit because kitty's `CSI 2J` frees every image without
    /// a placement, so a clear between a transmit and its place fails the place with `ENOENT`.
    fn after_clear(frame: Outgoing, clear: Vec<Segment>) -> Outgoing {
        let Outgoing {
            frame,
            segments,
            name,
            ..
        } = frame;
        Outgoing {
            frame,
            segments: clear.into_iter().chain(segments).collect(),
            synced_from: 0,
            name,
        }
    }

    /// `CSI 0m CSI 2J`, then `note` centred in Taylor's text colour on her stage, cut to fit a
    /// row without reaching its last cell. Control characters in `note` are left out, since it
    /// comes from the parent.
    fn too_small_notice(grid: Grid, note: &str) -> Vec<u8> {
        let cols = usize::from(grid.cols.get());
        let rows = grid.rows.get();
        let (text, width) = fitting(note, cols.saturating_sub(1));
        let row = rows.div_ceil(2);
        let col = cols.saturating_sub(width) / 2 + 1;
        let (ink, stage) = (NOTE_INK, NOTE_STAGE);
        format!(
            "\x1b[0m\x1b[2J\x1b[{row};{col}H\x1b[38;2;{};{};{}m\x1b[48;2;{};{};{}m{text}\x1b[0m",
            ink.0, ink.1, ink.2, stage.0, stage.1, stage.2
        )
        .into_bytes()
    }

    /// The longest prefix of `note`'s printable characters that fits in `cols` cells, and its
    /// width in cells.
    fn fitting(note: &str, cols: usize) -> (String, usize) {
        let mut text = String::new();
        let mut width = 0;
        for char in note.chars().filter(|char| !char.is_control()) {
            let next = width + char.width().unwrap_or(0);
            if next > cols {
                break;
            }
            width = next;
            text.push(char);
        }
        (text, width)
    }

    /// The modes a resume turns on again (11-session-input.md §11.5).
    fn resume_modes(focus: bool, resize: ResizeReports, registers: SixelRegisters) -> Vec<u8> {
        let mut modes = b"\x1b[?1049h\x1b[?25l\x1b[?2004h".to_vec();
        if focus {
            modes.extend_from_slice(FOCUS_ON);
        }
        if resize == ResizeReports::On {
            modes.extend_from_slice(b"\x1b[?2048h");
        }
        if registers == SixelRegisters::Set {
            modes.extend_from_slice(b"\x1b[?1;3;256S");
        }
        modes
    }

    /// Nearest-rank p50, p95 and max; zero with no samples.
    fn latency(mut samples: Vec<Duration>) -> Latency {
        samples.sort_unstable();
        let rank = |percent: usize| {
            let index = (samples.len() * percent).div_ceil(100).saturating_sub(1);
            samples.get(index).copied().unwrap_or_default()
        };
        Latency {
            p50: rank(50),
            p95: rank(95),
            max: samples.last().copied().unwrap_or_default(),
        }
    }

    /// One timing log entry (08-pacing.md §8.8), relative to the probe's start. A frame answered
    /// before its write returned ends its write at the answer; one abandoned before then, at its
    /// start. Clock-paced frames have no answer.
    fn timing(done: &Done, started: Instant, clock: bool) -> FrameTiming {
        let since = |at: Instant| at.saturating_duration_since(started);
        FrameTiming {
            frame: done.frame.0,
            bytes: done.bytes,
            submitted: since(done.submitted),
            write_start: since(done.write_start),
            write_end: since(done.write_end.or(done.answered).unwrap_or(done.write_start)),
            answered: done.answered.filter(|_| !clock).map(since),
        }
    }
}
