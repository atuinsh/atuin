//! The task that runs the helper when the settings enable capture.

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use atuin_common::futures::{Backoff, Delays};
use atuin_common::rmp::frame::FrameError;
use atuin_desktop_capture::link::{HelperFrame, LinkConfig};
use futures::future;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, sleep_until, timeout};
use tracing::{debug, info, warn};

use super::DeleteError;
use super::helper::{Helper, HelperEnd, Received};
use super::helper_file::HelperFile;
use super::process::{PrepareError, Spawn};
use super::records::WritePolicy;
use super::settings::{Change, HelperSettings};
use crate::desktop_capture::session_watch::{DesktopWait, SessionWatch};
use crate::desktop_capture::stop_file::{Requested, StopFile, StopFileError};
use crate::desktop_capture::storage::{OpenError, Opened, Storage};
use crate::desktop_capture::store::{Deleted, Selection};
use crate::desktop_capture::{CaptureState, Published, StoreNotOpen};

/// How long a new helper has to say hello.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the preparation of the helper may take.
pub const PREPARE_TIMEOUT: Duration = Duration::from_mins(2);

/// The error of a helper that did not answer a ping in time.
pub const STOPPED_ANSWERING: &str = "the helper stopped answering";

/// How often a run ends the background segments that it has not written to for an hour.
pub const IDLE_CHECK: Duration = Duration::from_mins(5);

/// How often a helper that lacks the permission is started again.
const PERMISSION_RETRY: Duration = Duration::from_mins(1);

/// The delays before a helper that failed, or a store that failed to open, is tried again.
const BACKOFF: Backoff = Backoff::Exponential {
    initial: Duration::from_secs(1),
    max: Duration::from_mins(1),
    factor: NonZeroU32::new(2).expect("two is not zero"),
};

/// How long a helper must run for the backoff to start over.
const STEADY: Duration = Duration::from_mins(5);

/// A message from the [`Supervisor`](super::Supervisor) handle to its task.
pub enum Command {
    Settings(HelperSettings),
    /// Carries out a `start` or `stop`, and answers on `done` once the state and the stop file
    /// show it.
    Request {
        requested: Requested,
        done: oneshot::Sender<Result<(), StopFileError>>,
    },
    Delete(DeleteRequest),
    /// A desktop session started: its autostart entry ran `atuin desktop-capture login`.
    SessionStarted,
    Shutdown,
}

/// A deletion of captured content, which answers on `done`.
pub struct DeleteRequest {
    pub selection: Selection,
    pub done: oneshot::Sender<Result<Deleted, DeleteError>>,
}

/// Where the helper stands. The state shows it unless the settings or a stop take precedence.
#[derive(Debug, Clone, PartialEq, Eq)]
enum HelperPhase {
    Starting,
    /// The helper is connected and capturing.
    Running,
    NeedsPermission,
    NoDesktop,
    /// The helper is connected and doesn't read anything until the screen unlocks.
    ScreenLocked,
    /// The helper, or the store that it writes to, failed.
    Failed {
        error: String,
    },
}

impl HelperPhase {
    /// Whether `state` shows this phase.
    fn is_shown_by(&self, state: &CaptureState) -> bool {
        match (self, state) {
            (Self::Starting, CaptureState::Starting)
            | (Self::Running, CaptureState::Running)
            | (Self::NeedsPermission, CaptureState::NeedsPermission)
            | (Self::NoDesktop, CaptureState::NoDesktop)
            | (Self::ScreenLocked, CaptureState::ScreenLocked) => true,
            (Self::Failed { error }, CaptureState::Failed { error: shown }) => error == shown,
            _ => false,
        }
    }
}

impl From<&HelperPhase> for CaptureState {
    fn from(phase: &HelperPhase) -> Self {
        match phase {
            HelperPhase::Starting => Self::Starting,
            HelperPhase::Running => Self::Running,
            HelperPhase::NeedsPermission => Self::NeedsPermission,
            HelperPhase::NoDesktop => Self::NoDesktop,
            HelperPhase::ScreenLocked => Self::ScreenLocked,
            HelperPhase::Failed { error } => Self::Failed {
                error: error.clone(),
            },
        }
    }
}

