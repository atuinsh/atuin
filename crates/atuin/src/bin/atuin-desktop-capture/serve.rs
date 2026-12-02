//! The capture loop that the daemon drives over the helper's stdin and stdout.

#[cfg(test)]
mod tests;

use std::sync::Arc;

use atuin_common::rmp::frame::{FrameError, FrameWriter, forward_frames};
use atuin_common::secrets::Redactor;
use atuin_desktop_capture::link::{DaemonFrame, HelperFrame, HelperStatus, LinkConfig, Mode};
use atuin_desktop_capture::{
    AppFilter, Backend, Capture, Config, Limits, NextIds, Output, Parts, Record, Screen, Stopped,
    Timing, WaitingEdit,
};
use eyre::WrapErr as _;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio_util::task::AbortOnDropHandle;
use tracing::{debug, warn};

use crate::redact::AtuinRedactor;

/// How many commands from the daemon wait to be handled before the reader stops reading.
const QUEUED_COMMANDS: usize = 8;

/// How [`serve`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Served {
    /// The daemon sent `Shutdown` or closed the input.
    Finished,
    /// The desktop stopped sending events, as it does when the desktop session ends.
    DesktopEnded,
}

/// Captures from `backend` under the daemon's commands on `input`, and writes the records to
/// `output`.
///
/// Returns once the daemon sends `Shutdown` or closes `input`, or once the desktop stops.
///
/// # Errors
///
/// Fails when writing to `output` fails, and when the input fails or ends inside a frame.
pub async fn serve<B, R, W>(backend: B, input: R, output: W, build: &str) -> eyre::Result<Served>
where
    B: Backend,
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin,
{
    let mut output = FrameWriter::new(output);
    send(&mut output, &HelperFrame::Hello {
        build: build.to_owned(),
    })
    .await?;
    let mut commands = Commands::read(input);
    backend.pause();
    let screen = backend.screen();
    let mut phase = Phase::Unconfigured(Parts {
        backend,
        ids: NextIds::default(),
        screen,
    });
    loop {
        let command = match phase.wait(&mut commands, &mut output).await? {
            Interrupt::Command(command) => command,
            Interrupt::DesktopEnded => return Ok(Served::DesktopEnded),
        };
        phase = match phase.handle(command, &mut output).await? {
            Flow::Continue(phase) => phase,
            Flow::Done(served) => return Ok(served),
        };
    }
}

/// What interrupted the capture loop.
enum Interrupt {
    Command(Command),
    /// The desktop stopped sending events.
    DesktopEnded,
}

/// What arrived from the daemon.
enum Command {
    Frame(DaemonFrame),
    /// A frame failed to read in a way that leaves the input at an unknown position.
    Unreadable(FrameError),
    /// The daemon closed the input.
    InputEnded,
}

/// Whether the capture loop goes on after a command.
#[expect(
    clippy::large_enum_variant,
    reason = "a flow is handled right away, so boxing the phase would only add an allocation"
)]
enum Flow<B: Backend> {
    Continue(Phase<B>),
    Done(Served),
}

/// Forwards the records of `capture` and the state of the screen to `output`, and answers pings
/// until another command arrives.
async fn next_command<B, W>(
    capture: &mut Capture<B>,
    commands: &mut Commands,
    output: &mut FrameWriter<W>,
) -> eyre::Result<Interrupt>
where
    B: Backend,
    W: AsyncWrite + Unpin,
{
    loop {
        // Dropping `capture.next()` can lose a window event, so a ping is answered while the
        // same `next()` waits. Every other command stops this capture, which makes the loss
        // acceptable.
        let mut next = std::pin::pin!(capture.next_output());
        let next = loop {
            tokio::select! {
                biased;
                command = commands.next() => match command {
                    Command::Frame(DaemonFrame::Ping) => send(output, &HelperFrame::Pong).await?,
                    command => return Ok(Interrupt::Command(command)),
                },
                next = &mut next => break next,
            }
        };
        match next {
            Some(item) => send_output(output, item).await?,
            None => return Ok(Interrupt::DesktopEnded),
        }
    }
}

