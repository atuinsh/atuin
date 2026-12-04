//! What `atuin setup` does about desktop capture.
//!
//! Setup turns capture on and off, and offers to start capture that `atuin desktop-capture stop`
//! stopped. Platform-specific setup steps live in [`platform`].

mod path;
mod permission;
mod platform;
mod start;

use atuin_client::settings::{AppSelection, Settings, desktop_capture};
#[cfg(feature = "ai")]
use atuin_common::harnesstools::{
    AnyHarness, Harness as _, InstallHookError, mcp::InstallMcp as _,
    prompt_hook::InstallPromptHook as _,
};
use eyre::Result;
use ratatui::DefaultTerminal;
use toml_edit::Value;

use self::permission::PermissionOutcome;
use self::start::StartOutcome;
use super::super::config::{every_app_value, listed_apps_value, update_config_file};
use super::super::desktop_capture::{
    Conflict, HelperAccess, StopState, start_through_daemon, stop_state,
};
use super::plan::{DesktopApps, DesktopCapture, FoundDesktop, ListedApps, Plan};
#[cfg(feature = "ai")]
use super::{AgentsTouched, join_with_and};
use super::{Found, Scope, Status, Step, Updates, send, send_also, summary};

pub(super) fn is_away_from_screen() -> bool {
    platform::is_away_from_screen()
}

/// What the desktop capture settings of `settings` say, for the first screen.
pub(super) fn found(settings: &Settings) -> FoundDesktop {
    FoundDesktop::read(&settings.desktop_capture)
}

impl FoundDesktop {
    /// What `config` says, for the first screen. An empty list when capture is off reads as every
    /// application, which setup proposes.
    fn read(config: &desktop_capture::DesktopCapture) -> Self {
        let selection = config.selection();
        Self {
            capture: config.enabled,
            apps: match selection {
                AppSelection::Only(_) => DesktopApps::Listed,
                AppSelection::None if config.enabled => DesktopApps::Listed,
                AppSelection::All | AppSelection::None => DesktopApps::All,
            },
            listed: match selection {
                AppSelection::Only(_) => ListedApps::Populated,
                AppSelection::All | AppSelection::None => ListedApps::Empty,
            },
        }
    }
}

/// Pushes to `changes` what `plan` changes in the desktop capture settings of `settings`, as far as
/// `scope` covers.
pub(super) fn push_config_changes(
    plan: &Plan,
    found: &Found,
    scope: Scope<'_>,
    settings: &Settings,
    changes: &mut Vec<(&'static str, Value)>,
) {
    if scope.covers::<DesktopCapture>()
        && plan.desktop_capture.0 != settings.desktop_capture.enabled
    {
        changes.push((desktop_capture::ENABLED_KEY, Value::from(plan.desktop_capture.0)));
    }
    // A hand-written list stays as it is when the choice stays on the listed applications.
    if sets_desktop_apps(plan, found, scope) {
        let all = settings.desktop_capture.apps == desktop_capture::Apps::All;
        let apps = match plan.desktop_apps {
            DesktopApps::All if !all => every_app_value(),
            DesktopApps::Listed if all => listed_apps_value([]),
            DesktopApps::All | DesktopApps::Listed => return,
        };
        changes.push((desktop_capture::APPS_KEY, apps));
    }
}

/// Whether setup writes the applications that desktop capture reads, as far as `scope` reaches.
///
/// Setup writes them when capture ends up on and either `scope` names them or `scope` turns
/// capture on. Capture that turns on without the applications captures nothing.
fn sets_desktop_apps(plan: &Plan, found: &Found, scope: Scope<'_>) -> bool {
    let turns_on = scope.covers::<DesktopCapture>() && !found.desktop_capture;
    plan.desktop_capture.0 && (scope.covers::<DesktopApps>() || turns_on)
}

/// What setup does about desktop capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DesktopChange {
    TurnOn,
    /// Capture stays on, and setup does what turning capture on does, apart from an autostart entry
    /// that the desktop turned off, which stays off.
    ///
    /// Keeping capture on brings the files up to date after `atuin` moved, puts back a block that
    /// the user took out, and turns `toolkit-accessibility` on when the setting is off.
    KeepOn,
    TurnOff,
    /// Capture stays off, and `--no-desktop-capture` asks to remove what setup wrote for it.
    KeepOff,
}

impl DesktopChange {
    /// What `plan` does about desktop capture, as far as `scope` reaches.
    pub(super) fn of(plan: &Plan, found: &Found, scope: Scope<'_>) -> Option<Self> {
        if !scope.covers::<DesktopCapture>() {
            return None;
        }
        match (found.desktop_capture, plan.desktop_capture.0) {
            (false, true) => Some(Self::TurnOn),
            (true, true) => Some(Self::KeepOn),
            (true, false) => Some(Self::TurnOff),
            (false, false) => plan.asks.removes_desktop_capture.then_some(Self::KeepOff),
        }
    }

    pub(super) const fn is_on(self) -> bool {
        matches!(self, Self::TurnOn | Self::KeepOn)
    }

    /// Whether the change turns capture on or off.
    pub(super) const fn flips(self) -> bool {
        matches!(self, Self::TurnOn | Self::TurnOff)
    }
}

/// Whether a run of setup wrote the applications that desktop capture reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppsWrite {
    Written,
    Kept,
}

