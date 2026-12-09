//! The probe after the terminal is open and raw (04-detection.md §4.2 steps 5-7, §4.3-§4.8).
//!
//! One write enters the alternate screen and sends batch A, ending in DA1; answers come in order,
//! so DA1 closes the batch. A terminal with no kitty `OK`, no sixel and no tmux is told "no" at
//! once. Otherwise a 20 ms grace read folds in late answers and two idle DA1 round trips time the
//! route. Under tmux, batch B asks the outer terminal through passthrough, and only its wrapped DA1
//! proves passthrough works. [`decide`] then picks; the probe objects are unlinked and the screen
//! cleared whatever the outcome.

use std::collections::VecDeque;
use std::io;
use std::os::fd::BorrowedFd;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use rustix::termios::{QueueSelector, tcflush};

use super::decide::{Answers, Decision, Outer, decide};
use super::parse::{Answer, Parsed, Parser};
use super::tmux::{self, PassthroughGuard, TmuxControl, TmuxError};
use super::tty::window_size;
use super::{
    Backend, BackendChoice, Caps, Hints, KittySetup, PlaySetup, ProbeError, ProbeOptions,
    ResizeReports, SessionEnv, SixelRegisters, Ssh, TmuxPassthrough, Unsupported, WindowSize,
};
use crate::kitty::{
    self, ImageIds, MediaName, Names, OUTER_DIRECT, OUTER_SHM, OUTER_TEMP_FILE, OUTER_TRANSIENT,
    PROBE_DIRECT, PROBE_SHM, PROBE_TEMP_FILE, PROBE_TRANSIENT, PROBE_ZLIB, Query,
};
use crate::seed::process_seed;

/// The DA1 deadline (04-detection.md §4.4); the slowest measured batch took 3.5 ms.
const DEADLINE: Duration = Duration::from_millis(1000);
const SSH_DEADLINE: Duration = Duration::from_millis(2500);
/// How long late answers (resize reports, a slow XTVERSION) may follow DA1.
const GRACE: Duration = Duration::from_millis(20);
/// How long the outer DA1 may follow tmux's `CSI 0n` before passthrough counts as off.
const PASSTHROUGH_WAIT: Duration = Duration::from_millis(500);
const IDLE_ROUND_TRIPS: usize = 2;

/// Alternate screen, hidden cursor.
const ENTER: &[u8] = b"\x1b[?1049h\x1b[?25l";
const DA1: &[u8] = b"\x1b[c";
/// Some terminals leave the `p` of DECRQM on screen.
const CLEAR: &[u8] = b"\x1b[2J";
const RESIZE_REPORTS_ON: &[u8] = b"\x1b[?2048h";
/// The sixel register count back to the terminal's default.
const RESET_REGISTERS: &[u8] = b"\x1b[?1;2;0S";
const BRACKETED_PASTE_ON: &[u8] = b"\x1b[?2004h";
/// Batch A after its kitty queries: XTVERSION, DA2, `16t`, `14t`, DECRQM 2026 and 2048, 256
/// sixel registers, the register count, the largest image, iTerm2's cell size, and DA1.
const BATCH_A_TAIL: &[u8] = b"\x1b[>0q\x1b[>c\x1b[16t\x1b[14t\x1b[?2026$p\x1b[?2048$p\
    \x1b[?1;3;256S\x1b[?1;1;0S\x1b[?2;1;0S\x1b]1337;ReportCellSize\x1b\\\x1b[c";
/// Unwrapped, so tmux itself answers `CSI 0n` at once.
const STATUS: &[u8] = b"\x1b[5n";
/// What the shared memory object and temp file of a probe hold: one black RGB pixel.
const PIXEL: [u8; 3] = [0; 3];

/// The terminal's two file descriptors.
#[derive(Debug, Clone, Copy)]
pub struct ProbeTty<'a> {
    pub input: BorrowedFd<'a>,
    pub output: BorrowedFd<'a>,
}

#[derive(Debug)]
pub enum Outcome {
    Ready(Box<Ready>),
    Unsupported(Unsupported),
}

