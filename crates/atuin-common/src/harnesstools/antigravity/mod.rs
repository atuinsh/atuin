//! Integrations and utilities for Google Antigravity.
//!
//! Atuin reads the CLI and desktop apps' conversations (see [`session`]). It writes restored
//! conversations to the CLI's store for `agy` to resume (see [`rehydrate`]).

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::rehydrate::{RehydrateError, RehydrateSession, Rehydrated};
use super::resume::{self, CwdRequirement, ResumeError, ResumePlan, ResumeTarget};
use super::{Harness, HookChange, HookChanges, HookSet, InstallHookError, json_hooks};
use crate::dirs::home_dir;
use crate::env::var_nonempty;
use crate::path::PathBufExt as _;

pub mod rehydrate;
pub mod session;

/// Top-level hook name Atuin owns inside Antigravity's `config/hooks.json`.
const ATUIN_HOOK_NAME: &str = "atuin";

const CLI: &str = "antigravity-cli";
const DESKTOP: &str = "antigravity";

/// Antigravity's `.gemini` root: `$GEMINI_HOME`, else `~/.gemini`.
fn gemini_dir() -> PathBuf {
    var_nonempty("GEMINI_HOME").map_or_else(|| home_dir().joined(".gemini"), PathBuf::from)
}

fn app_dir(name: &str) -> PathBuf {
    gemini_dir().joined(name)
}

/// The Antigravity CLI has its own store. The Antigravity desktop app and Gemini for Mac share one.
pub(crate) fn app_dirs() -> [PathBuf; 2] {
    [CLI, DESKTOP].map(app_dir)
}

/// Antigravity's global customization hooks file: `$GEMINI_HOME/config/hooks.json`,
/// else `~/.gemini/config/hooks.json`.
fn hooks_path() -> PathBuf {
    gemini_dir().joined("config").joined("hooks.json")
}

fn build_atuin_hook_spec(command: &str) -> Value {
    let handler = json!({
        "type": "command",
        "command": command,
        "timeout": 5,
    });
    json!({
        "SessionStart": [handler],
        "PreInvocation": [handler],
        "PostToolUse": [
            {
                "matcher": "*",
                "hooks": [handler],
            }
        ],
        "Stop": [handler],
    })
}

