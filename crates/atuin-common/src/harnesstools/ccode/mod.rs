//! Integrations and utilities for interacting with claude code.
use std::path::PathBuf;

use super::json_hooks::{ConfigFile, HookConfig, HookEvent, HookStyle};
use super::rehydrate::{RehydrateError, RehydrateSession, Rehydrated};
use super::resume::{self, CwdRequirement, ResumeError, ResumePlan, ResumeTarget};
use super::{Harness, HookChanges, HookSet, InstallHookError, json_hooks};
use crate::dirs::home_dir;
use crate::env::var_nonempty;
use crate::path::PathBufExt as _;

/// Claude Code lifecycle hooks installed by `atuin setup`:
/// - `PreToolUse` / `PostToolUse` on shell & edit tools (shell history + interrupt drain/edit tracking)
/// - `PostToolUseFailure` on shell tools (shell failure exit code + interrupt error context)
/// - `SessionStart`, `UserPromptSubmit`, `Stop` (thread sharing + interrupt prompt/turn lifecycle)
const CLAUDE_HOOK_EVENTS: &[HookEvent<'static>] = &[
    HookEvent::matching("PreToolUse", "^(Bash|PowerShell|Edit|Write|MultiEdit|NotebookEdit)$"),
    HookEvent::matching("PostToolUse", "^(Bash|PowerShell|Edit|Write|MultiEdit|NotebookEdit)$"),
    HookEvent::matching("PostToolUseFailure", "^(Bash|PowerShell)$"),
    HookEvent::matching("SessionStart", ".*"),
    HookEvent::unmatched("UserPromptSubmit"),
    HookEvent::unmatched("Stop"),
];

pub mod rehydrate;
pub mod session;

/// Claude Code's config directory: `$CLAUDE_CONFIG_DIR`, else `~/.claude`.
pub(crate) fn config_dir() -> PathBuf {
    var_nonempty("CLAUDE_CONFIG_DIR").map_or_else(|| home_dir().joined(".claude"), PathBuf::from)
}

