//! The applications that own windows, which the watcher observes for new windows, sheets, and
//! changes of content.

use std::collections::HashMap;
use std::time::Instant;

use super::desktop::{BundleIds, WindowOwners, append_regular_apps, is_terminal_app};
use super::element::Pid;
use super::observer::{AxNotification, AxObserver, Delivery, ObserveRetry, observe};
use crate::backend::Screen;

/// The notifications that capture needs from every application with a window.
///
/// They report new windows and sheets, dialogs inside a window, and changes of content. Capture
/// reads changes of content in background windows too.
const OWNER_NOTIFICATIONS: [AxNotification; 6] = [
    AxNotification::WindowCreated,
    AxNotification::SheetCreated,
    AxNotification::FocusedUiElementChanged,
    AxNotification::ValueChanged,
    AxNotification::LoadComplete,
    AxNotification::LayoutChanged,
];

/// The notifications that capture needs from a terminal, whose content it never reads: the
/// windows and sheets that can hold a dialog.
const TERMINAL_NOTIFICATIONS: [AxNotification; 2] =
    [AxNotification::WindowCreated, AxNotification::SheetCreated];

/// The frontmost application now, and before the look that is under way.
#[derive(Debug, Clone, Copy)]
pub struct Fronts {
    pub now: Option<Pid>,
    pub before: Option<Pid>,
}

/// The applications that own windows, and an observer of each one.
#[derive(Default)]
pub struct Owners {
    /// The owners of the on-screen windows where a dialog can appear, as of the last scan.
    /// Nothing owns such a window when the screen is locked.
    windows: WindowOwners,
    /// The applications in `windows` that were announced, or that owned a window when capture
    /// started.
    announced: Vec<Pid>,
    /// The applications that the last scan followed: the owners of windows, and every other
    /// regular application. The vec is kept to reuse its allocation.
    followed: Vec<Pid>,
    /// An observer of [`OWNER_NOTIFICATIONS`] for every application in `followed`, and for the
    /// frontmost application.
    observers: HashMap<Pid, AxObserver>,
    /// Backoff state for owner-level observers, kept separate from the frontmost-window observer.
    retry: ObserveRetry,
    /// Whether `windows` was filled once. Only the applications that come to own a window after
    /// the first scan are announced.
    started: bool,
}

impl Owners {
    /// Scans on-screen window owners and observes new windows, sheets, and content changes in
    /// every application that owns a window on screen and every regular application.
    ///
    /// Returns the applications that came to own a window on screen since the last scan.
    ///
    /// A regular application is observed because its windows can all be minimized. The
    /// observers of the frontmost applications in `fronts` stay.
    pub fn follow(
        &mut self,
        screen: Screen,
        fronts: Fronts,
        delivery: Delivery,
        bundles: &BundleIds,
    ) -> &[Pid] {
        match screen {
            Screen::Locked => self.windows.clear(),
            Screen::Unlocked => self.windows.collect(bundles),
        }
        let mut followed = std::mem::take(&mut self.followed);
        followed.clone_from(&self.windows.readable);
        // Nothing is followed when the screen is locked.
        if screen == Screen::Unlocked {
            append_regular_apps(&mut followed);
        }
        let kept = |pid: &Pid| followed.contains(pid) || fronts.now == Some(*pid);
        self.observers.retain(|pid, _| kept(pid) || fronts.before == Some(*pid));
        self.retry.retain(kept);
        // Every scan looks up the bundle ids of the processes that own windows, so those stay.
        bundles.retain(|pid| kept(pid) || self.windows.owns_a_window(*pid));
        for &pid in &followed {
            if self.observers.contains_key(&pid) || self.retry.backs_off(pid, Instant::now()) {
                continue;
            }
            // An application that is not ready is announced once a later scan observes it.
            if let Some(observer) = observe_owner(pid, delivery, bundles, &mut self.retry) {
                self.observers.insert(pid, observer);
            }
        }
        self.followed = followed;
        self.announce()
    }

    /// Whether `pid` was followed on the most recent scan.
    pub fn is_followed(&self, pid: Pid) -> bool {
        self.followed.contains(&pid)
    }

    /// Notes the applications that own a window on screen and have an observer, and returns
    /// the ones that are new since the last scan.
    ///
    /// An application that shows only a dialog comes to own a window with the dialog. Such an
    /// application can have an observer already, because it became frontmost before its window
    /// showed. For example, UserNotificationCenter becomes frontmost before its alerts show.
    fn announce(&mut self) -> &[Pid] {
        announce_window_owners(
            &mut self.announced,
            &self.windows.readable,
            &mut self.started,
            |pid| self.observers.contains_key(&pid),
        )
    }

