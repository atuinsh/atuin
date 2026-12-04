//! Shared install logic for harnesses that register Atuin through a Claude-Code-style JSON hook
//! config.
//!
//! TODO(markovejnovic): This is a little bit of legacy slop and should be revisited.

use std::path::Path;

use serde_json::{Map, Value, json};

use super::InstallHookError;

/// The tool events that Atuin records a shell command's start and end from, each under the matcher
/// of the harness's shell tool.
const HOOK_EVENT_TYPES: &[&str] = &["PreToolUse", "PostToolUse", "PostToolUseFailure"];

/// The event for the prompts that the user submits, which Atuin registers only for desktop
/// capture. [`install_prompt_hook`] registers it.
const PROMPT_EVENT_TYPE: &str = "UserPromptSubmit";

/// The event that a harness runs as a session starts, before its first message, which Atuin hears
/// to tell who the session's thread will be shared with before then.
const SESSION_START: &str = "SessionStart";

/// What Atuin's `SessionStart` hook matches: each way a session starts (`startup`, `resume`,
/// `clear`, `compact`), as a regex both Claude Code and Codex take. A matcher at all, rather than
/// none, as Codex hashes the hooks it trusts with their matcher.
const EVERY_START: &str = ".*";

/// Whether Atuin hears of a harness's sessions starting, as well as of its shell commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStarts {
    Heard,
    /// The harness doesn't provide a `SessionStart` event in this shape, or Atuin hasn't checked
    /// whether it does.
    Unheard,
}

/// The events that Atuin hooks, each with the matcher its entry runs under.
fn hooked_events(matcher: &str, starts: SessionStarts) -> Vec<(&'static str, &str)> {
    let tools = HOOK_EVENT_TYPES.iter().map(|event| (*event, matcher));
    let start = (starts == SessionStarts::Heard).then_some((SESSION_START, EVERY_START));
    tools.chain(start).collect()
}

/// The events that [`install`] can register an Atuin hook in, which [`has`] looks through.
fn recording_events() -> impl Iterator<Item = &'static str> {
    HOOK_EVENT_TYPES.iter().copied().chain([SESSION_START])
}

/// Every event that an Atuin hook can sit in, which taking Atuin's hooks out looks through. The
/// prompt hook's event is among them.
fn every_event() -> impl Iterator<Item = &'static str> {
    recording_events().chain([PROMPT_EVENT_TYPE])
}

/// How a hook entry tells the harness to run `atuin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookStyle {
    /// A `command` string, run through the harness's shell.
    Shell,
    /// `exec` and `args`, run directly without a shell. Avoids quoting the executable path, which
    /// PowerShell rejects at the start of a command.
    Exec,
}

/// Merge Atuin's command hooks into a Claude-Code-style JSON hook config at `config_path`, leaving
/// the user's existing keys, values, and ordering intact.
///
/// The hooks run `atuin` by absolute path, since harnesses do not necessarily run them with the
/// user's shell `PATH`. The path is the one that [`launch_path`](crate::atuin_exe::launch_path)
/// gives, which outlasts a package manager's upgrade.
pub async fn install(
    config_path: &Path,
    matcher: &str,
    harness: &str,
    starts: SessionStarts,
) -> Result<(), InstallHookError> {
    let skeleton = Value::Object(Map::new());
    install_in(config_path, matcher, harness, starts, HookStyle::Shell, skeleton).await
}

/// [`install`], into `skeleton` when there is no config at `config_path` yet: what the harness
/// wants around the hooks (Copilot's `"version": 1`).
pub async fn install_in(
    config_path: &Path,
    matcher: &str,
    harness: &str,
    starts: SessionStarts,
    style: HookStyle,
    skeleton: Value,
) -> Result<(), InstallHookError> {
    let hook = hook_entry(crate::atuin_exe::launch_path().await?, harness, style)?;
    edit_hooks(config_path, skeleton, |hooks| {
        add_hook_entries(hooks, &hooked_events(matcher, starts), harness, &hook)
    })
    .await
}

/// Merge Atuin's hook for the prompts that the user submits into the JSON hook config at
/// `config_path`, leaving the other hooks as they are.
///
/// The hook omits a matcher so that it runs for every prompt.
pub async fn install_prompt_hook(
    config_path: &Path,
    harness: &str,
) -> Result<(), InstallHookError> {
    install_prompt_hook_in(config_path, harness, HookStyle::Shell, Value::Object(Map::new())).await
}

/// [`install_prompt_hook`], with the hook in `style` and into `skeleton` when there is no config
/// at `config_path` yet.
pub async fn install_prompt_hook_in(
    config_path: &Path,
    harness: &str,
    style: HookStyle,
    skeleton: Value,
) -> Result<(), InstallHookError> {
    let hook = hook_entry(crate::atuin_exe::launch_path().await?, harness, style)?;
    edit_hooks(config_path, skeleton, |hooks| {
        add_hook_entry(hooks, PROMPT_EVENT_TYPE, json!({"hooks": [hook]}), harness)
    })
    .await
}

