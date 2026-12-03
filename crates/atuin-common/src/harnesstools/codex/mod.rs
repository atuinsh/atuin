use std::path::PathBuf;

use hook_trust::Forget;

use super::json_hooks::SessionStarts;
use super::prompt_hook::InstallPromptHook;
use super::rehydrate::{RehydrateError, RehydrateSession, Rehydrated};
use super::resume::{self, CwdRequirement, ResumeError, ResumePlan, ResumeTarget};
use super::{Harness, InstallHookError, json_hooks};
use crate::dirs::home_dir;
use crate::env::var_nonempty;
use crate::path::PathBufExt as _;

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
        let installed =
            match json_hooks::install(&config_path, "^Bash$", self.name(), SessionStarts::Heard)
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
        let untrusted = hook_trust::untrust(&home, self.name(), Forget::AllHooks, config).await?;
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

impl InstallPromptHook for Codex {
    /// Installs the prompt hook, trusted like the other hooks.
    async fn install_prompt_hook(&self) -> Result<PathBuf, InstallHookError> {
        let home = home();
        let config_path = home.join("hooks.json");
        let config = hook_trust::config(&home).await?;
        let installed = match json_hooks::install_prompt_hook(&config_path, self.name()).await {
            Ok(()) => true,
            Err(InstallHookError::AlreadyInstalled) => false,
            Err(err) => return Err(err),
        };
        let trusted = hook_trust::trust(&home, self.name(), config).await?;
        if !installed && !trusted {
            return Err(InstallHookError::AlreadyInstalled);
        }
        Ok(config_path)
    }