#[derive(Debug)]
pub struct Ready {
    pub caps: Caps,
    pub setup: PlaySetup,
    pub tmux: Option<PassthroughGuard>,
}

/// Sweeps leftovers, enters the alternate screen, asks, decides and prepares the screen for play.
/// It returns with the alternate screen still on whatever the outcome; the caller's restore
/// guard leaves it.
///
/// # Errors
/// [`ProbeError::Write`] or [`ProbeError::Read`]; one after batch A went out first puts back
/// the sixel register count, as a decline does.
#[expect(clippy::trivially_copy_pass_by_ref, reason = "the signature `Session::probe_with` calls")]
pub fn run(
    tty: ProbeTty<'_>,
    hints: &Hints,
    options: &ProbeOptions,
    env: &SessionEnv,
    started: Instant,
) -> Result<Outcome, ProbeError> {
    tcflush(tty.input, QueueSelector::IFlush).map_err(|err| ProbeError::Read(err.into()))?;
    kitty::tempfile::sweep(&env.temp_base, env.shm_dir.as_deref());
    let names = Names::new(std::process::id(), process_seed());
    let deadline = env.deadline.unwrap_or_else(|| match hints.ssh() {
        Ssh::Yes => SSH_DEADLINE,
        Ssh::No => DEADLINE,
    });
    let mut reader = Reader::new(tty.input);
    let mut answers = Answers {
        waited: deadline,
        ..Answers::default()
    };
    // Dropping these unlinks them, after the decision: the terminal may read them until then.
    let batch_a_media = ProbeMedia::create(&names, &env.temp_base, "q");
    let batch_a = [ENTER, &batch_a(&batch_a_media)].concat();
    let sent = Instant::now();
    write_all(tty.output, &batch_a)?;
    let probing = Probing {
        tty,
        hints,
        options: *options,
        env,
        names: &names,
        deadline,
    };
    let gathered = match gather(&probing, &mut reader, &mut answers, sent) {
        Ok(gathered) => gathered,
        Err(err) => {
            let registers = answers.register_request();
            if let Err(cleanup) = put_back_registers(&mut reader, tty.output, registers, deadline) {
                tracing::debug!(?cleanup, "could not put the sixel register count back");
            }
            return Err(err);
        }
    };
    let decision = match gathered.size {
        Some(size) => decide(&answers, hints, *options, size),
        None if answers.da1.is_none() && options.backend == BackendChoice::Auto => {
            Err(Unsupported::NoAnswer { waited: deadline })
        }
        None => Err(Unsupported::TooSmall { cols: 0, rows: 0 }),
    };
    drop((batch_a_media, gathered.outer_media));
    tracing::debug!(elapsed = ?started.elapsed(), ?decision, "probed the terminal");
    let decision = match decision {
        Ok(decision) => decision,
        Err(reason) => {
            decline(&mut reader, tty.output, answers.register_request(), deadline)?;
            return Ok(Outcome::Unsupported(reason));
        }
    };
    let resize = match decision.resize_reports {
        ResizeReports::On => RESIZE_REPORTS_ON,
        ResizeReports::Off => b"",
    };
    write_all(tty.output, &[CLEAR, resize, BRACKETED_PASTE_ON].concat())?;
    let ready = ready(decision, gathered.notes, names, gathered.tmux);
    Ok(Outcome::Ready(Box::new(ready)))
}

/// What one probe asks with.
struct Probing<'a> {
    tty: ProbeTty<'a>,
    hints: &'a Hints,
    options: ProbeOptions,
    env: &'a SessionEnv,
    names: &'a Names,
    deadline: Duration,
}

/// What the probe learned after batch A went out, besides its [`Answers`].
struct Gathered {
    size: Option<WindowSize>,
    notes: Vec<String>,
    tmux: Option<PassthroughGuard>,
    /// Batch B's probe objects: the terminal may read them until the decision.
    outer_media: Vec<ProbeMedia>,
}

