//! Opening a session: the platform checks, the tty, raw mode, signals and the panic hook
//! (04-detection.md §4.1-§4.2), then the probe.

#[cfg(unix)]
use std::{
    io,
    os::fd::{AsFd as _, BorrowedFd, OwnedFd},
    path::PathBuf,
    sync::Arc,
    time::Instant,
};

use super::{Caps, Hints, Probe, ProbeError, ProbeOptions, Session, Unsupported};
#[cfg(unix)]
use super::{
    JobControl, Live, SessionEnv,
    decide::BackendText,
    probe::{self, Outcome, ProbeTty},
    restore::{RestoreGuard, RestoreState, Teardown, final_wait},
    signals::{self, ActiveGuard},
    tmux::TmuxCommand,
    tty::{RawMode, TtyPair},
};

impl Session {
    /// Opens the terminal on stdout, asks it what it can show and picks a backend.
    ///
    /// While the session lives it owns the terminal (raw mode, alternate screen), and the
    /// process-wide panic hook and signal handlers act for it. Only one session can exist per
    /// process. Log nothing to the terminal while it lives: the CLI's stderr log layer must stay
    /// quiet until `play` returns.
    ///
    /// # Errors
    /// I/O faults on the terminal, a thread that can't start, or [`ProbeError::AlreadyActive`].
    /// "Can't play here" is `Ok(Probe::Unsupported(_))`.
    #[cfg(unix)]
    #[allow(clippy::trivially_copy_pass_by_ref, reason = "`probe_with` takes the same reference")]
    pub fn probe(hints: &Hints, options: &ProbeOptions) -> Result<Probe, ProbeError> {
        Self::probe_with(rustix::stdio::stdout(), hints, options, SessionEnv::system())
    }

    /// Opens the terminal on stdout, asks it what it can show and picks a backend.
    ///
    /// # Errors
    /// None on this platform: it is always `Ok(Probe::Unsupported(Unsupported::Platform))`.
    #[cfg(not(unix))]
    #[expect(
        clippy::missing_const_for_fn,
        clippy::trivially_copy_pass_by_ref,
        clippy::unnecessary_wraps,
        reason = "the same signature as the unix `probe`"
    )]
    pub fn probe(_hints: &Hints, _options: &ProbeOptions) -> Result<Probe, ProbeError> {
        Ok(Probe::Unsupported(Unsupported::Platform))
    }

    #[cfg(unix)]
    #[must_use]
    pub const fn caps(&self) -> &Caps {
        &self.live.caps
    }

    #[cfg(not(unix))]
    #[must_use]
    pub const fn caps(&self) -> &Caps {
        match self.live {}
    }

    /// The bytes that give the terminal back, as `ready.teardown` carries them.
    #[cfg(unix)]
    pub(crate) fn teardown_bytes(&self) -> Vec<u8> {
        Teardown::new(&self.live.caps, &self.live.setup).bytes()
    }

    /// `probe` on the terminal `stdout` with `env`: the pty tests' entry point (13-tests.md
    /// §13.3).
    #[cfg(unix)]
    #[allow(clippy::trivially_copy_pass_by_ref, reason = "the same arguments as `probe`")]
    pub(crate) fn probe_with(
        stdout: BorrowedFd<'_>,
        hints: &Hints,
        options: &ProbeOptions,
        env: SessionEnv,
    ) -> Result<Probe, ProbeError> {
        let started = Instant::now();
        let active = ActiveGuard::take()?;
        if let Some(unsupported) = refusal(stdout, hints, env.job.as_ref())? {
            return Ok(Probe::Unsupported(unsupported));
        }
        let mut opened = Opened::open(stdout, active)?;
        let signals = signals::watch()?;
        opened.active.arm(signals);
        let tty = ProbeTty {
            input: opened.tty_in.as_fd(),
            output: opened.tty_out.as_fd(),
        };
        let ready = match probe::run(tty, hints, options, &env, started)? {
            Outcome::Ready(ready) => *ready,
            Outcome::Unsupported(unsupported) => {
                tracing::info!(%unsupported, "the probe declined");
                return Ok(Probe::Unsupported(unsupported));
            }
        };
        log_caps(&ready.caps);
        let teardown = Teardown::new(&ready.caps, &ready.setup);
        let wait = final_wait(ready.caps.route);
        opened.restore.state().set_teardown(teardown, wait);
        let Opened {
            restore,
            raw,
            active,
            tty_out,
            tty_in,
        } = opened;
        Ok(Probe::Ready(Self {
            live: Live {
                caps: ready.caps,
                setup: ready.setup,
                env,
                started,
                _tmux: ready.tmux,
                restore,
                raw,
                _active: active,
                signals,
                tty_out,
                tty_in,
            },
        }))
    }
}