/// Discards the events of `backend` until a command arrives.
///
/// Reading the events keeps the platform's queue from filling up, and keeps the events of a
/// pause from being replayed once capture resumes.
async fn discard_until_command<B: Backend>(backend: &mut B, commands: &mut Commands) -> Interrupt {
    let mut discarded: u64 = 0;
    let interrupt = loop {
        tokio::select! {
            biased;
            command = commands.next() => break Interrupt::Command(command),
            event = backend.next() => match event {
                Some(_) => discarded += 1,
                None => break Interrupt::DesktopEnded,
            },
        }
    };
    if discarded > 0 {
        debug!("discarded {discarded} desktop events while capture was not running");
    }
    interrupt
}

/// The commands that the daemon sends.
struct Commands {
    frames: mpsc::Receiver<Result<DaemonFrame, FrameError>>,
    /// The task that reads the frames, so that the capture loop can wait on the channel.
    _reader: AbortOnDropHandle<()>,
}

impl Commands {
    fn read<R: AsyncRead + Unpin + Send + 'static>(input: R) -> Self {
        let (sender, frames) = mpsc::channel(QUEUED_COMMANDS);
        let reader = tokio::spawn(forward_frames(input, sender));
        Self {
            frames,
            _reader: AbortOnDropHandle::new(reader),
        }
    }

    /// Waits for the next command, or for the end of the input.
    async fn next(&mut self) -> Command {
        match self.frames.recv().await {
            Some(Ok(frame)) => Command::Frame(frame),
            Some(Err(error)) => Command::Unreadable(error),
            None => Command::InputEnded,
        }
    }
}

/// Where the link stands with respect to the daemon's commands.
#[expect(
    clippy::large_enum_variant,
    reason = "one phase lives at a time, so boxing the capture would only add an allocation"
)]
enum Phase<B: Backend> {
    /// Waiting for the first `Configure`.
    Unconfigured(Parts<B>),
    Running {
        capture: Capture<B>,
        /// The redactor that `capture` uses, which the capture hands out again when it stops.
        redactor: Arc<Redactor>,
    },
    Paused {
        parts: Parts<B>,
        settings: Settings,
        /// The screen state last reported to the daemon, so resuming can resync if the screen
        /// locked or unlocked while capture was paused.
        daemon_screen: Screen,
    },
}

impl<B: Backend> Phase<B> {
    /// Waits for a command that this phase does not answer by itself, or for the end of the
    /// desktop.
    async fn wait<W>(
        &mut self,
        commands: &mut Commands,
        output: &mut FrameWriter<W>,
    ) -> eyre::Result<Interrupt>
    where
        W: AsyncWrite + Unpin,
    {
        match self {
            Self::Running { capture, .. } => next_command(capture, commands, output).await,
            Self::Unconfigured(Parts { backend, .. })
            | Self::Paused {
                parts: Parts { backend, .. },
                ..
            } => Ok(discard_until_command(backend, commands).await),
        }
    }

    /// Carries out `command`.
    async fn handle<W>(self, command: Command, output: &mut FrameWriter<W>) -> eyre::Result<Flow<B>>
    where
        W: AsyncWrite + Unpin,
    {
        let phase = match command {
            Command::Frame(DaemonFrame::Configure { config, mode }) => {
                self.configure(config, mode, output).await?
            }
            Command::Frame(DaemonFrame::Pause) => self.pause(output).await?,
            Command::Frame(DaemonFrame::Resume) => self.resume(output).await?,
            Command::Frame(DaemonFrame::Ping) => {
                send(output, &HelperFrame::Pong).await?;
                self
            }
            Command::Frame(DaemonFrame::Shutdown) | Command::InputEnded => {
                self.finish(output).await?;
                return Ok(Flow::Done(Served::Finished));
            }
            Command::Unreadable(error) => {
                if let Err(finish_error) = self.finish(output).await {
                    warn!(
                        error = %finish_error,
                        "could not drain capture after an unreadable command"
                    );
                }
                return Err(error).wrap_err("reading a command from the daemon");
            }
        };
        Ok(Flow::Continue(phase))
    }

