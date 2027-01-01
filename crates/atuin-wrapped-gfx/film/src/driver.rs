//! The parent's side of the wire: spawns the side-car, streams the film, backstops it.
//!
//! The driver owns the side-car from spawn to exit (design 01 §1.4-§1.8). It writes `film` at
//! once, `scenes` when the facts load, a `report` per action and `stop` when the facts fail. Two
//! tasks move the lines: one writes to the side-car's stdin, one reads its stdout from the first
//! instant. A side-car that stays quiet past a backstop gets SIGTERM, then SIGKILL; after any
//! abnormal end the driver puts the terminal back from what the side-car said it had done to it.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::future::{self, Future};
use std::io::{self, Write as _};
use std::os::unix::process::ExitStatusExt as _;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::{ExitStatus, Stdio};
use std::task::{Context, Poll};
use std::time::Duration;

use base64::Engine as _;
use rustix::process::{Pid, Signal};
use rustix::termios::Termios;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::wire::{
    ActionId, Declined, Ended, FilmScenes, FilmStart, FromSidecar, Prose, Report, Stop, ToSidecar,
};
use crate::{ANY_TERMINAL, COMMAND, Exit, PROTOCOL, Terminals};

/// The facts, loading.
pub type Load<'a, T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'a>>;

/// What the parent hands the driver.
pub struct Launch<'a, T, E> {
    /// The running atuin, which plays the side-car with [`COMMAND`].
    pub binary: PathBuf,
    pub film: FilmStart,
    pub load: Load<'a, T, E>,
    /// The session runs over SSH: the longer backstops of design 01 §1.7.
    pub remote: bool,
    pub terminals: Terminals,
}

pub enum Outcome<'a, T, E> {
    /// The film played; `ended` if the side-car sent it.
    Played {
        ended: Option<Ended>,
        exit: ExitStatus,
    },
    /// Play the cell film with `load`, maybe half-done or already done.
    Declined {
        load: Load<'a, T, E>,
        reason: Option<Declined>,
    },
    /// The facts failed and the side-car was stopped.
    LoadFailed(E),
}

#[derive(Debug, thiserror::Error)]
pub enum DriverError {
    #[error("failed to start {path}: {source}", path = .path.display())]
    Spawn {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("the shader film failed: {0}")]
    Failed(String),
    #[error("the shader film ended with {0}")]
    Crashed(ExitStatus),
    #[error("failed to talk to the shader film: {0}")]
    Io(#[source] std::io::Error),
}

/// An action that is running, and its report once it has run.
pub type Performing<'a> = Pin<Box<dyn Future<Output = Prose> + Send + 'a>>;

/// Runs the side-car until it plays the film or declines (design 01 §1.4-§1.8).
///
/// A side-car that can't start, never answers or dies before its first frame is a decline.
/// Once `ready` arrives, SIGINT, SIGTERM, SIGHUP and SIGQUIT go to the side-car instead of this
/// process, for the rest of the process.
///
/// # Errors
/// The side-car failed after `started`, crashed after it, or its pipes broke.
pub async fn play<'a, T: Send + 'a, E: Send + 'a>(
    launch: Launch<'a, T, E>,
    scenes: &(dyn Fn(&T) -> FilmScenes + Sync + 'a),
    perform: &mut (dyn FnMut(ActionId) -> Performing<'a> + Send + 'a),
) -> Result<Outcome<'a, T, E>, DriverError> {
    let mut terminal = StdoutTerminal::save();
    let backstops = match launch.terminals {
        Terminals::Proven => Backstops::DEFAULT,
        Terminals::Any => Backstops::ANY_TERMINAL,
    };
    drive(launch, scenes, perform, &backstops, &mut terminal).await
}

/// How long the driver waits on the side-car in each phase (design 01 §1.7).
#[derive(Debug, Clone, Copy)]
struct Backstops {
    /// Spawn to `ready` or `declined`: the probe's 1 s, the GPU's 1 s in parallel, and slack.
    answer: Duration,
    /// The same with SSH hints, where the probe waits 2.5 s.
    answer_remote: Duration,
    /// `ready` to `started`.
    first_frame: Duration,
    /// `stop` to exit: the teardown's last DA1 waits up to 1 s over SSH.
    stop: Duration,
    /// `declined` or `ended` to exit.
    exit: Duration,
    /// SIGTERM to SIGKILL.
    kill: Duration,
}