/// What the probe picked, at info.
#[cfg(unix)]
fn log_caps(caps: &Caps) {
    tracing::info!(
        terminal = %caps.terminal,
        version = caps.version_text.as_deref().map(tracing::field::debug),
        backend = %BackendText(&caps.backend),
        route = ?caps.route,
        fence = ?caps.fence,
        sync = ?caps.sync,
        grid = %format_args!("{}x{}", caps.grid.cols, caps.grid.rows),
        cell = %format_args!("{}x{}", caps.cell.width, caps.cell.height),
        scale = caps.scale.get().get(),
        round_trip = ?caps.round_trip,
        notes = ?caps.notes,
        "the probe picked a backend"
    );
}

/// 04 §4.1 checks 3-6, before anything touches the terminal: the side-car runs them before it
/// tells the parent `probing`.
#[cfg(unix)]
pub(crate) fn refusal(
    stdout: BorrowedFd<'_>,
    hints: &Hints,
    job: &dyn JobControl,
) -> Result<Option<Unsupported>, ProbeError> {
    if !rustix::termios::isatty(stdout) {
        return Ok(Some(Unsupported::NotATerminal));
    }
    if !job.is_foreground(stdout).map_err(ProbeError::GetAttr)? {
        return Ok(Some(Unsupported::Background));
    }
    Ok(match hints.term() {
        None | Some("" | "dumb") => Some(Unsupported::DumbTerminal),
        Some("linux") => Some(Unsupported::LinuxConsole),
        Some(_) => None,
    })
}

/// The terminal opened and raw, with its fields in `Live`'s teardown order: dropping it on the
/// probe's `Unsupported` and error paths leaves the alternate screen, then restores the
/// settings, then frees the session flag.
#[cfg(unix)]
struct Opened {
    restore: RestoreGuard,
    raw: RawMode,
    active: ActiveGuard,
    tty_out: Arc<OwnedFd>,
    tty_in: Arc<OwnedFd>,
}

#[cfg(unix)]
impl Opened {
    fn open(stdout: BorrowedFd<'_>, active: ActiveGuard) -> Result<Self, ProbeError> {
        let (pair, path) = TtyPair::open_named(stdout)?;
        let saved = rustix::termios::tcgetattr(&pair.input)
            .map_err(|err| ProbeError::GetAttr(err.into()))?;
        let dup = pair.input.try_clone().map_err(|source| ProbeError::Open { path, source })?;
        let restore = RestoreGuard::new(Arc::new(RestoreState::new(saved, dup)));
        let tty_in = Arc::new(pair.input);
        let raw = RawMode::enter(Arc::clone(&tty_in), Arc::clone(restore.state()))?;
        Ok(Self {
            restore,
            raw,
            active,
            tty_out: Arc::new(pair.output),
            tty_in,
        })
    }
}

#[cfg(unix)]
impl SessionEnv {
    /// `/tmp`, `/dev/shm` on Linux, the deadline rule, `TmuxCommand` and the real job control.
    #[must_use]
    pub fn system() -> Self {
        Self {
            temp_base: PathBuf::from("/tmp"),
            shm_dir: cfg!(target_os = "linux").then(|| PathBuf::from("/dev/shm")),
            deadline: None,
            tmux: Arc::new(TmuxCommand::default()),
            job: Arc::new(SystemJob),
        }
    }
}

/// Job control on the real process group.
#[cfg(unix)]
#[derive(Debug)]
struct SystemJob;

#[cfg(unix)]
impl JobControl for SystemJob {
    fn is_foreground(&self, tty: BorrowedFd<'_>) -> io::Result<bool> {
        Ok(rustix::termios::tcgetpgrp(tty)? == rustix::process::getpgrp())
    }

    fn suspend(&self) -> io::Result<()> {
        Ok(rustix::process::kill_current_process_group(rustix::process::Signal::TSTP)?)
    }
}