/// Batch A's answers, the round trip, batch B under tmux, and the window size.
fn gather(
    probing: &Probing<'_>,
    reader: &mut Reader<'_>,
    answers: &mut Answers,
    sent: Instant,
) -> Result<Gathered, ProbeError> {
    let Probing {
        tty,
        hints,
        options,
        env,
        names,
        deadline,
    } = *probing;
    let batch_end = sent.checked_add(deadline).unwrap_or(sent);
    if let Some(answered) = read_batch_a(reader, answers, batch_end)? {
        let first = answered.saturating_duration_since(sent);
        answers.round_trip = if is_fast_no(answers, options.backend) {
            first
        } else {
            measure(reader, tty.output, answers, first, deadline)?
        };
    }
    let mut notes = Vec::new();
    let mut guard = None;
    let mut outer_media = Vec::new();
    if answers.da1.is_some() && answers.is_tmux() {
        let first = ProbeMedia::create(names, &env.temp_base, "o");
        answers.outer = batch_b(reader, tty.output, &first, deadline)?;
        outer_media.push(first);
        if let Some(pane) = hints.tmux_pane() {
            match env.tmux.pane_facts(pane) {
                Ok(facts) => answers.pane = facts,
                Err(err) => notes.push(format!("tmux pane facts unknown: {err}")),
            }
            let enable = options.tmux == TmuxPassthrough::EnableForPane;
            if answers.outer.is_none() && enable {
                match enable_passthrough(env.tmux.clone(), pane) {
                    Ok(enabled) => {
                        guard = Some(enabled);
                        let again = ProbeMedia::create(names, &env.temp_base, "p");
                        answers.outer = batch_b(reader, tty.output, &again, deadline)?;
                        outer_media.push(again);
                    }
                    Err(err) => notes.push(format!("tmux passthrough not enabled: {err}")),
                }
            }
        }
    }
    let size = window_size(tty.input).map_err(ProbeError::Read)?;
    Ok(Gathered {
        size,
        notes,
        tmux: guard,
        outer_media,
    })
}

/// Clears the screen and puts back the sixel register count: no teardown follows a decline.
fn decline(
    reader: &mut Reader<'_>,
    output: BorrowedFd<'_>,
    registers: SixelRegisters,
    deadline: Duration,
) -> Result<(), ProbeError> {
    write_all(output, CLEAR)?;
    put_back_registers(reader, output, registers, deadline)
}

/// Resets the sixel register count when batch A's 256-register request took; the reset's
/// answer is read up to a DA1, or the shell would get it.
fn put_back_registers(
    reader: &mut Reader<'_>,
    output: BorrowedFd<'_>,
    registers: SixelRegisters,
    deadline: Duration,
) -> Result<(), ProbeError> {
    if registers == SixelRegisters::Untouched {
        return Ok(());
    }
    let start = Instant::now();
    write_all(output, &[RESET_REGISTERS, DA1].concat())?;
    let until = start.checked_add(deadline).unwrap_or(start);
    while let Some(answer) = reader.next(until)? {
        if matches!(answer, Answer::Da1 { .. }) {
            break;
        }
    }
    Ok(())
}

/// The probe's shared memory object and temp file; either is `None` when it couldn't be made,
/// and its query is then left out.
#[derive(Debug)]
pub(super) struct ProbeMedia {
    shm: Option<MediaName>,
    file: Option<MediaName>,
}

impl ProbeMedia {
    fn create(names: &Names, temp_base: &Path, suffix: &str) -> Self {
        let shm = kitty::shm::create(&names.shm(suffix), &PIXEL)
            .inspect_err(|err| tracing::debug!(?err, "no shared memory probe"))
            .ok();
        let file = kitty::tempfile::create(temp_base, &names.file(suffix), &PIXEL)
            .inspect_err(|err| tracing::debug!(?err, "no temp file probe"))
            .ok();
        Self { shm, file }
    }
}

