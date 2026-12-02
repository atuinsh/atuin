//! The signals that the backend listens for, and what each one means to capture.

mod signals;

use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use atuin_common::collections::{ForgetfulMap, PausePolicy, Pauses};
use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _, future};
use parking_lot::Mutex;
use tokio::sync::Notify;
use tokio::sync::futures::Notified;
use tokio::time::Instant;
use zbus::{Connection, MessageStream};

use self::signals::{Meaning, SignalFields, added_child, is_event, listen, with_fields};
use super::apps::{self, AppKind, KnownApp, Profiles, Waiter};
use super::bus::{App, Bus, Object, REGISTRY};
use super::location::{HiddenDocuments, Located, Locations};
use super::notices::Notices;
use super::quirks;
use super::roles::AtspiRole;
use crate::backend::{Backend, Cause, Error, Event, Mark, Notice, Purpose};

/// How many elements [`Marks`] keeps the last "checked" value of. A full map is emptied, and
/// fills again as the elements announce their values.
const MAX_MARKS: NonZeroUsize = NonZeroUsize::new(10_000).unwrap();

/// Pause policy for `dialog_role` queries on added children, preventing a slow or hung GTK 4
/// app or GNOME Shell from stalling the event queue.
const DIALOG_PAUSES: PausePolicy = PausePolicy {
    slow: Duration::from_secs(1),
    silent: Duration::from_secs(5),
    max_slow: 1,
};

/// Pause state shared between [`super::AtSpi::pause`], [`super::AtSpi::resume`], and
/// [`EventQueue::next`].
///
/// The generation counter increments on every [`pause`](Self::pause) so [`EventQueue::next`]
/// drops stale in-flight lookups and held activations even when pause and resume both occur
/// between two polls of `next`.
pub struct PauseState {
    paused: AtomicBool,
    generation: AtomicU64,
    /// Wakes a waiting [`EventQueue::next`] when the queue pauses or resumes.
    changed: Notify,
}

impl PauseState {
    /// Creates a pause state matching the [`Backend`] contract: connections for
    /// [`Purpose::Capture`] start paused, and inspection connections start unpaused.
    #[must_use]
    pub const fn for_purpose(purpose: Purpose) -> Self {
        Self {
            paused: AtomicBool::new(matches!(purpose, Purpose::Capture)),
            generation: AtomicU64::new(0),
            changed: Notify::const_new(),
        }
    }

    pub fn pause(&self) {
        self.paused.store(true, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.changed.notify_waiters();
    }

    pub fn resume(&self) {
        self.paused.store(false, Ordering::Release);
        self.changed.notify_waiters();
    }

    /// Completes at the next [`pause`](Self::pause) or [`resume`](Self::resume) after this
    /// call, even when the future is first polled after that change.
    fn changed(&self) -> Notified<'_> {
        self.changed.notified()
    }

    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
}

/// An activation that counts only when no deactivation of the same window follows at once.
///
/// See [`quirks::ACTIVATION_HOLD`].
struct HeldActivation {
    window: Object,
    until: Instant,
}

/// A change to the content of an application, and the element that announced it.
struct ContentChange {
    source: Object,
    cause: Cause,
    hidden: HiddenDocuments,
}

/// A backend-independent event emitted by [`EventQueue`], convertible into any
/// [`Event<B>`] whose associated types are [`App`] and [`Object`].
#[derive(Debug, PartialEq, Eq)]
enum QueueEvent {
    Activated {
        window: Object,
    },
    Deactivated {
        window: Object,
    },
    TitleChanged {
        window: Object,
        title: String,
    },
    FocusMoved {
        app: App,
    },
    Opened {
        window: Object,
    },
    Joined {
        app: App,
    },
    ContentChanged {
        app: App,
        window: Option<Object>,
        cause: Cause,
    },
    Notified {
        notice: Notice,
    },
}

impl QueueEvent {
    fn into_backend<B: Backend<App = App, Window = Object>>(self) -> Event<B> {
        match self {
            Self::Activated { window } => Event::Activated { window },
            Self::Deactivated { window } => Event::Deactivated { window },
            Self::TitleChanged { window, title } => Event::TitleChanged { window, title },
            Self::FocusMoved { app } => Event::FocusMoved { app },
            Self::Opened { window } => Event::Opened { window },
            Self::Joined { app } => Event::Joined { app },
            Self::ContentChanged { app, window, cause } => {
                Event::ContentChanged { app, window, cause }
            }
            Self::Notified { notice } => Event::Notified { notice },
        }
    }
}

/// What a signal means to capture.
enum Signal {
    Event(QueueEvent),
    /// A content change, which needs its window before it becomes an event.
    Content(ContentChange),
    Activation(Object),
}

/// The outcome of checking whether an added child has a dialog or alert role.
enum DialogOutcome {
    Dialog(Object),
    Other,
    TimedOut,
    NoAnswer,
    Failed,
}

/// Whether a [`dialog_role`] check ran for a sorted signal.
enum DialogCheck {
    Skipped,
    Checked(DialogOutcome),
}

/// A signal whose sender or added child is still being looked up.
///
/// The mutex makes [`EventQueue`] `Sync`. Only `&mut self` reaches the lookup, so the mutex
/// never contends.
struct Unsorted(Mutex<BoxFuture<'static, Sorted>>);

/// What the lookups found out about a signal.
struct Sorted {
    msg: zbus::Message,
    /// The application that sent the signal.
    sender: App,
    kind: AppKind,
    dialog: DialogCheck,
}

/// Outcome of synchronizing [`QueueState`] with [`PauseState::generation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PauseSync {
    Unchanged,
    Cleared,
}