/// The phrase of the summary that says what `change` and `apps` did to capture, when they did
/// anything.
///
/// `selection` holds the applications that capture reads after the run, and `stop` says whether
/// `atuin desktop-capture stop` keeps capture off.
fn capture_phrase(
    change: DesktopChange,
    apps: AppsWrite,
    selection: AppSelection<'_>,
    stop: StopState,
) -> Option<&'static str> {
    const ONCE_LISTED: &str = "capturing your desktop once you run `atuin desktop-capture apps`, \
                               which writes the applications that expose content into \
                               `desktop_capture.apps`";
    match (change, apps, selection, stop) {
        (DesktopChange::TurnOff, ..) => Some("not capturing your desktop"),
        (DesktopChange::KeepOff, ..)
        | (DesktopChange::KeepOn, AppsWrite::Kept, ..)
        | (DesktopChange::KeepOn, _, _, StopState::Stopped) => None,
        // A line of its own says that capture stays stopped, and how to start it.
        (DesktopChange::TurnOn, _, _, StopState::Stopped) => Some("turned desktop capture on"),
        (DesktopChange::TurnOn | DesktopChange::KeepOn, _, AppSelection::None, _) => {
            Some(ONCE_LISTED)
        }
        (DesktopChange::TurnOn, ..) => Some("capturing your desktop"),
        (DesktopChange::KeepOn, AppsWrite::Written, AppSelection::All, _) => {
            Some("capturing every application on your desktop")
        }
        (DesktopChange::KeepOn, AppsWrite::Written, AppSelection::Only(_), _) => {
            Some("capturing the applications in `desktop_capture.apps`")
        }
    }
}

/// The phrases of what a change to capture did, and of what failed, for the summary.
#[derive(Debug, Default)]
pub(super) struct Phrases {
    pub(super) done: Vec<String>,
    pub(super) failed: Vec<String>,
}

/// Applies what `plan` does about desktop capture, as far as `scope` reaches, and returns that
/// change. `changed` holds the config keys that this run wrote.
pub(super) async fn apply(
    plan: &Plan,
    found: &Found,
    scope: Scope<'_>,
    changed: &[&str],
    settings: &Settings,
    tx: &Updates,
) -> Option<DesktopChange> {
    let change = DesktopChange::of(plan, found, scope)?;
    let apps = if changed.contains(&desktop_capture::APPS_KEY) {
        AppsWrite::Written
    } else {
        AppsWrite::Kept
    };
    capture_desktop(change, apps, settings, tx).await;
    Some(change)
}

/// Applies `change` to desktop capture, including platform setup.
///
/// A running daemon reads the config's change by itself.
async fn capture_desktop(
    change: DesktopChange,
    apps: AppsWrite,
    settings: &Settings,
    tx: &Updates,
) {
    // A run that leaves capture as it is says only what it changed.
    if change.flips() {
        send(tx, Step::DesktopCapture, Status::Running("Setting up desktop capture".into()));
    }
    let mut phrases = Phrases::default();
    let stop = if change.is_on() {
        stop_state(settings).await
    } else {
        StopState::NotStopped
    };
    let selection = settings.desktop_capture.selection();
    if let Some(phrase) = capture_phrase(change, apps, selection, stop) {
        phrases.done.push(phrase.to_owned());
    }
    platform::apply(change, &mut phrases).await;
    if let Some(status) = summary(phrases.done, phrases.failed) {
        send(tx, Step::DesktopCapture, status);
    }
}

/// Whether desktop capture is on once setup is done.
#[cfg(feature = "ai")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CaptureOn {
    On,
    Off,
}

#[cfg(feature = "ai")]
impl From<bool> for CaptureOn {
    fn from(enabled: bool) -> Self {
        if enabled {
            Self::On
        } else {
            Self::Off
        }
    }
}

/// Whether Atuin's hooks or its MCP server are installed for a harness.
#[cfg(feature = "ai")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Integration {
    Connected,
    Disconnected,
    /// Setup couldn't read the harness's config, so it can't tell.
    Unknown,
}

/// Whether a harness should have the prompt hook, which adds recent desktop activity to each
/// prompt.
#[cfg(feature = "ai")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PromptHookWanted {
    Wanted,
    Unwanted,
    /// The harness keeps the prompt hook as it is.
    Unchanged,
}

/// Whether a harness should have the prompt hook, given `capture` and its `integration`.
#[cfg(feature = "ai")]
pub(super) const fn prompt_hook_wanted(
    capture: CaptureOn,
    integration: Integration,
) -> PromptHookWanted {
    match (capture, integration) {
        (CaptureOn::On, Integration::Connected) => PromptHookWanted::Wanted,
        (CaptureOn::On, Integration::Unknown) => PromptHookWanted::Unchanged,
        (CaptureOn::Off, _) | (_, Integration::Disconnected) => PromptHookWanted::Unwanted,
    }
}

/// Gives the prompt hook to every harness that should have it, and takes the hook out of every
/// other harness, adding what changed and what failed to `phrases`.
#[cfg(feature = "ai")]
pub(super) async fn sync_prompt_hooks(capture: CaptureOn, phrases: &mut Phrases) {
    let synced = futures_util::future::join_all(
        AnyHarness::all().iter().map(|&harness| sync_prompt_hook(harness, capture)),
    )
    .await;
    let mut removed = Vec::new();
    for (harness, sync) in AnyHarness::all().iter().zip(synced) {
        let name = harness.display_name();
        match sync {
            PromptHookSync::Unreported => {}
            PromptHookSync::Removed => removed.push(name),
            PromptHookSync::InstallFailed(e) => {
                phrases.failed.push(format!("couldn't add the prompt hook to {name} ({e})"));
            }
            PromptHookSync::UninstallFailed(e) => {
                phrases.failed.push(format!("couldn't take the prompt hook out of {name} ({e})"));
            }
        }
    }
    if !removed.is_empty() {
        phrases.done.push(format!("took the prompt hook out of {}", join_with_and(&removed)));
    }
}