/// Owns settings, stop-file state, helper phase, and publication so every state transition keeps
/// `published`, `stop_file`, and `start_requested` consistent.
struct CaptureControl {
    settings: HelperSettings,
    requested: Requested,
    /// Whether an explicit `Command::Request` has already set `requested`.
    has_explicit_request: bool,
    /// Whether the startup stop-file refresh has already run.
    refreshed_stop_file: bool,
    stop_file: StopFile,
    helper_phase: HelperPhase,
    /// Whether an explicit `start` requested the next helper launch even if the session watch
    /// would otherwise wait for a desktop session.
    start_requested: bool,
    published: watch::Sender<Published>,
}

impl CaptureControl {
    fn new(settings: HelperSettings, stop_file: StopFile, requested: Requested) -> Self {
        let (published, _) = watch::channel(Published {
            state: CaptureState::Starting,
            requested,
        });
        let control = Self {
            settings,
            requested,
            has_explicit_request: false,
            refreshed_stop_file: false,
            stop_file,
            helper_phase: HelperPhase::Starting,
            start_requested: false,
            published,
        };
        control.publish();
        control
    }

    fn subscribe(&self) -> watch::Receiver<Published> {
        self.published.subscribe()
    }

    fn publisher(&self) -> watch::Sender<Published> {
        self.published.clone()
    }

    const fn settings(&self) -> &HelperSettings {
        &self.settings
    }

    const fn captures(&self) -> bool {
        self.settings.captures()
    }

    const fn link(&self) -> Option<&LinkConfig> {
        self.settings.link.as_ref()
    }

    const fn requested(&self) -> Requested {
        self.requested
    }

    const fn phase(&self) -> &HelperPhase {
        &self.helper_phase
    }

    const fn write_policy(&self) -> WritePolicy {
        if matches!(self.requested, Requested::Stopped) || !self.settings.captures() {
            WritePolicy::CloseOnly
        } else {
            WritePolicy::All
        }
    }

    fn take_start_requested(&mut self) -> bool {
        std::mem::take(&mut self.start_requested)
    }

    const fn mark_start_requested(&mut self) {
        self.start_requested = true;
    }

    const fn clear_start_requested(&mut self) {
        self.start_requested = false;
    }

    /// Applies `settings`, optionally updating `helper_phase`, and publishes once.
    fn apply_settings(&mut self, settings: HelperSettings, phase: Option<HelperPhase>) {
        self.settings = settings;
        if let Some(phase) = phase {
            self.helper_phase = phase;
        }
        self.publish();
    }

    fn set_phase(&mut self, phase: HelperPhase) {
        self.helper_phase = phase;
        self.publish();
    }

    /// Takes on `requested`, optionally updating `helper_phase` on success, keeping `stop_file`,
    /// `start_requested`, and `published` in sync.
    ///
    /// A stop takes effect before the stop file is written, so capture stops even when the file
    /// cannot be written. A start takes effect only once the stop file is removed, so capture
    /// never runs while a restart of the daemon would keep it stopped.
    async fn apply_request(
        &mut self,
        requested: Requested,
        phase_on_ok: Option<HelperPhase>,
    ) -> Result<(), StopFileError> {
        if requested == Requested::Running {
            self.stop_file.set(requested).await?;
        }
        self.requested = requested;
        self.has_explicit_request = true;
        if requested == Requested::Stopped {
            self.start_requested = false;
        }
        if let Some(phase) = phase_on_ok {
            self.helper_phase = phase;
        }
        self.publish();
        if requested == Requested::Stopped {
            self.stop_file.set(requested).await?;
        }
        Ok(())
    }

    /// Re-reads the stop file once after startup when no explicit `start` or `stop` command has
    /// arrived yet, closing the window between daemon startup and gRPC readiness.
    async fn refresh_stop_file_once(&mut self) {
        if self.refreshed_stop_file || self.has_explicit_request {
            return;
        }
        self.refreshed_stop_file = true;
        let requested = self.stop_file.requested().await;
        if requested != self.requested {
            self.requested = requested;
            if requested == Requested::Stopped {
                self.start_requested = false;
            }
            self.publish();
        }
    }

