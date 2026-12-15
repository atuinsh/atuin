//! Trusting the hooks atuin installs for Codex. Since 0.160 Codex runs a hook from `hooks.json`
//! only once the user has trusted it: in its `config.toml`, under `[hooks.state."<key>"]`, a
//! `trusted_hash` of the hook as it was trusted, so a hook changed since runs no more. The user
//! asked for atuin's hooks by installing them, so atuin records them as trusted, each as it
//! installed it.
//!
//! The key is where the hook is: `<Codex home>/hooks.json:<event>:<group>:<handler>`, the home's
//! path with its symlinks resolved but not `hooks.json`'s own (as codex 0.160.1 keys them).

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use toml_edit::{DocumentMut, Item, Table, TableLike};

use crate::harnesstools::InstallHookError;
use crate::harnesstools::json_hooks::invokes_atuin_hook;
use crate::path::{AbsPathBuf, PathBufExt as _};

/// The events Codex runs atuin's hooks for, as `hooks.json` and the trust key name them.
const EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session_start"),
    ("UserPromptSubmit", "user_prompt_submit"),
    ("PreToolUse", "pre_tool_use"),
    ("PostToolUse", "post_tool_use"),
    ("Stop", "stop"),
];

/// Codex's `config.toml`, read before anything is installed, so a config atuin can't record
/// trust in leaves nothing half done.
pub(super) struct Config {
    path: PathBuf,
    doc: DocumentMut,
}

const MALFORMED: InstallHookError =
    InstallHookError::Malformed("`hooks.state` in Codex's config.toml is not a table");

/// The `config.toml` of Codex home `home` (empty where there is none yet), refused where it
/// isn't TOML or holds a `hooks.state` that isn't a table.
pub(super) async fn config(home: &Path) -> Result<Config, InstallHookError> {
    let path = home.join("config.toml");
    let text = match tokio::fs::read_to_string(&path).await {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err.into()),
    };
    let mut doc: DocumentMut =
        text.parse().map_err(|_| InstallHookError::Malformed("Codex's config.toml is not TOML"))?;
    state(&mut doc)?;
    Ok(Config { path, doc })
}

/// The `hooks.state` table of `doc`, made where there is none (inline or not, as it is).
fn state(doc: &mut DocumentMut) -> Result<&mut dyn TableLike, InstallHookError> {
    doc.entry("hooks")
        .or_insert_with(implicit)
        .as_table_like_mut()
        .and_then(|hooks| hooks.entry("state").or_insert_with(implicit).as_table_like_mut())
        .ok_or(MALFORMED)
}

/// The `hooks.json` of Codex home `home`, null where there is none.
pub(super) async fn read_hooks(home: &Path) -> Result<Value, InstallHookError> {
    match tokio::fs::read_to_string(home.join("hooks.json")).await {
        Ok(text) => Ok(serde_json::from_str(&text)?),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
        Err(err) => Err(err.into()),
    }
}

/// Brings the trust in `config` in line with Atuin's hooks in `home/hooks.json`.
///
/// Each hook that runs `atuin hook <harness>` gets trusted where it is. `before` is the
/// `hooks.json` from before Atuin changed it. Each of Atuin's hooks in `before` loses its trust if
/// its place doesn't hold one of Atuin's hooks now.
///
/// Codex keys trust by where a hook is, so a user's hook after one of Atuin's that came out moves
/// up and needs trusting again. Atuin adds its own hooks last, so that's rare.
pub(super) async fn sync(
    home: &Path,
    harness: &str,
    mut config: Config,
    before: &Value,
) -> Result<(), InstallHookError> {
    let now = read_hooks(home).await?;
    let (old, new) = (atuin_hooks(before, harness), atuin_hooks(&now, harness));
    if old.is_empty() && new.is_empty() {
        return Ok(());
    }
    let hooks_path =
        AbsPathBuf::canonicalize_async(home).await?.into_path_buf().joined("hooks.json");
    let state = state(&mut config.doc)?;
    let mut changed = false;
    for gone in old.iter().filter(|old| !new.iter().any(|new| new.is_at(old))) {
        changed |= state.remove(&gone.key(&hooks_path)).is_some();
    }
    for hook in new {
        let entry = state
            .entry(&hook.key(&hooks_path))
            .or_insert_with(|| Item::Table(Table::new()))
            .as_table_like_mut()
            .ok_or(InstallHookError::Malformed("a hook's state in Codex's config.toml"))?;
        if entry.get("trusted_hash").and_then(Item::as_str) != Some(hook.hash.as_str()) {
            entry.insert("trusted_hash", toml_edit::value(hook.hash));
            changed = true;
        }
    }
    if changed {
        tokio::fs::write(&config.path, config.doc.to_string()).await?;
    }
    Ok(())
}