/// Brings the agents' prompt hooks in line with the capture setting, if this run needs to, given
/// whether it touched the `agents` and the `desktop` change that it made.
#[cfg(feature = "ai")]
pub(super) async fn update_prompt_hooks(
    agents: AgentsTouched,
    desktop: Option<DesktopChange>,
    settings: &Settings,
    tx: &Updates,
) {
    let capture = CaptureOn::from(settings.desktop_capture.enabled);
    if prompt_hooks_need_sync(capture, agents, desktop) {
        report_prompt_hooks(capture, tx).await;
    }
}

/// Whether a run brings the agents' prompt hooks in line with the capture setting.
///
/// A run that leaves capture off syncs only when it changed desktop capture, so that users who
/// never used capture don't see errors from the agents' configs.
#[cfg(feature = "ai")]
const fn prompt_hooks_need_sync(
    capture: CaptureOn,
    agents: AgentsTouched,
    desktop: Option<DesktopChange>,
) -> bool {
    match capture {
        CaptureOn::On => matches!(agents, AgentsTouched::Touched) || desktop.is_some(),
        CaptureOn::Off => desktop.is_some(),
    }
}

/// Syncs every harness's prompt hook with `capture`, and adds what that did to the
/// [`Step::DesktopCapture`] line of the summary.
#[cfg(feature = "ai")]
async fn report_prompt_hooks(capture: CaptureOn, tx: &Updates) {
    let mut phrases = Phrases::default();
    sync_prompt_hooks(capture, &mut phrases).await;
    if let Some(status) = summary(phrases.done, phrases.failed) {
        send_also(tx, Step::DesktopCapture, status);
    }
}

/// What [`sync_prompt_hook`] did to one harness, as far as the summary says.
#[cfg(feature = "ai")]
enum PromptHookSync {
    /// The harness got the hook, already had it, still lacks it, kept it as it was, or has no
    /// prompt hook. The summary doesn't mention any of these.
    Unreported,
    Removed,
    InstallFailed(InstallHookError),
    UninstallFailed(InstallHookError),
}

/// Gives `harness` the prompt hook when it should have it, and takes the hook out otherwise.
#[cfg(feature = "ai")]
async fn sync_prompt_hook(harness: AnyHarness, capture: CaptureOn) -> PromptHookSync {
    let integration = match capture {
        CaptureOn::On => integration(harness).await,
        // Capture that is off takes every prompt hook out, so the harness's integration doesn't
        // matter.
        CaptureOn::Off => Integration::Disconnected,
    };
    match prompt_hook_wanted(capture, integration) {
        PromptHookWanted::Wanted => match harness.install_prompt_hook().await {
            Ok(_) | Err(InstallHookError::AlreadyInstalled | InstallHookError::Unsupported) => {
                PromptHookSync::Unreported
            }
            Err(e) => PromptHookSync::InstallFailed(e),
        },
        PromptHookWanted::Unwanted => match harness.uninstall_prompt_hook().await {
            Ok(true) => PromptHookSync::Removed,
            Ok(false) => PromptHookSync::Unreported,
            Err(e) => PromptHookSync::UninstallFailed(e),
        },
        PromptHookWanted::Unchanged => PromptHookSync::Unreported,
    }
}

/// Whether Atuin's hooks or its MCP server are installed for `harness`.
#[cfg(feature = "ai")]
async fn integration(harness: AnyHarness) -> Integration {
    match (harness.has_hooks().await, harness.has_mcp().await) {
        (Ok(true), _) | (_, Ok(true)) => Integration::Connected,
        (Ok(false), Ok(false)) => Integration::Disconnected,
        (Err(_), _) | (_, Err(_)) => Integration::Unknown,
    }
}

/// Whether this run sets up desktop capture, and capture ends up on.
fn sets_up_capture(plan: &Plan, scope: Scope<'_>) -> bool {
    scope.covers::<DesktopCapture>() && plan.desktop_capture.0
}

/// Says in the summary what desktop capture waits for when this run sets up capture.
///
/// A run without interactive pages calls this in place of [`finish`].
pub(super) async fn report_what_capture_waits_for(
    plan: &Plan,
    scope: Scope<'_>,
    settings: &Settings,
    tx: &Updates,
) {
    if !sets_up_capture(plan, scope) {
        return;
    }
    let (stop, permission, conflict) = tokio::join!(
        stop_state(settings),
        platform::check_permission(settings),
        later_conflict(plan, scope),
    );
    report_stop(stop, tx);
    match permission {
        Some(Ok(access)) => report_access(Some(access), tx),
        Some(Err(e)) => {
            let failed =
                format!("Couldn't check desktop capture's Accessibility permission ({e:#})");
            send_also(tx, Step::DesktopCapture, Status::Failed(failed));
        }
        None => {}
    }
    if let Some(conflict) = conflict {
        report_conflict(conflict, tx);
    }
}

/// Runs the interactive desktop-capture pages after setup applies the plan.
///
/// Offers to start stopped capture, asks for Accessibility permission when needed, and warns
/// about another `atuin` binary that will stop capture.
pub(super) async fn finish(
    terminal: &mut DefaultTerminal,
    plan: &mut Plan,
    settings: &Settings,
    tx: &Updates,
) -> Result<()> {
    offer_start(terminal, plan, settings, tx).await?;
    ask_for_permission(terminal, plan, settings, tx).await?;
    warn_about_conflict(terminal, plan, tx).await
}