    /// Publishes the state, and whether the user stopped capture, which holds in every state.
    ///
    /// The state is what the settings and the stop file say, or else the helper's phase.
    fn publish(&self) {
        let fixed = if !self.settings.enabled {
            Some(CaptureState::Disabled)
        } else if self.settings.link.is_none() {
            Some(CaptureState::NoApps)
        } else if self.requested == Requested::Stopped {
            Some(CaptureState::Stopped)
        } else {
            None
        };
        self.published.send_if_modified(|current| {
            let state_shown = match &fixed {
                Some(state) => current.state == *state,
                None => self.helper_phase.is_shown_by(&current.state),
            };
            if state_shown && current.requested == self.requested {
                return false;
            }
            current.requested = self.requested;
            if !state_shown {
                current.state = fixed.unwrap_or_else(|| CaptureState::from(&self.helper_phase));
            }
            true
        });
    }
}

/// How a run of the helper ended.
#[derive(derive_more::From)]
enum RunEnd {
    #[from]
    Helper(HelperEnd),
    /// The daemon is shutting down.
    Shutdown,
    /// The settings changed in a way that needs a new helper, or no helper.
    Respawn,
    /// A deletion is waiting for the helper to stop.
    Delete(DeleteRequest),
}

/// How an attempt to open the store ended.
enum StoreOpening<'s> {
    Opened(&'s Opened),
    Failed(OpenError),
    /// The daemon is shutting down.
    Shutdown,
}

/// Whether the supervisor goes on after a wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    Continue,
    Shutdown,
}

/// What a wait lasts for. Every wait ends when the settings change, and every wait for a helper
/// also ends on a `start`, which starts a helper at once.
enum Wait {
    /// Until the settings change, when the settings or the store don't need a helper.
    Change,
    /// Until the duration elapses.
    Within(Duration),
    /// Until the duration of a failure's backoff elapses, a session is reported, or the helper's
    /// file changes. A new session or a new helper is a good reason to try again at once.
    Backoff(Duration),
    /// After a helper of another build: until the helper's file changes.
    Mismatch,
    /// Waiting for a desktop session: until `until`, or until [`SessionWatch::wait_for_session`]
    /// resolves when `until` is `None`.
    Desktop {
        until: Option<Instant>,
    },
}

impl Wait {
    fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Change | Self::Mismatch => None,
            Self::Within(duration) | Self::Backoff(duration) => Some(Instant::now() + *duration),
            Self::Desktop { until } => *until,
        }
    }

    /// Whether the [`SessionWatch`] looks for a session during the wait.
    const fn watches_sessions(&self) -> bool {
        matches!(self, Self::Desktop { until: None })
    }

    /// Whether the wait ends when the helper's file changes, which can fix the failure that the
    /// wait follows.
    const fn watches_helper(&self) -> bool {
        matches!(self, Self::Backoff(_) | Self::Mismatch)
    }

    /// Whether a `start` ends the wait. Every wait for a helper ends.
    const fn ends_on_start(&self) -> bool {
        !matches!(self, Self::Change)
    }
}

/// What ended one turn of a wait.
enum Woken {
    Command(Option<Command>),
    Elapsed,
    /// The [`SessionWatch`] saw a session become available.
    Session,
    /// The helper's file changed.
    HelperChanged,
}

/// What woke the supervisor while a helper runs.
enum Event {
    Command(Option<Command>),
    Frame(Option<Result<HelperFrame, FrameError>>),
    /// The helper did not say hello in time.
    Silent,
    /// The time came to ping the helper, or the helper did not answer a ping in time.
    Liveness,
    /// The time came to end the idle background segments.
    IdleCheck,
}

/// The running helper and open store available while handling a command.
struct ActiveHelper<'a> {
    helper: &'a mut Helper,
    opened: &'a Opened,
}

/// The task that runs the helper when the settings enable capture.
pub struct Task {
    spawner: Arc<dyn Spawn>,
    storage: Arc<Storage>,
    control: CaptureControl,
    sessions: Box<dyn SessionWatch>,
    /// The helper's file as the last run found it. `None` before the first run.
    helper_file: Option<HelperFile>,
    commands: mpsc::UnboundedReceiver<Command>,
    delays: Delays,
}

impl Task {
    /// A task that starts with what the stop file says in `requested`. The task publishes its
    /// first state at once, and opens the store when it [runs](Self::run).
    pub fn new(
        spawner: Arc<dyn Spawn>,
        sessions: Box<dyn SessionWatch>,
        storage: Arc<Storage>,
        settings: HelperSettings,
        stop_file: StopFile,
        requested: Requested,
        commands: mpsc::UnboundedReceiver<Command>,
    ) -> Self {
        Self {
            spawner,
            storage,
            control: CaptureControl::new(settings, stop_file, requested),
            sessions,
            helper_file: None,
            commands,
            delays: BACKOFF.delays(),
        }
    }

