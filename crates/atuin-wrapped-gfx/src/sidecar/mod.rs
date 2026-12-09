//! `play`: the contract's side (design 01, 03 §3.4).

pub(crate) mod demo;
#[cfg(unix)]
mod inbox;
#[cfg(unix)]
mod outbox;
pub(crate) mod still;

use std::io;
use std::path::{Path, PathBuf};

use atuin_wrapped_film::Exit;
use atuin_wrapped_film::wire::{
    DeclineReason, Declined, FilmScenes, FilmStart, FromSidecar, Report, ToSidecar,
};

#[cfg(unix)]
use crate::cli::PlayArgs;
use crate::term::Unsupported;

/// Runs the side-car for the parent on stdin and stdout; the exit status of design 01 §1.6.
#[cfg(unix)]
pub(crate) fn play(args: &PlayArgs) -> u8 {
    let spawned = std::time::Instant::now();
    if let Some(declined) = protocol_refusal(args.protocol) {
        write_line(&mut io::stdout().lock(), &FromSidecar::Declined(declined));
        return Exit::Declined.code();
    }
    parent::log_to_file();
    let terminals = if args.any_terminal {
        atuin_wrapped_film::Terminals::Any
    } else {
        atuin_wrapped_film::Terminals::Proven
    };
    parent::play(spawned, terminals)
}

/// The parent speaks only protocols newer or older than ours: `declined protocol` with our range.
fn protocol_refusal(protocol: u16) -> Option<Declined> {
    let range = atuin_wrapped_film::PROTOCOLS;
    (!range.contains(&protocol)).then(|| Declined {
        reason: DeclineReason::Protocol,
        detail: format!(
            "the parent speaks protocol {protocol}; this side-car speaks {}..={}",
            range.start(),
            range.end()
        ),
        min: Some(*range.start()),
        max: Some(*range.end()),
    })
}

/// The `declined` reason for a terminal that can't play.
const fn unsupported_reason(unsupported: &Unsupported) -> DeclineReason {
    match unsupported {
        Unsupported::Platform => DeclineReason::Platform,
        Unsupported::NotATerminal => DeclineReason::NotATerminal,
        Unsupported::Background => DeclineReason::Background,
        Unsupported::DumbTerminal => DeclineReason::DumbTerminal,
        Unsupported::LinuxConsole => DeclineReason::LinuxConsole,
        Unsupported::NoAnswer { .. } => DeclineReason::NoAnswer,
        Unsupported::NoGraphics { .. } => DeclineReason::NoGraphics,
        Unsupported::BrokenGraphics { .. } => DeclineReason::BrokenGraphics,
        Unsupported::Unproven { .. } => DeclineReason::Unproven,
        Unsupported::TooSmall { .. } => DeclineReason::TooSmall,
        Unsupported::TmuxPassthroughOff => DeclineReason::TmuxPassthroughOff,
        Unsupported::TmuxNoGraphics { .. } => DeclineReason::TmuxNoGraphics,
        Unsupported::TmuxSeveralClients { .. } => DeclineReason::TmuxClients,
    }
}

/// One message and its newline, flushed; a failure is logged, since the parent is gone.
fn write_line(out: &mut dyn io::Write, message: &FromSidecar) {
    let written = serde_json::to_writer(&mut *out, message)
        .map_err(io::Error::from)
        .and_then(|()| out.write_all(b"\n"))
        .and_then(|()| out.flush());
    if let Err(err) = written {
        tracing::warn!(%err, "failed to write to the parent");
    }
}

/// Writes `declined` on stdout and gives the exit status that goes with it.
#[cfg(not(unix))]
pub(crate) fn decline(reason: DeclineReason, detail: &str) -> u8 {
    let message = FromSidecar::Declined(Declined {
        reason,
        detail: detail.to_owned(),
        min: None,
        max: None,
    });
    write_line(&mut io::stdout().lock(), &message);
    Exit::Declined.code()
}

/// The side-car with its parent, after `hello`: 03 §3.4 from spawning the threads on.
#[cfg(unix)]
mod parent {
    use std::fs::File;
    use std::io;
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
    use std::sync::{Arc, OnceLock};
    use std::time::{Duration, Instant};

