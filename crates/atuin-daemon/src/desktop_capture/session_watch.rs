//! Watches cheaply for desktop sessions that start while capture is waiting for one, so that the
//! supervisor starts a helper when a session may have started rather than at fixed intervals.
//!
//! - `display_sockets`: on Unix systems other than macOS, the compositor or X server of a session
//!   creates a display socket, and the watch combines socket snapshots with short quick-retry
//!   windows.
//! - `console`: on macOS, the user at the screen owns the console, and a helper finds a desktop
//!   exactly when the user is at the screen.

#[cfg(any(target_os = "macos", test))]
mod console;
#[cfg(all(unix, not(target_os = "macos")))]
mod display_sockets;

use std::time::Duration;

use futures::future::BoxFuture;
use tokio::time::Instant;

/// How often a watch looks at the system.
///
/// Each look takes a few system calls, so a watch costs little however long it runs.
#[cfg_attr(all(not(unix), not(test)), expect(dead_code, reason = "only the Unix watches look"))]
const POLL: Duration = Duration::from_secs(2);

/// How often a helper is started again during a stretch of quick retries.
///
/// A helper that doesn't find a desktop exits at once, so a short interval costs little. The quick
/// retries let capture resume soon after a desktop session that became ready only after its hint.
#[cfg(any(not(target_os = "macos"), test))]
pub const NO_DESKTOP_RETRY: Duration = Duration::from_secs(2);

/// How long the quick retries last after helpers stop finding a desktop session when the watch
/// cannot determine definitively whether a session is available.
///
/// A machine that never has a desktop session, such as a server that shares the user's
/// configuration, would otherwise start a helper every 2 s for as long as the daemon runs.
#[cfg(any(not(target_os = "macos"), test))]
pub const NO_DESKTOP_PATIENCE: Duration = Duration::from_mins(2);

/// How long the quick retries last after a hint that a desktop session may have started.
///
/// Both hints arrive once a session is starting: the autostart entry runs when the desktop session
/// is up, and the display socket watch sees a socket once the compositor or X server is listening.
/// The accessibility bus of a desktop session follows within seconds. An X server that runs tests,
/// such as one of `xvfb-run`, never gets a desktop, so retries for its socket stay few.
#[cfg(any(not(target_os = "macos"), test))]
pub const HINT_PATIENCE: Duration = Duration::from_secs(20);

/// How the supervisor waits after a helper doesn't find a desktop session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopWait {
    /// Retry at the given instant, resetting failure backoff.
    #[cfg_attr(
        all(target_os = "macos", not(test)),
        expect(dead_code, reason = "constructed by heuristic watches on non-macOS platforms")
    )]
    RetryAt(Instant),
    /// Wait for [`SessionWatch::wait_for_session`] to resolve, resetting failure backoff.
    UntilSession,
    /// Back off using the failure backoff schedule.
    #[cfg_attr(
        all(not(target_os = "macos"), not(test)),
        expect(dead_code, reason = "constructed by Console on macOS")
    )]
    Backoff,
}

/// Platform-neutral policy for watching desktop session availability.
pub trait SessionWatch: Send + Sync {
    /// Whether the supervisor may spawn a helper without an explicit `start` request.
    fn can_spawn_without_start(&self) -> bool;

    /// Decides how the supervisor waits after a helper doesn't find a desktop session or when
    /// [`Self::can_spawn_without_start`] returned `false`.
    fn on_no_desktop(&mut self) -> BoxFuture<'_, DesktopWait>;

    /// Notes a desktop session report from `atuin desktop-capture login`.
    fn on_session_reported(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(futures::future::ready(()))
    }

    /// Notes that a helper connected to a desktop session.
    fn on_session_connected(&mut self) {}

    /// Resets transient retry patience after a user request or configuration change.
    fn reset_patience(&mut self) {}

    /// Resolves once a desktop session may have become available.
    fn wait_for_session(&mut self) -> BoxFuture<'_, ()>;
}

/// The watch of this platform.
#[must_use]
pub fn for_platform() -> Box<dyn SessionWatch> {
    #[cfg(target_os = "macos")]
    let watch = console::Console::new(atuin_common::os::macos::console::is_at_screen);
    #[cfg(all(unix, not(target_os = "macos")))]
    let watch = display_sockets::DisplaySockets::of_this_user();
    #[cfg(not(unix))]
    let watch = Unwatched::default();
    Box::new(watch)
}

/// Whether a heuristic session watch should take a fresh baseline snapshot now.
#[cfg(any(not(target_os = "macos"), test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkAction {
    Keep,
    Mark,
}