/// The settings file that Claude Code reads its hooks from.
fn settings_path() -> PathBuf {
    config_dir().joined("settings.json")
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Ccode;

impl Ccode {
    #[must_use]
    pub fn new() -> Self {
        Self {}
    }
}

impl Harness for Ccode {
    fn name(&self) -> &'static str {
        "claude-code"
    }

    fn display_name(&self) -> &'static str {
        "Claude Code"
    }

    fn program(&self) -> &'static str {
        "claude"
    }

    fn home_vars(&self) -> &'static [&'static str] {
        &["CLAUDE_CONFIG_DIR"]
    }

    fn alias_names(&self) -> &'static [&'static str] {
        &["claude"]
    }

    fn offered_hooks(&self) -> HookSet {
        HookSet::ALL
    }

    /// The history hooks include the prompt hook, which Atuin Interrupt also needs. The prompt
    /// hook on its own serves a Claude Code that has Atuin's MCP server without the history hooks.
    async fn change_hooks(&self, changes: HookChanges) -> Result<HookSet, InstallHookError> {
        let path = settings_path();
        let config = HookConfig {
            path: &path,
            harness: self.name(),
            style: HookStyle::Shell,
            file: ConfigFile::Shared,
        };
        json_hooks::change(&config, CLAUDE_HOOK_EVENTS, changes).await
    }

    async fn hooks(&self) -> Result<HookSet, InstallHookError> {
        json_hooks::installed(&settings_path(), self.name()).await
    }

    /// `claude --resume <id>`. Claude Code finds the id from any directory, but the session
    /// works in the directory it is started from.
    fn resume_plan(&self, target: &ResumeTarget) -> Result<ResumePlan, ResumeError> {
        // A subagent's transcript is captured as its own session (`agent-<id>`), but Claude Code
        // only resumes the session that spawned it.
        if target.id.starts_with("agent-") {
            return Err(ResumeError::NotResumable(
                "a Claude Code subagent cannot be resumed on its own; resume its parent session",
            ));
        }
        let args = ["--resume".to_owned(), target.id.clone()];
        Ok(resume::plan(target, CwdRequirement::Preferred, self.program(), args))
    }

    async fn locate(&self, id: &str) -> Option<PathBuf> {
        let (root, id) = (session::default_root(), id.to_owned());
        resume::blocking(move || session::locate(&root, &id)).await
    }

    async fn rehydrate(&self, session: &RehydrateSession) -> Result<Rehydrated, RehydrateError> {
        rehydrate::rehydrate(session).await.map(Rehydrated::at)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::Value;

    use super::*;
    use crate::env::MockEnv;

    #[rstest::fixture]
    fn home() -> (tempfile::TempDir, MockEnv) {
        let dir = tempfile::tempdir().unwrap();
        let env = MockEnv::install();
        env.set("HOME", dir.path());
        (dir, env)
    }

    #[rstest]
    fn the_config_dir_is_dot_claude_unless_overridden(home: (tempfile::TempDir, MockEnv)) {
        let (dir, env) = home;
        assert_eq!(config_dir(), dir.path().join(".claude"));
        env.set("CLAUDE_CONFIG_DIR", "");
        assert_eq!(config_dir(), dir.path().join(".claude"));
        env.set("CLAUDE_CONFIG_DIR", dir.path().join("custom"));
        assert_eq!(config_dir(), dir.path().join("custom"));
    }

    /// With `CLAUDE_CONFIG_DIR` set, the hooks land in the settings Claude Code reads from there,
    /// not the real `~/.claude/settings.json`.
    #[rstest]
    #[tokio::test]
    async fn hooks_install_under_claude_config_dir(home: (tempfile::TempDir, MockEnv)) {
        let (dir, env) = home;
        let custom = dir.path().join("custom");
        env.set("CLAUDE_CONFIG_DIR", &custom);

        assert_eq!(
            Ccode::new().change_hooks(HookChanges::exactly(HookSet::HISTORY)).await.unwrap(),
            HookSet::ALL
        );

        let path = custom.join("settings.json");
        let settings: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(settings["hooks"]["PreToolUse"].is_array(), "{settings}");
        assert_eq!(
            settings["hooks"]["PreToolUse"][0]["matcher"],
            "^(Bash|PowerShell|Edit|Write|MultiEdit|NotebookEdit)$"
        );
        assert!(settings["hooks"]["UserPromptSubmit"].is_array(), "{settings}");
        assert!(settings["hooks"]["Stop"].is_array(), "{settings}");
        assert!(!dir.path().join(".claude").exists());
    }

    #[rstest]
    #[tokio::test]
    async fn reinstall_upgrades_legacy_bash_matcher(home: (tempfile::TempDir, MockEnv)) {
        let (dir, _env) = home;
        let path = dir.path().join(".claude").joined("settings.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&serde_json::json!({
                "hooks": {
                    "PreToolUse": [{"matcher": "^Bash$", "hooks": [{"type": "command", "command": "atuin hook claude-code"}]}],
                    "PostToolUse": [{"matcher": "^Bash$", "hooks": [{"type": "command", "command": "atuin hook claude-code"}]}],
                    "PostToolUseFailure": [{"matcher": "^Bash$", "hooks": [{"type": "command", "command": "atuin hook claude-code"}]}]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        Ccode::new().change_hooks(HookChanges::exactly(HookSet::HISTORY)).await.unwrap();

        let settings: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for (stage, expected) in [
            ("PreToolUse", "^(Bash|PowerShell|Edit|Write|MultiEdit|NotebookEdit)$"),
            ("PostToolUse", "^(Bash|PowerShell|Edit|Write|MultiEdit|NotebookEdit)$"),
            ("PostToolUseFailure", "^(Bash|PowerShell)$"),
        ] {
            let entries = settings["hooks"][stage].as_array().unwrap();
            assert_eq!(entries.len(), 1, "{settings}");
            assert_eq!(entries[0]["matcher"], expected, "{settings}");
        }
        assert!(settings["hooks"]["UserPromptSubmit"].is_array(), "{settings}");
        assert!(settings["hooks"]["Stop"].is_array(), "{settings}");
    }
}