    use atuin_wrapped_film::wire::{
        DeclineReason, Declined, EndReason as WireEndReason, Ended, FilmStart, FromSidecar, Hello,
        Ready, Stats, ToSidecar,
    };
    use atuin_wrapped_film::{Exit, PROTOCOL, Terminals};
    use base64::Engine as _;

    use super::inbox::{self, ProtocolError};
    use super::outbox::Outbox;
    use super::unsupported_reason;
    use crate::film::Film as _;
    use crate::gpu::{self, Gpu, GpuError, GpuOptions};
    use crate::look::Look;
    use crate::play::event::{Event, EventChannel};
    use crate::play::report::{EndReason, Report, Signal};
    use crate::play::{self, FirstFrames, PlayError, PlayOptions, Played};
    use crate::reel::Reel;
    use crate::shaded::ShaderFilm;
    use crate::term::restore::thread_name;
    use crate::term::{
        Backend, Caps, Hints, KittyMedium, KittyPlacement, Probe, ProbeOptions, Route, Session,
        SessionEnv, ThreadRole, refusal,
    };

    /// The GPU thread's time from spawn: adapter, device, atlas, pipelines and the self-test
    /// (design 01 §1.7). The `film` line has until the same instant.
    const GPU_BUDGET: Duration = Duration::from_millis(1000);
    /// The GPU's time from spawn with [`Terminals::Any`], which plays on a slow GPU too. The
    /// driver's backstop for that case allows for it.
    const ANY_TERMINAL_GPU_BUDGET: Duration = Duration::from_secs(10);

    /// `ATUIN_WRAPPED_GFX_LOG=<path>`: tracing to that file, appended; nothing logs otherwise,
    /// since stderr is the parent's terminal.
    pub(super) fn log_to_file() {
        #[expect(clippy::disallowed_methods, reason = "the side-car has no settings to carry it")]
        let Some(path) = std::env::var_os("ATUIN_WRAPPED_GFX_LOG") else {
            return;
        };
        let Ok(file) = File::options().create(true).append(true).open(path) else {
            return;
        };
        let subscriber =
            tracing_subscriber::fmt().with_writer(Arc::new(file)).with_ansi(false).finish();
        let _ = tracing::subscriber::set_global_default(subscriber);
    }