/// Explains how another `atuin` will stop desktop capture when this run sets up capture and
/// another `atuin` will take the daemon.
async fn later_conflict(plan: &Plan, scope: Scope<'_>) -> Option<String> {
    if !sets_up_capture(plan, scope) {
        return None;
    }
    Conflict::later().await.explain()
}

/// Says in the summary how another `atuin` will stop desktop capture.
fn report_conflict(conflict: String, tx: &Updates) {
    send(tx, Step::DesktopCaptureConflict, Status::Failed(conflict));
}

/// Shows the page that says that another `atuin` will stop desktop capture, and repeats the
/// explanation in the summary, when capture ends up on.
async fn warn_about_conflict(
    terminal: &mut DefaultTerminal,
    plan: &Plan,
    tx: &Updates,
) -> Result<()> {
    let Some(conflict) = later_conflict(plan, Scope::All).await else {
        return Ok(());
    };
    terminal.clear()?;
    path::show(terminal, &conflict).await?;
    report_conflict(conflict, tx);
    Ok(())
}

/// Says in the summary that desktop capture is waiting for the Accessibility permission, when
/// `access` says that the permission is missing.
fn report_access(access: Option<HelperAccess>, tx: &Updates) {
    if access == Some(HelperAccess::Denied) {
        leave_permission_for_later(tx);
    }
}

/// Shows the page that offers to start desktop capture, when this run sets up capture and
/// `atuin desktop-capture stop` keeps capture off, and starts capture when the user asks.
async fn offer_start(
    terminal: &mut DefaultTerminal,
    plan: &Plan,
    settings: &Settings,
    tx: &Updates,
) -> Result<()> {
    if !sets_up_capture(plan, Scope::All) || stop_state(settings).await != StopState::Stopped {
        return Ok(());
    }
    terminal.clear()?;
    match start::ask(terminal).await? {
        StartOutcome::Start => match start_through_daemon(settings).await {
            Ok(()) => {
                send_also(tx, Step::DesktopCapture, Status::Done("Started desktop capture".into()));
            }
            Err(e) => {
                let failed = format!(
                    "Couldn't start desktop capture ({e:#}): run `atuin desktop-capture start`"
                );
                send_also(tx, Step::DesktopCapture, Status::Failed(failed));
            }
        },
        StartOutcome::LeaveStopped => leave_stopped(tx),
    }
    Ok(())
}

/// The phrase that says that desktop capture stays stopped, and how to start it.
const STOPPED: &str = "Desktop capture stays stopped, as `atuin desktop-capture stop` asked: run \
                       `atuin desktop-capture start` to start it";

/// Says in the summary that desktop capture stays stopped, when `stop` says that a stop keeps
/// capture off.
fn report_stop(stop: StopState, tx: &Updates) {
    if stop == StopState::Stopped {
        leave_stopped(tx);
    }
}

/// Says in the summary that desktop capture stays stopped.
fn leave_stopped(tx: &Updates) {
    send_also(tx, Step::DesktopCapture, Status::Failed(STOPPED.into()));
}

/// Shows the permission page when desktop capture lacks the Accessibility permission, and
/// records how the user left the page. Turning capture off there turns it off in `plan`.
async fn ask_for_permission(
    terminal: &mut DefaultTerminal,
    plan: &mut Plan,
    settings: &Settings,
    tx: &Updates,
) -> Result<()> {
    if !sets_up_capture(plan, Scope::All) {
        return Ok(());
    }
    let Some(outcome) = platform::ask_permission_if_denied(terminal, settings, |e| {
        let failed = format!("Couldn't check desktop capture's Accessibility permission ({e:#})");
        send_also(tx, Step::DesktopCapture, Status::Failed(failed));
    })
    .await?
    else {
        return Ok(());
    };
    match outcome {
        Ok(PermissionOutcome::Granted) => {
            let selection = settings.desktop_capture.selection();
            let after = if matches!(selection, AppSelection::None) {
                AfterGrant::Waits
            } else {
                start_after_grant(selection, stop_state(settings).await, settings).await
            };
            send_also(tx, Step::DesktopCapture, Status::Done(after.phrase().into()));
        }
        Ok(PermissionOutcome::TurnOff) => turn_off_desktop_capture(plan, settings, tx).await,
        Ok(PermissionOutcome::Later) => leave_permission_for_later(tx),
        Err(e) => {
            let failed = format!("Couldn't ask for the Accessibility permission ({e:#})");
            permission_failed(failed, tx);
        }
    }
    Ok(())
}

/// What desktop capture does once its helper has the Accessibility permission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AfterGrant {
    /// Capture doesn't select any application, or a stop keeps capture off.
    Waits,
    /// The daemon started a helper.
    Starts,
    /// The daemon didn't answer, and will start a helper at its next try.
    StartsWithinAMinute,
}

impl AfterGrant {
    /// What the summary says.
    const fn phrase(self) -> &'static str {
        match self {
            Self::Waits => "Desktop capture has the Accessibility permission",
            Self::Starts => "Desktop capture has the Accessibility permission, and is starting",
            Self::StartsWithinAMinute => {
                "Desktop capture has the Accessibility permission, and will start within a minute"
            }
        }
    }
}