/// Batch A's kitty queries (04-detection.md §4.3) and the rest of it.
pub(super) fn batch_a(media: &ProbeMedia) -> Vec<u8> {
    let mut out = kitty::query(PROBE_DIRECT, Query::Direct);
    if let Some(name) = &media.shm {
        out.extend(kitty::query(PROBE_SHM, Query::SharedMemory(name)));
    }
    if let Some(name) = &media.file {
        out.extend(kitty::query(PROBE_TEMP_FILE, Query::TempFile(name)));
    }
    out.extend(kitty::query(PROBE_TRANSIENT, Query::Transient));
    out.extend(kitty::query(PROBE_ZLIB, Query::Zlib));
    out.extend_from_slice(BATCH_A_TAIL);
    out
}

/// Reads batch A's answers until its DA1, returning when that came; `None` at `until`.
fn read_batch_a(
    reader: &mut Reader<'_>,
    answers: &mut Answers,
    until: Instant,
) -> Result<Option<Instant>, ProbeError> {
    while let Some(answer) = reader.next(until)? {
        let da1 = matches!(answer, Answer::Da1 { .. });
        answers.note(answer);
        if da1 {
            return Ok(Some(Instant::now()));
        }
    }
    Ok(None)
}

/// No kitty `OK`, no sixel and no tmux: nothing a grace read or a round trip could change.
fn is_fast_no(answers: &Answers, backend: BackendChoice) -> bool {
    backend == BackendChoice::Auto
        && answers.kitty_ok.is_empty()
        && !answers.da1_has(4)
        && !answers.is_tmux()
}

/// The grace read, then the idle DA1 round trips; the median of them and batch A's `first`.
fn measure(
    reader: &mut Reader<'_>,
    output: BorrowedFd<'_>,
    answers: &mut Answers,
    first: Duration,
    deadline: Duration,
) -> Result<Duration, ProbeError> {
    let now = Instant::now();
    let grace_end = now.checked_add(GRACE).unwrap_or(now);
    while let Some(answer) = reader.next(grace_end)? {
        answers.note(answer);
    }
    let mut trips = vec![first];
    for _ in 0..IDLE_ROUND_TRIPS {
        let start = Instant::now();
        write_all(output, DA1)?;
        let until = start.checked_add(deadline).unwrap_or(start);
        while let Some(answer) = reader.next(until)? {
            if matches!(answer, Answer::Da1 { .. }) {
                trips.push(start.elapsed());
                break;
            }
            answers.note(answer);
        }
    }
    trips.sort_unstable();
    Ok(trips.get(trips.len() / 2).copied().unwrap_or(first))
}

/// Batch B (04-detection.md §4.6): each query wrapped for passthrough, then an unwrapped
/// `CSI 5n`. `None` when the outer DA1 doesn't come within 500 ms of tmux's `CSI 0n`.
fn batch_b(
    reader: &mut Reader<'_>,
    output: BorrowedFd<'_>,
    media: &ProbeMedia,
    deadline: Duration,
) -> Result<Option<Outer>, ProbeError> {
    let start = Instant::now();
    write_all(output, &batch_b_bytes(media))?;
    let mut until = start.checked_add(deadline).unwrap_or(start);
    let mut outer = Outer::default();
    while let Some(answer) = reader.next(until)? {
        match answer {
            Answer::Da1 { .. } => return Ok(Some(outer)),
            Answer::Status => {
                let now = Instant::now();
                until = until.min(now.checked_add(PASSTHROUGH_WAIT).unwrap_or(now));
            }
            other => outer.note(other),
        }
    }
    Ok(None)
}

pub(super) fn batch_b_bytes(media: &ProbeMedia) -> Vec<u8> {
    let mut queries = vec![kitty::query(OUTER_DIRECT, Query::Direct)];
    if let Some(name) = &media.shm {
        queries.push(kitty::query(OUTER_SHM, Query::SharedMemory(name)));
    }
    if let Some(name) = &media.file {
        queries.push(kitty::query(OUTER_TEMP_FILE, Query::TempFile(name)));
    }
    queries.push(kitty::query(OUTER_TRANSIENT, Query::Transient));
    queries.extend([b"\x1b[>0q".to_vec(), b"\x1b[16t".to_vec(), DA1.to_vec()]);
    let mut batch: Vec<u8> = queries.iter().flat_map(|query| tmux::wrap(query)).collect();
    batch.extend_from_slice(STATUS);
    batch
}