    /// Takes on `config`, and lands in `mode`. A change of mode sends the status that `pause`
    /// or `resume` sends.
    async fn configure<W>(
        self,
        config: LinkConfig,
        mode: Mode,
        output: &mut FrameWriter<W>,
    ) -> eyre::Result<Self>
    where
        W: AsyncWrite + Unpin,
    {
        let settings = Settings::from(config);
        let (parts, daemon_screen, notice) = match self {
            Self::Unconfigured(parts) => {
                send(output, &HelperFrame::Status(HelperStatus::Connected)).await?;
                (parts, Screen::Unlocked, ResumeNotice::None)
            }
            Self::Running { capture, .. } => {
                // The new configuration may leave out the followed window, so the edit that waits
                // there is dropped.
                let Stopped { parts, .. } = drain(capture, WaitingEdit::Discard, output).await?;
                let daemon_screen = parts.screen;
                if mode == Mode::Paused {
                    parts.backend.pause();
                    send(output, &HelperFrame::Status(HelperStatus::Paused)).await?;
                }
                (parts, daemon_screen, ResumeNotice::None)
            }
            Self::Paused {
                parts,
                daemon_screen,
                ..
            } => (parts, daemon_screen, ResumeNotice::Resumed),
        };
        Ok(match mode {
            Mode::Running => settings.start(parts, daemon_screen, notice, output).await?,
            Mode::Paused => Self::Paused {
                parts,
                settings,
                daemon_screen,
            },
        })
    }

    async fn pause<W: AsyncWrite + Unpin>(self, output: &mut FrameWriter<W>) -> eyre::Result<Self> {
        match self {
            Self::Running { capture, redactor } => {
                let Stopped { parts, config } = drain(capture, WaitingEdit::Read, output).await?;
                let daemon_screen = parts.screen;
                parts.backend.pause();
                send(output, &HelperFrame::Status(HelperStatus::Paused)).await?;
                Ok(Self::Paused {
                    parts,
                    settings: Settings { config, redactor },
                    daemon_screen,
                })
            }
            Self::Paused { .. } => {
                debug!("the daemon paused capture, which was paused already");
                Ok(self)
            }
            Self::Unconfigured(_) => {
                warn!("the daemon paused capture before configuring it");
                Ok(self)
            }
        }
    }

    async fn resume<W: AsyncWrite + Unpin>(
        self,
        output: &mut FrameWriter<W>,
    ) -> eyre::Result<Self> {
        match self {
            Self::Paused {
                parts,
                settings,
                daemon_screen,
            } => settings.start(parts, daemon_screen, ResumeNotice::Resumed, output).await,
            Self::Running { .. } => {
                debug!("the daemon resumed capture, which was running already");
                Ok(self)
            }
            Self::Unconfigured(_) => {
                warn!("the daemon resumed capture before configuring it");
                Ok(self)
            }
        }
    }

    /// Ends capture, and sends the records that close it.
    ///
    /// The edit that waits in the followed window is dropped. The daemon shuts the helper down
    /// when capture is turned off, and a read after that would store what the user no longer
    /// wants captured.
    async fn finish<W: AsyncWrite + Unpin>(self, output: &mut FrameWriter<W>) -> eyre::Result<()> {
        if let Self::Running { capture, .. } = self {
            drain(capture, WaitingEdit::Discard, output).await?;
        }
        Ok(())
    }
}

/// Stops `capture`, sends the records and screen changes that it still yields, and gives its
/// backend, next ids, screen state, and configuration back.
async fn drain<B, W>(
    mut capture: Capture<B>,
    edit: WaitingEdit,
    output: &mut FrameWriter<W>,
) -> eyre::Result<Stopped<B>>
where
    B: Backend,
    W: AsyncWrite + Unpin,
{
    capture.stop(edit).await;
    while let Some(item) = capture.next_output().await {
        send_output(output, item).await?;
    }
    Ok(capture.into_stopped())
}

/// What one `Configure` asks for, in the form that a [`Capture`] takes.
struct Settings {
    config: Config,
    redactor: Arc<Redactor>,
}

