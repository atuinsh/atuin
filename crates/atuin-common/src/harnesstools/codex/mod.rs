use std::path::PathBuf;

use super::json_hooks::{ConfigFile, HookConfig, HookEvent, HookStyle};
use super::rehydrate::{RehydrateError, RehydrateSession, Rehydrated};
use super::resume::{self, CwdRequirement, ResumeError, ResumePlan, ResumeTarget};
use super::{Harness, HookChanges, HookSet, InstallHookError, json_hooks};
use crate::dirs::home_dir;
use crate::env::var_nonempty;
use crate::path::PathBufExt as _;

/// Codex lifecycle hooks installed by `atuin setup`:
/// - `SessionStart` (`.*`): thread sharing + interrupt session registration
/// - `UserPromptSubmit` (no matcher): interrupt prompt capture + drain
/// - `PreToolUse` / `PostToolUse` (`.*`): Bash shell history + interrupt edit/error tracking & drain
/// - `PostToolUseFailure` (`^Bash$`): Bash failure exit codes + interrupt error context
/// - `Stop` (no matcher): turn completion + single-shot interrupt delivery
const CODEX_HOOK_EVENTS: &[HookEvent<'static>] = &[
    HookEvent::matching("SessionStart", ".*"),
    HookEvent::unmatched("UserPromptSubmit"),
    HookEvent::matching("PreToolUse", ".*"),
    HookEvent::matching("PostToolUse", ".*"),
    HookEvent::matching("PostToolUseFailure", "^Bash$"),
    HookEvent::unmatched("Stop"),
];

mod hook_trust;
pub mod rehydrate;
pub mod session;
mod session_index;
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

    fn offered_hooks(&self) -> HookSet {
        HookSet::ALL
    }

    /// The hooks go in `hooks.json`, trusted (see `hook_trust`).
    ///
    /// The history hooks include the prompt hook, which Atuin Interrupt also needs. The prompt hook
    /// on its own serves a Codex that has Atuin's MCP server without the history hooks.
    async fn change_hooks(&self, changes: HookChanges) -> Result<HookSet, InstallHookError> {
        let home = home();
        let path = home.join("hooks.json");
        let config = HookConfig {
            path: &path,
            harness: self.name(),
            style: HookStyle::Shell,
            file: ConfigFile::Shared,
        };
        // Codex keys trust by where each hook is, so the trust follows what the hooks were.
        let before = hook_trust::read_hooks(&home).await?;
        let trust = hook_trust::config(&home).await?;
        let runs = json_hooks::change(&config, CODEX_HOOK_EVENTS, changes).await?;
        hook_trust::sync(&home, self.name(), trust, &before).await?;
        Ok(runs)
    }

    async fn hooks(&self) -> Result<HookSet, InstallHookError> {
        json_hooks::installed(&home().joined("hooks.json"), self.name()).await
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