/// Applies `edit` to the `hooks` object of the JSON config at `config_path`, or of `skeleton`
/// when there is no config yet, and writes the config back when `edit` says that it changed.
///
/// Returns [`InstallHookError::AlreadyInstalled`] when `edit` says that nothing changed.
async fn edit_hooks(
    config_path: &Path,
    skeleton: Value,
    edit: impl FnOnce(&mut Map<String, Value>) -> Result<bool, InstallHookError>,
) -> Result<(), InstallHookError> {
    if let Some(parent) = config_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let mut root: Value = match tokio::fs::read_to_string(config_path).await {
        Ok(content) => serde_json::from_str(&content)?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => skeleton,
        Err(err) => return Err(err.into()),
    };

    let hooks = root
        .as_object_mut()
        .ok_or(InstallHookError::Malformed("root is not an object"))?
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or(InstallHookError::Malformed("`hooks` is not an object"))?;

    if !edit(hooks)? {
        return Err(InstallHookError::AlreadyInstalled);
    }

    tokio::fs::write(config_path, serde_json::to_string_pretty(&root)?).await?;

    Ok(())
}

/// Replace the Atuin hooks of each of `events` with one `hook` entry under the event's matcher,
/// returning whether `hooks` changed.
///
/// Atuin hooks are removed wherever they sit, so reinstalling after an upgrade or a moved binary
/// never leaves a stale or duplicate hook behind. An entry already as it would be added stays
/// where it is: Codex trusts each hook by where it is, so moving it would move the user's after
/// it and leave them untrusted.
fn add_hook_entries(
    hooks: &mut Map<String, Value>,
    events: &[(&str, &str)],
    harness: &str,
    hook: &Value,
) -> Result<bool, InstallHookError> {
    let mut changed = false;
    for (event_type, matcher) in events {
        let installed = json!({
            "matcher": matcher,
            "hooks": [hook],
        });
        changed |= add_hook_entry(hooks, event_type, installed, harness)?;
    }

    Ok(changed)
}

/// Make `installed` the only entry of `event_type` in `hooks` that runs `atuin hook <harness>`,
/// returning whether `hooks` changed.
fn add_hook_entry(
    hooks: &mut Map<String, Value>,
    event_type: &str,
    installed: Value,
    harness: &str,
) -> Result<bool, InstallHookError> {
    let mut changed = false;
    let entries = hooks
        .entry(event_type)
        .or_insert_with(|| {
            changed = true;
            Value::Array(Vec::new())
        })
        .as_array_mut()
        .ok_or(InstallHookError::Malformed("a hook event is not an array"))?;

    let kept = entries.iter().position(|entry| *entry == installed);
    for (at, entry) in entries.iter_mut().enumerate() {
        if Some(at) == kept {
            continue;
        }
        if let Some(entry_hooks) = entry.get_mut("hooks").and_then(Value::as_array_mut) {
            let before_len = entry_hooks.len();
            entry_hooks.retain(|hook| !hook_invokes_atuin(hook, harness));
            if entry_hooks.len() != before_len {
                changed = true;
            }
        }
    }
    let before_entries = entries.len();
    entries.retain(|entry| {
        entry.get("hooks").and_then(Value::as_array).is_none_or(|hooks| !hooks.is_empty())
    });
    if entries.len() != before_entries {
        changed = true;
    }

    if kept.is_none() {
        entries.push(installed);
        changed = true;
    }
    Ok(changed)
}

/// Build the hook entry that runs `atuin hook <harness>` through `executable`.
fn hook_entry(
    executable: &Path,
    harness: &str,
    style: HookStyle,
) -> Result<Value, InstallHookError> {
    match style {
        HookStyle::Shell => {
            Ok(json!({"type": "command", "command": hook_command(executable, harness)?}))
        }
        HookStyle::Exec => {
            let executable = executable
                .to_str()
                .ok_or_else(|| InstallHookError::NonUtf8Executable(executable.to_owned()))?;
            Ok(json!({"type": "command", "exec": executable, "args": ["hook", harness]}))
        }
    }
}