fn implicit() -> Item {
    let mut table = Table::new();
    table.set_implicit(true);
    Item::Table(table)
}

/// A hook running `atuin hook <harness>` in a `hooks.json`, as Atuin installs it: a command alone.
struct AtuinHook {
    /// The hook's event, as the trust key names it.
    event: &'static str,
    /// The hook's group in the event.
    group: usize,
    /// The hook's place in its group.
    handler: usize,
    /// The hash that Codex trusts the hook by.
    hash: String,
}

impl AtuinHook {
    /// The key of the hook's trust, where `hooks_path` is the path of `hooks.json` in Codex's real
    /// home.
    fn key(&self, hooks_path: &Path) -> String {
        format!("{}:{}:{}:{}", hooks_path.display(), self.event, self.group, self.handler)
    }

    fn is_at(&self, other: &Self) -> bool {
        (self.event, self.group, self.handler) == (other.event, other.group, other.handler)
    }
}

/// The hooks running `atuin hook <harness>` in the `hooks.json` `hooks`.
fn atuin_hooks(hooks: &Value, harness: &str) -> Vec<AtuinHook> {
    let mut found = Vec::new();
    for (event, key) in EVENTS {
        let Some(groups) = hooks["hooks"][event].as_array() else {
            continue;
        };
        for (group_at, group) in groups.iter().enumerate() {
            let Some(handlers) = group["hooks"].as_array() else {
                continue;
            };
            for (handler_at, handler) in handlers.iter().enumerate() {
                let Some(command) = handler["command"].as_str() else {
                    continue;
                };
                let installed = *handler == json!({"type": "command", "command": command});
                if installed && invokes_atuin_hook(command, harness) {
                    found.push(AtuinHook {
                        event: key,
                        group: group_at,
                        handler: handler_at,
                        hash: hash(key, &group["matcher"], command),
                    });
                }
            }
        }
    }
    found
}