impl Backstops {
    const DEFAULT: Self = Self {
        answer: Duration::from_secs(2),
        answer_remote: Duration::from_secs(4),
        first_frame: Duration::from_secs(10),
        stop: Duration::from_secs(3),
        exit: Duration::from_secs(1),
        kill: Duration::from_secs(1),
    };

    /// [`Self::DEFAULT`] with the side-car's 10 s for a slow GPU under [`Terminals::Any`].
    const ANY_TERMINAL: Self = Self {
        answer: Duration::from_secs(12),
        answer_remote: Duration::from_secs(14),
        ..Self::DEFAULT
    };
}

/// How long to keep reading lines after the exit: the side-car's last lines may still be in the
/// pipe, and an orphan holding the pipe must not hold up the parent.
const DRAIN: Duration = Duration::from_millis(100);

/// Lines over this are a protocol error (design 01 §1.3).
const MAX_LINE_BYTES: usize = 16 << 20;

/// What `CSI ?25h CSI ?1049l` undoes: the probe's alternate screen and hidden cursor.
const LEAVE_PROBE: &[u8] = b"\x1b[?25h\x1b[?1049l";
/// The query that ends a teardown, so the side-car knows the terminal took it.
const DA1: &[u8] = b"\x1b[c";

/// The parent's terminal: where the side-car's stderr goes, and the repair after an abnormal end.
trait Terminal {
    fn stderr(&self) -> Stdio;
    /// Puts the settings saved before the spawn back, drops typed input, then writes `bytes`.
    fn repair(&mut self, bytes: &[u8]);
}

/// The terminal on this process's stdout, its settings saved at construction.
struct StdoutTerminal {
    /// `None` when stdout is not a terminal.
    saved: Option<Termios>,
}

impl StdoutTerminal {
    fn save() -> Self {
        Self {
            saved: rustix::termios::tcgetattr(rustix::stdio::stdout()).ok(),
        }
    }
}

impl Terminal for StdoutTerminal {
    fn stderr(&self) -> Stdio {
        Stdio::from(io::stdout())
    }

    fn repair(&mut self, bytes: &[u8]) {
        let fd = rustix::stdio::stdout();
        if let Some(saved) = &self.saved {
            if let Err(err) =
                rustix::termios::tcsetattr(fd, rustix::termios::OptionalActions::Now, saved)
            {
                tracing::warn!(%err, "failed to restore the terminal settings");
            }
            if let Err(err) = rustix::termios::tcflush(fd, rustix::termios::QueueSelector::IFlush) {
                tracing::warn!(%err, "failed to drop the input typed during the shader film");
            }
        }
        if bytes.is_empty() {
            return;
        }
        let mut out = io::stdout().lock();
        if let Err(err) = out.write_all(bytes).and_then(|()| out.flush()) {
            tracing::warn!(%err, "failed to write the terminal's teardown");
        }
    }
}

/// How far the side-car got with the terminal, for the repair (design 01 §1.6 step 4).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum Touched {
    #[default]
    Nothing,
    Probing,
    Ready {
        teardown: Vec<u8>,
    },
}

/// What an abnormal end writes to give the screen back. The teardown's closing DA1 is left out
/// because nothing reads its answer here, and the shell would echo it.
fn repair_bytes(touched: &Touched) -> &[u8] {
    match touched {
        // Leaving an alternate screen never entered moves the cursor in tmux and xterm.
        Touched::Nothing => &[],
        Touched::Probing => LEAVE_PROBE,
        Touched::Ready { teardown } => teardown.strip_suffix(DA1).unwrap_or(teardown),
    }
}

/// What the side-car said so far.
#[derive(Debug, Default)]
struct Seen {
    touched: Touched,
    /// `hello` named a protocol other than ours.
    refused: bool,
    ready_at: Option<Instant>,
    started: bool,
    declined: Option<Declined>,
    ended: Option<Ended>,
    /// When `declined` or `ended` arrived.
    last_at: Option<Instant>,
    /// When the driver wrote `stop`.
    stop_at: Option<Instant>,
    /// A signal went to the side-car.
    forwarded: bool,
}

impl Seen {
    fn observe(&mut self, message: &FromSidecar, now: Instant) {
        match message {
            FromSidecar::Hello(hello) => self.refused = hello.protocol != PROTOCOL,
            FromSidecar::Probing => self.touched = Touched::Probing,
            FromSidecar::Ready(ready) => {
                let teardown = base64::engine::general_purpose::STANDARD
                    .decode(&ready.teardown)
                    .unwrap_or_else(|err| {
                        tracing::warn!(%err, "`ready.teardown` is not base64");
                        LEAVE_PROBE.to_vec()
                    });
                self.touched = Touched::Ready { teardown };
                self.ready_at = Some(now);
            }
            FromSidecar::Declined(declined) => {
                self.declined = Some(declined.clone());
                self.last_at = Some(now);
            }
            FromSidecar::Started(_) => self.started = true,
            FromSidecar::Ended(ended) => {
                self.ended = Some(ended.clone());
                self.last_at = Some(now);
            }
            FromSidecar::Act(_) | FromSidecar::Unknown => {}
        }
    }