/// Build the shell command that runs `atuin hook <harness>` through `executable`.
pub(super) fn hook_command(executable: &Path, harness: &str) -> Result<String, InstallHookError> {
    let executable_str = executable
        .to_str()
        .ok_or_else(|| InstallHookError::NonUtf8Executable(executable.to_owned()))?;

    // shlex quotes for POSIX shells, but a Windows harness may run the hook through cmd.exe, which
    // only understands double quotes.
    #[cfg(windows)]
    let command = format!(r#""{executable_str}" hook {harness}"#);

    #[cfg(not(windows))]
    let command = shlex::try_join([executable_str, "hook", harness]).map_err(|source| {
        InstallHookError::UnquotableExecutable {
            path: executable.to_owned(),
            source,
        }
    })?;

    Ok(command)
}

/// Whether the JSON hook config at `config_path` runs `atuin hook <harness>` at any stage that
/// [`install`] writes. A config that holds only the prompt hook counts as one without Atuin's
/// hooks, so that the prompt hook doesn't keep itself installed.
pub async fn has(config_path: &Path, harness: &str) -> Result<bool, InstallHookError> {
    has_in(config_path, harness, recording_events()).await
}

/// Whether the JSON hook config at `config_path` holds Atuin's hook for the prompts that the user
/// submits.
pub async fn has_prompt_hook(config_path: &Path, harness: &str) -> Result<bool, InstallHookError> {
    has_in(config_path, harness, [PROMPT_EVENT_TYPE]).await
}

/// Whether one of `stages` in the JSON hook config at `config_path` holds a hook that runs
/// `atuin hook <harness>`.
async fn has_in(
    config_path: &Path,
    harness: &str,
    stages: impl IntoIterator<Item = &'static str>,
) -> Result<bool, InstallHookError> {
    let Some(root) = read(config_path).await? else {
        return Ok(false);
    };
    let Some(hooks) = root.get("hooks").and_then(Value::as_object) else {
        return Ok(false);
    };
    let ours = this_atuins(harness);
    let runs_atuin = |entry: &Value| {
        let hooks = entry.get("hooks").and_then(Value::as_array);
        hooks.is_some_and(|hooks| hooks.iter().any(|hook| is_atuins(hook, harness, &ours)))
    };
    Ok(stages.into_iter().any(|stage| {
        let entries = hooks.get(stage).and_then(Value::as_array);
        entries.is_some_and(|entries| entries.iter().any(runs_atuin))
    }))
}

/// Take every hook running `atuin hook <harness>` out of the JSON hook config at `config_path`,
/// with the entries and stages that leaves empty, keeping the rest of it as it is. `false` when
/// there were none.
pub async fn uninstall(config_path: &Path, harness: &str) -> Result<bool, InstallHookError> {
    let Some(mut root) = read(config_path).await? else {
        return Ok(false);
    };
    let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut) else {
        return Ok(false);
    };
    if !remove_hook_entries(hooks, harness) {
        return Ok(false);
    }
    tokio::fs::write(config_path, serde_json::to_string_pretty(&root)?).await?;
    Ok(true)
}

/// Take Atuin's hook for the prompts that the user submits out of the JSON hook config at
/// `config_path`, keeping Atuin's other hooks and the rest of the config as they are. Returns
/// `false` when the config didn't hold that hook.
pub async fn uninstall_prompt_hook(
    config_path: &Path,
    harness: &str,
) -> Result<bool, InstallHookError> {
    let Some(mut root) = read(config_path).await? else {
        return Ok(false);
    };
    let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut) else {
        return Ok(false);
    };
    if !remove_from_stages(hooks, [PROMPT_EVENT_TYPE], harness) {
        return Ok(false);
    }
    tokio::fs::write(config_path, serde_json::to_string_pretty(&root)?).await?;
    Ok(true)
}

/// [`uninstall_prompt_hook`] for a config that Atuin made from `skeleton`, which goes once only
/// that's left of it.
pub async fn uninstall_own_prompt_hook(
    config_path: &Path,
    harness: &str,
    skeleton: &Value,
) -> Result<bool, InstallHookError> {
    if !uninstall_prompt_hook(config_path, harness).await? {
        return Ok(false);
    }
    remove_if_only_skeleton(config_path, skeleton).await?;
    Ok(true)
}

/// [`uninstall`] for a config that Atuin made from `skeleton`, which goes once only that's left of
/// it. What another tool merged into it keeps it, and stays.
pub async fn uninstall_own(
    config_path: &Path,
    harness: &str,
    skeleton: &Value,
) -> Result<bool, InstallHookError> {
    if !uninstall(config_path, harness).await? {
        return Ok(false);
    }
    remove_if_only_skeleton(config_path, skeleton).await?;
    Ok(true)
}

/// Removes the config at `config_path` when nothing but `skeleton` is left in it.
async fn remove_if_only_skeleton(
    config_path: &Path,
    skeleton: &Value,
) -> Result<(), InstallHookError> {
    let Some(mut left) = read(config_path).await? else {
        return Ok(());
    };
    if let Some(root) = left.as_object_mut()
        && root.get("hooks").and_then(Value::as_object).is_some_and(Map::is_empty)
    {
        root.remove("hooks");
    }
    if left == *skeleton {
        super::remove_own_file(config_path).await?;
    }
    Ok(())
}