async fn read_hooks_file(path: &Path) -> Result<Option<Value>, InstallHookError> {
    match tokio::fs::read_to_string(path).await {
        Ok(content) => Ok(Some(serde_json::from_str(&content)?)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// Puts Atuin's hook, which runs `atuin hook <harness>`, in Antigravity's hooks file.
async fn add_hook(harness: &str) -> Result<(), InstallHookError> {
    let config_path = hooks_path();
    let command = json_hooks::hook_command(crate::atuin_exe::launch_path().await?, harness)?;
    let desired = build_atuin_hook_spec(&command);

    let mut root = read_hooks_file(&config_path).await?.unwrap_or_else(|| json!({}));
    let obj = root
        .as_object_mut()
        .ok_or(InstallHookError::Malformed("Antigravity hooks.json root is not an object"))?;
    if obj.get(ATUIN_HOOK_NAME) == Some(&desired) {
        return Ok(());
    }
    obj.insert(ATUIN_HOOK_NAME.to_owned(), desired);
    if let Some(parent) = config_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(&config_path, serde_json::to_string_pretty(&root)?).await?;
    Ok(())
}

/// Takes Atuin's hook out of Antigravity's hooks file. The file goes with the hook when nothing
/// else is left in it.
async fn remove_hook() -> Result<(), InstallHookError> {
    let config_path = hooks_path();
    let Some(mut root) = read_hooks_file(&config_path).await? else {
        return Ok(());
    };
    let Some(obj) = root.as_object_mut() else {
        return Ok(());
    };
    if obj.shift_remove(ATUIN_HOOK_NAME).is_none() {
        return Ok(());
    }
    if obj.is_empty() {
        super::remove_own_file(&config_path).await?;
    } else {
        tokio::fs::write(&config_path, serde_json::to_string_pretty(&root)?).await?;
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Antigravity;

impl Harness for Antigravity {
    fn name(&self) -> &'static str {
        "antigravity"
    }

    fn alias_names(&self) -> &'static [&'static str] {
        &["agy"]
    }

    fn display_name(&self) -> &'static str {
        "Antigravity"
    }

    fn program(&self) -> &'static str {
        "agy"
    }

    fn home_vars(&self) -> &'static [&'static str] {
        &["GEMINI_HOME"]
    }

    async fn change_hooks(&self, changes: HookChanges) -> Result<HookSet, InstallHookError> {
        match changes.history {
            HookChange::Install => add_hook(self.name()).await?,
            HookChange::Remove => remove_hook().await?,
            HookChange::Keep => {}
        }
        self.hooks().await
    }

    async fn hooks(&self) -> Result<HookSet, InstallHookError> {
        let root = read_hooks_file(&hooks_path()).await?;
        let history = root.is_some_and(|root| {
            root.as_object().is_some_and(|obj| obj.contains_key(ATUIN_HOOK_NAME))
        });
        Ok(HookSet {
            history,
            prompt: false,
        })
    }

    /// Run `agy` in the conversation's workspace and point it at the store that owns the session.
    fn resume_plan(&self, target: &ResumeTarget) -> Result<ResumePlan, ResumeError> {
        let mut args = Vec::new();
        if target.native_path.as_deref().is_some_and(|path| path.starts_with(app_dir(DESKTOP))) {
            args.push(format!("--app_data_dir={DESKTOP}"));
        }
        args.extend(["--conversation".to_owned(), target.id.clone()]);
        Ok(resume::plan(target, CwdRequirement::Preferred, self.program(), args))
    }

    async fn locate(&self, id: &str) -> Option<PathBuf> {
        session::locate_local(id).await.map(|(_, native)| native)
    }

    /// agy's steps are a line, so a turn `/rewind` dropped stays out of what atuin writes.
    fn writes_one_branch(&self) -> bool {
        true
    }

    /// A fork names the conversation it was made from, as agy's own `/fork` does.
    fn restores_fork_links(&self) -> bool {
        true
    }

    async fn rehydrate(&self, session: &RehydrateSession) -> Result<Rehydrated, RehydrateError> {
        rehydrate::rehydrate(&app_dir(CLI), session).await.map(Rehydrated::at)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::harnesstools::AnyHarness;

    #[rstest]
    #[case("antigravity")]
    #[case("agy")]
    fn lookup_resolves_name_and_alias(#[case] name: &str) {
        assert_eq!(AnyHarness::from_name(name).unwrap().name(), "antigravity");
    }

    #[rstest]
    fn resume_plan_prefers_session_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let target = ResumeTarget::new("c5efc5c4-6406-4ebd-9d32-2f4e90314063").with_cwd(dir.path());
        let plan = Antigravity.resume_plan(&target).unwrap().prepare().unwrap();
        assert_eq!(plan.program, "agy");
        assert_eq!(plan.args, ["--conversation", "c5efc5c4-6406-4ebd-9d32-2f4e90314063"]);
        assert_eq!(plan.cwd.as_deref(), Some(dir.path()));
    }

    #[rstest]
    fn resume_plan_passes_desktop_app_data_dir_under_gemini_home() {
        let dir = tempfile::tempdir().unwrap();
        let env = crate::env::MockEnv::install();
        env.set("HOME", dir.path());
        let custom = dir.path().join("custom-gemini");
        env.set("GEMINI_HOME", &custom);

        let native = custom
            .join(DESKTOP)
            .joined("brain")
            .joined("c5efc5c4-6406-4ebd-9d32-2f4e90314063")
            .joined(".system_generated/logs/transcript_full.jsonl");
        let target =
            ResumeTarget::new("c5efc5c4-6406-4ebd-9d32-2f4e90314063").with_native_path(native);
        let plan = Antigravity.resume_plan(&target).unwrap().prepare().unwrap();
        assert_eq!(
            plan.args,
            ["--app_data_dir=antigravity", "--conversation", "c5efc5c4-6406-4ebd-9d32-2f4e90314063"]
        );
    }

    #[rstest]
    fn gemini_dir_defaults_to_dot_gemini_unless_overridden() {
        let home = tempfile::tempdir().unwrap();
        let env = crate::env::MockEnv::install();
        env.set("HOME", home.path());

        assert_eq!(gemini_dir(), home.path().join(".gemini"));
        env.set("GEMINI_HOME", "");
        assert_eq!(gemini_dir(), home.path().join(".gemini"));
        let custom = home.path().join("custom");
        env.set("GEMINI_HOME", &custom);
        assert_eq!(gemini_dir(), custom);
    }

    #[rstest]
    #[tokio::test]
    async fn hooks_install_under_gemini_home() {
        let home = tempfile::tempdir().unwrap();
        let env = crate::env::MockEnv::install();
        env.set("HOME", home.path());
        let custom = home.path().join("custom");
        env.set("GEMINI_HOME", &custom);

        assert_eq!(
            Antigravity.change_hooks(HookChanges::exactly(HookSet::HISTORY)).await.unwrap(),
            HookSet {
                history: true,
                prompt: false,
            }
        );

        let path = custom.join("config").joined("hooks.json");
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(saved["atuin"]["SessionStart"].is_array());
        assert!(!home.path().join(".gemini").exists());
    }

    #[rstest]
    #[tokio::test]
    async fn installs_and_uninstalls_hooks_preserving_other_named_hooks() {
        let home = tempfile::tempdir().unwrap();
        let env = crate::env::MockEnv::install();
        env.set("HOME", home.path());

        let path = home.path().join(".gemini").join("config").join("hooks.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&json!({
                "user-linter": { "Stop": [{ "type": "command", "command": "echo ok" }] }
            }))
            .unwrap(),
        )
        .unwrap();

        let history = |history| HookSet {
            history,
            prompt: false,
        };
        assert_eq!(Antigravity.hooks().await.unwrap(), history(false));
        assert_eq!(
            Antigravity.change_hooks(HookChanges::exactly(HookSet::ALL)).await.unwrap(),
            history(true)
        );
        assert_eq!(Antigravity.hooks().await.unwrap(), history(true));
        let text = std::fs::read_to_string(&path).unwrap();
        Antigravity.change_hooks(HookChanges::exactly(HookSet::HISTORY)).await.unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);

        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(saved["user-linter"].is_object());
        assert!(saved["atuin"]["SessionStart"].is_array());
        assert!(saved["atuin"]["PreInvocation"].is_array());
        assert!(saved["atuin"]["PostToolUse"].is_array());
        assert!(saved["atuin"]["Stop"].is_array());

        assert_eq!(
            Antigravity.change_hooks(HookChanges::exactly(HookSet::NONE)).await.unwrap(),
            history(false)
        );
        assert_eq!(Antigravity.hooks().await.unwrap(), history(false));
        let after: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(after["user-linter"].is_object());
        assert!(after.get("atuin").is_none());
    }
}
