//! What `atuin setup` does about desktop capture in a build without it: nothing, with capture
//! always off.

use atuin_client::settings::Settings;
use eyre::Result;
use ratatui::DefaultTerminal;
use toml_edit::Value;

#[cfg(feature = "ai")]
use super::AgentsTouched;
use super::plan::{FoundDesktop, Plan};
use super::{Found, Scope, Updates};

/// What setup does about desktop capture, which is never anything in this build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DesktopChange {}

/// Returns `false`, because only desktop capture asks where the user is.
pub(super) const fn is_away_from_screen() -> bool {
    false
}

/// Returns that capture is off, as in a config without its section.
pub(super) fn found(_settings: &Settings) -> FoundDesktop {
    FoundDesktop::default()
}

/// Does nothing, because this build doesn't write desktop capture's settings.
pub(super) const fn push_config_changes(
    _plan: &Plan,
    _found: &Found,
    _scope: Scope<'_>,
    _settings: &Settings,
    _changes: &mut Vec<(&'static str, Value)>,
) {
}

/// Returns `None`, because this build never changes desktop capture.
#[expect(clippy::unused_async, reason = "matches the desktop capture build's signature")]
pub(super) async fn apply(
    _plan: &Plan,
    _found: &Found,
    _scope: Scope<'_>,
    _changed: &[&str],
    _settings: &Settings,
    _tx: &Updates,
) -> Option<DesktopChange> {
    None
}

/// Does nothing, because the agents' prompt hooks come only with desktop capture.
#[cfg(feature = "ai")]
#[expect(clippy::unused_async, reason = "matches the desktop capture build's signature")]
pub(super) async fn update_prompt_hooks(
    _agents: AgentsTouched,
    _desktop: Option<DesktopChange>,
    _settings: &Settings,
    _tx: &Updates,
) {
}

/// Does nothing, because capture never waits for anything in this build.
#[expect(clippy::unused_async, reason = "matches the desktop capture build's signature")]
pub(super) async fn report_what_capture_waits_for(
    _plan: &Plan,
    _scope: Scope<'_>,
    _settings: &Settings,
    _tx: &Updates,
) {
}

/// Does nothing, because this build doesn't have desktop capture's pages.
#[expect(clippy::unused_async, reason = "matches the desktop capture build's signature")]
pub(super) async fn finish(
    _terminal: &mut DefaultTerminal,
    _plan: &mut Plan,
    _settings: &Settings,
    _tx: &Updates,
) -> Result<()> {
    Ok(())
}
