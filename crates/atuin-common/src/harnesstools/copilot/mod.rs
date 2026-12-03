//! GitHub Copilot CLI (`copilot`): reading its sessions, writing them back out, installing its
//! hooks and resuming.
//!
//! Copilot's log format is undocumented and the CLI closed: what the reader and writer know of
//! it was verified against Copilot CLI 1.0.104 (see their module docs).

use std::path::PathBuf;

use serde_json::json;

use super::json_hooks::{HookStyle, SessionStarts};
use super::prompt_hook::InstallPromptHook;
use super::rehydrate::{RehydrateError, RehydrateSession, Rehydrated};
use super::resume::{self, CwdRequirement, ResumeError, ResumePlan, ResumeTarget};
use super::{Harness, InstallHookError, json_hooks};
use crate::dirs::home_dir;
use crate::env::var_nonempty;
use crate::path::PathBufExt as _;

pub mod rehydrate;
pub mod session;

/// Copilot's config directory: `$COPILOT_HOME`, else `~/.copilot`.
pub(crate) fn copilot_home() -> PathBuf {
    var_nonempty("COPILOT_HOME").map(PathBuf::from).unwrap_or_else(|| home_dir().joined(".copilot"))
}

/// The file that holds Atuin's hooks, which Copilot reads along with every other `*.json` in its
/// hooks directory.
fn config_path() -> PathBuf {
    copilot_home().joined("hooks").joined("atuin.json")
}

/// What Copilot wants around the hooks: it rejects a file without a valid `version`.
fn skeleton() -> serde_json::Value {
    json!({"version": 1})
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Copilot;

impl Harness for Copilot {
    fn name(&self) -> &'static str {
        "copilot"
    }

    fn display_name(&self) -> &'static str {
        "Copilot"
    }

    fn program(&self) -> &'static str {
        "copilot"
    }

    fn home_vars(&self) -> &'static [&'static str] {
        &["COPILOT_HOME"]
    }

    fn alias_names(&self) -> &'static [&'static str] {
        &["github-copilot", "copilot-cli"]
    }

    /// Copilot reads every `*.json` in its hooks directory. Under PascalCase event names it
    /// takes Claude Code's entries and sends Claude Code's payload (`hook_event_name`,
    /// `tool_name` `Bash`, `tool_input.command`), so atuin's hook reads it as Claude Code's
    /// (verified against Copilot CLI 1.0.104).
    ///
    /// The hook is registered as `exec` and `args` rather than a `command` string: on Windows
    /// Copilot runs commands through PowerShell, which cannot parse a quoted executable path at
    /// the start of one.
    async fn install_hooks(&self) -> Result<PathBuf, InstallHookError> {
        let config_path = config_path();
        json_hooks::install_in(
            &config_path,
            "^Bash$",
            self.name(),
            SessionStarts::Unheard,
            HookStyle::Exec,
            skeleton(),
        )
        .await?;
        Ok(config_path)
    }

    async fn has_hooks(&self) -> Result<bool, InstallHookError> {
        json_hooks::has(&config_path(), self.name()).await
    }

    /// The file goes with atuin's hooks, unless something else was put in it.
    async fn uninstall_hooks(&self) -> Result<bool, InstallHookError> {
        json_hooks::uninstall_own(&config_path(), self.name(), &skeleton()).await
    }

    /// `copilot --resume=<id>`. Copilot finds the session from anywhere and reopens it in the
    /// directory its log records, wherever it is run from.
    fn resume_plan(&self, target: &ResumeTarget) -> Result<ResumePlan, ResumeError> {
        // A subagent is captured as a session of its own, but Copilot only resumes the session
        // that spawned it.
        if session::is_subagent_id(&target.id) {
            return Err(ResumeError::NotResumable(
                "a Copilot subagent cannot be resumed on its own; resume its parent session",
            ));
        }
        let args = [format!("--resume={}", target.id)];
        Ok(resume::plan(target, CwdRequirement::None, self.program(), args))
    }

    async fn locate(&self, id: &str) -> Option<PathBuf> {
        let (root, id) = (session::default_root(), id.to_owned());
        resume::blocking(move || session::locate(&root, &id)).await
    }

    async fn rehydrate(&self, session: &RehydrateSession) -> Result<Rehydrated, RehydrateError> {
        rehydrate::rehydrate(session).await.map(Rehydrated::at)
    }
}

