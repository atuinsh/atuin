use std::path::PathBuf;

use super::json_hooks::HookStyle;
use super::rehydrate::{RehydrateError, RehydrateSession, Rehydrated};
use super::resume::{self, CwdRequirement, ResumeError, ResumePlan, ResumeTarget};
use super::{Harness, InstallHookError, json_hooks};
use crate::dirs::home_dir;
use crate::env::var_nonempty;
use crate::path::PathBufExt as _;

/// Codex lifecycle hooks installed by `atuin setup`:
/// - `SessionStart` (`.*`): thread sharing + interrupt session registration
/// - `UserPromptSubmit` (no matcher): interrupt prompt capture + drain
/// - `PreToolUse` / `PostToolUse` (`.*`): Bash shell history + interrupt edit/error tracking & drain
/// - `PostToolUseFailure` (`^Bash$`): Bash failure exit codes + interrupt error context
/// - `Stop` (no matcher): turn completion + single-shot interrupt delivery
const CODEX_HOOK_EVENTS: &[(&str, Option<&str>)] = &[
    ("SessionStart", Some(".*")),
    ("UserPromptSubmit", None),
    ("PreToolUse", Some(".*")),
    ("PostToolUse", Some(".*")),
    ("PostToolUseFailure", Some("^Bash$")),
    ("Stop", None),
];

mod hook_trust;
pub mod rehydrate;
pub mod session;
pub(crate) mod state_db;

/// Codex's home: `$CODEX_HOME`, else `~/.codex`.
pub(crate) fn home() -> PathBuf {
    var_nonempty("CODEX_HOME").map_or_else(|| home_dir().joined(".codex"), PathBuf::from)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Codex;

impl Codex {
    #[must_use]
    pub fn new() -> Self {
        Self {}
    }
}

impl Harness for Codex {
    fn name(&self) -> &'static str {
        "codex"
    }

    fn display_name(&self) -> &'static str {
        "Codex"
    }

    fn program(&self) -> &'static str {
        "codex"
    }

    fn home_vars(&self) -> &'static [&'static str] {
        &["CODEX_HOME"]
    }

    /// Install the hooks on the current active user's machine, trusted (see `hook_trust`).
    async fn install_hooks(&self) -> Result<PathBuf, InstallHookError> {
        // Codex reads Claude-Code-style hooks from $CODEX_HOME/hooks.json.
        let home = home();
        let config_path = home.join("hooks.json");
        let config = hook_trust::config(&home).await?;
        let installed = match json_hooks::install_events(
            &config_path,
            CODEX_HOOK_EVENTS,
            self.name(),
            HookStyle::Shell,
            serde_json::json!({}),
        )
        .await
        {
            Ok(()) => true,
            Err(InstallHookError::AlreadyInstalled) => false,
            Err(err) => return Err(err),
        };
        // Hooks installed before atuin trusted them are trusted on installing them again.
        let trusted = hook_trust::trust(&home, self.name(), config).await?;
        if !installed && !trusted {
            return Err(InstallHookError::AlreadyInstalled);
        }
        Ok(config_path)
    }

    async fn has_hooks(&self) -> Result<bool, InstallHookError> {
        json_hooks::has(&home().joined("hooks.json"), self.name()).await
    }

    /// With their trust, read first, as Codex keys it by where each hook is.
    async fn uninstall_hooks(&self) -> Result<bool, InstallHookError> {
        let home = home();
        let config = hook_trust::config(&home).await?;
        let untrusted = hook_trust::untrust(&home, self.name(), config).await?;
        let removed = json_hooks::uninstall(&home.join("hooks.json"), self.name()).await?;
        Ok(removed || untrusted)
    }

    /// `codex resume <id>`. Codex finds the id from any directory, but asks whether to work in
    /// the session's directory or the current one when they differ.
    fn resume_plan(&self, target: &ResumeTarget) -> Result<ResumePlan, ResumeError> {
        let id = session::resume_id(&target.id);
        Ok(resume::plan(target, CwdRequirement::Preferred, self.program(), [
            "resume".to_owned(),
            id.to_owned(),
        ]))
    }

    async fn locate(&self, id: &str) -> Option<PathBuf> {
        let (root, id) = (session::default_root(), id.to_owned());
        resume::blocking(move || session::locate(&root, &id)).await
    }

    async fn rehydrate(&self, session: &RehydrateSession) -> Result<Rehydrated, RehydrateError> {
        rehydrate::rehydrate(session).await.map(Rehydrated::at)
    }
}
