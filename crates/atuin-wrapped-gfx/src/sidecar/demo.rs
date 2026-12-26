//! `demo`, `record` and `probe`: the side-car without a parent.

use std::io::{self, Write as _};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use atuin_wrapped_film::Exit;
#[cfg(unix)]
use {
    super::read_fixture,
    crate::cli::ViewerArg,
    crate::look::Look,
    crate::play::Fps,
    crate::record::{RecordTarget, Viewer},
    crate::reel::Reel,
    crate::shaded::ShaderFilm,
    crate::size::PixelSize,
};

use super::{FixtureError, parse_size};
use crate::cli::{DemoArgs, FormatArg, ProbeArgs, RecordArgs};
use crate::gpu::{self, GpuError, GpuOptions};
use crate::play::FpsError;
use crate::record::{FrameSink, RecordError, RecordFormat};
use crate::sixel::Dither;
use crate::size::{Grid, SizeError};
use crate::term::Zlib;

/// How long the GPU may take to start; nobody waits on these subcommands.
const GPU_BUDGET: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
enum DemoError {
    #[error(transparent)]
    Fixture(#[from] FixtureError),
    #[error(transparent)]
    Fps(#[from] FpsError),
    #[error("{0:?} is not WIDTHxHEIGHT")]
    Size(String),
    #[error(transparent)]
    Pixels(#[from] SizeError),
    #[error("{0:?} is not COLSxROWS")]
    Grid(String),
    #[error("--until {0} is not a number of seconds")]
    Until(f32),
    #[error(transparent)]
    Gpu(#[from] GpuError),
    #[error(transparent)]
    Record(#[from] RecordError),
    #[error("the terminal can't play the film: {0}")]
    Unsupported(crate::term::Unsupported),
    #[error(transparent)]
    Probe(#[from] crate::term::ProbeError),
    #[cfg(unix)]
    #[error(transparent)]
    Play(#[from] crate::play::PlayError),
    #[error("failed to write {path}: {source}", path = .path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

impl DemoError {
    const fn exit(&self) -> Exit {
        match self {
            Self::Fps(_) | Self::Size(_) | Self::Pixels(_) | Self::Grid(_) | Self::Until(_) => {
                Exit::Usage
            }
            Self::Unsupported(_) => Exit::Declined,
            Self::Fixture(_)
            | Self::Gpu(_)
            | Self::Record(_)
            | Self::Probe(_)
            | Self::Write { .. } => Exit::Failed,
            #[cfg(unix)]
            Self::Play(_) => Exit::Failed,
        }
    }
}

fn finish(command: &str, done: Result<u8, DemoError>) -> u8 {
    done.unwrap_or_else(|err| {
        let _ = writeln!(io::stderr(), "wrapped-gfx {command}: {err}");
        err.exit().code()
    })
}

fn start_gpu(allow_software: bool) -> Result<gpu::Gpu, GpuError> {
    let now = Instant::now();
    gpu::start(GpuOptions {
        deadline: now.checked_add(GPU_BUDGET).unwrap_or(now),
        allow_software,
        debug: false,
    })
}

/// Plays a fixture on this terminal; the fixture's `report` lines answer its actions.
pub(crate) fn demo(args: &DemoArgs) -> u8 {
    finish("demo", demo_on_terminal(args))
}

#[cfg(not(unix))]
const fn demo_on_terminal(_args: &DemoArgs) -> Result<u8, DemoError> {
    Err(DemoError::Unsupported(crate::term::Unsupported::Platform))
}

#[cfg(unix)]
fn demo_on_terminal(args: &DemoArgs) -> Result<u8, DemoError> {
    use crate::cli::{AcksArg, BackendArg};
    use crate::play::event::EventChannel;
    use crate::play::{Acks, PlayOptions, Played};
    use crate::term::{BackendChoice, Hints, Probe, ProbeOptions, Session};

    let spawned = Instant::now();
    super::parent::log_to_file();
    let (start, scenes, reports) = read_fixture(&args.film)?;
    let fps = Fps::new(args.fps)?;
    let gpu = start_gpu(false)?;
    #[expect(clippy::disallowed_methods, reason = "a developer subcommand without settings")]
    let hints = Hints::from_lookup(|name| std::env::var_os(name));
    let backend = match args.backend {
        BackendArg::Auto => BackendChoice::Auto,
        BackendArg::Kitty => BackendChoice::Kitty,
        BackendArg::Sixel => BackendChoice::Sixel,
    };
    let probe = ProbeOptions {
        backend,
        ..ProbeOptions::default()
    };
    let session = match Session::probe(&hints, &probe)? {
        Probe::Ready(session) => session,
        Probe::Unsupported(unsupported) => return Err(DemoError::Unsupported(unsupported)),
    };
    let mut options = PlayOptions::new(spawned, start.strings.size_note.clone());
    options.fps = fps;
    options.acks = match args.acks {
        AcksArg::Errors => Acks::Errors,
        AcksArg::All => Acks::All,
    };
    let now = Instant::now();
    let mut reel = Reel::new(start, now);
    if let Some(scenes) = scenes {
        reel.add_scenes(scenes, now);
    }
    let caps = session.caps();
    let ambient = crate::play::ambient_for(&caps.backend, caps.route);
    let look = Look::new(gpu.atlas(), &reel.data().palette, ambient);
    let film = ShaderFilm::new(reel, look, gpu.renderer());
    let channel = EventChannel::new();
    let local = local::Reports::new(reports, channel.sender.clone());
    let (reason, report) = match args.viewer {
        ViewerArg::Keys => {
            let Played { reason, report, .. } =
                session.play_film(film, &options, &local, channel)?;
            (reason, report)
        }
        ViewerArg::Auto => {
            let film = local::Auto::new(film, channel.sender.clone());
            let Played { reason, report, .. } =
                session.play_film(film, &options, &local, channel)?;
            (reason, report)
        }
    };
    if let Some(path) = &args.report {
        let json = local::report_json(reason, &report);
        std::fs::write(path, format!("{json:#}\n")).map_err(|source| DemoError::Write {
            path: path.clone(),
            source,
        })?;
    }
    Ok(super::parent::end_reason(reason).1)
}

/// Renders a fixture's frames offscreen, one file per frame into `--png-dir`.
pub(crate) fn record(args: &RecordArgs) -> u8 {
    finish("record", record_frames(args))
}

#[cfg(not(unix))]
const fn record_frames(_args: &RecordArgs) -> Result<u8, DemoError> {
    Err(DemoError::Unsupported(crate::term::Unsupported::Platform))
}

#[cfg(unix)]
fn record_frames(args: &RecordArgs) -> Result<u8, DemoError> {
    let (start, scenes, reports) = read_fixture(&args.film)?;
    let (width, height) =
        parse_size(&args.size).ok_or_else(|| DemoError::Size(args.size.clone()))?;
    let target = RecordTarget {
        format: record_format(args.format),
        size: PixelSize::new(width, height)?,
        grid: grid(&args.grid).ok_or_else(|| DemoError::Grid(args.grid.clone()))?,
        fps: Fps::new(args.fps)?,
        until: args
            .until
            .map(|seconds| {
                Duration::try_from_secs_f32(seconds).map_err(|_| DemoError::Until(seconds))
            })
            .transpose()?,
        reports,
    };
    let mut sink = Files::create(args.png_dir.clone(), extension(target.format))?;
    let gpu = start_gpu(args.software)?;
    let now = Instant::now();
    let mut reel = Reel::new(start, now);
    if let Some(scenes) = scenes {
        reel.add_scenes(scenes, now);
    }
    let ambient = target.format.ambient();
    let look = Look::new(gpu.atlas(), &reel.data().palette, ambient);
    let mut film = ShaderFilm::new(reel, look, gpu.renderer());
    let viewer = match args.viewer {
        ViewerArg::Auto => Viewer::Auto,
        // Nobody presses anything: with `--until`, the film's opening as it waits.
        ViewerArg::Keys => Viewer::Keys(Vec::new()),
    };
    let stats = crate::record::record(&mut film, &viewer, &target, &mut sink)?;
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{} frames, {} bytes", stats.frames, stats.bytes);
    for (scene, bytes) in &stats.scenes {
        let _ = writeln!(out, "  {scene}: {bytes} bytes");
    }
    Ok(Exit::Finished.code())
}

fn grid(text: &str) -> Option<Grid> {
    let (cols, rows) = parse_size(text)?;
    Some(Grid {
        cols: NonZeroU16::new(cols)?,
        rows: NonZeroU16::new(rows)?,
    })
}

const fn record_format(format: FormatArg) -> RecordFormat {
    const REGISTERS: NonZeroU16 = NonZeroU16::MIN.saturating_add(255);
    match format {
        FormatArg::Png => RecordFormat::Png,
        FormatArg::Rgba => RecordFormat::Rgba,
        FormatArg::KittyZlib => RecordFormat::KittyDirect { zlib: Zlib::On },
        FormatArg::KittyRaw => RecordFormat::KittyDirect { zlib: Zlib::Off },
        FormatArg::Sixel => RecordFormat::Sixel {
            registers: REGISTERS,
            dither: Dither::Full,
        },
    }
}

const fn extension(format: RecordFormat) -> &'static str {
    match format {
        RecordFormat::Png => "png",
        RecordFormat::Rgba => "rgba",
        RecordFormat::KittyDirect { .. } => "kitty",
        RecordFormat::Sixel { .. } => "sixel",
    }
}

/// `<dir>/<frame, six digits>.<format>`; no directory counts the frames only.
struct Files {
    dir: Option<PathBuf>,
    extension: &'static str,
}

impl Files {
    fn create(dir: Option<PathBuf>, extension: &'static str) -> Result<Self, DemoError> {
        if let Some(dir) = &dir {
            std::fs::create_dir_all(dir).map_err(|source| DemoError::Write {
                path: dir.clone(),
                source,
            })?;
        }
        Ok(Self { dir, extension })
    }

    fn path(dir: &Path, index: u32, extension: &str) -> PathBuf {
        dir.join(format!("{index:06}.{extension}"))
    }
}

impl FrameSink for Files {
    fn frame(&mut self, index: u32, _at: Duration, bytes: &[u8]) -> io::Result<()> {
        let Some(dir) = &self.dir else {
            return Ok(());
        };
        std::fs::write(Self::path(dir, index, self.extension), bytes)
    }
}

/// Prints what the probe found on this terminal and what GPU starts, as JSON, after the
/// terminal is back.
pub(crate) fn probe(_args: &ProbeArgs) -> u8 {
    finish("probe", probe_json())
}

#[cfg(not(unix))]
const fn probe_json() -> Result<u8, DemoError> {
    Err(DemoError::Unsupported(crate::term::Unsupported::Platform))
}

#[cfg(unix)]
fn probe_json() -> Result<u8, DemoError> {
    use serde_json::json;

    use super::parent::{backend_name, route_name};
    use crate::term::{Hints, Probe, ProbeOptions, Session};

    #[expect(clippy::disallowed_methods, reason = "a developer subcommand without settings")]
    let hints = Hints::from_lookup(|name| std::env::var_os(name));
    let terminal = match Session::probe(&hints, &ProbeOptions::default())? {
        Probe::Ready(session) => {
            let caps = session.caps().clone();
            let teardown = session.teardown_bytes().len();
            // Gives the terminal back before anything is printed.
            drop(session);
            json!({
                "ready": true,
                "terminal": caps.terminal.to_string(),
                "version": caps.version_text,
                "backend": backend_name(&caps.backend),
                "transient": transient(&caps.backend),
                "route": route_name(caps.route),
                "cells": [caps.grid.cols.get(), caps.grid.rows.get()],
                "cell_px": [caps.cell.width.get(), caps.cell.height.get()],
                "round_trip_ms": caps.round_trip.as_secs_f64() * 1000.0,
                "teardown_bytes": teardown,
                "notes": caps.notes,
            })
        }
        Probe::Unsupported(unsupported) => json!({
            "ready": false,
            "reason": super::unsupported_reason(&unsupported),
            "detail": unsupported.to_string(),
            "hint": unsupported.hint(),
        }),
    };
    let gpu = match start_gpu(true) {
        Ok(gpu) => json!({
            "label": gpu.info().label(),
            "name": gpu.info().name,
            "backend": gpu.info().backend,
            "software": gpu.info().software,
        }),
        Err(err) => json!({
            "reason": err.reason(),
            "error": err.to_string(),
        }),
    };
    let found = json!({ "terminal": terminal, "gpu": gpu });
    let _ = writeln!(io::stdout(), "{found:#}");
    Ok(Exit::Finished.code())
}

/// Whether kitty takes transient images (`N=1`); `None` for sixel, which has none.
#[cfg(unix)]
const fn transient(backend: &crate::term::Backend) -> Option<bool> {
    use crate::term::{Backend, Transient};

    match backend {
        Backend::Kitty {
            transient: Transient::Supported,
            ..
        } => Some(true),
        Backend::Kitty {
            transient: Transient::Unsupported,
            ..
        } => Some(false),
        Backend::Sixel { .. } => None,
    }
}

/// `demo`'s stand-ins for the parent and the viewer.
#[cfg(unix)]
mod local {
    use std::num::NonZeroU16;
    use std::sync::mpsc::Sender;
    use std::time::{Duration, Instant};

    use atuin_wrapped_film::wire::{ActionId, Report, ToSidecar};
    use serde_json::{Value, json};

    use crate::film::{Film, FilmAction, FilmResult, FrameGeometry, Parent};
    use crate::gpu::RenderError;
    use crate::look::AmbientRate;
    use crate::pixels::Pixels;
    use crate::play::event::Event;
    use crate::play::report::{self, EndReason};
    use crate::record::{self, AutoViewer};
    use crate::shaded::ShaderFilm;
    use crate::sixel::ScenePalette;
    use crate::size::{Grid, PixelSize};
    use crate::term::parse::Key;

    /// The parent of a demo: answers each action with the fixture's report.
    pub(super) struct Reports {
        reports: Vec<Report>,
        events: Sender<Event>,
    }

    impl Reports {
        pub(super) const fn new(reports: Vec<Report>, events: Sender<Event>) -> Self {
            Self { reports, events }
        }
    }

    impl Parent for Reports {
        fn started(&self, _since_spawn: Duration) {}

        fn act(&self, id: ActionId) {
            let report = record::report_for(&self.reports, id);
            let _ = self.events.send(Event::Parent(ToSidecar::Report(report)));
        }
    }

    /// The viewer of `--viewer auto`: [`AutoViewer`] pressing keys through the player's own
    /// channel.
    pub(super) struct Auto {
        film: ShaderFilm,
        keys: Sender<Event>,
        viewer: AutoViewer,
    }

    impl Auto {
        pub(super) fn new(film: ShaderFilm, keys: Sender<Event>) -> Self {
            Self {
                film,
                keys,
                viewer: AutoViewer::default(),
            }
        }

        fn next_key(&mut self, now: Instant, grid: Grid) -> Option<Key> {
            let view = self.film.reel().view(now, grid);
            let last_scene = view.scene.index.saturating_add(1) >= self.film.scene_count();
            self.viewer.key(&view, last_scene)
        }
    }

    impl Film for Auto {
        type Spec = <ShaderFilm as Film>::Spec;

        fn spec(&mut self, now: Instant, at: FrameGeometry) -> Self::Spec {
            if let Some(key) = self.next_key(now, at.grid) {
                let _ = self.keys.send(Event::Key(key));
            }
            self.film.spec(now, at)
        }

        fn render(
            &mut self,
            spec: &Self::Spec,
            size: PixelSize,
        ) -> Result<Pixels<'_>, RenderError> {
            self.film.render(spec, size)
        }

        fn on_key(&mut self, key: Key, now: Instant) -> FilmAction {
            self.film.on_key(key, now)
        }

        fn on_parent(&mut self, message: ToSidecar, now: Instant) -> FilmAction {
            self.film.on_parent(message, now)
        }

        fn finished(&self) -> bool {
            self.film.finished()
        }

        fn frozen(&self) -> bool {
            self.film.frozen()
        }

        fn suspend(&mut self, now: Instant) {
            self.film.suspend(now);
        }

        fn resume(&mut self, now: Instant) {
            self.film.resume(now);
        }

        fn set_ambient(&mut self, ambient: AmbientRate) {
            self.film.set_ambient(ambient);
        }

        fn scene(&self) -> usize {
            self.film.scene()
        }

        fn scene_count(&self) -> usize {
            self.film.scene_count()
        }

        fn scene_name(&self, index: usize) -> Option<&str> {
            self.film.scene_name(index)
        }

        fn palette(&mut self, index: usize, registers: NonZeroU16) -> ScenePalette {
            self.film.palette(index, registers)
        }

        fn result(&self) -> FilmResult {
            self.film.result()
        }
    }

    /// The play report as `--report` writes it.
    pub(super) fn report_json(reason: EndReason, report: &report::Report) -> Value {
        let ms = |duration: Duration| duration.as_secs_f64() * 1000.0;
        let latency = |latency: &report::Latency| json!({ "p50_ms": ms(latency.p50), "p95_ms": ms(latency.p95), "max_ms": ms(latency.max) });
        json!({
            "reason": format!("{reason:?}"),
            "terminal": report.caps.terminal.to_string(),
            "backend": super::super::parent::backend_name(&report.caps.backend),
            "elapsed_ms": ms(report.elapsed),
            "first_frame_ms": ms(report.first_frame),
            "frames_sent": report.frames_sent,
            "ticks_changed": report.ticks_changed,
            "ticks_skipped": report.ticks_skipped,
            "ticks_unchanged": report.ticks_unchanged,
            "fence_latency": latency(&report.fence_latency),
            "write_time": latency(&report.write_time),
            "render_time": latency(&report.render_time),
            "kitty_oks": report.kitty_oks,
            "fence_timeouts": report.fence_timeouts,
            "abandoned_frames": report.abandoned_frames,
            "stray_answers": report.stray_answers,
            "quality_steps": report.quality_steps.iter().map(|step| json!({
                "at_ms": ms(step.at),
                "pixels": step.to.pixels,
                "fps": step.to.fps.get().get(),
                "still": step.to.still,
                "why": format!("{:?}", step.why),
            })).collect::<Vec<_>>(),
            "kitty_errors": report.kitty_errors.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "medium_changes": report.medium_changes.len(),
            "scenes": report.scenes.iter().map(|scene| json!({
                "scene": scene.scene,
                "frames_sent": scene.frames_sent,
                "ticks_changed": scene.ticks_changed,
                "played_ms": ms(scene.played),
            })).collect::<Vec<_>>(),
        })
    }
}