/// The JSON at `path`, `None` when there's no file.
async fn read(path: &Path) -> Result<Option<Value>, InstallHookError> {
    match tokio::fs::read_to_string(path).await {
        Ok(content) => Ok(Some(serde_json::from_str(&content)?)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// Take Atuin's hooks out of each stage of `hooks`. Then remove the entries and stages that the
/// removal leaves empty, and return whether `hooks` changed.
fn remove_hook_entries(hooks: &mut Map<String, Value>, harness: &str) -> bool {
    remove_from_stages(hooks, every_event(), harness)
}

/// Take Atuin's hooks out of `stages` of `hooks`. Then remove the entries and stages that the
/// removal leaves empty, and return whether `hooks` changed.
fn remove_from_stages<'a>(
    hooks: &mut Map<String, Value>,
    stages: impl IntoIterator<Item = &'a str>,
    harness: &str,
) -> bool {
    let mut changed = false;
    let ours = this_atuins(harness);
    for stage in stages {
        let Some(entries) = hooks.get_mut(stage).and_then(Value::as_array_mut) else {
            continue;
        };
        let had_some = !entries.is_empty();
        for entry in entries.iter_mut() {
            if let Some(entry_hooks) = entry.get_mut("hooks").and_then(Value::as_array_mut) {
                let before_len = entry_hooks.len();
                entry_hooks.retain(|hook| !is_atuins(hook, harness, &ours));
                if entry_hooks.len() != before_len {
                    changed = true;
                }
            }
        }
        let before_entries = entries.len();
        entries.retain(|entry| {
            entry.get("hooks").and_then(Value::as_array).is_none_or(|hooks| !hooks.is_empty())
        });
        if entries.len() != before_entries {
            changed = true;
        }
        if had_some && entries.is_empty() {
            hooks.remove(stage);
            changed = true;
        }
    }
    changed
}

/// The hook entries that this `atuin` writes for `harness`, in each style.
///
/// Install writes [`crate::atuin_exe::launch_path`], which is either the running executable or an
/// `atuin` on `PATH`. [`is_atuins`] already matches an executable named `atuin`, so the running
/// executable is the only one to list. Using it also saves `launch_path`'s probes.
fn this_atuins(harness: &str) -> Vec<Value> {
    let Ok(exe) = crate::os::process::current_exe() else {
        return Vec::new();
    };
    let styles = [HookStyle::Shell, HookStyle::Exec];
    styles.into_iter().filter_map(|style| hook_entry(&exe, harness, style).ok()).collect()
}

/// Whether `hook` runs `atuin hook <harness>`: an executable named `atuin`, or this one, regardless
/// of what it is called, as one of `ours`.
fn is_atuins(hook: &Value, harness: &str, ours: &[Value]) -> bool {
    hook_invokes_atuin(hook, harness) || ours.contains(hook)
}

/// Whether `config_path` already registers `atuin hook <harness>` across every tool event, so an
/// inherited hook from another harness can defer to it without losing commands when the native
/// hook has not been installed.
#[must_use]
pub fn has_installed(config_path: &Path, harness: &str) -> bool {
    let Ok(content) = std::fs::read_to_string(config_path) else {
        return false;
    };
    let Ok(root) = serde_json::from_str::<Value>(&content) else {
        return false;
    };
    let Some(hooks) = root.get("hooks").and_then(Value::as_object) else {
        return false;
    };
    let self_cmd = std::env::current_exe().ok().and_then(|exe| hook_command(&exe, harness).ok());
    HOOK_EVENT_TYPES.iter().all(|stage| {
        hooks.get(*stage).and_then(Value::as_array).is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry.get("hooks").and_then(Value::as_array).is_some_and(|cmds| {
                    cmds.iter().any(|cmd| {
                        cmd.get("command").and_then(Value::as_str).is_some_and(|command| {
                            invokes_atuin_hook(command, harness)
                                || self_cmd.as_deref() == Some(command)
                        })
                    })
                })
            })
        })
    })
}

/// Whether `command` runs `atuin hook <harness>`, through any path to the `atuin` executable.
pub fn invokes_atuin_hook(command: &str, harness: &str) -> bool {
    let Some(parts) = shlex::split(command) else {
        return false;
    };

    is_atuin_hook_argv(parts.iter().map(String::as_str), harness)
}

/// Whether the hook entry runs `atuin hook <harness>`, as a `command` string or as `exec` and
/// `args`.
fn hook_invokes_atuin(hook: &Value, harness: &str) -> bool {
    if let Some(command) = hook.get("command").and_then(Value::as_str) {
        return invokes_atuin_hook(command, harness);
    }

    let Some(executable) = hook.get("exec").and_then(Value::as_str) else {
        return false;
    };
    let args = hook.get("args").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let mut argv = vec![Some(executable)];
    argv.extend(args.iter().map(Value::as_str));

    argv.into_iter()
        .collect::<Option<Vec<_>>>()
        .is_some_and(|argv| is_atuin_hook_argv(argv, harness))
}