    /// When the side-car must have moved on, or `None` while the film plays.
    fn deadline(&self, spawned: Instant, backstops: &Backstops, remote: bool) -> Option<Instant> {
        if self.refused {
            return Some(spawned);
        }
        if let Some(at) = self.last_at {
            return at.checked_add(backstops.exit);
        }
        if let Some(at) = self.stop_at {
            return at.checked_add(backstops.stop);
        }
        if self.started {
            return None;
        }
        if let Some(at) = self.ready_at {
            return at.checked_add(backstops.first_frame);
        }
        spawned.checked_add(if remote {
            backstops.answer_remote
        } else {
            backstops.answer
        })
    }

    /// The side-car ended without saying so, or a signal ended it.
    fn abnormal(&self, status: ExitStatus) -> bool {
        status.signal().is_some() || (self.declined.is_none() && self.ended.is_none())
    }
}

/// What an exit means for the parent (design 01 §1.5).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Verdict {
    Played,
    Declined,
    /// It stopped after the driver's `stop`.
    Stopped,
    /// It failed after its first frame, saying why.
    Failed(String),
    /// It ended some other way after its first frame.
    Crashed,
}

/// The rows of design 01 §1.5 for exit `code`, `None` when a signal ended the process.
fn verdict(code: Option<i32>, seen: &Seen) -> Verdict {
    if seen.declined.is_some() || code == Some(i32::from(Exit::Declined.code())) {
        return Verdict::Declined;
    }
    match code.and_then(Exit::from_code) {
        Some(Exit::Finished | Exit::Quit) => return Verdict::Played,
        Some(Exit::Stopped) if seen.stop_at.is_some() => return Verdict::Stopped,
        Some(Exit::Failed) if seen.started => {
            let error = seen.ended.as_ref().and_then(|ended| ended.error.clone());
            return Verdict::Failed(error.unwrap_or_else(|| "no reason given".to_owned()));
        }
        Some(Exit::Failed | Exit::Usage | Exit::Declined | Exit::Stopped) | None => {}
    }
    // 128 + n: the side-car ran its teardown for signal n, as the parent now should.
    let signalled = code.is_some_and(|code| code > 128);
    if signalled && (seen.started || seen.forwarded) {
        Verdict::Played
    } else if seen.started {
        Verdict::Crashed
    } else {
        Verdict::Declined
    }
}

/// The facts as Taylor's player takes them.
enum Facts<'a, T, E> {
    Loading(Load<'a, T, E>),
    Loaded(T),
    Failed(E),
}

impl<'a, T: Send + 'a, E: Send + 'a> Facts<'a, T, E> {
    const fn is_loading(&self) -> bool {
        matches!(self, Self::Loading(_))
    }

    /// The load's result; never resolves once it has.
    async fn loaded(&mut self) -> Result<T, E> {
        match self {
            Self::Loading(load) => load.as_mut().await,
            Self::Loaded(_) | Self::Failed(_) => future::pending().await,
        }
    }

    /// The load, still running or finished.
    fn into_load(self) -> Load<'a, T, E> {
        match self {
            Self::Loading(load) => load,
            Self::Loaded(facts) => Box::pin(future::ready(Ok(facts))),
            Self::Failed(err) => Box::pin(future::ready(Err(err))),
        }
    }
}

/// INT, TERM, HUP and QUIT, caught so that they reach the side-car (design 01 §1.8).
struct Forward {
    streams: Vec<(tokio::signal::unix::Signal, Signal)>,
}

impl Forward {
    fn listen() -> io::Result<Self> {
        let kinds = [
            (SignalKind::interrupt(), Signal::INT),
            (SignalKind::terminate(), Signal::TERM),
            (SignalKind::hangup(), Signal::HUP),
            (SignalKind::quit(), Signal::QUIT),
        ];
        let streams = kinds
            .into_iter()
            .map(|(kind, sig)| Ok((signal(kind)?, sig)))
            .collect::<io::Result<_>>()?;
        Ok(Self { streams })
    }

    fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Signal> {
        for (stream, sig) in &mut self.streams {
            if let Poll::Ready(Some(())) = stream.poll_recv(cx) {
                return Poll::Ready(*sig);
            }
        }
        Poll::Pending
    }
}

fn pid(child: &Child) -> Option<Pid> {
    child.id().and_then(|id| i32::try_from(id).ok()).and_then(Pid::from_raw)
}

/// SIGTERM, then SIGKILL `kill` later.
async fn terminate(child: &mut Child, kill: Duration) -> io::Result<ExitStatus> {
    if let Some(pid) = pid(child)
        && let Err(err) = rustix::process::kill_process(pid, Signal::TERM)
    {
        tracing::debug!(%err, "failed to send SIGTERM to the side-car");
    }
    if let Ok(status) = tokio::time::timeout(kill, child.wait()).await {
        return status;
    }
    tracing::warn!("the side-car outlived SIGTERM; sending SIGKILL");
    child.kill().await?;
    child.wait().await
}

async fn until(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => future::pending().await,
    }
}

/// Writes each message as one JSON line until the channel closes or the side-car stops reading.
async fn write_messages(mut stdin: ChildStdin, mut messages: mpsc::UnboundedReceiver<ToSidecar>) {
    while let Some(message) = messages.recv().await {
        let mut line = match serde_json::to_vec(&message) {
            Ok(line) => line,
            Err(err) => {
                tracing::warn!(%err, "failed to encode a message for the side-car");
                continue;
            }
        };
        line.push(b'\n');
        let written = async {
            stdin.write_all(&line).await?;
            stdin.flush().await
        };
        if let Err(err) = written.await {
            tracing::debug!(%err, "the side-car stopped reading");
            return;
        }
    }
}

/// Reads the side-car's lines until end of file, a read error or a line over the limit.
async fn read_messages(mut stdout: ChildStdout, messages: mpsc::UnboundedSender<FromSidecar>) {
    let mut buf = Vec::new();
    let mut searched = 0;
    loop {
        let newline = buf.get(searched..).and_then(|rest| rest.iter().position(|&b| b == b'\n'));
        if let Some(end) = newline {
            let line = buf.drain(..=searched + end).collect::<Vec<u8>>();
            searched = 0;
            match serde_json::from_slice::<FromSidecar>(&line) {
                Ok(message) => {
                    if messages.send(message).is_err() {
                        return;
                    }
                }
                Err(err) => {
                    tracing::debug!(%err, "the side-car wrote a line that is not a message");
                }
            }
            continue;
        }
        searched = buf.len();
        if buf.len() > MAX_LINE_BYTES {
            tracing::warn!("the side-car wrote a line over {MAX_LINE_BYTES} bytes");
            return;
        }
        buf.reserve(8 << 10);
        match stdout.read_buf(&mut buf).await {
            Ok(0) => return,
            Ok(_) => {}
            Err(err) => {
                tracing::debug!(%err, "failed to read from the side-car");
                return;
            }
        }
    }
}