    /// A receiver of what the task publishes.
    pub fn subscribe(&self) -> watch::Receiver<Published> {
        self.control.subscribe()
    }

    /// A sender of what the task publishes, for the code that runs the task.
    pub fn publisher(&self) -> watch::Sender<Published> {
        self.control.publisher()
    }

    /// Runs until the daemon shuts down or drops the capture.
    ///
    /// The store opens in the first turn of the loop, so that the daemon serves its other
    /// clients while a large store is recovering.
    pub async fn run(mut self) {
        let storage = Arc::clone(&self.storage);
        loop {
            self.control.publish();
            let flow = if self.needs_store().await {
                match self.open_store(&storage).await {
                    StoreOpening::Opened(opened) => {
                        self.control.refresh_stop_file_once().await;
                        if self.control.captures() {
                            self.capture(opened).await
                        } else {
                            self.idle().await
                        }
                    }
                    StoreOpening::Failed(err) => self.fail(err.to_string()).await,
                    StoreOpening::Shutdown => Flow::Shutdown,
                }
            } else {
                storage.leave_closed();
                self.control.refresh_stop_file_once().await;
                self.idle().await
            };
            if flow == Flow::Shutdown {
                return;
            }
        }
    }

    /// Waits until the settings change, when the settings don't run a helper.
    ///
    /// Resets transient failure state, backoff delays, and pending start requests so re-enabling
    /// capture starts cleanly.
    async fn idle(&mut self) -> Flow {
        self.control.clear_start_requested();
        self.control.set_phase(HelperPhase::Starting);
        self.delays = BACKOFF.delays();
        self.sessions.reset_patience();
        self.wait(Wait::Change).await
    }