/// Pure state machine of [`EventQueue`], decoupled from the D-Bus streams so transitions can
/// be unit-tested without a live bus.
struct QueueState {
    /// The unique bus name of the registry, whose own changes aren't content.
    registry: Option<App>,
    locations: Locations,
    /// A content change whose window is still to be found. The change waits here so that
    /// cancelling [`EventQueue::next`] during the search doesn't lose it.
    unlocated: Option<ContentChange>,
    /// Activations waiting for [`quirks::ACTIVATION_HOLD`] before becoming events, in FIFO
    /// expiration order.
    held: VecDeque<HeldActivation>,
    /// Events ready to be emitted in FIFO order, including expired activations flushed ahead
    /// of a later signal.
    ready: VecDeque<QueueEvent>,
    marks: Marks,
    /// Per-app backoff for slow or unresponsive `dialog_role` calls.
    dialog_pauses: Pauses<App>,
    /// Last [`PauseState::generation`] observed by the queue.
    pause_generation: u64,
}

impl QueueState {
    fn new(registry: Option<App>) -> Self {
        Self {
            registry,
            locations: Locations::default(),
            unlocated: None,
            held: VecDeque::new(),
            ready: VecDeque::new(),
            marks: Marks::default(),
            dialog_pauses: Pauses::new(DIALOG_PAUSES),
            pause_generation: 0,
        }
    }

    fn clear_pending(&mut self) {
        self.unlocated = None;
        self.held.clear();
        self.ready.clear();
        self.locations.clear_caches();
        self.marks.clear();
    }

    /// Clears pending state and caches when `generation` differs from
    /// [`pause_generation`](Self::pause_generation), then records `generation`.
    fn sync_pause_generation(&mut self, generation: u64) -> PauseSync {
        if generation == self.pause_generation {
            return PauseSync::Unchanged;
        }
        self.clear_pending();
        self.pause_generation = generation;
        PauseSync::Cleared
    }

    /// Moves every held activation whose hold window has elapsed at `now` into
    /// [`ready`](Self::ready).
    fn flush_expired(&mut self, now: Instant) {
        while self.held.front().is_some_and(|held| now >= held.until) {
            let held = self.held.pop_front().expect("an expired activation is present");
            self.ready.push_back(QueueEvent::Activated {
                window: held.window,
            });
        }
    }

    /// Flushes expired held activations at `now` and returns the oldest ready event.
    fn next_ready(&mut self, now: Instant) -> Option<QueueEvent> {
        self.flush_expired(now);
        self.ready.pop_front()
    }

    /// Flushes expired held activations at `now`, queues `event` behind them, and returns the
    /// oldest ready event.
    fn enqueue(&mut self, event: QueueEvent, now: Instant) -> Option<QueueEvent> {
        self.flush_expired(now);
        self.ready.push_back(event);
        self.ready.pop_front()
    }

    /// Updates [`dialog_pauses`](Self::dialog_pauses) from `dialog` and returns the added dialog
    /// window when the check found one.
    fn record_dialog_check(
        &mut self,
        sender: &App,
        dialog: DialogCheck,
        now: Instant,
    ) -> Option<Object> {
        let DialogCheck::Checked(outcome) = dialog else {
            return None;
        };
        match outcome {
            DialogOutcome::Dialog(window) => {
                self.dialog_pauses.answered(sender.as_str());
                Some(window)
            }
            DialogOutcome::Other => {
                self.dialog_pauses.answered(sender.as_str());
                None
            }
            DialogOutcome::Failed => None,
            DialogOutcome::NoAnswer => {
                self.dialog_pauses.not_answered(sender, now);
                None
            }
            DialogOutcome::TimedOut => {
                tracing::debug!(app = ?sender, "checking an added child's role took too long");
                self.dialog_pauses.answered_slowly(sender, now);
                None
            }
        }
    }

    /// Interprets a signal that an application of the kind `kind` sent, flushing any expired
    /// held activations into [`ready`](Self::ready) before the signal runs.
    fn apply(
        &mut self,
        msg: &zbus::Message,
        sender: &App,
        kind: AppKind,
        added_dialog: Option<Object>,
        now: Instant,
    ) -> Option<QueueEvent> {
        self.flush_expired(now);
        let event = match kind {
            // An alert inside a window is a dialog of its own, and also changes the window,
            // whose change waits in `unlocated`.
            AppKind::Application => {
                let event = self.consider_signal(msg, sender, now);
                added_dialog.map(|window| QueueEvent::Opened { window }).or(event)
            }
            // The frame of a window repeats the window's activations and its title.
            AppKind::FrameDrawer => None,
            AppKind::Shell => Self::consider_from_shell(msg, sender, added_dialog),
        };
        if let Some(event) = event {
            self.ready.push_back(event);
        }
        self.ready.pop_front()
    }

    /// Interprets one signal after expired activations have been flushed.
    ///
    /// An activation waits in [`held`](Self::held) for [`quirks::ACTIVATION_HOLD`], and a
    /// content change waits in [`unlocated`](Self::unlocated) for its window.
    fn consider_signal(
        &mut self,
        msg: &zbus::Message,
        sender: &App,
        now: Instant,
    ) -> Option<QueueEvent> {
        match self.interpret(msg, sender) {
            // Toolkits announce one activation with two signals, window:activate and the
            // active state, and the second must not enqueue a duplicate.
            Some(Signal::Activation(window))
                if self.held.iter().any(|held| held.window == window) =>
            {
                None
            }
            Some(Signal::Activation(window)) => {
                self.held.push_back(HeldActivation {
                    window,
                    until: now + quirks::ACTIVATION_HOLD,
                });
                None
            }
            Some(Signal::Event(QueueEvent::Deactivated { window })) => {
                if let Some(pos) =
                    self.held.iter().position(|held| held.window == window && now < held.until)
                {
                    tracing::debug!(?window, "dropping an activation that a deactivation followed");
                    self.held.remove(pos);
                }
                Some(QueueEvent::Deactivated { window })
            }
            Some(Signal::Event(event)) => Some(event),
            Some(Signal::Content(change)) => {
                self.unlocated = Some(change);
                None
            }
            None => None,
        }
    }