    pub(super) fn play(spawned: Instant, terminals: Terminals) -> u8 {
        let channel = EventChannel::new();
        let outbox = Outbox::new(channel.sender.clone());
        outbox.send(&FromSidecar::Hello(Hello {
            protocol: PROTOCOL,
            version: env!("CARGO_PKG_VERSION").to_owned(),
        }));
        let budget = match terminals {
            Terminals::Proven => GPU_BUDGET,
            Terminals::Any => ANY_TERMINAL_GPU_BUDGET,
        };
        let deadline = spawned.checked_add(budget).unwrap_or(spawned);
        let fault = Arc::new(OnceLock::new());
        if let Err(err) = start_inbox(&channel, &fault) {
            decline(&outbox, DeclineReason::Other, &format!("failed to read stdin: {err}"));
        }
        let gpu = match start_gpu(deadline, terminals) {
            Ok(gpu) => gpu,
            Err(err) => decline(&outbox, DeclineReason::GpuFailed, &err.to_string()),
        };
        let session = probe(&outbox, terminals);
        let gpu = match gpu.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Ok(gpu)) => gpu,
            Ok(Err(err)) => {
                drop(session);
                decline(&outbox, err.reason(), &err.to_string())
            }
            Err(RecvTimeoutError::Timeout) => {
                drop(session);
                let err = GpuError::Slow {
                    elapsed: spawned.elapsed(),
                };
                decline(&outbox, err.reason(), &err.to_string())
            }
            Err(RecvTimeoutError::Disconnected) => {
                drop(session);
                decline(&outbox, DeclineReason::GpuFailed, "the GPU thread panicked")
            }
        };
        let start = match film(&channel.receiver, deadline, &fault) {
            Ok(start) => start,
            Err(detail) => {
                drop(session);
                decline(&outbox, DeclineReason::BadFilm, &detail)
            }
        };
        let mut options = PlayOptions::new(spawned, start.strings.size_note.clone());
        options.first_frames = match terminals {
            Terminals::Proven => FirstFrames::Checked,
            Terminals::Any => FirstFrames::Unchecked,
        };
        let ready = ready(&session, &gpu, &options);
        let fallback = Stats {
            backend: ready.backend.clone(),
            fps: ready.fps,
            frames: 0,
            skipped: 0,
            rung_changes: 0,
        };
        outbox.send(&FromSidecar::Ready(ready));
        let shader_film = shader_film(start, &gpu, session.caps());
        let played = session.play_film(shader_film, &options, &outbox, channel);
        end(played, &outbox, &fault, fallback)
    }

    /// `awg-stdin`; a protocol error lands in `fault`, and the player sees the parent as gone.
    fn start_inbox(channel: &EventChannel, fault: &Arc<OnceLock<ProtocolError>>) -> io::Result<()> {
        let stdin = rustix::io::dup(rustix::stdio::stdin())?;
        // Never joined: it blocks in `read` and dies with the process (03 §3.4).
        drop(inbox::spawn(File::from(stdin), channel.sender.clone(), Arc::clone(fault))?);
        Ok(())
    }

    /// `awg-gpu`: the GPU's start-up, in parallel with the probe. [`Terminals::Any`] accepts a
    /// software rasterizer.
    fn start_gpu(
        deadline: Instant,
        terminals: Terminals,
    ) -> io::Result<Receiver<Result<Gpu, GpuError>>> {
        let (sender, receiver) = mpsc::sync_channel(1);
        #[expect(clippy::disallowed_methods, reason = "a debugging switch, read once at start")]
        let debug = std::env::var_os("ATUIN_WRAPPED_GFX_DEBUG").is_some_and(|value| value == "gpu");
        let options = GpuOptions {
            deadline,
            allow_software: terminals == Terminals::Any,
            debug,
        };
        // Never joined: a GPU later than the deadline is declined without waiting for it.
        drop(std::thread::Builder::new().name(thread_name(ThreadRole::Gpu).to_owned()).spawn(
            move || {
                let _ = sender.send(gpu::start(options));
            },
        )?);
        Ok(receiver)
    }

    /// The checks that touch nothing, `probing`, then the probe on fd 2's terminal.
    fn probe(outbox: &Outbox, terminals: Terminals) -> Session {
        #[expect(clippy::disallowed_methods, reason = "the side-car has no settings to carry it")]
        let hints = Hints::from_lookup(|name| std::env::var_os(name));
        // Settled for v1: tmux viewers get the cell film, as they do from Taylor's player, unless
        // they insist on the shader film.
        if terminals == Terminals::Proven && hints.tmux_pane().is_some() {
            decline(outbox, DeclineReason::Other, "tmux: the shader film doesn't play in tmux yet");
        }
        // stdout is the pipe to the parent; stderr is the parent's terminal (design 01 §1.4).
        let terminal = rustix::stdio::stderr();
        let env = SessionEnv::system();
        match refusal(terminal, &hints, env.job.as_ref()) {
            Ok(None) => {}
            Ok(Some(unsupported)) => {
                decline(outbox, unsupported_reason(&unsupported), &unsupported.to_string())
            }
            Err(err) => decline(outbox, DeclineReason::Other, &err.to_string()),
        }
        outbox.send(&FromSidecar::Probing);
        let options = ProbeOptions {
            terminals,
            ..ProbeOptions::default()
        };
        match Session::probe_with(terminal, &hints, &options, env) {
            Ok(Probe::Ready(session)) => session,
            Ok(Probe::Unsupported(unsupported)) => {
                decline(outbox, unsupported_reason(&unsupported), &unsupported.to_string())
            }
            Err(err) => decline(outbox, DeclineReason::Other, &err.to_string()),
        }
    }

    /// The parent's first line, which it writes at spawn.
    ///
    /// # Errors
    /// What the parent sent instead, or that nothing came by `deadline`.
    fn film(
        events: &Receiver<Event>,
        deadline: Instant,
        fault: &OnceLock<ProtocolError>,
    ) -> Result<FilmStart, String> {
        let first = events.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        match first {
            Ok(Event::Parent(ToSidecar::Film(start))) => Ok(start),
            Ok(Event::Parent(_)) => Err("the first message was not `film`".to_owned()),
            Ok(Event::ParentGone) => Err(fault.get().map_or_else(
                || "the parent closed stdin before `film`".to_owned(),
                ToString::to_string,
            )),
            Ok(other) => Err(format!("{other:?} came before `film`")),
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                Err("no `film` by the GPU's deadline".to_owned())
            }
        }
    }

    fn ready(session: &Session, gpu: &Gpu, options: &PlayOptions) -> Ready {
        let caps = session.caps();
        let start = session.start(options);
        let render = start.render.map_or([0, 0], |render| {
            [u32::from(render.width().get()), u32::from(render.height().get())]
        });
        Ready {
            terminal: caps.terminal.to_string(),
            backend: backend_name(&caps.backend).to_owned(),
            route: route_name(caps.route).to_owned(),
            gpu: gpu.info().label(),
            fps: start.fps.get().get(),
            render,
            cells: [caps.grid.cols.get(), caps.grid.rows.get()],
            teardown: base64::engine::general_purpose::STANDARD.encode(session.teardown_bytes()),
        }
    }

    pub(super) const fn backend_name(backend: &Backend) -> &'static str {
        match backend {
            Backend::Kitty {
                placement: KittyPlacement::Placeholders,
                ..
            } => "kitty-placeholder",
            Backend::Kitty {
                medium: KittyMedium::SharedMemory,
                placement: KittyPlacement::Cells,
                ..
            } => "kitty-shm",
            Backend::Kitty {
                medium: KittyMedium::TempFile,
                placement: KittyPlacement::Cells,
                ..
            } => "kitty-file",
            Backend::Kitty {
                medium: KittyMedium::Direct { .. },
                placement: KittyPlacement::Cells,
                ..
            } => "kitty-direct",
            Backend::Sixel { .. } => "sixel",
        }
    }

    pub(super) const fn route_name(route: Route) -> &'static str {
        match route {
            Route::Local => "local",
            Route::Remote => "remote",
            Route::Tmux => "tmux",
        }
    }

    fn shader_film(start: FilmStart, gpu: &Gpu, caps: &Caps) -> ShaderFilm {
        let reel = Reel::new(start, Instant::now());
        let ambient = play::ambient_for(&caps.backend, caps.route);
        let look = Look::new(gpu.atlas(), &reel.data().palette, ambient);
        ShaderFilm::new(reel, look, gpu.renderer())
    }

    /// `ended` once the terminal is back, or `declined` if no frame was answered yet.
    fn end(
        played: Result<Played<ShaderFilm>, PlayError>,
        outbox: &Outbox,
        fault: &OnceLock<ProtocolError>,
        fallback: Stats,
    ) -> u8 {
        let (ended, exit) = match (played, fault.get()) {
            (_, Some(fault)) if !outbox.has_started() => {
                decline(outbox, DeclineReason::BadFilm, &fault.to_string())
            }
            (Err(err), _) if !outbox.has_started() => {
                let reason = match err {
                    PlayError::TooSlow { .. } => DeclineReason::TooSlow,
                    PlayError::Unfit(_) => DeclineReason::SmallFrame,
                    PlayError::Write(_)
                    | PlayError::Refused { .. }
                    | PlayError::Panicked { .. }
                    | PlayError::Interrupted
                    | PlayError::Spawn { .. }
                    | PlayError::Render(_) => DeclineReason::FirstFrame,
                };
                decline(outbox, reason, &err.to_string())
            }
            (Err(err), _) => (failed(err.to_string(), fallback), Exit::Failed.code()),
            (Ok(played), Some(fault)) => {
                (failed(fault.to_string(), stats(&played.report)), Exit::Failed.code())
            }
            (Ok(played), None) => ended(&played),
        };
        outbox.send(&FromSidecar::Ended(ended));
        exit
    }

    const fn failed(error: String, stats: Stats) -> Ended {
        Ended {
            reason: WireEndReason::Failed,
            scene: None,
            answers: Vec::new(),
            acted: Vec::new(),
            game: None,
            error: Some(error),
            stats,
        }
    }

    fn ended(played: &Played<ShaderFilm>) -> (Ended, u8) {
        let (reason, exit) = end_reason(played.reason);
        let result = played.film.result();
        let error = (reason == WireEndReason::TerminalGone)
            .then(|| "the terminal stopped taking writes".to_owned());
        let ended = Ended {
            reason,
            scene: result.scene,
            answers: result.answers,
            acted: result.acted,
            game: result.game,
            error,
            stats: stats(&played.report),
        };
        (ended, exit)
    }

    /// The reason `ended` names and the exit status (design 01 §1.5).
    pub(super) const fn end_reason(reason: EndReason) -> (WireEndReason, u8) {
        const SIGNALLED: u8 = 128;
        match reason {
            EndReason::Finished => (WireEndReason::Finished, Exit::Finished.code()),
            EndReason::Quit => (WireEndReason::Quit, Exit::Quit.code()),
            EndReason::Interrupted => (WireEndReason::Interrupted, Exit::Quit.code()),
            EndReason::Stopped => (WireEndReason::Stopped, Exit::Stopped.code()),
            // `--stop-after`, a developer's limit: the film ended as asked.
            EndReason::TimeLimit => (WireEndReason::Other, Exit::Finished.code()),
            EndReason::TerminalGone => (WireEndReason::TerminalGone, Exit::Failed.code()),
            EndReason::Signal(signal) => {
                let number = match signal {
                    Signal::Hangup => 1,
                    Signal::Interrupt => 2,
                    Signal::Quit => 3,
                    Signal::Terminate => 15,
                };
                (WireEndReason::Signal, SIGNALLED + number)
            }
        }
    }

    fn stats(report: &Report) -> Stats {
        Stats {
            backend: backend_name(&report.caps.backend).to_owned(),
            fps: report.fps.get().get(),
            frames: report.frames_sent,
            skipped: report.ticks_skipped,
            rung_changes: u32::try_from(report.quality_steps.len()).unwrap_or(u32::MAX),
        }
    }

    /// `declined` once the terminal is back, then exit 3 at once: the GPU thread is not waited
    /// for (design 01 §1.7).
    fn decline(outbox: &Outbox, reason: DeclineReason, detail: &str) -> ! {
        outbox.send(&FromSidecar::Declined(Declined {
            reason,
            detail: detail.to_owned(),
            min: None,
            max: None,
        }));
        std::process::exit(i32::from(Exit::Declined.code()))
    }
}