    /// The store and the index. The call opens them when they are not open yet. A store that
    /// opens clears the failure of an earlier attempt from the state.
    ///
    /// The commands that arrive during the open take effect at once, except for deletions,
    /// which run once the store is open.
    async fn open_store<'s>(&mut self, storage: &'s Storage) -> StoreOpening<'s> {
        if let Some(opened) = storage.opened() {
            return StoreOpening::Opened(opened);
        }
        let mut deletions = Vec::new();
        let opening = storage.get_or_open();
        tokio::pin!(opening);
        let opened = loop {
            tokio::select! {
                biased;
                command = self.commands.recv() => match command {
                    None | Some(Command::Shutdown) => return StoreOpening::Shutdown,
                    Some(Command::Settings(settings)) => {
                        if settings != *self.control.settings() {
                            self.take_settings(settings);
                        }
                    }
                    Some(Command::Request { requested, done }) => {
                        let result = self.control.apply_request(requested, None).await;
                        self.sessions.reset_patience();
                        if result.is_ok() && requested == Requested::Running {
                            self.control.mark_start_requested();
                        }
                        let _ = done.send(result);
                    }
                    Some(Command::Delete(request)) => deletions.push(request),
                    // The first helper starts once the store is open.
                    Some(Command::SessionStarted) => {}
                },
                opened = &mut opening => break opened,
            }
        };
        let opened = match opened {
            Ok(opened) => opened,
            Err(err) => {
                for request in deletions {
                    let _ = request.done.send(Err(StoreNotOpen.into()));
                }
                return StoreOpening::Failed(err);
            }
        };
        // No helper runs before the store opens, so a failure is the store's.
        if matches!(self.control.phase(), HelperPhase::Failed { .. }) {
            self.set_phase(HelperPhase::Starting);
        }
        if !deletions.is_empty() {
            opened.close_open_segments().await;
        }
        for request in deletions {
            delete(opened, request).await;
        }
        StoreOpening::Opened(opened)
    }

    /// Whether the store should be open: the settings enable capture, or an earlier run left a
    /// store to read.
    async fn needs_store(&self) -> bool {
        self.control.settings().enabled || self.storage.has_store().await
    }

    /// Runs one helper, and then waits for as long as the way that the helper ended requires.
    ///
    /// If the [`SessionWatch`] reports that a helper should not spawn without an explicit `start`,
    /// the task waits for a session without starting a helper.
    async fn capture(&mut self, opened: &Opened) -> Flow {
        if !self.control.take_start_requested() && !self.sessions.can_spawn_without_start() {
            return self.await_desktop().await;
        }
        // A failure, lack of a desktop, or missing permission stays in the state across automatic
        // retries until the next helper connects or the user explicitly starts capture.
        if !matches!(
            self.control.phase(),
            HelperPhase::Failed { .. } | HelperPhase::NoDesktop | HelperPhase::NeedsPermission
        ) {
            self.set_phase(HelperPhase::Starting);
        }
        let end = match self.run_helper(opened).await {
            RunEnd::Helper(end) => end,
            RunEnd::Shutdown => return Flow::Shutdown,
            RunEnd::Respawn => return Flow::Continue,
            // The run ended at the user's request, so the next helper starts at once.
            RunEnd::Delete(request) => {
                delete(opened, request).await;
                return Flow::Continue;
            }
        };
        match end {
            HelperEnd::Mismatch(error) => {
                warn!("{error}");
                self.set_phase(HelperPhase::Failed { error });
                self.wait(Wait::Mismatch).await
            }
            HelperEnd::NeedsPermission => {
                self.set_phase(HelperPhase::NeedsPermission);
                self.wait(Wait::Within(PERMISSION_RETRY)).await
            }
            HelperEnd::NoDesktop => self.await_desktop().await,
            HelperEnd::Failed(error) => self.fail(error).await,
            HelperEnd::Unanswered => self.fail(STOPPED_ANSWERING.to_owned()).await,
        }
    }

    /// Shows `error` in the state, and waits for the backoff's next delay.
    async fn fail(&mut self, error: String) -> Flow {
        warn!("desktop capture failed: {error}");
        let delay = self.delays.next_delay();
        self.set_phase(HelperPhase::Failed { error });
        self.control.refresh_stop_file_once().await;
        self.wait(Wait::Backoff(delay)).await
    }

    /// Shows that no desktop session is running, and waits as the [`SessionWatch`] policy directs.
    async fn await_desktop(&mut self) -> Flow {
        if *self.control.phase() != HelperPhase::NoDesktop {
            info!("no desktop session is running, so desktop capture is waiting for one");
        }
        self.control.set_phase(HelperPhase::NoDesktop);
        let wait = match self.sessions.on_no_desktop().await {
            DesktopWait::RetryAt(until) => {
                self.delays = BACKOFF.delays();
                Wait::Desktop { until: Some(until) }
            }
            DesktopWait::UntilSession => {
                self.delays = BACKOFF.delays();
                Wait::Desktop { until: None }
            }
            DesktopWait::Backoff => Wait::Backoff(self.delays.next_delay()),
        };
        self.wait(wait).await
    }

    /// Runs one helper until it ends.
    async fn run_helper(&mut self, opened: &Opened) -> RunEnd {
        opened.close_open_segments().await;
        self.helper_file = Some(HelperFile::of(&self.control.settings().helper).await);
        let program = match self.prepare().await {
            Ok(program) => program,
            Err(ended) => return ended,
        };
        let process = match self.spawner.spawn(&program) {
            Ok(process) => process,
            Err(err) => {
                return HelperEnd::Failed(format!(
                    "could not start the helper {}: {err}",
                    program.display()
                ))
                .into();
            }
        };
        let mut helper = Helper::new(process);
        let stopped = self.converse(&mut helper, opened).await;
        if helper.ran_for(STEADY) {
            self.delays = BACKOFF.delays();
        }
        let ended = match stopped {
            // A helper that stopped answering would not answer `Shutdown` either, so dropping
            // `helper` below kills the helper's process.
            Some(RunEnd::Helper(HelperEnd::Unanswered)) => HelperEnd::Unanswered.into(),
            Some(ended) => {
                helper.stop(opened, self.control.write_policy()).await;
                ended
            }
            None => helper.exited().await.into(),
        };
        // The run reads a background window again only when the window changes, so each
        // background segment lasts until the run stops reading.
        helper.end_background(opened).await;
        drop(helper);
        opened.close_open_segments().await;
        ended
    }

    /// Returns the program to start for the helper, and handles commands meanwhile. Returns
    /// how the run ends when a command ends it first, or when the preparation fails.
    ///
    /// Abandoning the preparation stops the programs that it runs.
    async fn prepare(&mut self) -> Result<PathBuf, RunEnd> {
        // The preparation uses its own clones of the spawner and the helper path, because
        // commands can change the settings while the preparation runs.
        let spawner = Arc::clone(&self.spawner);
        let prepared =
            timeout(PREPARE_TIMEOUT, spawner.prepare(self.control.settings().helper.clone()));
        tokio::pin!(prepared);
        loop {
            tokio::select! {
                biased;
                command = self.commands.recv() => {
                    if let Some(ended) = self.command(command, None).await {
                        return Err(ended);
                    }
                }
                prepared = &mut prepared => {
                    return match prepared {
                        Ok(Ok(program)) => Ok(program),
                        // `atuin setup` asks for the permission after it creates the
                        // certificate, so the helper waits as a helper that lacks the
                        // permission does.
                        Ok(Err(PrepareError::NoCertificate)) => {
                            debug!("waiting for `atuin setup` to create the signing certificate");
                            Err(HelperEnd::NeedsPermission.into())
                        }
                        Ok(Err(err)) => Err(HelperEnd::Failed(err.to_string()).into()),
                        Err(_) => Err(HelperEnd::Failed(format!(
                            "preparing the helper took longer than {} s",
                            PREPARE_TIMEOUT.as_secs()
                        ))
                        .into()),
                    };
                }
            }
        }
    }

    /// Exchanges frames with `helper`. Returns how the run should end when the helper must be
    /// stopped, and `None` once the helper has closed its output.
    async fn converse(&mut self, helper: &mut Helper, opened: &Opened) -> Option<RunEnd> {
        let hello_by = Instant::now() + HELLO_TIMEOUT;
        let mut idle_check = Instant::now() + IDLE_CHECK;
        loop {
            let liveness = helper.liveness_due();
            let event = tokio::select! {
                biased;
                command = self.commands.recv() => Event::Command(command),
                frame = helper.frame() => Event::Frame(frame),
                () = sleep_until(hello_by), if helper.awaits_hello() => Event::Silent,
                () = sleep_until(liveness.unwrap_or(hello_by)), if liveness.is_some() => {
                    Event::Liveness
                }
                () = sleep_until(idle_check) => Event::IdleCheck,
            };
            let ended = match event {
                Event::Command(command) => {
                    self.command(command, Some(ActiveHelper { helper, opened })).await
                }
                Event::Frame(Some(Ok(frame))) => self.receive(helper, frame, opened).await,
                Event::Frame(Some(Err(err))) => {
                    Some(HelperEnd::Failed(format!("could not read from the helper: {err}")).into())
                }
                Event::Frame(None) => return None,
                Event::Silent => Some(
                    HelperEnd::Failed(format!(
                        "the helper did not say hello within {} s",
                        HELLO_TIMEOUT.as_secs()
                    ))
                    .into(),
                ),
                Event::Liveness => helper.check_liveness().await.map(RunEnd::from),
                Event::IdleCheck => {
                    helper.end_idle_background(opened).await;
                    idle_check = Instant::now() + IDLE_CHECK;
                    None
                }
            };
            if ended.is_some() {
                return ended;
            }
        }
    }

    /// Handles a command during a run, before or after the helper starts. Returns how the run
    /// should end when the command ends it.
    async fn command(
        &mut self,
        command: Option<Command>,
        active: Option<ActiveHelper<'_>>,
    ) -> Option<RunEnd> {
        match command {
            None | Some(Command::Shutdown) => Some(RunEnd::Shutdown),
            Some(Command::Settings(settings)) => {
                self.reconfigure(active.map(|active| active.helper), settings).await
            }
            Some(Command::Request { requested, done }) => {
                let resuming_locked = active
                    .as_ref()
                    .is_some_and(|active| active.helper.told() == Some(Requested::Stopped))
                    && *self.control.phase() == HelperPhase::ScreenLocked;
                let pending = active.as_ref().is_none_or(|active| !active.helper.has_outcome());
                // The start's outcome is either the outcome of the helper that is starting, or
                // the resumed status of a paused helper that was previously screen-locked.
                let resets_phase = requested == Requested::Running && (pending || resuming_locked);
                let result = self
                    .control
                    .apply_request(requested, resets_phase.then_some(HelperPhase::Starting))
                    .await;
                self.sessions.reset_patience();
                let _ = done.send(result);
                let ActiveHelper { helper, opened } = active?;
                // The run reads a background window again only when the window changes, so each
                // background segment lasts until the stop.
                if self.control.requested() == Requested::Stopped {
                    helper.end_background(opened).await;
                }
                // A start whose stop file could not be removed leaves capture stopped, so the
                // helper hears what took effect.
                helper.tell(self.control.requested()).await.map(RunEnd::from)
            }
            Some(Command::Delete(request)) => Some(RunEnd::Delete(request)),
            // A helper of the quick retries keeps running, and the report holds for the wait
            // after it. A helper that found a desktop doesn't need a session report.
            Some(Command::SessionStarted) => {
                if *self.control.phase() == HelperPhase::NoDesktop {
                    self.sessions.on_session_reported().await;
                }
                None
            }
        }
    }

    /// Handles one frame from the helper.
    async fn receive(
        &mut self,
        helper: &mut Helper,
        frame: HelperFrame,
        opened: &Opened,
    ) -> Option<RunEnd> {
        // `reconfigure` ends the run when the settings lose their link, so this branch is only a
        // guard.
        let Some(config) = self.control.link() else {
            return Some(RunEnd::Respawn);
        };
        match helper.receive(frame, opened, config, self.control.requested()).await {
            Received::Nothing => {}
            Received::Connected => self.set_phase(HelperPhase::Running),
            Received::Resumed => {
                if *self.control.phase() == HelperPhase::Starting {
                    self.set_phase(HelperPhase::Running);
                }
            }
            Received::NeedsPermission => self.set_phase(HelperPhase::NeedsPermission),
            Received::ScreenLocked => {
                // The helper doesn't read anything while the screen is locked, so the background
                // segments end at the lock. They end before the state changes, so that a status
                // that says the screen is locked never shows them still open.
                helper.end_background(opened).await;
                self.set_phase(HelperPhase::ScreenLocked);
            }
            Received::ScreenUnlocked => self.set_phase(HelperPhase::Running),
            Received::Ended(ended) => return Some(ended.into()),
        }
        None
    }

    /// Applies new settings to the run. Returns [`RunEnd::Respawn`] when the settings need a new
    /// helper, or none.
    async fn reconfigure(
        &mut self,
        helper: Option<&mut Helper>,
        settings: HelperSettings,
    ) -> Option<RunEnd> {
        let change = self.control.settings().change_to(&settings);
        if change == Change::None {
            return None;
        }
        self.take_settings(settings);
        match change {
            Change::None => unreachable!("handled above"),
            // Settings that turn capture off already published in `take_settings`.
            Change::Respawn => Some(RunEnd::Respawn),
            Change::Reconfigure => {
                // A helper that has not started yet is configured from the new settings when it
                // says hello.
                match (helper, self.control.link()) {
                    (Some(helper), Some(config)) => {
                        helper.reconfigure(config).await.map(RunEnd::from)
                    }
                    _ => None,
                }
            }
        }
    }

    /// Takes on changed settings, resets session-wait patience, and resets failure backoff and
    /// phase when the helper path changes.
    fn take_settings(&mut self, settings: HelperSettings) {
        let helper_changed = settings.helper != self.control.settings().helper;
        if helper_changed {
            self.delays = BACKOFF.delays();
        }
        self.control.apply_settings(settings, helper_changed.then_some(HelperPhase::Starting));
        self.sessions.reset_patience();
    }

    /// Waits as `wait` says, and handles `start`, `stop`, deletions, and new settings meanwhile.
    ///
    /// A `start` that ends the wait starts the backoff over, and shows `Starting` until the next
    /// helper's outcome.
    async fn wait(&mut self, wait: Wait) -> Flow {
        let deadline = wait.deadline();
        loop {
            let command = match self.next_wake(&wait, deadline).await {
                Woken::Command(command) => command,
                Woken::Elapsed | Woken::Session => return Flow::Continue,
                Woken::HelperChanged => {
                    info!("the helper's file changed, so desktop capture starts the helper again");
                    self.delays = BACKOFF.delays();
                    return Flow::Continue;
                }
            };
            match command {
                None | Some(Command::Shutdown) => return Flow::Shutdown,
                Some(Command::Settings(settings)) => {
                    if settings != *self.control.settings() {
                        self.take_settings(settings);
                        return Flow::Continue;
                    }
                }
                Some(Command::Request { requested, done }) => {
                    let starts = requested == Requested::Running && wait.ends_on_start();
                    let result = self
                        .control
                        .apply_request(requested, starts.then_some(HelperPhase::Starting))
                        .await;
                    self.sessions.reset_patience();
                    let starts = result.is_ok() && starts;
                    if starts {
                        self.delays = BACKOFF.delays();
                        self.control.mark_start_requested();
                    }
                    let _ = done.send(result);
                    if starts {
                        return Flow::Continue;
                    }
                }
                Some(Command::Delete(request)) => match self.storage.opened() {
                    Some(opened) => {
                        opened.close_open_segments().await;
                        delete(opened, request).await;
                    }
                    None => {
                        let _ = request.done.send(Err(StoreNotOpen.into()));
                    }
                },
                Some(Command::SessionStarted) => match wait {
                    Wait::Desktop { .. } | Wait::Backoff(_) => {
                        info!("a desktop session was reported, so desktop capture tries again");
                        self.sessions.on_session_reported().await;
                        self.delays = BACKOFF.delays();
                        return Flow::Continue;
                    }
                    Wait::Change | Wait::Within(_) | Wait::Mismatch => {}
                },
            }
        }
    }

    /// Waits for the next command, for `deadline` of `wait` when there is one, for the
    /// [`SessionWatch`] when `wait` watches sessions, and for the helper's file when `wait`
    /// watches the helper.
    async fn next_wake(&mut self, wait: &Wait, deadline: Option<Instant>) -> Woken {
        let watches_sessions = wait.watches_sessions();
        let sessions = &mut self.sessions;
        let watch = async {
            if watches_sessions {
                sessions.wait_for_session().await;
            } else {
                future::pending::<()>().await;
            }
        };
        let helper_file = self.helper_file.as_ref().filter(|_| wait.watches_helper());
        let helper = &self.control.settings().helper;
        let helper_changed = async {
            match helper_file {
                Some(file) => file.changes(helper).await,
                None => future::pending().await,
            }
        };
        let elapsed = async {
            match deadline {
                Some(deadline) => sleep_until(deadline).await,
                None => future::pending().await,
            }
        };
        tokio::select! {
            command = self.commands.recv() => Woken::Command(command),
            () = elapsed => Woken::Elapsed,
            () = watch => Woken::Session,
            () = helper_changed => Woken::HelperChanged,
        }
    }

    fn set_phase(&mut self, phase: HelperPhase) {
        if phase == HelperPhase::Running {
            self.sessions.on_session_connected();
        } else if phase != HelperPhase::NoDesktop {
            self.sessions.reset_patience();
        }
        self.control.set_phase(phase);
    }
}