    /// Converts a signal of the desktop shell to an event when the event is about a window or
    /// a dialog that opened, such as a prompt for a password.
    ///
    /// Interprets raw [`Meaning`] directly so discarded shell signals never mutate
    /// [`locations`](Self::locations) or [`marks`](Self::marks).
    fn consider_from_shell(
        msg: &zbus::Message,
        sender: &App,
        dialog: Option<Object>,
    ) -> Option<QueueEvent> {
        with_fields(msg, sender, |signal| match signal.meaning()? {
            Meaning::Opened => Some(QueueEvent::Opened {
                window: signal.source(),
            }),
            Meaning::RootGained(child) if !child.is_root() => {
                Some(QueueEvent::Opened { window: child })
            }
            Meaning::Rearranged => dialog.map(|window| QueueEvent::Opened { window }),
            Meaning::Activated
            | Meaning::Deactivated
            | Meaning::Retitled(_)
            | Meaning::FocusMoved
            | Meaning::RootGained(_)
            | Meaning::Changed(_)
            | Meaning::Marked(_)
            | Meaning::Shown => None,
        })
    }

    /// Converts a signal from `sender` to an event when capture needs it.
    fn interpret(&mut self, msg: &zbus::Message, sender: &App) -> Option<Signal> {
        with_fields(msg, sender, |signal| {
            let meaning = signal.meaning()?;
            self.weigh(meaning, &signal)
        })
    }

    /// Turns what a signal says into a signal for capture, with the state that the queue keeps.
    fn weigh(&mut self, meaning: Meaning, signal: &SignalFields<'_>) -> Option<Signal> {
        // The registry's root changes when an application joins or leaves the bus.
        let from_registry =
            self.registry.as_ref().is_some_and(|registry| registry == signal.sender);
        let content = |source, cause, hidden| {
            (!from_registry).then_some(Signal::Content(ContentChange {
                source,
                cause,
                hidden,
            }))
        };
        let event = match meaning {
            Meaning::Activated => return Some(Signal::Activation(signal.source())),
            Meaning::Deactivated => QueueEvent::Deactivated {
                window: signal.source(),
            },
            Meaning::Retitled(title) => QueueEvent::TitleChanged {
                window: signal.source(),
                title,
            },
            Meaning::FocusMoved => QueueEvent::FocusMoved {
                app: signal.sender.clone(),
            },
            // A new window can hold elements that another window held before, such as a
            // browser tab that the user dragged out of its window.
            Meaning::Opened => {
                self.locations.forget_app(signal.sender.as_str());
                QueueEvent::Opened {
                    window: signal.source(),
                }
            }
            Meaning::RootGained(child) => {
                self.locations.forget_app(child.app().as_str());
                if child.is_root() {
                    QueueEvent::Joined {
                        app: child.into_app(),
                    }
                } else {
                    QueueEvent::Opened { window: child }
                }
            }
            Meaning::Rearranged => {
                let source = signal.source();
                // A window that gains or loses children can gain or lose elements of another
                // window, such as a tab that the user dragged into it.
                self.locations.forget_app_at_window(&source);
                return content(source, Cause::Restructured, HiddenDocuments::Report);
            }
            Meaning::Changed(cause) => {
                return content(signal.source(), cause, HiddenDocuments::Report);
            }
            // A toggle changes one mark in one burst, as a rearrangement does. Reading soon
            // after it matters because a dialog of settings often closes right after the toggle.
            // An event that repeats the last value of its element doesn't change anything. GTK 3
            // popovers send such repeats every half second. See
            // [`quirks::hides_popover_option_state`].
            Meaning::Marked(mark) => {
                let source = signal.source();
                if !self.marks.changes(&source, mark) {
                    return None;
                }
                return content(source, Cause::Restructured, HiddenDocuments::Report);
            }
            // Switching a tab or expanding a section only shows and hides elements. A switch
            // can announce itself before the document that it shows reports the showing state,
            // so the event counts regardless of the state of its document.
            Meaning::Shown => {
                self.locations.forget_visibilities();
                return content(signal.source(), Cause::Restructured, HiddenDocuments::Ignore);
            }
        };
        Some(Signal::Event(event))
    }
}

/// The signals of the accessibility bus and the notifications of the session, on their way to
/// becoming events.
pub struct EventQueue {
    signals: MessageStream,
    /// The notifications of the session, when the session bus lets this process monitor it.
    notices: Option<Notices>,
    /// A signal whose sorting is still to finish. The signal waits here so that cancelling
    /// [`next`](Self::next) during the lookups doesn't lose it.
    unsorted: Option<Unsorted>,
    state: QueueState,
}

impl EventQueue {
    /// Listens on the accessibility bus at `address`, resolves the AT-SPI registry owner after
    /// `RegisterEvent` activates it, and watches session-bus notifications when `purpose` is
    /// capture.
    pub async fn open(
        address: &str,
        bus: &Bus,
        session: Connection,
        purpose: Purpose,
    ) -> zbus::Result<Self> {
        let signals = listen(address).await?;
        let registry = bus.owner_of(REGISTRY).await;
        let notices = match purpose {
            Purpose::Capture => match Notices::watch(session).await {
                Ok(notices) => Some(notices),
                Err(error) => {
                    tracing::warn!(
                        %error,
                        "the session bus can't be monitored, so notifications come from the \
                         accessibility bus alone"
                    );
                    None
                }
            },
            Purpose::Inspect => None,
        };
        Ok(Self {
            signals,
            notices,
            unsorted: None,
            state: QueueState::new(registry),
        })
    }