/// Outcome of one [`HintPolicy::on_no_desktop`] decision.
#[cfg(any(not(target_os = "macos"), test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PolicyStep {
    pub mark: MarkAction,
    pub wait: DesktopWait,
}

/// Shared quick-retry and hint-window state for watches that cannot directly observe whether a
/// desktop session is ready.
#[cfg(any(not(target_os = "macos"), test))]
#[derive(Debug, Default)]
pub struct HintPolicy {
    /// When the current stretch of quick retries ends.
    quick_until: Option<Instant>,
}

#[cfg(any(not(target_os = "macos"), test))]
impl HintPolicy {
    /// Returns the next wait after a helper fails to find a desktop, starting a quick-retry
    /// window when none is active.
    pub fn on_no_desktop(&mut self) -> PolicyStep {
        let now = Instant::now();
        let mut mark = MarkAction::Keep;
        let quick_until = *self.quick_until.get_or_insert_with(|| {
            mark = MarkAction::Mark;
            now + NO_DESKTOP_PATIENCE
        });
        let wait = if now < quick_until {
            DesktopWait::RetryAt(now + NO_DESKTOP_RETRY)
        } else {
            DesktopWait::UntilSession
        };
        PolicyStep { mark, wait }
    }

    /// Extends quick-retry patience after the display watcher noticed a new session signal.
    #[cfg_attr(
        all(not(unix), not(test)),
        expect(dead_code, reason = "called by DisplaySockets on Unix")
    )]
    pub fn on_display_hint(&mut self) {
        self.extend_hint(Instant::now());
    }

    /// Extends quick-retry patience after an external session report, requesting a fresh baseline
    /// mark if no quick-retry window is active.
    pub fn on_autostart_report(&mut self) -> MarkAction {
        let now = Instant::now();
        let mark = if self.quick_until.is_none_or(|until| now >= until) {
            MarkAction::Mark
        } else {
            MarkAction::Keep
        };
        self.extend_hint(now);
        mark
    }

    fn extend_hint(&mut self, now: Instant) {
        let until = now + HINT_PATIENCE;
        self.quick_until = Some(self.quick_until.map_or(until, |current| current.max(until)));
    }

    /// Clears any active quick-retry window.
    pub const fn reset(&mut self) {
        self.quick_until = None;
    }
}

/// A watch that never sees a session start on its own, for platforms without a helper. Only
/// sessions reported through `atuin desktop-capture login` end a long wait for a desktop session.
#[cfg(not(unix))]
#[derive(Default)]
struct Unwatched {
    policy: HintPolicy,
}

#[cfg(not(unix))]
impl SessionWatch for Unwatched {
    fn can_spawn_without_start(&self) -> bool {
        true
    }

    fn on_no_desktop(&mut self) -> BoxFuture<'_, DesktopWait> {
        Box::pin(futures::future::ready(self.policy.on_no_desktop().wait))
    }

    fn on_session_reported(&mut self) -> BoxFuture<'_, ()> {
        let _ = self.policy.on_autostart_report();
        Box::pin(futures::future::ready(()))
    }

    fn on_session_connected(&mut self) {
        self.policy.reset();
    }

    fn reset_patience(&mut self) {
        self.policy.reset();
    }

    fn wait_for_session(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(futures::future::pending())
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[tokio::test(start_paused = true)]
    async fn autostart_report_marks_when_idle_and_after_window_expires() {
        let mut policy = HintPolicy::default();

        // No window is active yet, so an autostart report requests a fresh baseline mark.
        assert_eq!(policy.on_autostart_report(), MarkAction::Mark);

        // Inside the active hint window, a second report keeps the existing baseline mark.
        tokio::time::advance(HINT_PATIENCE / 2).await;
        assert_eq!(policy.on_autostart_report(), MarkAction::Keep);

        // Once the window expires, `on_no_desktop` switches to waiting for a session and leaves
        // the expired timestamp in `quick_until`.
        tokio::time::advance(HINT_PATIENCE).await;
        assert_eq!(policy.on_no_desktop(), PolicyStep {
            mark: MarkAction::Keep,
            wait: DesktopWait::UntilSession,
        });

        // A later autostart report sees the expired window and requests a fresh baseline mark.
        assert_eq!(policy.on_autostart_report(), MarkAction::Mark);
        assert!(matches!(policy.on_no_desktop().wait, DesktopWait::RetryAt(_)));

        // That renewed hint window expires again after `HINT_PATIENCE`.
        tokio::time::advance(HINT_PATIENCE).await;
        assert_eq!(policy.on_no_desktop().wait, DesktopWait::UntilSession);
    }
}