/// What Codex trusts a hook by: the SHA-256 of the JSON of its event, optional matcher, and
/// handler (its defaults filled in), keys sorted. Events without a matcher (`UserPromptSubmit`,
/// `Stop`) omit `"matcher"` from the hashed object, matching Codex >= 0.160.
fn hash(event: &str, matcher: &Value, command: &str) -> String {
    let mut hook = serde_json::Map::new();
    hook.insert("event_name".to_owned(), json!(event));
    hook.insert(
        "hooks".to_owned(),
        json!([{"async": false, "command": command, "timeout": 600, "type": "command"}]),
    );
    if !matcher.is_null() {
        hook.insert("matcher".to_owned(), matcher.clone());
    }
    format!("sha256:{:x}", Sha256::digest(Value::Object(hook).to_string()))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    const COMMAND: &str = "/opt/atuin/bin/atuin hook codex";

    /// The hashes codex 0.160.1 itself gave these hooks, as its app server's `hooks/list`
    /// reported them for a `hooks.json` holding them (`currentHash`): of the command a dev build
    /// installed, and of [`COMMAND`].
    #[rstest]
    #[case::pre_dev(
        "pre_tool_use",
        "/home/ellie/src/mono/.claude/worktrees/agent-a6cdedcfcffbcf53a/atuin/target/debug/atuin \
         hook codex",
        "sha256:5c43193105a163fcd3fed7f209bb1b1169cece43716091bc6dac24d2a7a059ab"
    )]
    #[case::post_dev(
        "post_tool_use",
        "/home/ellie/src/mono/.claude/worktrees/agent-a6cdedcfcffbcf53a/atuin/target/debug/atuin \
         hook codex",
        "sha256:3621fd71768b67a9c87d2732c34f77bd5403afb7f27226388dced73e52c18c78"
    )]
    #[case::pre(
        "pre_tool_use",
        COMMAND,
        "sha256:3b981b43c4878ddcca45ed5c03b71b76508a73e7c8492cdb3266c0867adade82"
    )]
    #[case::post(
        "post_tool_use",
        COMMAND,
        "sha256:274cc2128367ee69da364e7677ebe7489cc8f29de94635225f2e40735e09e642"
    )]
    fn hashes_are_codexs(#[case] event: &str, #[case] command: &str, #[case] expected: &str) {
        assert_eq!(hash(event, &json!("^Bash$"), command), expected);
    }

    /// The hash of a hook without a matcher is the one that Codex records.
    #[rstest]
    fn matcherless_hashes_are_codexs() {
        assert_eq!(
            hash("user_prompt_submit", &Value::Null, COMMAND),
            "sha256:e77fc673550ea474feaadc440987319d92c6160b0fcdead434f300bb3f983787"
        );
    }

    /// The keys and hashes of the trust that `home/config.toml` records. A config without a
    /// `hooks.state` table records none.
    fn trusted(home: &Path) -> Vec<(String, String)> {
        let text = std::fs::read_to_string(home.join("config.toml")).unwrap();
        let config: toml_edit::DocumentMut = text.parse().unwrap();
        let state = config.get("hooks").and_then(|hooks| hooks.get("state"));
        let Some(state) = state.and_then(Item::as_table_like) else {
            return Vec::new();
        };
        state
            .iter()
            .map(|(key, hook)| (key.to_owned(), hook["trusted_hash"].as_str().unwrap().to_owned()))
            .collect()
    }

    /// The path of `hooks.json` in the trust keys of Codex home `home`.
    fn hooks_path(home: &Path) -> PathBuf {
        AbsPathBuf::canonicalize(home).unwrap().into_path_buf().joined("hooks.json")
    }

    fn write_hooks(home: &Path, hooks: &Value) {
        std::fs::write(home.join("hooks.json"), hooks.to_string()).unwrap();
    }

    #[rstest]
    #[tokio::test]
    async fn trusts_and_forgets_matcherless_user_prompt_and_stop_hooks() {
        let home = tempfile::tempdir().unwrap();
        let hooks = json!({
            "hooks": {
                "SessionStart": [{"matcher": ".*", "hooks": [{"type": "command", "command": COMMAND}]}],
                "UserPromptSubmit": [{"hooks": [{"type": "command", "command": COMMAND}]}],
                "Stop": [{"hooks": [{"type": "command", "command": COMMAND}]}],
            }
        });
        write_hooks(home.path(), &hooks);

        sync(home.path(), "codex", config(home.path()).await.unwrap(), &Value::Null).await.unwrap();

        let path = hooks_path(home.path());
        pretty_assertions::assert_eq!(trusted(home.path()), [
            (
                format!("{}:session_start:0:0", path.display()),
                hash("session_start", &json!(".*"), COMMAND)
            ),
            (
                format!("{}:user_prompt_submit:0:0", path.display()),
                hash("user_prompt_submit", &Value::Null, COMMAND)
            ),
            (format!("{}:stop:0:0", path.display()), hash("stop", &Value::Null, COMMAND)),
        ]);

        write_hooks(home.path(), &json!({"hooks": {}}));
        sync(home.path(), "codex", config(home.path()).await.unwrap(), &hooks).await.unwrap();
        assert!(trusted(home.path()).is_empty());
    }

    fn installed() -> Value {
        json!({"matcher": "^Bash$", "hooks": [{"type": "command", "command": COMMAND}]})
    }

    /// Taking Atuin's hooks out forgets their trust, and only theirs.
    #[rstest]
    #[tokio::test]
    async fn atuins_hooks_alone_lose_their_trust() {
        let home = tempfile::tempdir().unwrap();
        let theirs = json!({"matcher": "", "hooks": [{"type": "command", "command": "echo hi"}]});
        let hooks =
            json!({"hooks": {"PreToolUse": [theirs, installed()], "PostToolUse": [installed()]}});
        write_hooks(home.path(), &hooks);
        let their_key = format!("{}:pre_tool_use:0:0", hooks_path(home.path()).display());
        // A literal key, as a Windows path's backslashes would be escapes in a quoted one.
        let before = format!("[hooks.state.'{their_key}']\ntrusted_hash = \"sha256:theirs\"\n");
        std::fs::write(home.path().join("config.toml"), before).unwrap();
        let config_of = || config(home.path());
        sync(home.path(), "codex", config_of().await.unwrap(), &Value::Null).await.unwrap();

        let theirs_alone = json!({"hooks": {"PreToolUse": [theirs]}});
        write_hooks(home.path(), &theirs_alone);
        sync(home.path(), "codex", config_of().await.unwrap(), &hooks).await.unwrap();

        assert_eq!(trusted(home.path()), [(their_key, "sha256:theirs".to_owned())]);
    }

    /// The trust of a hook of Atuin's that stays where it is stays, as the hooks around it come
    /// out.
    #[rstest]
    #[tokio::test]
    async fn the_hooks_that_stay_keep_their_trust() {
        let home = tempfile::tempdir().unwrap();
        let prompt = json!({"hooks": [{"type": "command", "command": COMMAND}]});
        let hooks = json!({"hooks": {"PreToolUse": [installed()], "UserPromptSubmit": [prompt]}});
        write_hooks(home.path(), &hooks);
        let config_of = || config(home.path());
        sync(home.path(), "codex", config_of().await.unwrap(), &Value::Null).await.unwrap();

        write_hooks(home.path(), &json!({"hooks": {"UserPromptSubmit": [prompt]}}));
        sync(home.path(), "codex", config_of().await.unwrap(), &hooks).await.unwrap();

        let key = format!("{}:user_prompt_submit:0:0", hooks_path(home.path()).display());
        assert_eq!(trusted(home.path()), [(
            key,
            hash("user_prompt_submit", &Value::Null, COMMAND)
        )]);
    }

    /// Atuin's hooks are trusted where they are, beside the user's, which are left untrusted;
    /// done again, nothing changes. A `hooks` table written inline is written to as it is.
    #[rstest]
    #[case::tables("model = \"o3\"\n")]
    #[case::inline("model = \"o3\"\nhooks = { state = {} }\n")]
    #[tokio::test]
    async fn atuins_hooks_are_trusted_where_they_are(#[case] before: &str) {
        let home = tempfile::tempdir().unwrap();
        let theirs = json!({"matcher": "", "hooks": [{"type": "command", "command": "echo hi"}]});
        let hooks = json!({"hooks": {
            "PreToolUse": [theirs, installed()],
            "PostToolUse": [installed()],
            "PostToolUseFailure": [installed()],
        }});
        write_hooks(home.path(), &hooks);
        let config_path = home.path().join("config.toml");
        std::fs::write(&config_path, before).unwrap();

        let config_of = || config(home.path());
        sync(home.path(), "codex", config_of().await.unwrap(), &Value::Null).await.unwrap();
        let text = std::fs::read_to_string(&config_path).unwrap();
        sync(home.path(), "codex", config_of().await.unwrap(), &hooks).await.unwrap();
        assert_eq!(std::fs::read_to_string(&config_path).unwrap(), text);

        let path = hooks_path(home.path());
        pretty_assertions::assert_eq!(trusted(home.path()), [
            (
                format!("{}:pre_tool_use:1:0", path.display()),
                hash("pre_tool_use", &json!("^Bash$"), COMMAND)
            ),
            (
                format!("{}:post_tool_use:0:0", path.display()),
                hash("post_tool_use", &json!("^Bash$"), COMMAND)
            ),
        ]);
        assert!(text.starts_with(before.lines().next().unwrap()), "{text}");
    }

    /// Codex keys a hook by its home's real path, `hooks.json` itself as it is named there, even
    /// where that is a link (a dotfiles checkout's).
    #[cfg(unix)]
    #[rstest]
    #[tokio::test]
    async fn the_key_names_hooks_json_in_codexs_real_home() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, dir.path().join("home")).unwrap();
        let home = dir.path().join("home");
        let hooks = json!({"hooks": {"PreToolUse": [installed()]}});
        std::fs::write(dir.path().join("dotfiles.json"), hooks.to_string()).unwrap();
        std::os::unix::fs::symlink(dir.path().join("dotfiles.json"), real.join("hooks.json"))
            .unwrap();

        sync(&home, "codex", config(&home).await.unwrap(), &Value::Null).await.unwrap();
        let text = std::fs::read_to_string(real.join("config.toml")).unwrap();
        let real = AbsPathBuf::canonicalize(&real).unwrap();
        assert!(text.contains(&format!("{}:pre_tool_use:0:0", real.join("hooks.json").display())));
    }

    /// A config whose `hooks.state` isn't a table is refused before anything is written.
    #[rstest]
    #[case::not_toml("model = ")]
    #[case::state_not_a_table("hooks = { state = 1 }\n")]
    #[tokio::test]
    async fn a_config_trust_cant_be_recorded_in_is_refused(#[case] text: &str) {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"), text).unwrap();
        assert!(matches!(config(home.path()).await, Err(InstallHookError::Malformed(_))));
    }
}