fn is_atuin_hook_argv<'a>(argv: impl IntoIterator<Item = &'a str>, harness: &str) -> bool {
    let argv: Vec<_> = argv.into_iter().collect();
    let [executable, "hook", name] = argv.as_slice() else {
        return false;
    };

    *name == harness
        && executable.rsplit(['/', '\\']).next().is_some_and(|name| {
            name.eq_ignore_ascii_case("atuin") || name.eq_ignore_ascii_case("atuin.exe")
        })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;

    /// A config that Atuin made goes with its hooks, unless something else was put in it, which
    /// stays.
    #[rstest]
    #[case::alone(json!({}), None)]
    #[case::beside_theirs(
        json!({"hooks": {"preToolUse": [{"matcher": "x", "hooks": [{"type": "command", "command": "printf keep-me"}]}]}}),
        Some(json!({"version": 1, "hooks": {"preToolUse": [{"matcher": "x", "hooks": [{"type": "command", "command": "printf keep-me"}]}]}})),
    )]
    #[case::beside_a_setting(
        json!({"disableAllHooks": false}),
        Some(json!({"version": 1, "disableAllHooks": false, "hooks": {}})),
    )]
    #[tokio::test]
    async fn own_config_goes_only_with_nothing_else_in_it(
        #[case] theirs: Value,
        #[case] left: Option<Value>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("atuin.json");
        let skeleton = json!({"version": 1});
        let mut config = skeleton.clone();
        config.as_object_mut().unwrap().extend(theirs.as_object().unwrap().clone());
        std::fs::write(&path, config.to_string()).unwrap();
        install_in(
            &path,
            "^Bash$",
            "copilot",
            SessionStarts::Unheard,
            HookStyle::Exec,
            skeleton.clone(),
        )
        .await
        .unwrap();

        assert!(uninstall_own(&path, "copilot", &skeleton).await.unwrap());
        let read = std::fs::read_to_string(&path).ok();
        assert_eq!(read.map(|read| serde_json::from_str::<Value>(&read).unwrap()), left);
        assert!(!uninstall_own(&path, "copilot", &skeleton).await.unwrap());
    }

    /// The prompt hook alone doesn't count as Atuin's hooks, and with the recording hooks the
    /// config has them.
    #[rstest]
    #[case::prompt_alone(&["UserPromptSubmit"], false)]
    #[case::prompt_and_recording(&["UserPromptSubmit", "PreToolUse"], true)]
    #[case::recording_alone(&["PreToolUse"], true)]
    #[case::session_start(&["SessionStart"], true)]
    #[tokio::test]
    async fn has_ignores_the_prompt_hook(#[case] stages: &[&str], #[case] expected: bool) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let atuin = json!({"type": "command", "command": "/opt/atuin/bin/atuin hook claude-code"});
        let hooks: Map<String, Value> =
            stages.iter().map(|&stage| (stage.to_owned(), json!([{"hooks": [atuin]}]))).collect();
        std::fs::write(&path, json!({"hooks": hooks}).to_string()).unwrap();

        assert_eq!(has(&path, "claude-code").await.unwrap(), expected);
    }

    /// Taken out, Atuin's hooks leave the user's behind, and drop the stages that they were alone
    /// in.
    #[rstest]
    #[tokio::test]
    async fn uninstall_leaves_the_users_hooks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let atuin = json!({"type": "command", "command": "/opt/atuin/bin/atuin hook claude-code"});
        let theirs = json!({"type": "command", "command": "printf keep-me"});
        let config = json!({
            "model": "opus",
            "hooks": {
                "PreToolUse": [{"matcher": "Bash", "hooks": [atuin, theirs]}],
                "PostToolUse": [{"matcher": "^Bash$", "hooks": [atuin]}],
            },
        });
        std::fs::write(&path, config.to_string()).unwrap();

        assert!(has(&path, "claude-code").await.unwrap());
        assert!(!has(&path, "codex").await.unwrap());
        assert!(uninstall(&path, "claude-code").await.unwrap());

        let left: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let theirs_alone = json!([{"matcher": "Bash", "hooks": [theirs]}]);
        assert_eq!(left, json!({"model": "opus", "hooks": {"PreToolUse": theirs_alone}}));
        assert!(!has(&path, "claude-code").await.unwrap());
        assert!(!uninstall(&path, "claude-code").await.unwrap());
    }

    /// Taking Atuin's hooks out also takes desktop capture's prompt hook out, and leaves the
    /// user's prompt hooks behind.
    #[rstest]
    #[tokio::test]
    async fn uninstall_takes_the_prompt_hook_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let atuin = json!({"type": "command", "command": "/opt/atuin/bin/atuin hook claude-code"});
        let theirs = json!({"type": "command", "command": "printf keep-me"});
        let config = json!({
            "hooks": {
                "PreToolUse": [{"matcher": "^Bash$", "hooks": [atuin]}],
                "UserPromptSubmit": [{"hooks": [atuin]}, {"hooks": [theirs]}],
            },
        });
        std::fs::write(&path, config.to_string()).unwrap();

        assert!(uninstall(&path, "claude-code").await.unwrap());

        let left: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(left, json!({"hooks": {"UserPromptSubmit": [{"hooks": [theirs]}]}}));
    }

    #[rstest]
    #[tokio::test]
    async fn no_config_has_no_hooks_to_take_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert!(!has(&path, "claude-code").await.unwrap());
        assert!(!uninstall(&path, "claude-code").await.unwrap());
    }

    /// What this `atuin` installs is found and taken out, regardless of what its executable is
    /// called.
    #[rstest]
    #[tokio::test]
    async fn the_hooks_this_atuin_installs_come_out(
        #[values(HookStyle::Shell, HookStyle::Exec)] style: HookStyle,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hooks.json");
        install_in(&path, "^Bash$", "grok", SessionStarts::Unheard, style, json!({}))
            .await
            .unwrap();

        assert!(has(&path, "grok").await.unwrap());
        assert!(uninstall(&path, "grok").await.unwrap());
        assert!(!has(&path, "grok").await.unwrap());
    }

    #[rstest]
    fn add_hook_entries_replaces_legacy_commands_without_duplicates() {
        let command = "/opt/atuin/bin/atuin hook claude-code";
        let hook = json!({"type": "command", "command": command});
        let mut hooks = json!({
            "PreToolUse": [{
                "matcher": "Bash",
                "hooks": [
                    {"type": "command", "command": "\"$HOME/.atuin/bin/atuin\" hook claude-code"},
                    {"type": "command", "command": "printf keep-me"},
                ],
            }, {
                "matcher": "^Bash$",
                "hooks": [{"type": "command", "command": "atuin hook claude-code"}],
            }, {
                "matcher": "^Bash$",
                "hooks": [{"type": "command", "command": "atuin hook codex"}],
            }],
        });
        let hooks_map = hooks.as_object_mut().unwrap();

        assert!(
            add_hook_entries(
                hooks_map,
                &hooked_events("^Bash$", SessionStarts::Unheard),
                "claude-code",
                &hook
            )
            .unwrap()
        );
        assert!(
            !add_hook_entries(
                hooks_map,
                &hooked_events("^Bash$", SessionStarts::Unheard),
                "claude-code",
                &hook
            )
            .unwrap()
        );

        let installed = json!({
            "matcher": "^Bash$",
            "hooks": [{"type": "command", "command": command}],
        });
        assert_eq!(
            hooks,
            json!({
                "PreToolUse": [{
                    "matcher": "Bash",
                    "hooks": [{"type": "command", "command": "printf keep-me"}],
                }, {
                    "matcher": "^Bash$",
                    "hooks": [{"type": "command", "command": "atuin hook codex"}],
                }, installed],
                "PostToolUse": [installed],
                "PostToolUseFailure": [installed],
            })
        );
    }

    /// A harness that hears sessions start gets Atuin's hook for each way one starts, beside its
    /// tool hooks, and loses it with them.
    #[rstest]
    #[tokio::test]
    async fn session_starts_are_hooked_where_heard_and_taken_out_with_the_rest() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("settings.json");
        let hook = json!({"type": "command", "command": "/opt/atuin/bin/atuin hook claude-code"});
        let mut hooks = Map::new();
        let events = hooked_events("^Bash$", SessionStarts::Heard);
        assert!(add_hook_entries(&mut hooks, &events, "claude-code", &hook).unwrap());

        let start = json!({"matcher": ".*", "hooks": [hook]});
        assert_eq!(hooks.get("SessionStart"), Some(&json!([start])));

        tokio::fs::write(&path, json!({"hooks": hooks}).to_string()).await.unwrap();
        assert!(has(&path, "claude-code").await.unwrap());
        assert!(uninstall(&path, "claude-code").await.unwrap());
        let left: Value =
            serde_json::from_str(&tokio::fs::read_to_string(&path).await.unwrap()).unwrap();
        assert_eq!(left, json!({"hooks": {}}));
    }

    /// Installed again, Atuin's entry stays where it is, ahead of the user's added since.
    #[rstest]
    fn add_hook_entries_keeps_an_installed_entry_in_place() {
        let command = "/opt/atuin/bin/atuin hook codex";
        let hook = json!({"type": "command", "command": command});
        let installed = json!({
            "matcher": "^Bash$",
            "hooks": [{"type": "command", "command": command}],
        });
        let theirs = json!({"matcher": "", "hooks": [{"type": "command", "command": "echo hi"}]});
        let stale = json!({"matcher": "^Bash$", "hooks": [{"type": "command", "command": "atuin hook codex"}]});
        let mut hooks = json!({
            "PreToolUse": [installed, theirs],
            "PostToolUse": [stale, installed, theirs],
            "PostToolUseFailure": [installed],
        });

        assert!(
            add_hook_entries(
                hooks.as_object_mut().unwrap(),
                &hooked_events("^Bash$", SessionStarts::Unheard),
                "codex",
                &hook
            )
            .unwrap()
        );
        assert_eq!(
            hooks,
            json!({
                "PreToolUse": [installed, theirs],
                "PostToolUse": [installed, theirs],
                "PostToolUseFailure": [installed],
            })
        );
    }

    /// Reinstalling Copilot's hook as `exec` replaces the quoted `command` that PowerShell rejects.
    #[rstest]
    fn add_hook_entries_replaces_a_command_with_exec() {
        let stale = json!({
            "matcher": "^Bash$",
            "hooks": [{"type": "command", "command": r#""C:\Users\me\atuin.exe" hook copilot"#}],
        });
        let hook =
            hook_entry(Path::new(r"C:\Users\me\atuin.exe"), "copilot", HookStyle::Exec).unwrap();
        let installed = json!({"matcher": "^Bash$", "hooks": [hook]});
        let mut hooks = json!({"PreToolUse": [stale]});
        let hooks_map = hooks.as_object_mut().unwrap();

        assert!(
            add_hook_entries(
                hooks_map,
                &hooked_events("^Bash$", SessionStarts::Unheard),
                "copilot",
                &hook
            )
            .unwrap()
        );
        assert!(
            !add_hook_entries(
                hooks_map,
                &hooked_events("^Bash$", SessionStarts::Unheard),
                "copilot",
                &hook
            )
            .unwrap()
        );

        assert_eq!(hooks["PreToolUse"], json!([installed]));
    }

    #[rstest]
    fn exec_hook_entry_runs_the_executable_without_a_shell() {
        let hook =
            hook_entry(Path::new(r"C:\Program Files\Atuin\atuin.exe"), "copilot", HookStyle::Exec)
                .unwrap();

        assert_eq!(
            hook,
            json!({
                "type": "command",
                "exec": r"C:\Program Files\Atuin\atuin.exe",
                "args": ["hook", "copilot"],
            })
        );
        assert!(hook_invokes_atuin(&hook, "copilot"));
        assert!(!hook_invokes_atuin(&hook, "codex"));
    }

    #[cfg(not(windows))]
    #[rstest]
    #[case::plain("/opt/atuin/bin/atuin", "/opt/atuin/bin/atuin hook codex")]
    #[case::apostrophe("/opt/Atuin's bin/atuin", r#""/opt/Atuin's bin/atuin" hook codex"#)]
    #[case::metacharacters(r#"/opt/"q"/$HOME/atuin"#, r#"'/opt/"q"/$HOME/atuin' hook codex"#)]
    fn hook_command_quotes_posix_executable_paths(
        #[case] executable: &str,
        #[case] expected: &str,
    ) {
        let command = hook_command(Path::new(executable), "codex").unwrap();

        assert_eq!(command, expected);
        assert!(invokes_atuin_hook(&command, "codex"));
    }

    #[cfg(windows)]
    #[rstest]
    fn hook_command_quotes_windows_executable_paths() {
        let command =
            hook_command(Path::new(r"C:\Program Files\Atuin\atuin.exe"), "codex").unwrap();

        assert_eq!(command, r#""C:\Program Files\Atuin\atuin.exe" hook codex"#);
        assert!(invokes_atuin_hook(&command, "codex"));
    }

    /// A prompt hook installed into a missing config starts from the caller's skeleton, which
    /// Copilot needs because it rejects a file without a valid `version`.
    #[rstest]
    #[tokio::test]
    async fn prompt_hook_keeps_version_skeleton() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("atuin.json");

        install_prompt_hook_in(&path, "copilot", HookStyle::Exec, json!({"version": 1}))
            .await
            .unwrap();

        let config: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let hook =
            hook_entry(&std::env::current_exe().unwrap(), "copilot", HookStyle::Exec).unwrap();
        assert_eq!(
            config,
            json!({"version": 1, "hooks": {"UserPromptSubmit": [{"hooks": [hook]}]}})
        );
    }

    /// The prompt hook joins the Bash hooks and the user's own prompt hooks, once.
    #[rstest]
    #[tokio::test]
    async fn prompt_hook_merges_without_matcher() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let theirs = json!({"hooks": [{"type": "command", "command": "echo hi"}]});
        let settings = json!({"model": "opus", "hooks": {"UserPromptSubmit": [theirs]}});
        std::fs::write(&path, settings.to_string()).unwrap();
        install(&path, "^Bash$", "claude-code", SessionStarts::Heard).await.unwrap();
        let read =
            || -> Value { serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap() };
        let before = read();

        install_prompt_hook(&path, "claude-code").await.unwrap();
        assert!(matches!(
            install_prompt_hook(&path, "claude-code").await,
            Err(InstallHookError::AlreadyInstalled)
        ));

        let after = read();
        let hook =
            hook_entry(&std::env::current_exe().unwrap(), "claude-code", HookStyle::Shell).unwrap();
        assert_eq!(after["hooks"]["UserPromptSubmit"], json!([theirs, {"hooks": [hook]}]));
        assert_eq!(after["model"], "opus");
        for event in HOOK_EVENT_TYPES {
            assert_eq!(after["hooks"][event], before["hooks"][event], "{event}");
        }
    }

    #[rstest]
    #[case::bare("atuin hook codex", true)]
    #[case::absolute("'/opt/atuin/bin/atuin' hook codex", true)]
    #[case::windows_suffix("'/opt/atuin/bin/atuin.exe' hook codex", true)]
    #[case::wrapper("'/opt/atuin/bin/atuin.sh' hook codex", false)]
    #[case::backup("'/opt/atuin/bin/atuin.backup' hook codex", false)]
    #[case::different_harness("atuin hook claude-code", false)]
    fn recognizes_only_atuin_executables(#[case] command: &str, #[case] expected: bool) {
        assert_eq!(invokes_atuin_hook(command, "codex"), expected);
    }

    /// The hook that the `hooks` strategy uses as the one that Atuin installs.
    const INSTALLED_COMMAND: &str = "/opt/atuin/bin/atuin hook claude-code";

    /// A hook config that mixes Atuin's current and stale hooks with the user's hooks, empty
    /// entries, entries without hooks, and stages of other events.
    fn hooks() -> impl Strategy<Value = Map<String, Value>> {
        let hook = prop_oneof![
            Just(json!({"type": "command", "command": INSTALLED_COMMAND})),
            Just(json!({"type": "command", "command": "atuin hook claude-code"})),
            Just(json!({"type": "command", "command": "atuin hook codex"})),
            Just(json!({"type": "command", "exec": "atuin", "args": ["hook", "claude-code"]})),
            Just(json!({"type": "command", "command": "echo hi"})),
        ];
        let matcher = prop_oneof![Just(Some("^Bash$")), Just(Some(".*")), Just(None)];
        let entry = prop_oneof![
            (matcher, proptest::collection::vec(hook, 0..3)).prop_map(|(matcher, entry_hooks)| {
                match matcher {
                    Some(matcher) => json!({"matcher": matcher, "hooks": entry_hooks}),
                    None => json!({"hooks": entry_hooks}),
                }
            }),
            Just(json!({"matcher": "^Bash$"})),
        ];
        let event = prop_oneof![
            Just("PreToolUse"),
            Just("PostToolUse"),
            Just("PostToolUseFailure"),
            Just("SessionStart"),
            Just("UserPromptSubmit"),
            Just("Notification"),
        ];
        proptest::collection::btree_map(event, proptest::collection::vec(entry, 0..4), 0..5)
            .prop_map(|stages| {
                stages
                    .into_iter()
                    .map(|(event, entries)| (event.to_owned(), Value::Array(entries)))
                    .collect()
            })
    }

    proptest! {
        /// Adding Atuin's hooks reports a change exactly when `hooks` changed, and a second add
        /// finds nothing left to change.
        #[rstest]
        fn add_hook_entries_reports_exactly_its_changes(
            mut hooks in hooks(),
            starts in prop_oneof![Just(SessionStarts::Heard), Just(SessionStarts::Unheard)],
        ) {
            let hook = json!({"type": "command", "command": INSTALLED_COMMAND});
            let events = hooked_events("^Bash$", starts);
            let before = hooks.clone();

            let changed = add_hook_entries(&mut hooks, &events, "claude-code", &hook).unwrap();

            prop_assert_eq!(changed, hooks != before);
            prop_assert!(!add_hook_entries(&mut hooks, &events, "claude-code", &hook).unwrap());
        }

        /// Taking Atuin's hooks out reports a change exactly when `hooks` changed, and a second
        /// removal finds nothing left to take out.
        #[rstest]
        fn remove_hook_entries_reports_exactly_its_changes(mut hooks in hooks()) {
            let before = hooks.clone();

            let changed = remove_hook_entries(&mut hooks, "claude-code");

            prop_assert_eq!(changed, hooks != before);
            prop_assert!(!remove_hook_entries(&mut hooks, "claude-code"));
        }
    }
}