    /// Forgets the trust of the prompt hook first, because Codex keys trust by where a hook is.
    /// Codex's `config.toml` is read only when `hooks.json` holds the prompt hook.
    async fn uninstall_prompt_hook(&self) -> Result<bool, InstallHookError> {
        let home = home();
        let hooks_path = home.join("hooks.json");
        if !json_hooks::has_prompt_hook(&hooks_path, self.name()).await? {
            return Ok(false);
        }
        let config = hook_trust::config(&home).await?;
        let untrusted = hook_trust::untrust(&home, self.name(), Forget::PromptHook, config).await?;
        let removed = json_hooks::uninstall_prompt_hook(&hooks_path, self.name()).await?;
        Ok(removed || untrusted)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::{Value, json};

    use super::*;
    use crate::env::MockEnv;

    /// The command of an `atuin` binary. The test executable isn't named `atuin`, so the command
    /// that installing writes isn't one that trust recognizes as Atuin's.
    const COMMAND: &str = "/opt/atuin/bin/atuin hook codex";

    #[rstest::fixture]
    fn home() -> (tempfile::TempDir, MockEnv) {
        let dir = tempfile::tempdir().unwrap();
        let env = MockEnv::install();
        env.set("CODEX_HOME", dir.path());
        (dir, env)
    }

    fn read_json(dir: &tempfile::TempDir) -> Value {
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("hooks.json")).unwrap())
            .unwrap()
    }

    /// The keys under `hooks.state` in `config.toml`.
    fn trusted_keys(dir: &tempfile::TempDir) -> Vec<String> {
        let Ok(text) = std::fs::read_to_string(dir.path().join("config.toml")) else {
            return Vec::new();
        };
        let config: toml_edit::DocumentMut = text.parse().unwrap();
        config["hooks"]["state"]
            .as_table_like()
            .map(|state| state.iter().map(|(key, _)| key.to_owned()).collect())
            .unwrap_or_default()
    }

    fn prompt_hooks(command: &str) -> Value {
        json!({"hooks": [{"type": "command", "command": command}]})
    }

    /// Writes `hooks.json` with Atuin's prompt hook after the user's, and trusts both.
    async fn seed_hooks(dir: &tempfile::TempDir, theirs: &Value) {
        let path = crate::path::AbsPathBuf::canonicalize(dir.path())
            .unwrap()
            .into_path_buf()
            .joined("hooks.json");
        let their_trust = format!(
            "[hooks.state.'{}:user_prompt_submit:0:0']\ntrusted_hash = \"sha256:theirs\"\n",
            path.display()
        );
        std::fs::write(dir.path().join("config.toml"), their_trust).unwrap();
        let hooks = json!({"hooks": {"UserPromptSubmit": [theirs, prompt_hooks(COMMAND)]}});
        std::fs::write(dir.path().join("hooks.json"), hooks.to_string()).unwrap();
        let home = dir.path();
        hook_trust::trust(home, "codex", hook_trust::config(home).await.unwrap()).await.unwrap();
    }

    #[rstest]
    #[tokio::test]
    async fn prompt_hook_is_installed_and_trusted(home: (tempfile::TempDir, MockEnv)) {
        let (dir, _env) = home;

        Codex.install_prompt_hook().await.unwrap();

        let hooks = read_json(&dir);
        let entry = &hooks["hooks"]["UserPromptSubmit"][0];
        assert!(entry["hooks"][0]["command"].as_str().unwrap().ends_with("hook codex"));
        assert!(entry.get("matcher").is_none(), "{entry}");

        // Trust only recognizes a hook that runs a binary named `atuin`.
        let renamed = json!({"hooks": {"UserPromptSubmit": [prompt_hooks(COMMAND)]}});
        std::fs::write(dir.path().join("hooks.json"), renamed.to_string()).unwrap();
        hook_trust::trust(dir.path(), "codex", hook_trust::config(dir.path()).await.unwrap())
            .await
            .unwrap();
        let keys = trusted_keys(&dir);
        assert_eq!(keys.len(), 1, "{keys:?}");
        assert!(keys[0].ends_with(":user_prompt_submit:0:0"), "{keys:?}");
    }

    /// The user's prompt hook and its trust stay, and Atuin's prompt hook and its trust go.
    #[rstest]
    #[tokio::test]
    async fn uninstalling_the_prompt_hook_keeps_user_hooks_and_trust(
        home: (tempfile::TempDir, MockEnv),
    ) {
        let (dir, _env) = home;
        let theirs = prompt_hooks("notify");
        seed_hooks(&dir, &theirs).await;
        assert_eq!(trusted_keys(&dir).len(), 2);

        let first = Codex.uninstall_prompt_hook().await.unwrap();
        let second = Codex.uninstall_prompt_hook().await.unwrap();

        assert_eq!((first, second), (true, false));
        assert_eq!(read_json(&dir)["hooks"]["UserPromptSubmit"], json!([theirs]));
        let keys = trusted_keys(&dir);
        assert_eq!(keys.len(), 1, "{keys:?}");
        assert!(keys[0].ends_with(":user_prompt_submit:0:0"), "{keys:?}");
    }

    /// Uninstalling all hooks forgets the trust of the prompt hook as well.
    #[rstest]
    #[tokio::test]
    async fn uninstalling_the_hooks_forgets_the_prompt_hooks_trust(
        home: (tempfile::TempDir, MockEnv),
    ) {
        let (dir, _env) = home;
        seed_hooks(&dir, &prompt_hooks("notify")).await;
        assert_eq!(trusted_keys(&dir).len(), 2);

        assert!(Codex.uninstall_hooks().await.unwrap());

        assert_eq!(trusted_keys(&dir).len(), 1);
        assert_eq!(read_json(&dir)["hooks"], json!({"UserPromptSubmit": [prompt_hooks("notify")]}));
    }

    /// A Codex without Atuin's prompt hook has nothing to take out, even when its `config.toml`
    /// isn't TOML.
    #[rstest]
    #[case::no_hooks_json(None)]
    #[case::only_their_hooks(Some(json!({"hooks": {"UserPromptSubmit": [prompt_hooks("notify")]}})))]
    #[tokio::test]
    async fn uninstalling_a_missing_prompt_hook_leaves_a_broken_config_alone(
        home: (tempfile::TempDir, MockEnv),
        #[case] hooks: Option<Value>,
    ) {
        let (dir, _env) = home;
        std::fs::write(dir.path().join("config.toml"), "not = = toml").unwrap();
        if let Some(hooks) = hooks {
            std::fs::write(dir.path().join("hooks.json"), hooks.to_string()).unwrap();
        }

        assert!(!Codex.uninstall_prompt_hook().await.unwrap());
    }
}
