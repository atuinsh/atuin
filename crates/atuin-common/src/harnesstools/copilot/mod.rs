//! GitHub Copilot CLI (`copilot`): reading its sessions, writing them back out, installing its
//! hooks and resuming.
//!
//! Copilot's log format is undocumented and the CLI closed: what the reader and writer know of
//! it was verified against Copilot CLI 1.0.104 (see their module docs).

use std::path::PathBuf;

use serde_json::json;

use super::json_hooks::{ConfigFile, HookConfig, HookStyle};
use super::rehydrate::{RehydrateError, RehydrateSession, Rehydrated};
use super::resume::{self, CwdRequirement, ResumeError, ResumePlan, ResumeTarget};
use super::{Harness, HookChanges, HookSet, InstallHookError, json_hooks};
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

    fn offered_hooks(&self) -> HookSet {
        HookSet::ALL
    }

    /// Install native Copilot tool events. They carry camelCase payloads and match the actual
    /// shell tool names. Atuin still accepts legacy PascalCase payloads from older installs.
    ///
    /// The hook uses `exec` and `args` to avoid shell quoting, including Windows executable paths.
    /// Keep the optional `UserPromptSubmit` hook in the legacy format because native
    /// `userPromptSubmitted` command hooks do not forward its desktop context.
    async fn change_hooks(&self, changes: HookChanges) -> Result<HookSet, InstallHookError> {
        let path = config_path();
        let config = HookConfig {
            path: &path,
            harness: self.name(),
            style: HookStyle::Exec,
            file: ConfigFile::Own {
                skeleton: skeleton(),
            },
        };
        let history = json_hooks::copilot_tool_events();
        json_hooks::change(&config, &history, changes).await
    }

    async fn hooks(&self) -> Result<HookSet, InstallHookError> {
        json_hooks::installed(&config_path(), self.name()).await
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

    /// The prompt hook alone isn't the history hooks, and taking it out removes the file that it
    /// made.
    #[rstest]
    #[tokio::test]
    async fn the_prompt_hook_alone_is_not_the_history_hooks(home: (tempfile::TempDir, MockEnv)) {
        let (_dir, _env) = home;
        Copilot.change_hooks(HookChanges::exactly(HookSet::PROMPT)).await.unwrap();
        assert_eq!(read_json(&config_path())["version"], 1);
        assert_eq!(Copilot.hooks().await.unwrap(), HookSet::PROMPT);

        Copilot.change_hooks(HookChanges::exactly(HookSet::NONE)).await.unwrap();

        assert!(!config_path().exists());
    }

    #[rstest]
    #[tokio::test]
    async fn taking_the_prompt_hook_out_keeps_the_history_hooks(
        home: (tempfile::TempDir, MockEnv),
    ) {
        let (_dir, _env) = home;
        Copilot.change_hooks(HookChanges::exactly(HookSet::HISTORY)).await.unwrap();
        let before = read_json(&config_path());
        Copilot.change_hooks(HookChanges::exactly(HookSet::ALL)).await.unwrap();

        assert_eq!(
            Copilot.change_hooks(HookChanges::exactly(HookSet::HISTORY)).await.unwrap(),
            HookSet::HISTORY
        );

        assert_eq!(read_json(&config_path()), before);
        assert_eq!(Copilot.hooks().await.unwrap(), HookSet::HISTORY);
    }

    #[rstest]
    #[tokio::test]
    async fn migrates_history_hooks_without_touching_other_hooks(
        home: (tempfile::TempDir, MockEnv),
    ) {
        let (_dir, _env) = home;
        let path = config_path();
        let old =
            json!({"type": "command", "exec": "/opt/Atuin/bin/atuin", "args": ["hook", "copilot"]});
        let other = json!({"type": "command", "exec": "other"});
        let prompt = json!({"hooks": [old]});
        let settings = json!({
            "version": 1,
            "hooks": {
                "PreToolUse": [{"matcher": "^Bash$", "hooks": [old, other]}],
                "PostToolUse": [{"matcher": "^Bash$", "hooks": [old]}],
                "PostToolUseFailure": [{"matcher": "^Bash$", "hooks": [old]}],
                "preToolUse": [other, old, old],
                "UserPromptSubmit": [prompt]
            }
        });
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, settings.to_string()).unwrap();
        assert_eq!(Copilot.hooks().await.unwrap(), HookSet::ALL);
        let changes = HookChanges {
            history: super::super::HookChange::Install,
            prompt: super::super::HookChange::Keep,
        };
        assert_eq!(Copilot.change_hooks(changes).await.unwrap(), HookSet::ALL);
        let migrated = read_json(&path);
        let native = migrated["hooks"]["preToolUse"][1].clone();
        assert_eq!(native["type"], "command");
        assert_eq!(native["matcher"], "bash|powershell");
        assert_eq!(native["args"], json!(["hook", "copilot"]));
        assert!(native["exec"].is_string());
        assert_eq!(migrated["hooks"]["postToolUse"], json!([native]));
        assert_eq!(migrated["hooks"]["postToolUseFailure"], json!([native]));
        assert_eq!(
            migrated["hooks"]["PreToolUse"],
            json!([{"matcher": "^Bash$", "hooks": [other]}])
        );
        assert!(migrated["hooks"].get("PostToolUse").is_none());
        assert!(migrated["hooks"].get("PostToolUseFailure").is_none());
        assert_eq!(migrated["hooks"]["preToolUse"][0], other);
        assert_eq!(migrated["hooks"]["UserPromptSubmit"], json!([prompt]));
        assert_eq!(Copilot.hooks().await.unwrap(), HookSet::ALL);
        assert_eq!(Copilot.change_hooks(changes).await.unwrap(), HookSet::ALL);
        assert_eq!(read_json(&path), migrated);

        assert_eq!(
            Copilot.change_hooks(HookChanges::exactly(HookSet::NONE)).await.unwrap(),
            HookSet::NONE
        );
        assert_eq!(
            read_json(&path),
            json!({
                "version": 1,
                "hooks": {
                    "PreToolUse": [{"matcher": "^Bash$", "hooks": [other]}],
                    "preToolUse": [other]
                }
            })
        );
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
}