    /// Whether the session's notifications arrive from the session bus.
    pub const fn watches_notices(&self) -> bool {
        self.notices.is_some()
    }

    /// Waits for the next event.
    ///
    /// When `pause` is paused, drains raw D-Bus messages without parsing them or issuing any
    /// D-Bus calls until `pause` resumes. Returns `None` if the accessibility signal stream
    /// ends. Cancelling the wait while running doesn't lose any signal.
    pub async fn next<B: Backend<App = App, Window = Object>>(
        &mut self,
        bus: &Bus,
        profiles: &Arc<Profiles>,
        pause: &PauseState,
    ) -> Option<Event<B>> {
        'pause_changed: loop {
            // The wait for a change starts before the check, so that a change right after the
            // check still ends the wait.
            let mut changed = pin!(pause.changed());
            if pause.is_paused() {
                let generation = pause.generation();
                self.clear_pending();
                self.state.pause_generation = generation;
                self.drain_while_paused(changed).await?;
                continue;
            }
            self.sync_pause_generation(pause.generation());
            loop {
                if let Some(event) = self.state.next_ready(Instant::now()) {
                    return Some(event.into_backend());
                }
                if self.state.unlocated.is_some() {
                    if let Some(event) = self.locate_change(bus).await {
                        return Some(event.into_backend());
                    }
                    continue;
                }
                if self.unsorted.is_some() {
                    if let Some(event) = self.sort_signal().await {
                        return Some(event.into_backend());
                    }
                    continue;
                }
                let notice = async {
                    match &mut self.notices {
                        Some(notices) => notices.next().await,
                        None => future::pending().await,
                    }
                };
                let held_until = self.state.held.front().map(|held| held.until);
                enum Input {
                    Signal(Option<zbus::Result<zbus::Message>>),
                    Notice(Option<Notice>),
                }
                let next_input = async {
                    tokio::select! {
                        msg = self.signals.next() => Input::Signal(msg),
                        notice = notice => Input::Notice(notice),
                    }
                };
                // A pause stops events at once. Otherwise, always emit an expired held activation
                // before reading new signals or notices so a late deactivation or title change
                // cannot race ahead of it.
                tokio::select! {
                    biased;
                    () = changed.as_mut() => continue 'pause_changed,
                    () = sleep_until(held_until) => {
                        let held = self.state.held.pop_front().expect("an activation is held");
                        return Some(QueueEvent::Activated { window: held.window }.into_backend());
                    }
                    input = next_input => match input {
                        Input::Signal(msg) => {
                            if let Ok(msg) = msg?
                                && let Some(event) = self.receive(msg, bus, profiles)
                            {
                                return Some(event.into_backend());
                            }
                        }
                        Input::Notice(Some(notice)) => {
                            if let Some(event) =
                                self.state.enqueue(QueueEvent::Notified { notice }, Instant::now())
                            {
                                return Some(event.into_backend());
                            }
                        }
                        Input::Notice(None) => self.drop_notices(),
                    }
                }
            }
        }
    }

    fn sync_pause_generation(&mut self, generation: u64) {
        if self.state.sync_pause_generation(generation) == PauseSync::Cleared {
            self.clear_stream_pending();
        }
    }

    fn clear_pending(&mut self) {
        self.state.clear_pending();
        self.clear_stream_pending();
    }

    fn clear_stream_pending(&mut self) {
        self.unsorted = None;
        if let Some(notices) = &mut self.notices {
            notices.clear_pending();
        }
    }

    fn drop_notices(&mut self) {
        tracing::warn!(
            "the session bus monitor ended, so notifications come from the accessibility bus alone"
        );
        self.notices = None;
    }

    /// Drains raw signal and notice messages without parsing them or calling any application on
    /// the bus, until `changed` completes. Returns `None` if the accessibility bus stream ends.
    async fn drain_while_paused(&mut self, mut changed: Pin<&mut Notified<'_>>) -> Option<()> {
        loop {
            let drain_notice = async {
                match &mut self.notices {
                    Some(notices) => notices.drain_raw().await,
                    None => future::pending().await,
                }
            };
            tokio::select! {
                () = changed.as_mut() => return Some(()),
                msg = self.signals.next() => {
                    let _ = msg?;
                }
                notice = drain_notice => {
                    if notice.is_none() {
                        self.drop_notices();
                    }
                }
            }
        }
    }

    /// Finds the window of the change in [`QueueState::unlocated`], and returns the event that
    /// the change becomes.
    ///
    /// The change stays in place until the search ends, so that a cancelled wait doesn't lose
    /// the change.
    async fn locate_change(&mut self, bus: &Bus) -> Option<QueueEvent> {
        let change = self.state.unlocated.as_ref()?;
        let located = self.state.locations.locate(bus, &change.source, change.hidden).await;
        let change = self.state.unlocated.take().expect("the change waits until now");
        let window = match located {
            // A background tab changes as a window of its own.
            Located::Window(window) | Located::HiddenPage(window) => Some(window),
            Located::Unknown => None,
            Located::Hidden => return None,
        };
        self.state.enqueue(
            QueueEvent::ContentChanged {
                app: change.source.into_app(),
                window,
                cause: change.cause,
            },
            Instant::now(),
        )
    }

    /// Takes a signal off the bus. Sorts the signal at once when that doesn't need any calls,
    /// and otherwise starts the lookups in [`unsorted`](Self::unsorted).
    fn receive(
        &mut self,
        msg: zbus::Message,
        bus: &Bus,
        profiles: &Arc<Profiles>,
    ) -> Option<QueueEvent> {
        // The stream also yields the replies to the calls that registered for the signals, and
        // the signals that the bus sends to every connection.
        if !is_event(&msg) {
            return None;
        }
        let header = msg.header();
        // Every AT-SPI event signal names its sender.
        let sender = header.sender()?.as_str();
        let now = Instant::now();
        let dialog_paused = self.state.dialog_pauses.is_paused(sender, now);
        let sorting = match profiles.known(sender) {
            Some(KnownApp { app, profile }) => {
                let child = (!dialog_paused && profile.adds_dialogs_inside_windows())
                    .then(|| added_child(&msg, &app))
                    .flatten();
                let Some(child) = child else {
                    return self.state.apply(&msg, &app, profile.kind, None, now);
                };
                let bus = bus.clone();
                async move {
                    Sorted {
                        msg,
                        dialog: DialogCheck::Checked(dialog_role(&bus, child).await),
                        sender: app,
                        kind: profile.kind,
                    }
                }
                .boxed()
            }
            None => {
                let sender = App::new(sender);
                let bus = bus.clone();
                let profiles = Arc::clone(profiles);
                async move {
                    let profile = profiles.profile(&bus, &sender, Waiter::Event).await;
                    let dialog = if !dialog_paused
                        && profile.adds_dialogs_inside_windows()
                        && let Some(child) = added_child(&msg, &sender)
                    {
                        DialogCheck::Checked(dialog_role(&bus, child).await)
                    } else {
                        DialogCheck::Skipped
                    };
                    Sorted {
                        msg,
                        sender,
                        kind: profile.kind,
                        dialog,
                    }
                }
                .boxed()
            }
        };
        self.unsorted = Some(Unsorted(Mutex::new(sorting)));
        None
    }

    /// Finishes the lookups of the signal in [`unsorted`](Self::unsorted), and returns the
    /// event that the signal completes.
    ///
    /// The signal stays in place until every call about it has answered, so that a cancelled
    /// wait doesn't lose the signal.
    async fn sort_signal(&mut self) -> Option<QueueEvent> {
        let unsorted = self.unsorted.as_mut()?;
        let sorted = unsorted.0.get_mut().await;
        self.unsorted = None;
        let now = Instant::now();
        let added_dialog = self.state.record_dialog_check(&sorted.sender, sorted.dialog, now);
        self.state.apply(&sorted.msg, &sorted.sender, sorted.kind, added_dialog, now)
    }
}