    /// Observes `app`, which just became frontmost. The frontmost application can change
    /// content before a scan finds its first window.
    pub fn observe_front(&mut self, app: Pid, delivery: Delivery, bundles: &BundleIds) {
        if !self.observers.contains_key(&app)
            && !self.retry.backs_off(app, Instant::now())
            && let Some(observer) = observe_owner(app, delivery, bundles, &mut self.retry)
        {
            self.observers.insert(app, observer);
        }
    }

    /// Whether `app` refused its last owner observer.
    pub fn refused(&self, app: Pid) -> bool {
        self.retry.refused(app)
    }

    /// Forgets backoff state for `app`, whose process exited.
    pub fn forget(&mut self, app: Pid) {
        self.retry.forget(app);
    }

    /// Drops every observer.
    pub fn stop_observing(&mut self) {
        self.observers.clear();
    }

    /// Drops every observer, and forgets which applications were announced. The next scan
    /// starts over, as the first one does.
    pub fn start_over(&mut self) {
        self.stop_observing();
        self.announced.clear();
        self.started = false;
    }
}

/// Updates `announced` from the currently `readable` window owners that satisfy `is_observed`,
/// returning the newly announced applications on scans after the first.
fn announce_window_owners<'a>(
    announced: &'a mut Vec<Pid>,
    readable: &[Pid],
    started: &mut bool,
    is_observed: impl Fn(Pid) -> bool,
) -> &'a [Pid] {
    announced.retain(|pid| readable.contains(pid));
    let known = announced.len();
    for &pid in readable {
        if is_observed(pid) && !announced.contains(&pid) {
            announced.push(pid);
        }
    }
    if std::mem::replace(started, true) {
        &announced[known..]
    } else {
        &[]
    }
}

/// Observes the notifications that capture needs from `app`, which owns a window.
fn observe_owner(
    app: Pid,
    delivery: Delivery,
    bundles: &BundleIds,
    retry: &mut ObserveRetry,
) -> Option<AxObserver> {
    let notifications: &[AxNotification] = if is_terminal_app(app, bundles) {
        &TERMINAL_NOTIFICATIONS
    } else {
        &OWNER_NOTIFICATIONS
    };
    retry.attempt(app, || observe(app, notifications, delivery))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// Announces only newly observed window owners after the first scan, re-announces an
    /// application that closes all windows and opens a new one, and resets after `start_over`.
    #[rstest]
    fn announce_tracks_window_owners_across_multiple_scans() {
        let mut owners = Owners::default();
        let [app1, app2, app3, app4, app5] = [1, 2, 3, 4, 5].map(Pid::new);
        let run = |owners: &mut Owners, readable: &[Pid], observed: &[Pid]| {
            owners.windows.readable = readable.to_vec();
            announce_window_owners(
                &mut owners.announced,
                &owners.windows.readable,
                &mut owners.started,
                |pid| observed.contains(&pid),
            )
            .to_vec()
        };

        // Scan 1 records initial window owners without announcing them.
        assert!(run(&mut owners, &[app1, app2], &[app1, app2]).is_empty());

        // Scan 2 with the same window owners announces nothing new.
        assert!(run(&mut owners, &[app1, app2], &[app1, app2]).is_empty());

        // Scan 3 adds unobserved `app3` and observed `app4`, so only `app4` is announced.
        assert_eq!(run(&mut owners, &[app1, app2, app3, app4], &[app1, app2, app4]), [app4]);

        // Scan 4 observes `app3` and announces it once.
        assert_eq!(run(&mut owners, &[app1, app2, app3, app4], &[app1, app2, app3, app4]), [app3]);

        // Scan 5 drops `app2` when its windows close; scan 6 re-announces `app2` when it returns.
        assert!(run(&mut owners, &[app1, app3, app4], &[app1, app3, app4]).is_empty());
        assert_eq!(run(&mut owners, &[app1, app2, app3, app4], &[app1, app2, app3, app4]), [app2]);

        // `start_over` treats the next scan as an initial scan again.
        owners.start_over();
        assert!(run(&mut owners, &[app1, app2], &[app1, app2]).is_empty());
        assert_eq!(run(&mut owners, &[app1, app2, app5], &[app1, app2, app5]), [app5]);
    }
}