/// Asks the daemon to start a helper at once, when capture selects `selection` and `stop` says
/// that no stop keeps capture off.
///
/// The daemon tries a helper that lacked the permission again only a minute later, so capture
/// would otherwise start up to a minute after the grant.
async fn start_after_grant(
    selection: AppSelection<'_>,
    stop: StopState,
    settings: &Settings,
) -> AfterGrant {
    if matches!(selection, AppSelection::None) || stop == StopState::Stopped {
        return AfterGrant::Waits;
    }
    // What the daemon logs would land in the middle of the screen.
    let quiet = atuin_common::userio::log::SINK.push(atuin_common::userio::log::Nop);
    let started = start_through_daemon(settings).await;
    drop(quiet);
    match started {
        Ok(()) => AfterGrant::Starts,
        Err(e) => {
            tracing::debug!("could not start desktop capture after the grant: {e:#}");
            AfterGrant::StartsWithinAMinute
        }
    }
}

/// Turns desktop capture off after the user declined the Accessibility permission, and sets the
/// plan to match.
async fn turn_off_desktop_capture(plan: &mut Plan, settings: &Settings, tx: &Updates) {
    let off = vec![(desktop_capture::ENABLED_KEY, Value::from(false))];
    if let Err(e) = update_config_file(off).await {
        permission_failed(format!("Couldn't turn off desktop capture in your config ({e:#})"), tx);
        return;
    }
    plan.desktop_capture = DesktopCapture(false);
    capture_desktop(DesktopChange::TurnOff, AppsWrite::Kept, settings, tx).await;
    #[cfg(feature = "ai")]
    report_prompt_hooks(CaptureOn::Off, tx).await;
}

/// The phrase that says how to grant the Accessibility permission later.
const PERMISSION_LATER: &str =
    "Desktop capture is waiting for the Accessibility permission: run `atuin setup` to grant it";

/// Says in the summary that desktop capture is waiting for the Accessibility permission.
fn leave_permission_for_later(tx: &Updates) {
    send_also(tx, Step::DesktopCapture, Status::Failed(PERMISSION_LATER.into()));
}