/// [`play`] with its backstops and terminal given.
async fn drive<'a, T: Send + 'a, E: Send + 'a>(
    launch: Launch<'a, T, E>,
    scenes: &(dyn Fn(&T) -> FilmScenes + Sync + 'a),
    perform: &mut (dyn FnMut(ActionId) -> Performing<'a> + Send + 'a),
    backstops: &Backstops,
    terminal: &mut (dyn Terminal + Send),
) -> Result<Outcome<'a, T, E>, DriverError> {
    let Launch {
        binary,
        film,
        load,
        remote,
        terminals,
    } = launch;
    let mut facts = Facts::Loading(load);
    let spawned = Instant::now();
    let child = Command::new(&binary)
        .args(COMMAND)
        .args(["--protocol", &PROTOCOL.to_string()])
        .args((terminals == Terminals::Any).then_some(ANY_TERMINAL))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(terminal.stderr())
        .kill_on_drop(true)
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(err) => {
            tracing::warn!(%err, path = %binary.display(), "failed to start the side-car");
            return Ok(Outcome::Declined {
                load: facts.into_load(),
                reason: None,
            });
        }
    };
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        tracing::warn!("the side-car has no pipes");
        terminate(&mut child, backstops.kill).await.map_err(DriverError::Io)?;
        return Ok(Outcome::Declined {
            load: facts.into_load(),
            reason: None,
        });
    };
    let (to_child, outgoing) = mpsc::unbounded_channel();
    let (incoming_tx, mut incoming) = mpsc::unbounded_channel();
    tokio::spawn(write_messages(stdin, outgoing));
    tokio::spawn(read_messages(stdout, incoming_tx));
    send(&to_child, ToSidecar::Film(film));

    let mut seen = Seen::default();
    let mut reports = BTreeMap::<ActionId, Prose>::new();
    // The card's copy runs on every `c`, as hers does; any other action runs once.
    let mut copy = None;
    let mut forward: Option<Forward> = None;
    let mut closed = false;
    let status = loop {
        let deadline = seen.deadline(spawned, backstops, remote);
        tokio::select! {
            status = child.wait() => break status.map_err(DriverError::Io)?,
            message = incoming.recv(), if !closed => {
                let Some(message) = message else {
                    closed = true;
                    continue;
                };
                seen.observe(&message, Instant::now());
                match message {
                    FromSidecar::Ready(_) => forward = listen(),
                    FromSidecar::Act(act) => {
                        let prose = if copy == Some(act.id) {
                            perform(act.id).await
                        } else {
                            match reports.entry(act.id) {
                                Entry::Occupied(report) => report.get().clone(),
                                Entry::Vacant(report) => {
                                    report.insert(perform(act.id).await).clone()
                                }
                            }
                        };
                        send(&to_child, ToSidecar::Report(Report { id: act.id, prose }));
                    }
                    FromSidecar::Hello(_)
                    | FromSidecar::Probing
                    | FromSidecar::Declined(_)
                    | FromSidecar::Started(_)
                    | FromSidecar::Ended(_)
                    | FromSidecar::Unknown => {}
                }
            }
            loaded = facts.loaded(), if facts.is_loading() => match loaded {
                Ok(loaded) => {
                    let film = scenes(&loaded);
                    copy = film.card.as_ref().map(|card| card.copy);
                    send(&to_child, ToSidecar::Scenes(film));
                    facts = Facts::Loaded(loaded);
                }
                Err(err) => {
                    send(&to_child, ToSidecar::Stop(Stop { error: None }));
                    seen.stop_at = Some(Instant::now());
                    facts = Facts::Failed(err);
                }
            },
            sig = future::poll_fn(|cx| forward.as_mut().map_or(Poll::Pending, |f| f.poll_recv(cx))) => {
                if let Some(pid) = pid(&child) {
                    match rustix::process::kill_process(pid, sig) {
                        Ok(()) => seen.forwarded = true,
                        Err(err) => tracing::warn!(%err, "failed to pass a signal to the side-car"),
                    }
                }
            }
            () = until(deadline) => {
                tracing::warn!(?seen, "the side-car missed its backstop");
                break terminate(&mut child, backstops.kill).await.map_err(DriverError::Io)?;
            }
        }
    };
    drain(&mut incoming, &mut seen).await;
    if seen.abnormal(status) {
        terminal.repair(repair_bytes(&seen.touched));
    }
    let verdict = verdict(status.code(), &seen);
    tracing::debug!(%status, ?verdict, "the side-car exited");
    let facts = match facts {
        Facts::Failed(err) => return Ok(Outcome::LoadFailed(err)),
        facts @ (Facts::Loading(_) | Facts::Loaded(_)) => facts,
    };
    match verdict {
        Verdict::Played => Ok(Outcome::Played {
            ended: seen.ended,
            exit: status,
        }),
        // `stop` goes out only when the facts failed, which returned above.
        Verdict::Declined | Verdict::Stopped => Ok(Outcome::Declined {
            load: facts.into_load(),
            reason: seen.declined,
        }),
        Verdict::Failed(error) => Err(DriverError::Failed(error)),
        Verdict::Crashed => Err(DriverError::Crashed(status)),
    }
}

fn send(to_child: &mpsc::UnboundedSender<ToSidecar>, message: ToSidecar) {
    if to_child.send(message).is_err() {
        tracing::debug!("the side-car's stdin is closed");
    }
}

fn listen() -> Option<Forward> {
    Forward::listen()
        .inspect_err(|err| tracing::warn!(%err, "failed to catch signals for the side-car"))
        .ok()
}

/// Records the lines the side-car wrote before it exited.
async fn drain(incoming: &mut mpsc::UnboundedReceiver<FromSidecar>, seen: &mut Seen) {
    let last = Instant::now().checked_add(DRAIN).unwrap_or_else(Instant::now);
    while let Ok(Some(message)) = tokio::time::timeout_at(last, incoming.recv()).await {
        seen.observe(&message, Instant::now());
    }
}
