//! VS Code's chat (GitHub Copilot Chat): reading its sessions.
//!
//! VS Code keeps its chats in its user data directory (see [`session`]). Atuin reads them, and
//! never writes them: VS Code reopens a chat only from its own chat view, so a VS Code thread can't
//! be resumed, restored or forked from a terminal. It can still be continued in another agent.

use std::path::PathBuf;

use super::rehydrate::{RehydrateError, RehydrateSession, Rehydrated};
use super::resume::{self, ResumeError, ResumePlan, ResumeTarget};
use super::{Harness, InstallHookError};
use crate::dirs::home_dir;
use crate::env::var_nonempty;
use crate::path::PathBufExt as _;

pub mod session;

/// VS Code's user data directory: `Code/User` under `$VSCODE_APPDATA`, else under the platform's
/// application data directory, as VS Code places it.
pub(crate) fn user_dir() -> PathBuf {
    var_nonempty("VSCODE_APPDATA")
        .map_or_else(app_data_dir, PathBuf::from)
        .joined("Code")
        .joined("User")
}

/// Where Electron keeps application data: `%APPDATA%` on Windows, `~/Library/Application Support`
/// on macOS, and `$XDG_CONFIG_HOME` (else `~/.config`) elsewhere.
fn app_data_dir() -> PathBuf {
    if cfg!(windows) {
        var_nonempty("APPDATA")
            .map_or_else(|| home_dir().joined("AppData").joined("Roaming"), PathBuf::from)
    } else if cfg!(target_os = "macos") {
        home_dir().joined("Library").joined("Application Support")
    } else {
        var_nonempty("XDG_CONFIG_HOME").map_or_else(|| home_dir().joined(".config"), PathBuf::from)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Vscode;

impl Harness for Vscode {
    fn name(&self) -> &'static str {
        "vscode"
    }

    fn alias_names(&self) -> &'static [&'static str] {
        &["code", "vs-code", "visual-studio-code"]
    }

    fn display_name(&self) -> &'static str {
        "VS Code"
    }

    fn program(&self) -> &'static str {
        "code"
    }

    /// The variables that move VS Code's user data directory on this platform.
    fn home_vars(&self) -> &'static [&'static str] {
        if cfg!(windows) {
            &["VSCODE_APPDATA", "APPDATA"]
        } else if cfg!(target_os = "macos") {
            &["VSCODE_APPDATA"]
        } else {
            &["VSCODE_APPDATA", "XDG_CONFIG_HOME"]
        }
    }

    fn supports_hooks(&self) -> bool {
        false
    }

    async fn install_hooks(&self) -> Result<PathBuf, InstallHookError> {
        Err(InstallHookError::Unsupported)
    }

    async fn has_hooks(&self) -> Result<bool, InstallHookError> {
        Ok(false)
    }

    async fn uninstall_hooks(&self) -> Result<bool, InstallHookError> {
        Ok(false)
    }

    fn resume_plan(&self, _target: &ResumeTarget) -> Result<ResumePlan, ResumeError> {
        Err(ResumeError::NotResumable("VS Code reopens a chat only from its own chat view"))
    }

    async fn locate(&self, id: &str) -> Option<PathBuf> {
        let (user, id) = (user_dir(), id.to_owned());
        resume::blocking(move || session::locate(&user, &id)).await
    }

    async fn rehydrate(&self, _session: &RehydrateSession) -> Result<Rehydrated, RehydrateError> {
        Err(RehydrateError::Unsupported("VS Code"))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use rstest::rstest;

    use super::*;
    use crate::env::MockEnv;
    use crate::harnesstools::AnyHarness;

    #[rstest]
    #[case("vscode")]
    #[case("code")]
    #[case("vs-code")]
    fn lookup_resolves_name_and_aliases(#[case] name: &str) {
        assert_eq!(AnyHarness::from_name(name).unwrap().name(), "vscode");
    }

    #[rstest]
    fn chats_are_not_resumable_from_a_terminal() {
        let target = ResumeTarget::new("0484e47e-253d-41b4-a948-ff95f9bcb676");
        assert!(matches!(Vscode.resume_plan(&target), Err(ResumeError::NotResumable(_))));
    }

    #[rstest]
    fn vscode_appdata_moves_the_user_dir() {
        let env = MockEnv::install();
        env.set("VSCODE_APPDATA", "/portable/data");
        assert_eq!(user_dir(), Path::new("/portable/data/Code/User"));
    }

    #[rstest]
    #[cfg_attr(any(windows, target_os = "macos"), ignore = "XDG_CONFIG_HOME is for Linux")]
    fn the_user_dir_follows_xdg_config_home() {
        let env = MockEnv::install();
        env.set("XDG_CONFIG_HOME", "/xdg");
        assert_eq!(user_dir(), Path::new("/xdg/Code/User"));
    }
}
