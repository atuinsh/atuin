//! Watches the desktop from the main thread: the frontmost application, the applications that
//! own windows, and the notification banners.

use std::cell::{BorrowMutError, RefCell, RefMut};
use std::ffi::c_void;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Weak};
use std::time::{Duration, Instant};

use atuin_common::collections::ForgetfulMap;
use atuin_common::os::macos::console::is_at_screen;
use core_foundation::base::{CFType, TCFType};
use core_foundation::runloop::CFRunLoopTimerRef;
use core_foundation::string::{CFString, CFStringRef};
use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::{
    NSRunningApplication, NSWorkspace, NSWorkspaceApplicationKey,
    NSWorkspaceDidActivateApplicationNotification, NSWorkspaceDidLaunchApplicationNotification,
    NSWorkspaceDidTerminateApplicationNotification, NSWorkspaceDidWakeNotification,
    NSWorkspaceSessionDidBecomeActiveNotification, NSWorkspaceSessionDidResignActiveNotification,
    NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{
    NSDistributedNotificationCenter, NSNotification, NSNotificationCenter, NSString,
};
use parking_lot::Mutex;
use tokio::sync::mpsc;

use super::banners::{BannerEvent, BannerWatcher};
use super::desktop::{
    BundleId, BundleIds, focused_window, frontmost_pid, is_window_element, screen_now,
};
use super::dialogs::DialogProbe;
use super::element::{AttributeNames, Element, Pid, str_of};
use super::observer::{
    AxNotification, AxObserver, Delivery, ObserveRetry, ScanTimer, Subscription, observe,
};
use super::owners::{Fronts, Owners};
use super::permission::{Prompt, is_trusted};
use super::wakes::{SecondWake, WakeLog};
use super::{MacAx, Window, ffi, main_thread, quirks};
use crate::backend::{Cause, Event, Screen};

/// How often the watcher looks for applications that came to own a window. No notification
/// announces a process that shows its first window without launching or activating.
const OWNER_SCAN: Duration = Duration::from_secs(1);
/// How soon the watcher scans again when the frontmost application isn't showing a window yet.
const EARLY_SCAN: Duration = Duration::from_millis(100);
/// How many early scans follow one another at most, before the scans keep [`OWNER_SCAN`].
const MAX_EARLY_SCANS: u32 = 10;
/// How many elements the watcher remembers windows or enclosing dialogs for between looks.
const REMEMBERED_ELEMENTS: NonZeroUsize = NonZeroUsize::new(1_000).unwrap();

/// The notifications that capture needs from the frontmost application.
const NOTIFICATIONS: [AxNotification; 3] = [
    AxNotification::FocusedWindowChanged,
    AxNotification::MainWindowChanged,
    AxNotification::TitleChanged,
];

static WINDOW_OF_ATTRIBUTES: LazyLock<AttributeNames> =
    LazyLock::new(|| AttributeNames::new(["AXWindow", "AXRole"]));

/// The frontmost application and its focused window, published atomically by the watcher.
#[derive(Default)]
struct ActiveState {
    front: Option<Pid>,
    window: Option<Window>,
}

/// State that the watcher on the main thread shares with the backend.
#[derive(Default)]
pub struct Shared {
    /// Whether capture is running. The watcher reads the desktop only when capture is running.
    running: AtomicBool,
    /// Whether the Mac is currently sleeping, between `WillSleep` and `DidWake`.
    asleep: AtomicBool,
    wakes: WakeLog,
    /// The frontmost application and its focused window, as of the watcher's last look.
    active: Mutex<ActiveState>,
    bundles: BundleIds,
}

impl Shared {
    pub const fn bundles(&self) -> &BundleIds {
        &self.bundles
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// Returns whether the screen is locked or the Mac is asleep.
    pub fn screen_now(&self) -> Screen {
        if self.asleep.load(Ordering::Acquire) {
            Screen::Locked
        } else {
            screen_now()
        }
    }

    fn enter_sleep(&self) {
        self.asleep.store(true, Ordering::Release);
    }

    fn wake_from_sleep(&self) {
        self.asleep.store(false, Ordering::Release);
    }

    /// Tells the watcher to stop reading the desktop, from its next callback on.
    pub fn pause(&self) {
        self.running.store(false, Ordering::Release);
    }

    /// Tells the watcher to read the desktop again, from its next callback on.
    pub fn resume(&self) {
        self.running.store(true, Ordering::Release);
    }

    /// Asks `app` to build its tree, and notes the first time that it was asked.
    ///
    /// Skips the AX requests once `app` has already completed both wakes.
    pub fn wake(&self, app: Pid) {
        if self.wakes.both_wakes_done(app) {
            return;
        }
        self.ask(app);
        self.wakes.note_first(app);
    }

    /// Forgets when the applications whose processes exited were asked to build their trees.
    pub fn forget_exited(&self) {
        self.wakes.forget_exited();
    }

    /// Asks `app` once more to build its tree, when [`quirks::WAKE_AGAIN`] has passed since
    /// the first request.
    pub fn wake_again_if_due(&self, app: Pid) {
        if self.wakes.take_second_wake(app) == SecondWake::Due {
            self.ask(app);
        }
    }

    fn ask(&self, app: Pid) {
        let bundle_id = self.bundles.get(app);
        quirks::wake(&Element::application(app), bundle_id.as_ref().map(BundleId::as_str));
    }

    /// Whether `app` may still be building its tree, because it was last asked to build it
    /// less than [`quirks::WAKE_TIME`] ago.
    pub fn may_be_building(&self, app: Pid) -> bool {
        self.wakes.may_be_building(app)
    }

    /// Returns the focused window of the frontmost application. Nothing is frontmost when the
    /// screen is locked or asleep.
    pub fn active_window(&self) -> Option<Window> {
        self.active.lock().window.clone()
    }

    /// Returns the currently frontmost application as of the watcher's last look.
    pub fn front_pid(&self) -> Option<Pid> {
        self.active.lock().front
    }

    fn set_active(&self, front: Option<Pid>, window: Option<Window>) {
        *self.active.lock() = ActiveState { front, window };
    }

    /// Forgets what is known about `app`, whose process exited. A new process can reuse its id.
    fn forget(&self, app: Pid) {
        self.wakes.forget(app);
        self.bundles.forget(app);
    }
}

/// The application that the watcher currently observes as frontmost.
struct Front {
    pid: Pid,
    _observer: AxObserver,
    window: Option<Element>,
}

impl Front {
    /// Follows the focused window of the application, and returns the event when it changed.
    ///
    /// Compares the raw `AXFocusedWindow` element against `self.window` before querying `AXRole`
    /// so steady-state scans avoid an extra AX call when focus has not moved.
    fn window_changed(&mut self) -> Option<Event<MacAx>> {
        let raw = Element::application(self.pid).element("AXFocusedWindow");
        if raw == self.window {
            return None;
        }
        let window = raw.filter(is_window_element);
        if window == self.window {
            return None;
        }
        let previous = std::mem::replace(&mut self.window, window.clone());
        match (window, previous) {
            (Some(element), _) => Some(Event::Activated {
                window: Window::new(element, self.pid),
            }),
            (None, Some(element)) => Some(Event::Deactivated {
                window: Window::new(element, self.pid),
            }),
            (None, None) => None,
        }
    }

    /// The event for a new title of `element`, when `element` is the focused window.
    fn title_changed(&self, element: Element) -> Option<Event<MacAx>> {
        if self.window.as_ref() != Some(&element) {
            return None;
        }
        let title = element.string("AXTitle")?;
        Some(Event::TitleChanged {
            window: Window::new(element, self.pid),
            title,
        })
    }
}

/// The sender of the backend's events.
struct Events(Option<mpsc::UnboundedSender<Event<MacAx>>>);

impl Events {
    fn send(&self, event: Event<MacAx>) {
        // A send fails only when the backend is gone, and then the watcher is about to stop.
        if let Some(events) = &self.0 {
            let _ = events.send(event);
        }
    }

    /// Ends the backend's events.
    fn end(&mut self) {
        self.0 = None;
    }

    const fn have_ended(&self) -> bool {
        self.0.is_none()
    }
}

/// Paces the watcher's scans: once every [`OWNER_SCAN`], and sooner when the frontmost
/// application isn't showing a window yet.
struct ScanPacer {
    timer: ScanTimer,
    /// How many scans in a row came early.
    early_scans: u32,
}

impl ScanPacer {
    /// Brings the next scan forward, for a frontmost application that doesn't show a window
    /// yet, unless [`MAX_EARLY_SCANS`] came early in a row.
    ///
    /// UserNotificationCenter activates before its alert shows, and an alert can close within
    /// the second between two scans. Only a scan finds the alert, because the process doesn't
    /// have a focused window.
    fn scan_early(&mut self) {
        if self.early_scans >= MAX_EARLY_SCANS {
            return;
        }
        self.early_scans += 1;
        self.timer.fire_in(EARLY_SCAN);
    }

    const fn reset(&mut self) {
        self.early_scans = 0;
    }
}

/// Holds an optional main-thread-only value so `Arc<MainThreadCell<T>>` and
/// `Weak<MainThreadCell<T>>` can cross threads safely.
///
/// Borrowing or dropping a populated value panics when called off the main thread. Dropping an
/// empty cell is safe from any thread.
struct MainThreadCell<T>(RefCell<Option<T>>);

// SAFETY: `MainThreadCell` allows borrowing or dropping a populated `T` only on the main thread,
// so a `T` never moves to or is accessed from another thread.
unsafe impl<T> Send for MainThreadCell<T> {}
// SAFETY: `MainThreadCell` allows borrowing the inner `RefCell` only on the main thread, so
// concurrent access from multiple threads cannot happen.
unsafe impl<T> Sync for MainThreadCell<T> {}

impl<T> MainThreadCell<T> {
    const fn new() -> Self {
        Self(RefCell::new(None))
    }

    /// Attempts to mutably borrow the stored value on the main thread.
    ///
    /// # Panics
    ///
    /// Panics when called off the main thread.
    fn try_borrow_mut(&self) -> Result<RefMut<'_, Option<T>>, BorrowMutError> {
        assert!(
            main_thread::is_main_thread(),
            "MainThreadCell must be accessed on the main thread"
        );
        self.0.try_borrow_mut()
    }
}

impl<T> Drop for MainThreadCell<T> {
    fn drop(&mut self) {
        if self.0.get_mut().is_some() && !main_thread::is_main_thread() {
            // Keep a main-thread-only value from running `Drop` on the wrong thread.
            let _ = std::mem::ManuallyDrop::new(self.0.get_mut().take());
            panic!("MainThreadCell holding a value must be dropped on the main thread");
        }
    }
}

pub struct Watcher {
    shared: Arc<Shared>,
    /// The watcher ends the events once this process loses the permission to use the AX API.
    events: Events,
    /// Where the observers of the watcher deliver their notifications.
    delivery: Delivery,
    front: Option<Front>,
    /// Backoff state for the frontmost-application observer, kept separate from [`Owners`].
    front_retry: ObserveRetry,
    /// The state of the screen that the watcher last reported. `None` until the first look
    /// after a start, pause, or resume.
    screen: Option<Screen>,
    owners: Owners,
    _subscriptions: Vec<Subscription>,
    scans: ScanPacer,
    banners: BannerWatcher,
    /// The window of each element that announced a change of content. Caching `Option<Element>`
    /// avoids repeated AX lookups on elements that do not belong to a window.
    ///
    /// Emptied on every look and whenever windows are created or focus changes.
    windows_of: ForgetfulMap<Element, Option<Element>>,
    /// Memoized enclosing-dialog walks for `AXFocusedUIElementChanged`.
    ///
    /// Emptied on every look and whenever windows are created or focus changes.
    enclosing_dialogs: ForgetfulMap<Element, Option<Element>>,
}

/// A watcher on the main thread, which stops when the handle is dropped.
pub struct WatcherHandle(Arc<MainThreadCell<Watcher>>);

impl WatcherHandle {
    /// Stops reading the desktop, and forgets what the watcher followed.
    ///
    /// `shared` must already tell that capture is paused, so that the watcher doesn't read
    /// anything before the pause reaches the main thread.
    pub fn pause(&self) {
        run_command(Arc::downgrade(&self.0), WatcherCommand::Pause);
    }

    /// Resets cached screen state and looks at the desktop again. `shared` must already tell
    /// that capture is running.
    pub fn resume(&self) {
        run_command(Arc::downgrade(&self.0), WatcherCommand::Resume);
    }
}

impl Drop for WatcherHandle {
    fn drop(&mut self) {
        let cell = Arc::clone(&self.0);
        main_thread::run(move || Watcher::stop(cell));
    }
}

/// A state-bearing command sent from [`WatcherHandle`] to the main thread.
#[derive(Debug, Clone, Copy)]
enum WatcherCommand {
    Pause,
    Resume,
}

/// Runs `command` with the live watcher on the main thread, re-enqueueing when the watcher is
/// already mutably borrowed on the stack.
fn run_command(weak: Weak<MainThreadCell<Watcher>>, command: WatcherCommand) {
    main_thread::run(move || {
        let Some(cell) = weak.upgrade() else {
            return;
        };
        let Ok(mut slot) = cell.try_borrow_mut() else {
            tracing::debug!(?command, "deferring watcher command while watcher is borrowed");
            run_command(weak, command);
            return;
        };
        let Some(watcher) = slot.as_mut() else {
            return;
        };
        match command {
            WatcherCommand::Pause => watcher.pause(),
            WatcherCommand::Resume => {
                watcher.screen = None;
                watcher.look(None);
            }
        }
    });
}

/// What made the watcher look at the desktop again.
#[derive(Debug, Clone, Copy)]
enum LookCause {
    /// An application became active.
    Activated,
    /// An application quit.
    Terminated,
    /// The Mac is going to sleep.
    WillSleep,
    /// The Mac woke from sleep.
    DidWake,
    /// An application launched, the screen locked or unlocked, or the session changed.
    Changed,
}

impl LookCause {
    /// Whether this cause carries state changes that must be re-enqueued if the watcher is
    /// already borrowed on the stack.
    const fn defers_on_reentry(self) -> bool {
        matches!(self, Self::Terminated | Self::WillSleep | Self::DidWake)
    }
}

impl Watcher {
    /// Creates the watcher slot and starts the watcher on the main thread.
    pub fn spawn(
        shared: Arc<Shared>,
        events: mpsc::UnboundedSender<Event<MacAx>>,
    ) -> WatcherHandle {
        let cell = Arc::new(MainThreadCell::new());
        let start_cell = Arc::clone(&cell);
        main_thread::run(move || Self::start(&start_cell, shared, events));
        WatcherHandle(cell)
    }

    /// Constructs the watcher on the main thread, registers its observers, and performs the
    /// initial desktop look.
    fn start(
        cell: &Arc<MainThreadCell<Self>>,
        shared: Arc<Shared>,
        events: mpsc::UnboundedSender<Event<MacAx>>,
    ) {
        let weak = Arc::downgrade(cell);
        let raw = Arc::as_ptr(cell);

        // SAFETY: the main thread runs `on_notification`, and `stop` drops every observer
        // owned by the watcher before releasing `cell`.
        let delivery = unsafe { Delivery::new(on_notification, raw.cast_mut().cast()) };

        let workspace = NSWorkspace::sharedWorkspace().notificationCenter();
        let workspace_names = [
            // SAFETY: each `NSWorkspace*Notification` static is valid for the life of the process.
            (unsafe { NSWorkspaceDidActivateApplicationNotification }, LookCause::Activated),
            // SAFETY: valid constant notification name static.
            (unsafe { NSWorkspaceDidLaunchApplicationNotification }, LookCause::Changed),
            // SAFETY: valid constant notification name static.
            (unsafe { NSWorkspaceDidTerminateApplicationNotification }, LookCause::Terminated),
            // SAFETY: valid constant notification name static.
            (unsafe { NSWorkspaceSessionDidBecomeActiveNotification }, LookCause::Changed),
            // SAFETY: valid constant notification name static.
            (unsafe { NSWorkspaceSessionDidResignActiveNotification }, LookCause::Changed),
            // SAFETY: valid constant notification name static.
            (unsafe { NSWorkspaceWillSleepNotification }, LookCause::WillSleep),
            // SAFETY: valid constant notification name static.
            (unsafe { NSWorkspaceDidWakeNotification }, LookCause::DidWake),
        ];
        let mut subscriptions = Vec::with_capacity(workspace_names.len() + 2);
        for (name, cause) in workspace_names {
            subscriptions.push(subscribe(
                &workspace,
                name,
                cause,
                Arc::clone(&shared),
                Weak::clone(&weak),
            ));
        }
        let distributed = Retained::into_super(NSDistributedNotificationCenter::defaultCenter());
        for name in ["com.apple.screenIsLocked", "com.apple.screenIsUnlocked"] {
            subscriptions.push(subscribe(
                &distributed,
                &NSString::from_str(name),
                LookCause::Changed,
                Arc::clone(&shared),
                Weak::clone(&weak),
            ));
        }

        // SAFETY: the timer runs on the main thread, and the watcher owns the timer, which
        // `stop` invalidates before releasing `cell`.
        let timer = unsafe { ScanTimer::start(OWNER_SCAN, on_scan_timer, raw.cast_mut().cast()) };

        let watcher = Self {
            shared,
            events: Events(Some(events)),
            delivery,
            front: None,
            front_retry: ObserveRetry::default(),
            screen: None,
            owners: Owners::default(),
            _subscriptions: subscriptions,
            scans: ScanPacer {
                timer,
                early_scans: 0,
            },
            banners: BannerWatcher::default(),
            windows_of: ForgetfulMap::new(REMEMBERED_ELEMENTS),
            enclosing_dialogs: ForgetfulMap::new(REMEMBERED_ELEMENTS),
        };

        let mut slot = cell.try_borrow_mut().expect("watcher cell is unborrowed during start");
        slot.insert(watcher).look(None);
    }

    /// Removes every observer of the watcher on the main thread, re-enqueueing when the watcher
    /// is currently borrowed on the stack.
    fn stop(cell: Arc<MainThreadCell<Self>>) {
        let taken = cell.try_borrow_mut().map(|mut slot| slot.take());
        let Ok(watcher) = taken else {
            tracing::debug!("deferring watcher stop while watcher is borrowed");
            main_thread::run(move || Self::stop(cell));
            return;
        };
        // Drop the watcher before `cell` so every run-loop source and timer is invalidated while
        // the cell address passed to C callbacks remains valid.
        drop(watcher);
        drop(cell);
    }

    /// Forgets cached state for an application whose process terminated.
    fn forget_terminated(&mut self, app: Pid) {
        self.shared.forget(app);
        self.front_retry.forget(app);
        self.owners.forget(app);
    }

    /// Follows the applications that own windows, and starts observing the frontmost
    /// application when it changed.
    ///
    /// `activated` is the application that just became active, when one did.
    fn look(&mut self, activated: Option<Pid>) {
        if self.events.have_ended() || !self.shared.is_running() {
            return;
        }
        // The AX API doesn't answer once the user revokes the permission, so capture would
        // only go quiet. Ending the events lets the helper report the missing permission.
        if !is_trusted(Prompt::Skip) {
            tracing::warn!("the Accessibility permission was revoked, so capture ends");
            self.end();
            return;
        }
        // The AX API reads only the session at the screen. A user who switched away, or who
        // logged out, ends capture as a Linux user without a desktop session does.
        if !is_at_screen() {
            tracing::debug!("this user left the screen, so capture ends");
            self.end();
            return;
        }
        self.clear_element_caches();
        // Nobody works in a locked or sleeping session, so capture stays idle.
        let screen = self.shared.screen_now();
        self.report_screen(screen);
        // Nothing is frontmost when the screen is locked or asleep.
        let pid = match screen {
            Screen::Locked => None,
            Screen::Unlocked => activated.or_else(frontmost_pid),
        };
        let fronts = Fronts {
            now: pid,
            before: self.front.as_ref().map(|front| front.pid),
        };
        for &app in self.owners.follow(screen, fronts, self.delivery, &self.shared.bundles) {
            self.front_retry.forget(app);
            self.events.send(Event::Joined { app });
        }
        self.front_retry
            .retain(|&candidate| Some(candidate) == pid || self.owners.is_followed(candidate));
        match screen {
            Screen::Locked => self.banners.stop(),
            Screen::Unlocked => self.banners.follow(self.delivery),
        }
        self.follow_front(pid);
        self.publish_active();
        if self.front.as_ref().is_some_and(|front| front.window.is_none()) {
            self.scans.scan_early();
        } else {
            self.scans.reset();
        }
    }

    /// Reports `screen` when it differs from the state that the watcher last reported.
    ///
    /// The report goes out before the events of the look, so that capture stops before the
    /// events of a locked screen, and reads the desktop again only after the unlock.
    fn report_screen(&mut self, screen: Screen) {
        if self.screen.replace(screen) != Some(screen) {
            tracing::debug!(?screen, "the state of the screen changed");
            self.events.send(Event::ScreenChanged { screen });
        }
    }

    /// Stops following the desktop, and ends the backend's events.
    ///
    /// The subscriptions and the scan timer stay, because this runs inside one of their
    /// callbacks. Each later look returns at once.
    fn end(&mut self) {
        self.events.end();
        self.forget_followed();
        self.owners.stop_observing();
    }

    /// Stops observing the applications, and forgets what the watcher followed. The next look
    /// starts over, as the first one does.
    fn pause(&mut self) {
        if self.shared.is_running() {
            return;
        }
        self.screen = None;
        self.forget_followed();
        self.owners.start_over();
        self.scans.reset();
    }

    /// Drops the observers of the frontmost application and of the banners, and publishes that
    /// no window is active.
    fn forget_followed(&mut self) {
        self.front = None;
        self.banners.stop();
        self.clear_element_caches();
        self.publish_active();
    }

    fn clear_element_caches(&mut self) {
        self.windows_of.clear();
        self.enclosing_dialogs.clear();
    }

    /// Stores the frontmost application and its focused window for [`Shared`].
    fn publish_active(&self) {
        let (front, window) = match &self.front {
            Some(front) => (
                Some(front.pid),
                front.window.clone().map(|element| Window::new(element, front.pid)),
            ),
            None => (None, None),
        };
        self.shared.set_active(front, window);
    }

    fn follow_front(&mut self, pid: Option<Pid>) {
        if let Some(front) = &mut self.front
            && Some(front.pid) == pid
        {
            self.shared.wake_again_if_due(front.pid);
            // An application that activates while it launches doesn't have a window yet, and
            // may not announce the window when it comes. An application whose last window
            // closes may not announce that either.
            let event = front.window_changed();
            if let Some(event) = event {
                self.publish_active();
                self.events.send(event);
            }
            return;
        }
        // Taking the old front drops its observer.
        if let Some(old) = self.front.take() {
            self.publish_active();
            if let Some(window) = old.window {
                self.events.send(Event::Deactivated {
                    window: Window::new(window, old.pid),
                });
            }
        }
        let Some(pid) = pid else {
            return;
        };
        if self.front_retry.backs_off(pid, Instant::now()) {
            return;
        }
        self.shared.forget_exited();
        let delivery = self.delivery;
        let Some(observer) =
            self.front_retry.attempt(pid, || observe(pid, &NOTIFICATIONS, delivery))
        else {
            return;
        };
        self.shared.wake(pid);
        self.owners.observe_front(pid, delivery, &self.shared.bundles);
        let window = focused_window(pid);
        self.front = Some(Front {
            pid,
            _observer: observer,
            window: window.clone(),
        });
        self.publish_active();
        if let Some(window) = window {
            self.events.send(Event::Activated {
                window: Window::new(window, pid),
            });
        }
        self.scans.reset();
    }

    fn notified(&mut self, element: Element, notification: &str) {
        // A notification queued before a pause or screen lock can arrive afterward.
        if !self.shared.is_running() || self.screen == Some(Screen::Locked) {
            return;
        }
        let pid = element.pid();
        match self.banners.handle(&element, pid, &self.shared.bundles) {
            BannerEvent::Notified(notice) => {
                self.events.send(Event::Notified { notice });
                return;
            }
            BannerEvent::Ignored => return,
            BannerEvent::NotBanner => {}
        }
        let Some(notification) = AxNotification::parse(notification) else {
            return;
        };
        match notification {
            AxNotification::FocusedUiElementChanged => self.on_focus_moved(element, pid),
            AxNotification::WindowCreated | AxNotification::SheetCreated => {
                let Some(pid) = pid else {
                    return;
                };
                // A new window can take elements from another one. For example, a tab that the
                // user drags out of its window moves into a new window.
                self.clear_element_caches();
                self.events.send(Event::Opened {
                    window: Window::new(element, pid),
                });
            }
            AxNotification::ValueChanged
            | AxNotification::LoadComplete
            | AxNotification::LayoutChanged => {
                let Some(pid) = pid else {
                    return;
                };
                let cause = match notification {
                    AxNotification::ValueChanged => Cause::Edited,
                    AxNotification::LoadComplete => Cause::Loaded,
                    _ => Cause::Restructured,
                };
                let window = self.window_of(element);
                self.events.send(Event::ContentChanged {
                    app: pid,
                    window: window.map(|element| Window::new(element, pid)),
                    cause,
                });
            }
            AxNotification::FocusedWindowChanged | AxNotification::MainWindowChanged => {
                self.clear_element_caches();
                self.on_front(element, notification);
            }
            AxNotification::TitleChanged => self.on_front(element, notification),
        }
    }

    /// Returns the window that holds `element`, or `element` itself when it is a window.
    fn window_of(&mut self, element: Element) -> Option<Element> {
        if let Some(window) = self.windows_of.get(&element) {
            return window.clone();
        }
        // A window doesn't report an `AXWindow` of its own.
        let values = element.attributes(&WINDOW_OF_ATTRIBUTES)?;
        let window =
            values.element(0).or_else(|| values.is(1, "AXWindow").then(|| element.clone()));
        self.windows_of.insert(element, window.clone());
        window
    }

    /// Announces the dialog group inside a window that took the focus.
    ///
    /// Safari and Firefox show a page's alert as a dialog group inside the window, and announce
    /// it only by moving the focus into it.
    fn on_focus_moved(&mut self, element: Element, pid: Option<Pid>) {
        let Some(pid) = pid else {
            return;
        };
        if self.owners.refused(pid) {
            return;
        }
        if let Some(dialog) = DialogProbe::enclosing_dialog(element, &mut self.enclosing_dialogs) {
            self.events.send(Event::Opened {
                window: Window::new(dialog, pid),
            });
        }
    }

    /// Follows a change of the focused window or of the title of the frontmost application.
    fn on_front(&mut self, element: Element, notification: AxNotification) {
        let Some(front) = &mut self.front else {
            return;
        };
        let event = if notification == AxNotification::TitleChanged {
            front.title_changed(element)
        } else {
            front.window_changed()
        };
        if let Some(event) = event {
            self.publish_active();
            self.events.send(event);
        }
    }
}

/// Subscribes to `name` on `center`, invoking `Watcher::look` on the main operation queue.
fn subscribe(
    center: &Retained<NSNotificationCenter>,
    name: &NSString,
    cause: LookCause,
    shared: Arc<Shared>,
    weak: Weak<MainThreadCell<Watcher>>,
) -> Subscription {
    Subscription::new(center, name, move |notification: &NSNotification| {
        let Some(cell) = weak.upgrade() else {
            return;
        };
        // Update sleep state immediately without borrowing the watcher so `Shared::screen_now`
        // reflects sleep and wake transitions even during a re-entrant callback.
        match cause {
            LookCause::WillSleep => shared.enter_sleep(),
            LookCause::DidWake => shared.wake_from_sleep(),
            LookCause::Activated | LookCause::Terminated | LookCause::Changed => {}
        }
        let app = match cause {
            LookCause::Activated | LookCause::Terminated => notified_app(notification),
            LookCause::WillSleep | LookCause::DidWake | LookCause::Changed => None,
        };
        apply_notification(&cell, cause, app);
    })
}

/// Applies a workspace notification to the watcher, deferring state-bearing causes if the watcher
/// is already mutably borrowed on the stack.
fn apply_notification(cell: &Arc<MainThreadCell<Watcher>>, cause: LookCause, app: Option<Pid>) {
    let Ok(mut slot) = cell.try_borrow_mut() else {
        if cause.defers_on_reentry() {
            tracing::debug!(?cause, "deferring workspace notification while watcher is borrowed");
            let weak = Arc::downgrade(cell);
            main_thread::run(move || {
                if let Some(cell) = weak.upgrade() {
                    apply_notification(&cell, cause, app);
                }
            });
        } else {
            tracing::debug!(?cause, "skipping re-entrant notification-center callback");
        }
        return;
    };
    let Some(watcher) = slot.as_mut() else {
        return;
    };
    let activated = match cause {
        LookCause::Activated => app,
        LookCause::Terminated => {
            if let Some(app) = app {
                watcher.forget_terminated(app);
            }
            None
        }
        LookCause::WillSleep | LookCause::DidWake | LookCause::Changed => None,
    };
    watcher.look(activated);
}

/// Borrows the watcher from `raw` when it is live and not already mutably borrowed on the stack.
///
/// # Safety
///
/// `raw` must point to a live [`MainThreadCell`] on the main thread.
unsafe fn with_watcher(raw: *const MainThreadCell<Watcher>, work: impl FnOnce(&mut Watcher)) {
    // SAFETY: guaranteed by the caller; `try_borrow_mut` verifies main-thread execution.
    let cell = unsafe { &*raw };
    let Ok(mut slot) = cell.try_borrow_mut() else {
        tracing::debug!("skipping re-entrant watcher callback");
        return;
    };
    if let Some(watcher) = slot.as_mut() {
        work(watcher);
    }
}

extern "C" fn on_scan_timer(_timer: CFRunLoopTimerRef, info: *mut c_void) {
    if info.is_null() {
        return;
    }
    autoreleasepool(|_| {
        // SAFETY: `info` is the `MainThreadCell<Watcher>` pointer that `start` registered. The run
        // loop calls this on the main thread, and `stop` invalidates the timer before releasing
        // the cell.
        unsafe {
            with_watcher(info.cast::<MainThreadCell<Watcher>>(), |watcher| watcher.look(None));
        }
    });
}

/// Returns the application that a workspace notification names, such as the application that
/// became active.
fn notified_app(notification: &NSNotification) -> Option<Pid> {
    let info = notification.userInfo()?;
    // SAFETY: the static is a valid constant string for the lifetime of the process.
    let key = unsafe { NSWorkspaceApplicationKey };
    let app = info.objectForKey(key)?.downcast::<NSRunningApplication>().ok()?;
    Some(Pid::new(app.processIdentifier()))
}

extern "C" fn on_notification(
    _observer: ffi::AXObserverRef,
    element: ffi::AXUIElementRef,
    notification: CFStringRef,
    context: *mut c_void,
) {
    if element.is_null() || notification.is_null() || context.is_null() {
        return;
    }
    autoreleasepool(|_| {
        // SAFETY: `element` is non-null and live for the duration of the callback, and wrapping
        // retains it.
        let Some(element) = Element::from_value(unsafe { CFType::wrap_under_get_rule(element) })
        else {
            return;
        };
        // SAFETY: `notification` is non-null and live for the duration of the callback, and
        // wrapping retains it.
        let notification = unsafe { CFString::wrap_under_get_rule(notification) };
        let name = str_of(&notification);
        // SAFETY: `context` is the `MainThreadCell<Watcher>` pointer of the watcher's delivery.
        // The run loop calls this on the main thread, and `stop` drops every observer before
        // releasing the cell.
        unsafe {
            with_watcher(context.cast::<MainThreadCell<Watcher>>(), |watcher| {
                watcher.notified(element, &name);
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use rstest::rstest;

    use super::*;

    /// `Shared` publishes frontmost pid and active window together and treats sleep as locked.
    #[rstest]
    fn shared_tracks_active_front_and_sleep_state() {
        let shared = Shared::default();
        assert_eq!(shared.front_pid(), None);
        assert_eq!(shared.active_window(), None);

        let pid = Pid::new(42);
        let window = Window::new(Element::application(pid), pid);
        shared.set_active(Some(pid), Some(window.clone()));
        assert_eq!(shared.front_pid(), Some(pid));
        assert_eq!(shared.active_window(), Some(window));

        shared.set_active(None, None);
        assert_eq!(shared.front_pid(), None);
        assert_eq!(shared.active_window(), None);

        shared.enter_sleep();
        assert_eq!(shared.screen_now(), Screen::Locked);
        shared.wake_from_sleep();
    }

    /// `MainThreadCell` is `Send + Sync` even for `!Send` inner values, drops safely when empty on
    /// another thread, and rejects off-main borrows.
    #[rstest]
    fn main_thread_cell_enforces_main_thread_access_and_empty_drop() {
        fn assert_send_sync<T: Send + Sync>() {}

        assert_send_sync::<MainThreadCell<Rc<()>>>();
        assert_send_sync::<Weak<MainThreadCell<Watcher>>>();

        let cell = Arc::new(MainThreadCell::<Rc<()>>::new());
        let borrow_cell = Arc::clone(&cell);
        let borrowed = std::thread::spawn(move || {
            let _ = borrow_cell.try_borrow_mut();
        })
        .join();
        assert!(borrowed.is_err(), "borrowing off the main thread must panic");

        std::thread::spawn(move || drop(cell))
            .join()
            .expect("dropping an empty MainThreadCell off the main thread must succeed");
    }

    #[rstest]
    #[case::terminated(LookCause::Terminated, true)]
    #[case::will_sleep(LookCause::WillSleep, true)]
    #[case::did_wake(LookCause::DidWake, true)]
    #[case::activated(LookCause::Activated, false)]
    #[case::changed(LookCause::Changed, false)]
    fn state_bearing_causes_defer_on_reentry(#[case] cause: LookCause, #[case] expected: bool) {
        assert_eq!(cause.defers_on_reentry(), expected);
    }
}