impl InstallPromptHook for Copilot {
    /// Registers the prompt hook as `UserPromptSubmit` in the same file as the other hooks.
    async fn install_prompt_hook(&self) -> Result<PathBuf, InstallHookError> {
        let config_path = config_path();
        json_hooks::install_prompt_hook_in(&config_path, self.name(), HookStyle::Exec, skeleton())
            .await?;
        Ok(config_path)
    }

    /// The file goes with the prompt hook, unless something else was put in it.
    async fn uninstall_prompt_hook(&self) -> Result<bool, InstallHookError> {
        json_hooks::uninstall_own_prompt_hook(&config_path(), self.name(), &skeleton()).await
    }
}

#[cfg(test)]
mod tests {
    use rstest::{fixture, rstest};
    use serde_json::Value;

    use super::*;
    use crate::env::MockEnv;

    #[fixture]
    fn home() -> (tempfile::TempDir, MockEnv) {
        let dir = tempfile::tempdir().unwrap();
        let env = MockEnv::install();
        env.set("HOME", dir.path());
        (dir, env)
    }

    fn read_json(path: &std::path::Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// Taking Atuin's hooks out takes the prompt hook too, and the config goes once nothing
    /// else is left in it.
    #[rstest]
    #[tokio::test]
    async fn uninstalling_tool_hooks_takes_the_prompt_hook_too(home: (tempfile::TempDir, MockEnv)) {
        let (_dir, _env) = home;
        let path = Copilot.install_hooks().await.unwrap();
        Copilot.install_prompt_hook().await.unwrap();
        assert!(read_json(&path)["hooks"]["UserPromptSubmit"].is_array());

        assert!(Copilot.uninstall_hooks().await.unwrap());

        assert!(!path.exists());
    }

    /// The prompt hook alone doesn't count as Atuin's hooks, and taking it out removes the file
    /// that it made.
    #[rstest]
    #[tokio::test]
    async fn the_prompt_hook_alone_is_not_the_hooks(home: (tempfile::TempDir, MockEnv)) {
        let (_dir, _env) = home;
        let path = Copilot.install_prompt_hook().await.unwrap();
        assert_eq!(read_json(&path)["version"], 1);
        assert!(!Copilot.has_hooks().await.unwrap());

        assert!(Copilot.uninstall_prompt_hook().await.unwrap());
        assert!(!Copilot.uninstall_prompt_hook().await.unwrap());

        assert!(!path.exists());
    }

    #[rstest]
    #[tokio::test]
    async fn uninstalling_the_prompt_hook_keeps_the_tool_hooks(home: (tempfile::TempDir, MockEnv)) {
        let (_dir, _env) = home;
        let path = Copilot.install_hooks().await.unwrap();
        let before = read_json(&path);
        Copilot.install_prompt_hook().await.unwrap();

        assert!(Copilot.uninstall_prompt_hook().await.unwrap());

        assert_eq!(read_json(&path), before);
        assert!(Copilot.has_hooks().await.unwrap());
    }

    #[rstest]
    fn resumes_by_id_from_anywhere() {
        let target = ResumeTarget::new("8623b9dc-b2aa-40dc-a8ce-1f3738d4d4db").with_cwd("/work");
        let plan = Copilot.resume_plan(&target).unwrap();
        assert_eq!(plan.program, "copilot");
        assert_eq!(plan.args, ["--resume=8623b9dc-b2aa-40dc-a8ce-1f3738d4d4db"]);
    }

    #[rstest]
    fn a_subagent_is_not_resumable_on_its_own() {
        let target = ResumeTarget::new("agent-toolu_01Cz14Gbx74QYDbB2WUL3D5T");
        assert!(matches!(Copilot.resume_plan(&target), Err(ResumeError::NotResumable(_))));
    }

    #[rstest]
    fn is_found_by_its_names() {
        for name in ["copilot", "github-copilot", "copilot-cli"] {
            let harness = super::super::AnyHarness::from_name(name).unwrap();
            assert_eq!(harness.name(), "copilot", "{name}");
        }
    }
}