/// Says in the summary that the permission page ended with `failed`, and how to grant the
/// permission later.
fn permission_failed(failed: String, tx: &Updates) {
    send_also(tx, Step::DesktopCapture, Status::Failed(failed));
    leave_permission_for_later(tx);
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "ai")]
    use atuin_common::path::PathBufExt as _;
    use rstest::rstest;
    use tokio::sync::mpsc;

    #[cfg(feature = "ai")]
    use super::super::AgentsTouched;
    use super::super::form::Form as _;
    use super::super::plan::Confirm;
    use super::super::tests::{found, setup};
    use super::super::{Login, Update, view};
    use super::*;

    /// The first screen proposes every application, unless capture is on with a list, or on
    /// with an empty list, which the user may be about to fill.
    #[rstest]
    #[case::all(false, desktop_capture::Apps::All, DesktopApps::All)]
    #[case::listed(
        false,
        desktop_capture::Apps::Listed(vec!["firefox".to_owned()]),
        DesktopApps::Listed
    )]
    #[case::empty_when_on(true, desktop_capture::Apps::Listed(Vec::new()), DesktopApps::Listed)]
    #[case::empty_when_off(false, desktop_capture::Apps::Listed(Vec::new()), DesktopApps::All)]
    fn found_desktop_apps(
        #[case] enabled: bool,
        #[case] apps: desktop_capture::Apps,
        #[case] expected: DesktopApps,
    ) {
        let config = desktop_capture::DesktopCapture {
            enabled,
            apps,
            ..Default::default()
        };
        assert_eq!(FoundDesktop::read(&config).apps, expected);
    }

    /// Capture that doesn't select any application doesn't start, and capture that a stop keeps off
    /// doesn't start either, so setup doesn't start a helper. A daemon that doesn't answer will
    /// start a helper at its next try.
    #[rstest]
    #[case::all(AppSelection::All, StopState::NotStopped, AfterGrant::StartsWithinAMinute)]
    #[case::only(
        AppSelection::Only(&["firefox".to_owned()]),
        StopState::NotStopped,
        AfterGrant::StartsWithinAMinute
    )]
    #[case::none(AppSelection::None, StopState::NotStopped, AfterGrant::Waits)]
    #[case::all_stopped(AppSelection::All, StopState::Stopped, AfterGrant::Waits)]
    #[case::only_stopped(
        AppSelection::Only(&["firefox".to_owned()]),
        StopState::Stopped,
        AfterGrant::Waits
    )]
    #[tokio::test]
    async fn a_grant_starts_capture_that_captures(
        #[case] selection: AppSelection<'_>,
        #[case] stop: StopState,
        #[case] expected: AfterGrant,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::utc();
        settings.daemon.socket_path = Some(dir.path().join("daemon.sock").try_into().unwrap());
        settings.daemon.pidfile_path = dir.path().join("atuin-daemon.pid").try_into().unwrap();
        settings.daemon.autostart = false;

        assert_eq!(start_after_grant(selection, stop, &settings).await, expected);
    }

    /// A harness gets the prompt hook when capture is on and Atuin's hooks or MCP server connect
    /// the harness. Capture that is on leaves the hook of a harness whose config setup can't read
    /// as it is.
    #[cfg(feature = "ai")]
    #[rstest]
    #[case::connected(CaptureOn::On, Integration::Connected, PromptHookWanted::Wanted)]
    #[case::disconnected(CaptureOn::On, Integration::Disconnected, PromptHookWanted::Unwanted)]
    #[case::unknown(CaptureOn::On, Integration::Unknown, PromptHookWanted::Unchanged)]
    #[case::off_connected(CaptureOn::Off, Integration::Connected, PromptHookWanted::Unwanted)]
    #[case::off_disconnected(CaptureOn::Off, Integration::Disconnected, PromptHookWanted::Unwanted)]
    #[case::off_unknown(CaptureOn::Off, Integration::Unknown, PromptHookWanted::Unwanted)]
    fn prompt_hook_follows_capture_and_integration(
        #[case] capture: CaptureOn,
        #[case] integration: Integration,
        #[case] expected: PromptHookWanted,
    ) {
        assert_eq!(prompt_hook_wanted(capture, integration), expected);
    }

    /// A temp home that Claude Code's settings and MCP config resolve into, with the settings
    /// path.
    #[cfg(feature = "ai")]
    struct ClaudeHome {
        _dir: tempfile::TempDir,
        _env: atuin_common::env::MockEnv,
        settings: std::path::PathBuf,
    }

    #[cfg(feature = "ai")]
    #[rstest::fixture]
    fn claude_home() -> ClaudeHome {
        let dir = tempfile::tempdir().unwrap();
        let env = atuin_common::env::MockEnv::install();
        env.set("HOME", dir.path());
        env.set("CLAUDE_CONFIG_DIR", dir.path().join(".claude"));
        let settings = dir.path().join(".claude").joined("settings.json");
        ClaudeHome {
            _dir: dir,
            _env: env,
            settings,
        }
    }

    /// The number of `UserPromptSubmit` entries in the settings at `path`.
    #[cfg(feature = "ai")]
    fn prompt_entries(path: &std::path::Path) -> usize {
        let settings: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        settings["hooks"]["UserPromptSubmit"].as_array().map_or(0, Vec::len)
    }

    /// A Claude Code that holds only Atuin's prompt hook isn't connected to Atuin, so capture that
    /// is on takes the hook out.
    #[cfg(feature = "ai")]
    #[rstest]
    #[tokio::test]
    #[expect(clippy::future_not_send, reason = "the mock environment belongs to this thread")]
    async fn the_prompt_hook_alone_is_taken_out(claude_home: ClaudeHome) {
        let claude = AnyHarness::ClaudeCode(atuin_common::harnesstools::ccode::Ccode);
        claude.install_prompt_hook().await.unwrap();
        assert_eq!(prompt_entries(&claude_home.settings), 1);

        assert_eq!(integration(claude).await, Integration::Disconnected);
        let sync = sync_prompt_hook(claude, CaptureOn::On).await;

        assert!(matches!(sync, PromptHookSync::Removed));
        assert_eq!(prompt_entries(&claude_home.settings), 0);
    }

    /// A Claude Code that has only Atuin's MCP server is connected to Atuin, so capture that is on
    /// gives it the prompt hook.
    #[cfg(feature = "ai")]
    #[rstest]
    #[tokio::test]
    #[expect(clippy::future_not_send, reason = "the mock environment belongs to this thread")]
    async fn an_mcp_server_alone_gets_the_prompt_hook(claude_home: ClaudeHome) {
        let claude = AnyHarness::ClaudeCode(atuin_common::harnesstools::ccode::Ccode);
        let mcp =
            serde_json::json!({"mcpServers": {"atuin": {"command": "atuin", "args": ["mcp"]}}});
        std::fs::create_dir_all(claude_home.settings.parent().unwrap()).unwrap();
        std::fs::write(claude.mcp_config_path(), mcp.to_string()).unwrap();

        assert_eq!(integration(claude).await, Integration::Connected);
        let sync = sync_prompt_hook(claude, CaptureOn::On).await;

        assert!(matches!(sync, PromptHookSync::Unreported));
        assert_eq!(prompt_entries(&claude_home.settings), 1);
    }

    /// Capture that a stop keeps off doesn't capture, so the summary doesn't say that it does.
    #[rstest]
    fn a_stop_keeps_the_summary_from_saying_that_capture_captures(
        #[values(DesktopChange::TurnOn, DesktopChange::KeepOn)] change: DesktopChange,
        #[values(AppsWrite::Written, AppsWrite::Kept)] apps: AppsWrite,
        #[values(AppSelection::All, AppSelection::None)] selection: AppSelection<'_>,
    ) {
        let phrase = capture_phrase(change, apps, selection, StopState::Stopped);

        let expected = (change == DesktopChange::TurnOn).then_some("turned desktop capture on");
        assert_eq!(phrase, expected);
    }

    /// A run checks the permission only when the run sets up desktop capture, so that a run
    /// scoped to other parts says nothing about capture.
    #[rstest]
    #[case::full_setup(&[], true)]
    #[case::only_capture(&["--only", "--desktop-capture"], true)]
    #[case::only_elsewhere(&["--only", "--no-up-arrow"], false)]
    #[case::turned_off(&["--no-desktop-capture"], false)]
    fn the_permission_is_checked_only_when_capture_is_set_up(
        mut found: Found,
        #[case] args: &[&str],
        #[case] expected: bool,
    ) {
        found.daemon = true;
        found.desktop_capture = true;
        let cmd = setup(args);
        let plan = cmd.plan_at_screen(&found, Confirm::Yes).unwrap().effective();
        assert_eq!(sets_up_capture(&plan, cmd.scope()), expected);
    }

    /// A scoped run that does not cover desktop capture never reports a desktop-capture conflict.
    #[rstest]
    #[tokio::test]
    async fn later_conflict_respects_scope(mut found: Found) {
        found.daemon = true;
        found.desktop_capture = true;
        let cmd = setup(&["--only", "--no-up-arrow"]);
        let plan = cmd.plan_at_screen(&found, Confirm::Yes).unwrap().effective();
        assert!(plan.desktop_capture.0);
        assert_eq!(later_conflict(&plan, cmd.scope()).await, None);
    }

    /// Each change to capture or to its applications gets one phrase, and a run that changes
    /// neither gets none.
    #[rstest]
    #[case::turn_on_all(
        DesktopChange::TurnOn,
        AppsWrite::Written,
        AppSelection::All,
        Some("capturing your desktop")
    )]
    #[case::turn_on_all_kept(
        DesktopChange::TurnOn,
        AppsWrite::Kept,
        AppSelection::All,
        Some("capturing your desktop")
    )]
    #[case::turn_on_none(
        DesktopChange::TurnOn,
        AppsWrite::Written,
        AppSelection::None,
        Some("capturing your desktop once you run")
    )]
    #[case::turn_on_kept_list(DesktopChange::TurnOn, AppsWrite::Kept, AppSelection::Only(&[]), Some("capturing your desktop"))]
    #[case::switch_to_all(
        DesktopChange::KeepOn,
        AppsWrite::Written,
        AppSelection::All,
        Some("capturing every application")
    )]
    #[case::switch_to_listed_empty(
        DesktopChange::KeepOn,
        AppsWrite::Written,
        AppSelection::None,
        Some("capturing your desktop once you run")
    )]
    #[case::switch_to_listed_populated(
        DesktopChange::KeepOn,
        AppsWrite::Written,
        AppSelection::Only(&["firefox".to_owned()]),
        Some("capturing the applications in `desktop_capture.apps`")
    )]
    #[case::keep_none(DesktopChange::KeepOn, AppsWrite::Kept, AppSelection::None, None)]
    #[case::keep_all(DesktopChange::KeepOn, AppsWrite::Kept, AppSelection::All, None)]
    #[case::turn_off(
        DesktopChange::TurnOff,
        AppsWrite::Kept,
        AppSelection::All,
        Some("not capturing")
    )]
    #[case::keep_off(DesktopChange::KeepOff, AppsWrite::Kept, AppSelection::None, None)]
    fn the_summary_says_what_changed_about_capture(
        #[case] change: DesktopChange,
        #[case] apps: AppsWrite,
        #[case] selection: AppSelection<'_>,
        #[case] expected: Option<&str>,
    ) {
        let phrase = capture_phrase(change, apps, selection, StopState::NotStopped);
        match expected {
            Some(start) => {
                assert!(phrase.is_some_and(|phrase| phrase.starts_with(start)), "{phrase:?}");
            }
            None => assert_eq!(phrase, None),
        }
    }

    const CERTIFICATE: &str = "Capturing your desktop; created a certificate";

    /// What the `DesktopCapture` step says after `report` sends to a step that said
    /// [`CERTIFICATE`].
    fn desktop_steps_after(report: impl FnOnce(&Updates)) -> Vec<(Step, Status)> {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut steps = vec![(Step::DesktopCapture, Status::Done(CERTIFICATE.into()))];
        report(&tx);
        while let Ok(update) = rx.try_recv() {
            match update {
                Update::Step(step, status) => view::set(&mut steps, step, status),
                Update::Also(step, status) => view::also(&mut steps, step, status),
                Update::Browser { .. } | Update::NeedKey(_) => {}
            }
        }
        steps
    }

    /// `--yes` never asks for the permission, so its summary says how to grant it, after what the
    /// step said already.
    #[rstest]
    #[case::denied(
        Some(HelperAccess::Denied),
        Status::Failed(
            "Capturing your desktop; created a certificate; desktop capture is waiting for the \
             Accessibility permission: run `atuin setup` to grant it"
                .into()
        )
    )]
    #[case::granted(Some(HelperAccess::Granted), Status::Done(CERTIFICATE.into()))]
    #[case::unchecked(None, Status::Done(CERTIFICATE.into()))]
    fn yes_says_how_to_grant_the_permission_later(
        #[case] access: Option<HelperAccess>,
        #[case] expected: Status,
    ) {
        let steps = desktop_steps_after(|tx| report_access(access, tx));
        assert_eq!(steps, [(Step::DesktopCapture, expected)]);
    }

    /// `--yes` never offers to start capture that `atuin desktop-capture stop` stopped, so its
    /// summary says how to start capture, after what the step said already.
    #[rstest]
    #[case::stopped(
        StopState::Stopped,
        Status::Failed(
            "Capturing your desktop; created a certificate; desktop capture stays stopped, as \
             `atuin desktop-capture stop` asked: run `atuin desktop-capture start` to start it"
                .into()
        )
    )]
    #[case::not_stopped(StopState::NotStopped, Status::Done(CERTIFICATE.into()))]
    fn yes_says_how_to_start_stopped_capture(#[case] stop: StopState, #[case] expected: Status) {
        let steps = desktop_steps_after(|tx| report_stop(stop, tx));
        assert_eq!(steps, [(Step::DesktopCapture, expected)]);
    }

    /// The explanation of another `atuin` that will stop desktop capture is several sentences long,
    /// so the summary shows it on a line of its own.
    #[rstest]
    fn the_conflict_has_a_line_of_its_own() {
        let conflict =
            "PATH runs /opt/homebrew/bin/atuin, another `atuin`. Run `brew unlink atuin`.";
        let steps = desktop_steps_after(|tx| report_conflict(conflict.into(), tx));
        assert_eq!(steps, [
            (Step::DesktopCapture, Status::Done(CERTIFICATE.into())),
            (Step::DesktopCaptureConflict, Status::Failed(conflict.into())),
        ]);
    }

    /// A page that ends in an error still says how to grant the permission later.
    #[rstest]
    fn a_failed_page_says_how_to_grant_the_permission_later() {
        let steps =
            desktop_steps_after(|tx| permission_failed("Couldn't ask (it broke)".into(), tx));
        let expected = "Capturing your desktop; created a certificate; couldn't ask (it broke); \
                        desktop capture is waiting for the Accessibility permission: run `atuin \
                        setup` to grant it";
        assert_eq!(steps, [(Step::DesktopCapture, Status::Failed(expected.into()))]);
    }

    /// A run that leaves capture off syncs the prompt hooks only when it changed desktop capture.
    #[cfg(feature = "ai")]
    #[rstest]
    #[case::on_untouched(CaptureOn::On, AgentsTouched::Untouched, None, false)]
    #[case::on_agents(CaptureOn::On, AgentsTouched::Touched, None, true)]
    #[case::on_desktop(CaptureOn::On, AgentsTouched::Untouched, Some(DesktopChange::KeepOn), true)]
    #[case::off_agents(CaptureOn::Off, AgentsTouched::Touched, None, false)]
    #[case::off_untouched(CaptureOn::Off, AgentsTouched::Untouched, None, false)]
    #[case::turned_off(CaptureOn::Off, AgentsTouched::Touched, Some(DesktopChange::TurnOff), true)]
    #[case::kept_off(CaptureOn::Off, AgentsTouched::Untouched, Some(DesktopChange::KeepOff), true)]
    fn prompt_hooks_sync_decision(
        #[case] capture: CaptureOn,
        #[case] agents: AgentsTouched,
        #[case] desktop: Option<DesktopChange>,
        #[case] want: bool,
    ) {
        assert_eq!(prompt_hooks_need_sync(capture, agents, desktop), want);
    }

    /// On platforms that tie capture permissions to console presence, setup turns desktop
    /// capture on only for the user at the screen, and leaves capture that is on already to the
    /// user wherever the user is.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[rstest]
    #[case::away_turning_on(
        false,
        Login::Elsewhere,
        Err(
            "`--desktop-capture` needs you to run setup at this computer's screen: log in there, \
             then run `atuin setup` in a terminal there"
        )
    )]
    #[case::at_screen_turning_on(false, Login::AtScreen, Ok(true))]
    #[case::away_keeping_on(true, Login::Elsewhere, Ok(true))]
    fn desktop_capture_turns_on_only_at_the_screen(
        #[case] on_already: bool,
        #[case] login: Login,
        #[case] expected: Result<bool, &str>,
        found: Found,
    ) {
        let found = Found {
            daemon: true,
            desktop_capture: on_already,
            ..found
        };

        let plan = setup(&["--only", "--desktop-capture"]).plan_for(&found, Confirm::Yes, login);

        let on = plan.map(|plan| plan.effective().desktop_capture.0);
        assert_eq!(on.map_err(|error| error.to_string()), expected.map_err(str::to_owned));
    }

    /// Away from the screen, the first screen shows capture as needing setup at the screen, and
    /// the proposal leaves capture off.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[rstest]
    fn away_from_the_screen_capture_stays_off(found: Found) {
        let found = Found {
            daemon: true,
            ..found
        };

        let plan = setup(&["--desktop-capture"]).plan_for(&found, Confirm::Ask, Login::Elsewhere);

        assert!(plan.is_err());
        let plan = setup(&[]).plan_for(&found, Confirm::Ask, Login::Elsewhere).unwrap();
        let needs = plan.ask::<DesktopCapture>().and_then(Result::err).map(|needs| needs.what);
        assert_eq!(needs, Some("you to run setup at this computer's screen"));
        assert!(!plan.effective().desktop_capture.0);
    }

    /// `--desktop-apps` sets which applications capture reads, beside `--desktop-capture`.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[rstest]
    fn desktop_apps_flag_sets_the_applications(mut found: Found) {
        found.daemon = true;
        let args = ["--only", "--desktop-apps", "listed", "--desktop-capture"];
        let plan = setup(&args).plan_at_screen(&found, Confirm::Yes).unwrap();
        assert_eq!(plan.desktop_apps, DesktopApps::Listed);
    }

    /// Setup turns desktop capture on and off as the flags say, brings the login files up to
    /// date when capture stays on, and removes them for `--no-desktop-capture` even when
    /// capture is already off.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[rstest]
    #[case::turn_on(&["--only", "--desktop-capture"], false, Some(DesktopChange::TurnOn))]
    #[case::keep_on(&["--only", "--desktop-capture"], true, Some(DesktopChange::KeepOn))]
    #[case::keep_on_in_a_full_setup(&[], true, Some(DesktopChange::KeepOn))]
    #[case::turn_off(&["--only", "--no-desktop-capture"], true, Some(DesktopChange::TurnOff))]
    #[case::left_on_by_daemon_flags(&["--only", "--no-daemon"], true, None)]
    #[case::keep_off(&["--only", "--no-desktop-capture"], false, Some(DesktopChange::KeepOff))]
    #[case::keep_off_in_a_full_setup(&["--no-desktop-capture"], false, Some(DesktopChange::KeepOff))]
    #[case::left_off_in_a_full_setup(&[], false, None)]
    #[case::elsewhere(&["--only", "--no-up-arrow"], true, None)]
    fn desktop_capture_changes(
        mut found: Found,
        #[case] args: &[&str],
        #[case] on: bool,
        #[case] expected: Option<DesktopChange>,
    ) {
        found.daemon = true;
        found.desktop_capture = on;
        let cmd = setup(args);
        let plan = cmd.plan_at_screen(&found, Confirm::Yes).unwrap().effective();
        assert_eq!(DesktopChange::of(&plan, &found, cmd.scope()), expected);
    }
}