/// Reads a fixture film (design 02 §2.6): the `film` line, then the `scenes` line if any.
///
/// # Errors
/// The file can't be read, a line isn't a message, or no line is `film`.
pub(crate) fn read_fixture(
    path: &Path,
) -> Result<(FilmStart, Option<FilmScenes>, Vec<Report>), FixtureError> {
    let text = std::fs::read_to_string(path).map_err(|source| FixtureError::Read {
        path: path.to_owned(),
        source,
    })?;
    let mut start = None;
    let mut scenes = None;
    let mut reports = Vec::new();
    for (line, json) in (1..).zip(text.lines()) {
        if json.trim().is_empty() {
            continue;
        }
        let message = serde_json::from_str(json).map_err(|source| FixtureError::Parse {
            path: path.to_owned(),
            line,
            source,
        })?;
        match message {
            ToSidecar::Film(film) => start = Some(film),
            ToSidecar::Scenes(film) => scenes = Some(film),
            ToSidecar::Report(report) => reports.push(report),
            ToSidecar::Stop(_) | ToSidecar::Unknown => {}
        }
    }
    let start = start.ok_or_else(|| FixtureError::NoFilm {
        path: path.to_owned(),
    })?;
    Ok((start, scenes, reports))
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum FixtureError {
    #[error("failed to read {path}: {source}", path = .path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("line {line} of {path} is not a message: {source}", path = .path.display())]
    Parse {
        path: PathBuf,
        line: usize,
        #[source]
        source: serde_json::Error,
    },
    #[error("{path} has no `film` line", path = .path.display())]
    NoFilm {
        path: PathBuf,
    },
}

/// Parses `1920x1080` and `80x24`.
pub(crate) fn parse_size(text: &str) -> Option<(u16, u16)> {
    let (width, height) = text.split_once('x')?;
    Some((width.parse().ok()?, height.parse().ok()?))
}