/// Checks whether `child`'s role is a dialog or an alert within [`apps::BUDGET`].
async fn dialog_role(bus: &Bus, child: Object) -> DialogOutcome {
    match tokio::time::timeout(apps::BUDGET, bus.role(&child)).await {
        Ok(Ok(AtspiRole::DIALOG | AtspiRole::ALERT)) => DialogOutcome::Dialog(child),
        Ok(Ok(_)) => DialogOutcome::Other,
        Ok(Err(Error::NoAnswer)) => DialogOutcome::NoAnswer,
        Ok(Err(_)) => DialogOutcome::Failed,
        Err(_) => DialogOutcome::TimedOut,
    }
}

async fn sleep_until(until: Option<Instant>) {
    match until {
        Some(until) => tokio::time::sleep_until(until).await,
        None => future::pending().await,
    }
}

/// The last mark that each element announced.
struct Marks(ForgetfulMap<Object, Mark>);

impl Default for Marks {
    fn default() -> Self {
        Self(ForgetfulMap::new(MAX_MARKS))
    }
}

impl Marks {
    /// Notes that `source` announced `mark`, and tells whether that changes the mark of
    /// `source`.
    fn changes(&mut self, source: &Object, mark: Mark) -> bool {
        if self.0.get(source) == Some(&mark) {
            return false;
        }
        self.0.insert(source.clone(), mark);
        true
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use zbus::{ObjectPath, Variant};

    use super::super::AtSpi;
    use super::super::test_bus::{TestBus, WINDOW_PATH, emit_window_signal};
    use super::*;

    /// A queue that listens on `test_bus`, which serves a registry.
    async fn listening_queue(test_bus: &TestBus) -> EventQueue {
        test_bus.serve_registry().await;
        EventQueue {
            signals: listen(test_bus.address()).await.expect("the registration succeeds"),
            notices: None,
            unsorted: None,
            state: QueueState::new(None),
        }
    }

    #[rstest]
    #[tokio::test]
    async fn a_wait_that_starts_paused_delivers_events_after_resuming() {
        let test_bus = TestBus::start();
        let mut queue = listening_queue(&test_bus).await;
        let bus = Bus::new(test_bus.connect().await);
        let profiles = Arc::default();
        let pause = PauseState::for_purpose(Purpose::Capture);
        let app = test_bus.connect().await;

        let mut next = pin!(queue.next::<AtSpi>(&bus, &profiles, &pause));
        let paused = tokio::time::timeout(Duration::from_millis(100), next.as_mut()).await;
        assert!(paused.is_err(), "a paused queue waits");
        pause.resume();
        emit_window_signal(&app, "Deactivate").await;
        let event = tokio::time::timeout(Duration::from_secs(5), next)
            .await
            .expect("the wait ends after the queue resumes");
        assert!(
            matches!(&event, Some(Event::Deactivated { window }) if window.path() == WINDOW_PATH)
        );
    }

    #[rstest]
    #[tokio::test]
    async fn a_running_wait_stops_delivering_events_once_paused() {
        let test_bus = TestBus::start();
        let mut queue = listening_queue(&test_bus).await;
        let bus = Bus::new(test_bus.connect().await);
        let profiles = Arc::default();
        let pause = PauseState::for_purpose(Purpose::Inspect);
        let app = test_bus.connect().await;

        let mut next = pin!(queue.next::<AtSpi>(&bus, &profiles, &pause));
        let running = tokio::time::timeout(Duration::from_millis(100), next.as_mut()).await;
        assert!(running.is_err(), "the queue waits for a signal");
        pause.pause();
        emit_window_signal(&app, "Deactivate").await;
        let paused = tokio::time::timeout(Duration::from_secs(1), next).await;
        assert!(paused.is_err(), "a paused queue delivers nothing");
    }

    fn app(name: &str) -> App {
        App::new(name)
    }

    fn obj(name: &str, path: &'static str) -> Object {
        Object::new(app(name), ObjectPath::from_static_str_unchecked(path))
    }

    fn signal_msg(
        path: &'static str,
        interface: &'static str,
        member: &'static str,
        detail: &str,
        detail1: i32,
        any_data: Variant<'_>,
    ) -> zbus::Message {
        zbus::Message::signal(path, interface, member)
            .build(&(detail, detail1, 0_i32, any_data))
            .expect("message builds")
    }

    #[rstest]
    fn a_mark_counts_only_when_it_changes() {
        let mut marks = Marks::default();
        let source = Object::root(app(":1.42"));
        assert!(marks.changes(&source, Mark::Checked));
        assert!(!marks.changes(&source, Mark::Checked));
        assert!(marks.changes(&source, Mark::Unchecked));
    }

    #[rstest]
    #[tokio::test(start_paused = true)]
    async fn qt_ghost_activation_is_cancelled_even_when_another_window_activates_first() {
        let mut state = QueueState::new(None);
        let qt_app = app(":1.10");
        let other_app = app(":1.20");
        let qt_win = obj(":1.10", "/w/qt");
        let other_win = obj(":1.20", "/w/other");

        let qt_act =
            signal_msg("/w/qt", "org.a11y.atspi.Event.Window", "Activate", "", 0, Variant::from(0));
        let other_act = signal_msg(
            "/w/other",
            "org.a11y.atspi.Event.Window",
            "Activate",
            "",
            0,
            Variant::from(0),
        );
        let qt_deact = signal_msg(
            "/w/qt",
            "org.a11y.atspi.Event.Window",
            "Deactivate",
            "",
            0,
            Variant::from(0),
        );

        let now = Instant::now();
        assert_eq!(state.apply(&qt_act, &qt_app, AppKind::Application, None, now), None);
        // Another window activating must NOT flush `qt_win` prematurely.
        assert_eq!(state.apply(&other_act, &other_app, AppKind::Application, None, now), None);
        assert_eq!(state.held.len(), 2);

        tokio::time::advance(Duration::from_millis(5)).await;
        // Qt ghost deactivation arrives within ACTIVATION_HOLD and cancels `qt_win` only.
        assert_eq!(
            state.apply(&qt_deact, &qt_app, AppKind::Application, None, Instant::now()),
            Some(QueueEvent::Deactivated { window: qt_win })
        );
        assert_eq!(state.held.len(), 1);

        tokio::time::advance(quirks::ACTIVATION_HOLD).await;
        assert_eq!(
            state.next_ready(Instant::now()),
            Some(QueueEvent::Activated { window: other_win })
        );
        assert_eq!(state.next_ready(Instant::now()), None);
        assert!(state.held.is_empty());
    }

    #[rstest]
    #[tokio::test(start_paused = true)]
    async fn duplicate_activation_does_not_enqueue_twice() {
        let mut state = QueueState::new(None);
        let sender = app(":1.10");
        let act =
            signal_msg("/w/1", "org.a11y.atspi.Event.Window", "Activate", "", 0, Variant::from(0));
        let active_state = signal_msg(
            "/w/1",
            "org.a11y.atspi.Event.Object",
            "StateChanged",
            "active",
            1,
            Variant::from(0),
        );

        let now = Instant::now();
        assert_eq!(state.apply(&act, &sender, AppKind::Application, None, now), None);
        assert_eq!(state.apply(&active_state, &sender, AppKind::Application, None, now), None);
        assert_eq!(state.held.len(), 1);
    }

    #[rstest]
    #[tokio::test(start_paused = true)]
    async fn deactivation_after_hold_expiry_does_not_cancel_activation() {
        let mut state = QueueState::new(None);
        let sender = app(":1.10");
        let win = obj(":1.10", "/w/1");
        let act =
            signal_msg("/w/1", "org.a11y.atspi.Event.Window", "Activate", "", 0, Variant::from(0));
        let deact = signal_msg(
            "/w/1",
            "org.a11y.atspi.Event.Window",
            "Deactivate",
            "",
            0,
            Variant::from(0),
        );

        assert_eq!(state.apply(&act, &sender, AppKind::Application, None, Instant::now()), None);
        tokio::time::advance(quirks::ACTIVATION_HOLD).await;

        // Deactivation arrives at or after `until`: the expired activation must emit before the
        // deactivation.
        let mut emitted = Vec::new();
        emitted.extend(state.apply(&deact, &sender, AppKind::Application, None, Instant::now()));
        while let Some(event) = state.next_ready(Instant::now()) {
            emitted.push(event);
        }
        assert_eq!(emitted, [
            QueueEvent::Activated {
                window: win.clone(),
            },
            QueueEvent::Deactivated { window: win },
        ]);
    }

    #[rstest]
    #[tokio::test(start_paused = true)]
    async fn expired_activation_emits_before_added_dialog_in_apply() {
        let mut state = QueueState::new(None);
        let sender = app(":1.10");
        let win = obj(":1.10", "/w/1");
        let dialog = obj(":1.10", "/w/1/alert");
        let act =
            signal_msg("/w/1", "org.a11y.atspi.Event.Window", "Activate", "", 0, Variant::from(0));
        let add = signal_msg(
            "/w/1",
            "org.a11y.atspi.Event.Object",
            "ChildrenChanged",
            "add",
            0,
            Variant::from(0),
        );

        assert_eq!(state.apply(&act, &sender, AppKind::Application, None, Instant::now()), None);
        tokio::time::advance(quirks::ACTIVATION_HOLD).await;

        let mut emitted = Vec::new();
        emitted.extend(state.apply(
            &add,
            &sender,
            AppKind::Application,
            Some(dialog.clone()),
            Instant::now(),
        ));
        while let Some(event) = state.next_ready(Instant::now()) {
            emitted.push(event);
        }
        assert_eq!(emitted, [QueueEvent::Activated { window: win }, QueueEvent::Opened {
            window: dialog
        },]);
        assert!(state.unlocated.is_some());
    }

    #[rstest]
    fn shell_discarded_signals_do_not_mutate_marks_or_unlocated() {
        let mut state = QueueState::new(None);
        let shell = app(":1.5");
        let checked = signal_msg(
            "/stage/opt",
            "org.a11y.atspi.Event.Object",
            "StateChanged",
            "checked",
            1,
            Variant::from(0),
        );
        let shown = signal_msg(
            "/stage/menu",
            "org.a11y.atspi.Event.Object",
            "StateChanged",
            "showing",
            1,
            Variant::from(0),
        );

        assert_eq!(state.apply(&checked, &shell, AppKind::Shell, None, Instant::now()), None);
        assert_eq!(state.apply(&shown, &shell, AppKind::Shell, None, Instant::now()), None);
        assert!(state.unlocated.is_none());
        // Marks cache must still treat `/stage/opt` as unseen because shell signals don't call weigh.
        assert!(state.marks.changes(&obj(":1.5", "/stage/opt"), Mark::Checked));
    }

    #[rstest]
    fn shell_rearranged_with_added_dialog_emits_opened() {
        let mut state = QueueState::new(None);
        let shell = app(":1.5");
        let dialog = obj(":1.5", "/stage/dialog");
        let add = signal_msg(
            "/stage",
            "org.a11y.atspi.Event.Object",
            "ChildrenChanged",
            "add",
            0,
            Variant::from(0),
        );
        assert_eq!(
            state.apply(&add, &shell, AppKind::Shell, Some(dialog.clone()), Instant::now()),
            Some(QueueEvent::Opened { window: dialog })
        );
    }

    #[rstest]
    fn pause_state_starts_paused_only_for_capture_and_bumps_generation() {
        let capture = PauseState::for_purpose(Purpose::Capture);
        assert!(capture.is_paused());
        assert_eq!(capture.generation(), 0);
        capture.resume();
        assert!(!capture.is_paused());
        assert_eq!(capture.generation(), 0);
        capture.pause();
        assert!(capture.is_paused());
        assert_eq!(capture.generation(), 1);
        capture.resume();
        assert!(!capture.is_paused());
        assert_eq!(capture.generation(), 1);

        let inspect = PauseState::for_purpose(Purpose::Inspect);
        assert!(!inspect.is_paused());
    }

    #[rstest]
    #[tokio::test(start_paused = true)]
    async fn pause_generation_change_clears_pending_state_and_caches_across_rounds() {
        let mut state = QueueState::new(None);
        let pause = PauseState::for_purpose(Purpose::Capture);
        pause.resume();
        let sender = app(":1.10");
        let win1 = obj(":1.10", "/w/1");
        let act1 =
            signal_msg("/w/1", "org.a11y.atspi.Event.Window", "Activate", "", 0, Variant::from(0));
        let act2 =
            signal_msg("/w/2", "org.a11y.atspi.Event.Window", "Activate", "", 0, Variant::from(0));
        let deact1 = signal_msg(
            "/w/1",
            "org.a11y.atspi.Event.Window",
            "Deactivate",
            "",
            0,
            Variant::from(0),
        );
        let checked = signal_msg(
            "/w/1/opt",
            "org.a11y.atspi.Event.Object",
            "StateChanged",
            "checked",
            1,
            Variant::from(0),
        );
        let edit = signal_msg(
            "/w/1/text",
            "org.a11y.atspi.Event.Object",
            "TextChanged",
            "insert",
            0,
            Variant::from(0),
        );

        // Round 1: populate held, ready, unlocated, and marks simultaneously.
        assert_eq!(state.apply(&act1, &sender, AppKind::Application, None, Instant::now()), None);
        tokio::time::advance(quirks::ACTIVATION_HOLD / 2).await;
        assert_eq!(state.apply(&act2, &sender, AppKind::Application, None, Instant::now()), None);
        assert_eq!(
            state.apply(&checked, &sender, AppKind::Application, None, Instant::now()),
            None
        );
        assert!(state.unlocated.is_some());
        // Repeat of the same checked mark is ignored while cached.
        state.unlocated = None;
        assert_eq!(
            state.apply(&checked, &sender, AppKind::Application, None, Instant::now()),
            None
        );
        assert!(state.unlocated.is_none());
        assert_eq!(state.apply(&edit, &sender, AppKind::Application, None, Instant::now()), None);
        // Expire `win1` while keeping `win2` held; `deact1` emits `Activated(win1)` and leaves
        // `Deactivated(win1)` buffered in `ready`.
        tokio::time::advance(quirks::ACTIVATION_HOLD - quirks::ACTIVATION_HOLD / 2).await;
        assert_eq!(
            state.apply(&deact1, &sender, AppKind::Application, None, Instant::now()),
            Some(QueueEvent::Activated { window: win1 })
        );
        assert_eq!(state.held.len(), 1);
        assert_eq!(state.ready.len(), 1);
        assert!(state.unlocated.is_some());

        // Pause then resume without polling `next()` in between.
        pause.pause();
        pause.resume();
        assert_eq!(state.sync_pause_generation(pause.generation()), PauseSync::Cleared);
        assert!(state.held.is_empty());
        assert!(state.ready.is_empty());
        assert!(state.unlocated.is_none());
        assert_eq!(state.sync_pause_generation(pause.generation()), PauseSync::Unchanged);

        // Round 2: same checked mark must count as new because `marks` cleared, then double
        // pause must clear everything cleanly again.
        assert_eq!(
            state.apply(&checked, &sender, AppKind::Application, None, Instant::now()),
            None
        );
        assert!(state.unlocated.is_some(), "cleared marks cache must accept repeated value");
        assert_eq!(state.apply(&act1, &sender, AppKind::Application, None, Instant::now()), None);

        pause.pause();
        pause.pause();
        pause.resume();
        assert_eq!(state.sync_pause_generation(pause.generation()), PauseSync::Cleared);
        assert!(state.held.is_empty());
        assert!(state.ready.is_empty());
        assert!(state.unlocated.is_none());
        assert_eq!(state.sync_pause_generation(pause.generation()), PauseSync::Unchanged);
    }

    #[rstest]
    #[tokio::test(start_paused = true)]
    async fn dialog_role_timeouts_escalate_and_reset_across_rounds() {
        let mut state = QueueState::new(None);
        let slow_app = app(":1.77");

        // `Skipped` and `Failed` do not pause the application.
        assert_eq!(
            state.record_dialog_check(&slow_app, DialogCheck::Skipped, Instant::now()),
            None
        );
        assert_eq!(
            state.record_dialog_check(
                &slow_app,
                DialogCheck::Checked(DialogOutcome::Failed),
                Instant::now(),
            ),
            None
        );
        assert!(!state.dialog_pauses.is_paused(slow_app.as_str(), Instant::now()));

        // First timeout pauses for `DIALOG_PAUSES.slow`.
        assert_eq!(
            state.record_dialog_check(
                &slow_app,
                DialogCheck::Checked(DialogOutcome::TimedOut),
                Instant::now(),
            ),
            None
        );
        assert!(state.dialog_pauses.is_paused(slow_app.as_str(), Instant::now()));
        tokio::time::advance(DIALOG_PAUSES.slow - Duration::from_millis(1)).await;
        assert!(state.dialog_pauses.is_paused(slow_app.as_str(), Instant::now()));
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(!state.dialog_pauses.is_paused(slow_app.as_str(), Instant::now()));

        // Second consecutive timeout without an answer escalates to `DIALOG_PAUSES.silent`.
        assert_eq!(
            state.record_dialog_check(
                &slow_app,
                DialogCheck::Checked(DialogOutcome::TimedOut),
                Instant::now(),
            ),
            None
        );
        tokio::time::advance(DIALOG_PAUSES.slow).await;
        assert!(
            state.dialog_pauses.is_paused(slow_app.as_str(), Instant::now()),
            "second timeout must escalate past `slow` to `silent`"
        );
        tokio::time::advance(DIALOG_PAUSES.silent - DIALOG_PAUSES.slow - Duration::from_millis(1))
            .await;
        assert!(state.dialog_pauses.is_paused(slow_app.as_str(), Instant::now()));
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(!state.dialog_pauses.is_paused(slow_app.as_str(), Instant::now()));

        // `Other` resets the timeout streak, so the next timeout pauses only for `slow`.
        assert_eq!(
            state.record_dialog_check(
                &slow_app,
                DialogCheck::Checked(DialogOutcome::Other),
                Instant::now(),
            ),
            None
        );
        assert_eq!(
            state.record_dialog_check(
                &slow_app,
                DialogCheck::Checked(DialogOutcome::TimedOut),
                Instant::now(),
            ),
            None
        );
        tokio::time::advance(DIALOG_PAUSES.slow).await;
        assert!(!state.dialog_pauses.is_paused(slow_app.as_str(), Instant::now()));

        // `NoAnswer` pauses immediately for `DIALOG_PAUSES.silent`.
        assert_eq!(
            state.record_dialog_check(
                &slow_app,
                DialogCheck::Checked(DialogOutcome::NoAnswer),
                Instant::now(),
            ),
            None
        );
        tokio::time::advance(DIALOG_PAUSES.slow).await;
        assert!(state.dialog_pauses.is_paused(slow_app.as_str(), Instant::now()));
        tokio::time::advance(DIALOG_PAUSES.silent - DIALOG_PAUSES.slow).await;
        assert!(!state.dialog_pauses.is_paused(slow_app.as_str(), Instant::now()));

        // `Dialog` clears any pause state and returns the window.
        let dialog = obj(":1.77", "/d/1");
        assert_eq!(
            state.record_dialog_check(
                &slow_app,
                DialogCheck::Checked(DialogOutcome::Dialog(dialog.clone())),
                Instant::now(),
            ),
            Some(dialog)
        );
        assert!(!state.dialog_pauses.is_paused(slow_app.as_str(), Instant::now()));
    }
}