/// `allow-passthrough on` for our pane, with a guard that puts the old value back.
fn enable_passthrough(
    control: Arc<dyn TmuxControl>,
    pane: &str,
) -> Result<PassthroughGuard, TmuxError> {
    let old = control.passthrough(pane)?;
    control.set_passthrough(pane, Some("on"))?;
    Ok(PassthroughGuard::new(control, pane.to_owned(), old))
}

fn ready(
    decision: Decision,
    notes: Vec<String>,
    names: Names,
    tmux: Option<PassthroughGuard>,
) -> Ready {
    let Decision {
        mut caps,
        fallbacks,
        fit,
        resize_reports,
        registers,
    } = decision;
    caps.notes = notes;
    let kitty = match caps.backend {
        Backend::Kitty { placement, .. } => Some(KittySetup {
            ids: ImageIds::random(process_seed(), placement),
            fallbacks,
        }),
        Backend::Sixel { .. } => None,
    };
    Ready {
        caps,
        setup: PlaySetup {
            kitty,
            fit,
            resize_reports,
            registers,
            names,
        },
        tmux,
    }
}

/// Parsed answers from the terminal's input, in order; keys typed during the probe are dropped.
struct Reader<'a> {
    input: BorrowedFd<'a>,
    parser: Parser,
    events: Vec<Parsed>,
    pending: VecDeque<Answer>,
}

impl<'a> Reader<'a> {
    fn new(input: BorrowedFd<'a>) -> Self {
        Self {
            input,
            parser: Parser::new(),
            events: Vec::new(),
            pending: VecDeque::new(),
        }
    }

    /// The next answer, or `None` once `until` passes without one.
    fn next(&mut self, until: Instant) -> Result<Option<Answer>, ProbeError> {
        loop {
            if let Some(answer) = self.pending.pop_front() {
                return Ok(Some(answer));
            }
            let now = Instant::now();
            if now >= until {
                return Ok(None);
            }
            self.fill(until.duration_since(now))?;
        }
    }

    /// Waits up to `wait` for input and parses what arrived.
    fn fill(&mut self, wait: Duration) -> Result<(), ProbeError> {
        let timeout = Timespec::try_from(wait).unwrap_or_default();
        let mut fds = [PollFd::from_borrowed_fd(self.input, PollFlags::IN)];
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) | Err(Errno::INTR) => return Ok(()),
            Ok(_) => {}
            Err(err) => return Err(ProbeError::Read(err.into())),
        }
        let mut buf = [0_u8; 4096];
        let read = match rustix::io::read(self.input, &mut buf) {
            Ok(0) => return Err(ProbeError::Read(io::ErrorKind::UnexpectedEof.into())),
            Ok(read) => read,
            Err(Errno::INTR | Errno::AGAIN) => return Ok(()),
            Err(err) => return Err(ProbeError::Read(err.into())),
        };
        let bytes = buf.get(..read).unwrap_or_default();
        self.parser.feed(bytes, Instant::now(), &mut self.events);
        self.pending.extend(self.events.drain(..).filter_map(|event| match event {
            Parsed::Answer(answer) => Some(answer),
            Parsed::Key(_) => None,
        }));
        Ok(())
    }
}

/// Writes all of `bytes`; `output` is blocking in a session, but a non-blocking one is waited on.
fn write_all(output: BorrowedFd<'_>, bytes: &[u8]) -> Result<(), ProbeError> {
    let mut rest = bytes;
    while !rest.is_empty() {
        match rustix::io::write(output, rest) {
            Ok(0) => return Err(ProbeError::Write(io::ErrorKind::WriteZero.into())),
            Ok(written) => rest = rest.get(written..).unwrap_or_default(),
            Err(Errno::INTR) => {}
            Err(Errno::AGAIN) => {
                let mut fds = [PollFd::from_borrowed_fd(output, PollFlags::OUT)];
                poll(&mut fds, None).map_err(|err| ProbeError::Write(err.into()))?;
            }
            Err(err) => return Err(ProbeError::Write(err.into())),
        }
    }
    Ok(())
}