/// Carries out `request`, and answers on its `done`.
///
/// The task runs one deletion at a time, and runs each to its end even when the caller stops
/// waiting, as [`Opened::delete`] requires.
async fn delete(opened: &Opened, request: DeleteRequest) {
    let deleted = opened.delete(request.selection).await.map_err(DeleteError::from);
    let _ = request.done.send(deleted);
}

#[cfg(test)]
mod tests {
    use atuin_client::settings::{Apps, DesktopCapture, Settings};
    use rstest::rstest;

    use super::*;

    #[rstest]
    fn disabling_from_failed_publishes_disabled_in_one_update() {
        let dir = tempfile::tempdir().expect("tempdir");
        let enabled = HelperSettings::from_settings(&Settings {
            desktop_capture: DesktopCapture {
                enabled: true,
                apps: Apps::Listed(vec!["gedit".to_owned()]),
                helper_path: Some(dir.path().join("helper")),
                ..DesktopCapture::default()
            },
            ..Settings::default()
        });
        let disabled = HelperSettings::from_settings(&Settings {
            desktop_capture: DesktopCapture {
                enabled: false,
                apps: Apps::Listed(vec!["gedit".to_owned()]),
                helper_path: Some(dir.path().join("helper")),
                ..DesktopCapture::default()
            },
            ..Settings::default()
        });
        let mut control = CaptureControl::new(
            enabled,
            StopFile::in_dir(dir.path().to_path_buf()),
            Requested::Running,
        );
        control.set_phase(HelperPhase::Failed {
            error: "boom".to_owned(),
        });
        let mut published = control.subscribe();
        assert!(matches!(published.borrow_and_update().state, CaptureState::Failed { .. }));

        control.apply_settings(disabled, Some(HelperPhase::Starting));

        assert!(published.has_changed().expect("channel open"));
        assert_eq!(published.borrow_and_update().state, CaptureState::Disabled);
        assert_eq!(*control.phase(), HelperPhase::Starting);
    }
}