impl From<LinkConfig> for Settings {
    fn from(config: LinkConfig) -> Self {
        let patterns = config.secret_patterns.iter().filter_map(|pattern| {
            regex::Regex::new(pattern)
                .inspect_err(|error| warn!("skipping the secret pattern {pattern:?}: {error}"))
                .ok()
        });
        let default_timing = Timing::default();
        let max_poll_interval =
            default_timing.max_poll_interval.max(config.poll_interval.unwrap_or_default());
        Self {
            config: Config {
                timing: Timing {
                    poll_interval: config.poll_interval,
                    max_poll_interval,
                    ..default_timing
                },
                limits: Limits {
                    budget: config.read_budget,
                    ..Limits::default()
                },
                filter: AppFilter {
                    scope: config.scope,
                    excluded: config.excluded,
                },
                private_windows: config.private_windows,
                ..Config::default()
            },
            redactor: Arc::new(Redactor::new(patterns.collect(), config.builtin_secrets)),
        }
    }
}

/// Whether starting a capture reports that the helper resumed from a pause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResumeNotice {
    /// Capture wasn't paused.
    None,
    /// Capture was paused, so send `Resumed` after syncing any screen state that the daemon
    /// needs.
    Resumed,
}

impl Settings {
    /// Resumes the backend, reconciles the screen state with the daemon, and starts a capture
    /// that continues the ids of `parts`, so that ids stay unique for as long as the helper runs.
    async fn start<B, W>(
        self,
        mut parts: Parts<B>,
        daemon_screen: Screen,
        notice: ResumeNotice,
        output: &mut FrameWriter<W>,
    ) -> eyre::Result<Phase<B>>
    where
        B: Backend,
        W: AsyncWrite + Unpin,
    {
        parts.screen = parts.backend.screen();
        let report_screen = match notice {
            ResumeNotice::None => parts.screen != daemon_screen,
            // When resuming from a pause, always report a locked screen before `Resumed` so the
            // daemon settles to `ScreenLocked` even if the daemon reset its phase to `Starting`.
            ResumeNotice::Resumed => {
                parts.screen == Screen::Locked || parts.screen != daemon_screen
            }
        };
        if report_screen {
            send_screen(output, parts.screen).await?;
        }
        if notice == ResumeNotice::Resumed {
            send(output, &HelperFrame::Status(HelperStatus::Resumed)).await?;
        }
        parts.backend.resume();
        let capture = Capture::resume(parts, self.config)
            .with_redactor(AtuinRedactor(Arc::clone(&self.redactor)));
        Ok(Phase::Running {
            capture,
            redactor: self.redactor,
        })
    }
}

async fn send_output<W: AsyncWrite + Unpin>(
    output: &mut FrameWriter<W>,
    item: Output,
) -> eyre::Result<()> {
    match item {
        Output::Record(record) => send_record(output, record).await,
        Output::Screen(screen) => send_screen(output, screen).await,
    }
}

async fn send_screen<W: AsyncWrite + Unpin>(
    output: &mut FrameWriter<W>,
    screen: Screen,
) -> eyre::Result<()> {
    let status = match screen {
        Screen::Locked => HelperStatus::ScreenLocked,
        Screen::Unlocked => HelperStatus::ScreenUnlocked,
    };
    send(output, &HelperFrame::Status(status)).await
}

/// Sends a record, and drops a record that cannot be written as a frame.
async fn send_record<W: AsyncWrite + Unpin>(
    output: &mut FrameWriter<W>,
    record: Record,
) -> eyre::Result<()> {
    match output.send(&HelperFrame::Record(record)).await {
        Err(error @ (FrameError::Encode(_) | FrameError::TooLarge { .. })) => {
            warn!("dropping a record: {error}");
            Ok(())
        }
        written => written.wrap_err("writing a record to the daemon"),
    }
}

async fn send<W: AsyncWrite + Unpin>(
    output: &mut FrameWriter<W>,
    frame: &HelperFrame,
) -> eyre::Result<()> {
    output.send(frame).await.wrap_err("writing to the daemon")
}
