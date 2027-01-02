//! Shared install logic for harnesses that register Atuin through a Claude-Code-style JSON hook
//! config.
//!
//! TODO(markovejnovic): This is a little bit of legacy slop and should be revisited.

use std::path::Path;

use serde_json::{Map, Value, json};

use super::{HookChange, HookChanges, HookSet, InstallHookError};

/// The tool events that Atuin records a shell command's start and end from, each under the matcher
/// of the harness's shell tool.
const HOOK_EVENT_TYPES: [&str; 3] = ["PreToolUse", "PostToolUse", "PostToolUseFailure"];
const COPILOT_TOOL_EVENT_TYPES: [&str; 3] = ["preToolUse", "postToolUse", "postToolUseFailure"];

/// The event for the prompts that the user submits.
const PROMPT_EVENT_TYPE: &str = "UserPromptSubmit";

/// The event that a harness runs as a session starts, before its first message, which Atuin hears
/// to tell who the session's thread will be shared with before then.
const SESSION_START: &str = "SessionStart";

/// Additional lifecycle events hooked for harnesses that support Atuin Interrupt (prompt capture,
/// turn-end delivery).
const EXTRA_LIFECYCLE_EVENTS: &[&str] = &[PROMPT_EVENT_TYPE, "Stop"];

/// An event that one of Atuin's hooks runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookEvent<'a> {
    pub name: &'a str,
    /// The matcher of the hook's entry. An entry without one omits the `"matcher"` key, as Claude
    /// Code and Codex >= 0.160 expect for `UserPromptSubmit` and `Stop`.
    pub matcher: Option<&'a str>,
}

impl<'a> HookEvent<'a> {
    /// The event `name`, for the tools that `matcher` matches.
    #[must_use]
    pub const fn matching(name: &'a str, matcher: &'a str) -> Self {
        Self {
            name,
            matcher: Some(matcher),
        }
    }

    /// The event `name`, with an entry that doesn't carry a matcher.
    #[must_use]
    pub const fn unmatched(name: &'a str) -> Self {
        Self {
            name,
            matcher: None,
        }
    }
}

/// The event of the prompt hook.
const PROMPT_EVENT: HookEvent<'static> = HookEvent::unmatched(PROMPT_EVENT_TYPE);

/// The events of the history hooks for a harness whose history hooks hear only its shell tool:
/// each tool event, under `matcher`, the matcher of the shell tool.
#[must_use]
pub fn tool_events(matcher: &str) -> [HookEvent<'_>; 3] {
    HOOK_EVENT_TYPES.map(|name| HookEvent::matching(name, matcher))
}

/// Native Copilot's history events match the runtime shell tool names, not Claude's aliases.
pub fn copilot_tool_events() -> [HookEvent<'static>; 3] {
    COPILOT_TOOL_EVENT_TYPES.map(|name| HookEvent::matching(name, "bash|powershell"))
}

fn is_native_copilot_event(harness: &str, name: &str) -> bool {
    harness == "copilot" && COPILOT_TOOL_EVENT_TYPES.contains(&name)
}

/// Every event that an Atuin hook can sit in, which taking Atuin's hooks out looks through.
fn every_event() -> impl Iterator<Item = &'static str> {
    HOOK_EVENT_TYPES
        .iter()
        .copied()
        .chain([SESSION_START])
        .chain(EXTRA_LIFECYCLE_EVENTS.iter().copied())
}

/// The events that Atuin's history hooks can sit in: every event of an Atuin hook except the
/// prompt's, because a config can hold the prompt hook alone.
fn recording_events(harness: &str) -> impl Iterator<Item = &'static str> {
    every_event()
        .filter(|event| *event != PROMPT_EVENT_TYPE)
        .chain(COPILOT_TOOL_EVENT_TYPES.into_iter().filter(move |_| harness == "copilot"))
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

/// A harness's Claude-Code-style JSON hook config, and how Atuin's hooks go in it.
#[derive(Debug)]
pub struct HookConfig<'a> {
    pub path: &'a Path,
    /// The harness, as `atuin hook` names it.
    pub harness: &'a str,
    pub style: HookStyle,
    pub file: ConfigFile,
}

/// Whose file a [`HookConfig`] is.
#[derive(Debug)]
pub enum ConfigFile {
    /// The harness's own config, which keeps the rest of its settings when Atuin's hooks come out.
    Shared,
    /// A file that Atuin creates from `skeleton` for its hooks.
    ///
    /// `skeleton` holds what the harness needs around the hooks. For example, Copilot needs
    /// `"version": 1`. The file goes once nothing but `skeleton` is left in it, and stays when
    /// another tool added something to it.
    Own {
        skeleton: Value,
    },
}

impl ConfigFile {
    /// What a config holds before Atuin adds its hooks to it.
    fn new_config(&self) -> Value {
        match self {
            Self::Shared => Value::Object(Map::new()),
            Self::Own { skeleton } => skeleton.clone(),
        }
    }
}

/// Makes `changes` to Atuin's hooks in the config, and returns the hooks that the config runs
/// then.
///
/// The history hooks are one hook for each of `history`. A hook that `changes` installs runs
/// `atuin` by absolute path, since harnesses do not necessarily run hooks with the user's shell
/// `PATH`. The path is the one that [`launch_path`](crate::atuin_exe::launch_path) gives, which
/// outlasts a package manager's upgrade. The rest of the config keeps its keys, values, and
/// ordering.
pub async fn change(
    config: &HookConfig<'_>,
    history: &[HookEvent<'_>],
    changes: HookChanges,
) -> Result<HookSet, InstallHookError> {
    let existing = read(config.path).await?;
    let before = existing.as_ref().map_or(HookSet::NONE, |root| atuins_hooks(root, config.harness));
    let outcome = Outcome::of(history, before, changes);
    let installs = events(history, outcome.runs.within(outcome.writes));
    let installing = installs.clone().next().is_some();
    if existing.is_none() && !installing {
        return Ok(outcome.runs);
    }

    let mut root = existing.unwrap_or_else(|| config.file.new_config());
    let entries = root
        .as_object_mut()
        .ok_or(InstallHookError::Malformed("root is not an object"))?
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or(InstallHookError::Malformed("`hooks` is not an object"))?;
    let cleared = cleared_stages(history, changes.history, outcome.runs, config.harness);
    let mut changed = remove_from_stages(entries, cleared, config.harness);
    if installing {
        let atuin = crate::atuin_exe::launch_path().await?;
        let hook = hook_entry(atuin, config.harness, config.style)?;
        changed |= add_hook_entries(entries, installs, config.harness, &hook)?;
    }
    if changed {
        write(config, &root).await?;
    }
    Ok(outcome.runs)
}

/// What a set of changes makes of Atuin's hooks in a config.
#[derive(Clone, Copy, Debug)]
struct Outcome {
    /// The hooks that the config runs after the changes.
    runs: HookSet,
    /// The hooks that the changes write for this `atuin`.
    writes: HookSet,
}

impl Outcome {
    /// What `changes` makes of a config that had `before`, where `history` holds the events of the
    /// history hooks.
    fn of(history: &[HookEvent<'_>], before: HookSet, changes: HookChanges) -> Self {
        let runs_history = match changes.history {
            HookChange::Install => !history.is_empty(),
            HookChange::Remove => false,
            HookChange::Keep => before.history,
        };
        // History hooks that hold the prompt's event write the prompt hook as they go in. Kept
        // history hooks keep the prompt hook only if they had it, because an older `atuin` might
        // have written them without it.
        let prompt_held = runs_history
            && history.contains(&PROMPT_EVENT)
            && (changes.history == HookChange::Install || before.prompt);
        Self {
            runs: HookSet {
                history: runs_history,
                prompt: changes.after(before).prompt || prompt_held,
            },
            writes: HookSet {
                history: changes.history == HookChange::Install,
                prompt: changes.prompt == HookChange::Install && !prompt_held,
            },
        }
    }
}

/// The stages that Atuin's hooks come out of when `change` applies to the history hooks.
///
/// `history` holds the events of the history hooks, and `runs` holds the hooks that the config
/// runs after the changes. An install clears the stages that the history hooks no longer use.
/// The prompt's stage is cleared if the config won't run the prompt hook.
fn cleared_stages<'a>(
    history: &'a [HookEvent<'a>],
    change: HookChange,
    runs: HookSet,
    harness: &'a str,
) -> impl Iterator<Item = &'static str> + 'a {
    let recording = recording_events(harness).filter(move |stage| match change {
        HookChange::Install => !history.iter().any(|event| event.name == *stage),
        HookChange::Remove => true,
        HookChange::Keep => false,
    });
    recording.chain((!runs.prompt).then_some(PROMPT_EVENT_TYPE))
}

/// The events of Atuin's hooks in a config that `runs` them, where `history` holds the events of
/// the history hooks.
fn events<'a>(
    history: &'a [HookEvent<'a>],
    runs: HookSet,
) -> impl Iterator<Item = HookEvent<'a>> + Clone {
    let prompt_in_history = runs.history && history.contains(&PROMPT_EVENT);
    let prompt = (runs.prompt && !prompt_in_history).then_some(PROMPT_EVENT);
    history.iter().copied().filter(move |_| runs.history).chain(prompt)
}

/// Writes `root` to the config at `config.path`. Removes the config instead when it is Atuin's own
/// and `root` holds nothing but the skeleton.
async fn write(config: &HookConfig<'_>, root: &Value) -> Result<(), InstallHookError> {
    if let ConfigFile::Own { skeleton } = &config.file
        && holds_only(root, skeleton)
    {
        super::remove_own_file(config.path).await?;
        return Ok(());
    }
    if let Some(parent) = config.path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(config.path, serde_json::to_string_pretty(root)?).await?;
    Ok(())
}

/// Whether `root` holds `skeleton` and nothing else but an empty `hooks` object.
fn holds_only(root: &Value, skeleton: &Value) -> bool {
    let (Some(root), Some(skeleton)) = (root.as_object(), skeleton.as_object()) else {
        return false;
    };
    let hooks = root.get("hooks");
    let no_hooks = hooks.is_none_or(|hooks| hooks.as_object().is_some_and(Map::is_empty));
    let other_keys = root.len() - usize::from(hooks.is_some());
    no_hooks
        && other_keys == skeleton.len()
        && skeleton.iter().all(|(key, value)| root.get(key) == Some(value))
}

/// Atuin's hooks for `harness` in the JSON hook config at `config_path`, as any `atuin` wrote
/// them.
pub async fn installed(config_path: &Path, harness: &str) -> Result<HookSet, InstallHookError> {
    let root = read(config_path).await?;
    Ok(root.map_or(HookSet::NONE, |root| atuins_hooks(&root, harness)))
}

/// Atuin's hooks for `harness` in the JSON hook config `root`, as any `atuin` wrote them.
fn atuins_hooks(root: &Value, harness: &str) -> HookSet {
    let Some(stages) = root.get("hooks").and_then(Value::as_object) else {
        return HookSet::NONE;
    };
    let ours = this_atuins(harness);
    let runs_atuin = |entry: &Value| {
        let hooks = entry.get("hooks").and_then(Value::as_array);
        hooks.is_some_and(|hooks| hooks.iter().any(|hook| is_atuins(hook, harness, &ours)))
    };
    let runs_in = |stage: &str| {
        let entries = stages.get(stage).and_then(Value::as_array);
        entries.is_some_and(|entries| {
            entries.iter().any(|entry| {
                runs_atuin(entry)
                    || (is_native_copilot_event(harness, stage) && is_atuins(entry, harness, &ours))
            })
        })
    };
    HookSet {
        history: recording_events(harness).any(runs_in),
        prompt: runs_in(PROMPT_EVENT_TYPE),
    }
}

/// Replace the Atuin hooks of each of `events` with one `hook` entry under the event's matcher,
/// returning whether `hooks` changed.
///
/// Atuin hooks are removed wherever they sit, so reinstalling after an upgrade or a moved binary
/// never leaves a stale or duplicate hook behind. An entry already as it would be added stays
/// where it is: Codex trusts each hook by where it is, so moving it would move the user's after
/// it and leave them untrusted.
fn add_hook_entries<'a>(
    hooks: &mut Map<String, Value>,
    events: impl IntoIterator<Item = HookEvent<'a>>,
    harness: &str,
    hook: &Value,
) -> Result<bool, InstallHookError> {
    let mut changed = false;
    for HookEvent { name, matcher } in events {
        let installed = if is_native_copilot_event(harness, name) {
            // Native Copilot's matcher is part of the flat command entry.
            let mut entry = hook.clone();
            if let Some(matcher) = matcher {
                entry["matcher"] = json!(matcher);
            }
            entry
        } else {
            match matcher {
                Some(m) => json!({"matcher": m, "hooks": [hook]}),
                None => json!({"hooks": [hook]}),
            }
        };
        changed |= add_hook_entry(hooks, name, installed, harness)?;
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
    let ours = this_atuins(harness);
    let mut at = 0;
    entries.retain(|entry| {
        let keep = Some(at) == kept;
        at += 1;
        if !keep && is_native_copilot_event(harness, event_type) && is_atuins(entry, harness, &ours)
        {
            return false;
        }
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

    // shlex quotes for POSIX shells. Windows commands are built in `windows_hook_command`.
    #[cfg(windows)]
    let command = windows_hook_command(executable_str, harness);

    #[cfg(not(windows))]
    let command = shlex::try_join([executable_str, "hook", harness]).map_err(|source| {
        InstallHookError::UnquotableExecutable {
            path: executable.to_owned(),
            source,
        }
    })?;

    Ok(command)
}

/// Shell command that runs `atuin hook <harness>` on Windows.
///
/// cmd.exe and PowerShell both start a path that is one word when it uses forward slashes.
/// Codex runs the hook in the session shell. A path with a space is quoted for cmd.exe. Codex
/// prefixes PowerShell's call operator so that quoted path runs there too.
#[cfg(any(windows, test))]
fn windows_hook_command(executable: &str, harness: &str) -> String {
    let slashed = executable.replace('\\', "/");
    if windows_exe_is_one_word(&slashed) {
        return format!("{slashed} hook {harness}");
    }
    if harness == "codex" {
        return format!("& {} hook {harness}", crate::quote::powershell(&slashed));
    }
    format!("\"{executable}\" hook {harness}")
}

/// Whether `executable` can be the first word of a cmd.exe or PowerShell command.
#[cfg(any(windows, test))]
fn windows_exe_is_one_word(executable: &str) -> bool {
    !executable.is_empty()
        && executable.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || matches!(character, '/' | ':' | '.' | '_' | '-' | '+' | '@')
        })
}

/// The JSON at `path`, `None` when there's no file.
async fn read(path: &Path) -> Result<Option<Value>, InstallHookError> {
    match tokio::fs::read_to_string(path).await {
        Ok(content) => Ok(Some(serde_json::from_str(&content)?)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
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
            if is_native_copilot_event(harness, stage) && is_atuins(entry, harness, &ours) {
                return false;
            }
            entry.get("hooks").and_then(Value::as_array).is_none_or(|hooks| !hooks.is_empty())
        });
        if entries.len() != before_entries {
            changed = true;
        }
        if had_some && entries.is_empty() {
            hooks.shift_remove(stage);
            changed = true;
        }
    }
    changed
}

/// The hook entries that this `atuin` writes for `harness`, in each style.
///
/// Install writes [`crate::atuin_exe::launch_path`], which is either the running executable or an
/// `atuin` in `PATH`. [`is_atuins`] already matches an executable named `atuin`, so the running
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
    if hook_invokes_atuin(hook, harness) || ours.contains(hook) {
        return true;
    }
    // A native Copilot entry has the matcher beside the executable and arguments.
    if harness == "copilot" && hook.get("matcher").is_some() {
        let mut command = hook.clone();
        if let Some(command) = command.as_object_mut() {
            command.shift_remove("matcher");
        }
        return ours.contains(&command);
    }
    false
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
    // Codex prefixes PowerShell's call operator when the executable path contains a space.
    let parts = parts.iter().map(String::as_str).skip_while(|part| *part == "&");

    is_atuin_hook_argv(parts, harness)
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
    use rstest::{fixture, rstest};
    use tempfile::TempDir;

    use super::*;

    const BASH_PRE_TOOL_USE: HookEvent<'static> = HookEvent::matching("PreToolUse", "^Bash$");

    /// History hooks that include the prompt's event, as Claude Code's do.
    const WITH_PROMPT: &[HookEvent<'static>] =
        &[BASH_PRE_TOOL_USE, PROMPT_EVENT, HookEvent::unmatched("Stop")];

    #[fixture]
    fn dir() -> TempDir {
        tempfile::tempdir().unwrap()
    }

    fn shared<'a>(path: &'a Path, harness: &'static str) -> HookConfig<'a> {
        HookConfig {
            path,
            harness,
            style: HookStyle::Shell,
            file: ConfigFile::Shared,
        }
    }

    fn read_json(path: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// The hook entry that this `atuin` writes for `harness` in `style`.
    fn this_hook(harness: &str, style: HookStyle) -> Value {
        hook_entry(&std::env::current_exe().unwrap(), harness, style).unwrap()
    }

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
        dir: TempDir,
        #[case] theirs: Value,
        #[case] left: Option<Value>,
    ) {
        let path = dir.path().join("atuin.json");
        let skeleton = json!({"version": 1});
        let mut config = skeleton.clone();
        config.as_object_mut().unwrap().extend(theirs.as_object().unwrap().clone());
        std::fs::write(&path, config.to_string()).unwrap();
        let config = HookConfig {
            path: &path,
            harness: "copilot",
            style: HookStyle::Exec,
            file: ConfigFile::Own { skeleton },
        };
        let events = tool_events("^Bash$");
        change(&config, &events, HookChanges::exactly(HookSet::HISTORY)).await.unwrap();

        for _ in 0..2 {
            assert_eq!(
                change(&config, &events, HookChanges::exactly(HookSet::NONE)).await.unwrap(),
                HookSet::NONE
            );
            let read = std::fs::read_to_string(&path).ok();
            let read = read.map(|read| serde_json::from_str::<Value>(&read).unwrap());
            assert_eq!(read, left);
        }
    }

    /// A config that holds the prompt hook alone has the prompt hook without the history hooks.
    #[rstest]
    #[case::none(&[], HookSet::NONE)]
    #[case::prompt_alone(&["UserPromptSubmit"], HookSet::PROMPT)]
    #[case::prompt_and_recording(&["UserPromptSubmit", "PreToolUse"], HookSet::ALL)]
    #[case::recording_alone(&["PreToolUse"], HookSet::HISTORY)]
    #[case::session_start(&["SessionStart"], HookSet::HISTORY)]
    #[case::stop(&["Stop"], HookSet::HISTORY)]
    #[tokio::test]
    async fn installed_tells_the_prompt_hook_from_the_history_hooks(
        dir: TempDir,
        #[case] stages: &[&str],
        #[case] expected: HookSet,
    ) {
        let path = dir.path().join("settings.json");
        let atuin = json!({"type": "command", "command": "/opt/atuin/bin/atuin hook claude-code"});
        let hooks: Map<String, Value> =
            stages.iter().map(|&stage| (stage.to_owned(), json!([{"hooks": [atuin]}]))).collect();
        std::fs::write(&path, json!({"hooks": hooks}).to_string()).unwrap();

        assert_eq!(installed(&path, "claude-code").await.unwrap(), expected);
    }

    /// Taken out, Atuin's hooks leave the user's behind, and drop the stages that they were alone
    /// in.
    #[rstest]
    #[tokio::test]
    async fn taking_the_hooks_out_leaves_the_users(dir: TempDir) {
        let path = dir.path().join("settings.json");
        let atuin = json!({"type": "command", "command": "/opt/atuin/bin/atuin hook claude-code"});
        let theirs = json!({"type": "command", "command": "printf keep-me"});
        let config = json!({
            "model": "opus",
            "hooks": {
                "PreToolUse": [{"matcher": "Bash", "hooks": [atuin, theirs]}],
                "PostToolUse": [{"matcher": "^Bash$", "hooks": [atuin]}],
                "UserPromptSubmit": [{"hooks": [atuin]}, {"hooks": [theirs]}],
            },
        });
        std::fs::write(&path, config.to_string()).unwrap();

        assert_eq!(installed(&path, "claude-code").await.unwrap(), HookSet::ALL);
        assert_eq!(installed(&path, "codex").await.unwrap(), HookSet::NONE);
        let config = shared(&path, "claude-code");
        assert_eq!(
            change(&config, WITH_PROMPT, HookChanges::exactly(HookSet::NONE)).await.unwrap(),
            HookSet::NONE
        );

        let left = json!({
            "PreToolUse": [{"matcher": "Bash", "hooks": [theirs]}],
            "UserPromptSubmit": [{"hooks": [theirs]}],
        });
        assert_eq!(read_json(&path), json!({"model": "opus", "hooks": left}));
        assert_eq!(installed(&path, "claude-code").await.unwrap(), HookSet::NONE);
    }

    /// Taking every hook out of a missing config doesn't create the config.
    #[rstest]
    #[tokio::test]
    async fn no_config_stays_without_one(dir: TempDir) {
        let path = dir.path().join("settings.json");

        assert_eq!(installed(&path, "claude-code").await.unwrap(), HookSet::NONE);
        let config = shared(&path, "claude-code");
        assert_eq!(
            change(&config, WITH_PROMPT, HookChanges::exactly(HookSet::NONE)).await.unwrap(),
            HookSet::NONE
        );
        assert!(!path.exists());
    }

    /// The config runs the history hooks for their events and the prompt hook for the prompt's
    /// event. History hooks that include the prompt's event run the prompt hook too.
    #[rstest]
    #[case::history_with_prompt(WITH_PROMPT, HookSet::HISTORY, HookSet::ALL)]
    #[case::prompt_beside_history_with_prompt(WITH_PROMPT, HookSet::ALL, HookSet::ALL)]
    #[case::prompt_alone(WITH_PROMPT, HookSet::PROMPT, HookSet::PROMPT)]
    #[case::tools(&[BASH_PRE_TOOL_USE], HookSet::HISTORY, HookSet::HISTORY)]
    #[case::tools_and_prompt(&[BASH_PRE_TOOL_USE], HookSet::ALL, HookSet::ALL)]
    #[case::no_history_events(&[], HookSet::ALL, HookSet::PROMPT)]
    #[tokio::test]
    async fn change_returns_the_hooks_that_the_config_runs(
        dir: TempDir,
        #[case] history: &[HookEvent<'_>],
        #[case] wanted: HookSet,
        #[case] expected: HookSet,
    ) {
        let path = dir.path().join("settings.json");

        let changes = HookChanges::exactly(wanted);
        let runs = change(&shared(&path, "claude-code"), history, changes).await.unwrap();

        assert_eq!(runs, expected);
        assert_eq!(installed(&path, "claude-code").await.unwrap(), expected);
    }

    /// Hooks that another `atuin` wrote stay as they are when the changes keep them, and an install
    /// rewrites them for this `atuin`.
    #[rstest]
    #[tokio::test]
    async fn kept_hooks_stay_as_another_atuin_wrote_them(dir: TempDir) {
        let path = dir.path().join("atuin.json");
        let theirs = json!({"type": "command", "command": "/opt/atuin/bin/atuin hook copilot"});
        let stage = json!([{"matcher": "^Bash$", "hooks": [theirs]}]);
        let stages: Map<String, Value> =
            HOOK_EVENT_TYPES.iter().map(|&event| (event.to_owned(), stage.clone())).collect();
        let before = json!({"hooks": stages});
        std::fs::write(&path, before.to_string()).unwrap();
        let config = shared(&path, "copilot");
        let events = tool_events("^Bash$");
        let keep_history = |prompt| HookChanges {
            history: HookChange::Keep,
            prompt,
        };

        let runs = change(&config, &events, keep_history(HookChange::Install)).await.unwrap();
        assert_eq!(runs, HookSet::ALL);
        let ours = json!([{"hooks": [this_hook("copilot", HookStyle::Shell)]}]);
        let mut with_prompt = before.clone();
        with_prompt["hooks"]["UserPromptSubmit"] = ours;
        assert_eq!(read_json(&path), with_prompt);

        let runs = change(&config, &events, keep_history(HookChange::Remove)).await.unwrap();
        assert_eq!(runs, HookSet::HISTORY);
        assert_eq!(read_json(&path), before);

        let install = HookChanges::exactly(HookSet::HISTORY);
        assert_eq!(change(&config, &events, install).await.unwrap(), HookSet::HISTORY);
        let ours =
            json!([{"matcher": "^Bash$", "hooks": [this_hook("copilot", HookStyle::Shell)]}]);
        for event in HOOK_EVENT_TYPES {
            assert_eq!(read_json(&path)["hooks"][event], ours, "{event}");
        }
    }

    /// History hooks that hold the prompt's event run the prompt hook, so changing only the prompt
    /// hook leaves them as they are.
    #[rstest]
    #[tokio::test]
    async fn the_prompt_event_of_kept_history_hooks_stays_as_it_is(
        dir: TempDir,
        #[values(HookChange::Install, HookChange::Remove)] prompt: HookChange,
    ) {
        let path = dir.path().join("settings.json");
        let theirs = json!({"type": "command", "command": "/opt/atuin/bin/atuin hook claude-code"});
        let config = json!({"hooks": {
            "PreToolUse": [{"matcher": "^Bash$", "hooks": [theirs]}],
            "UserPromptSubmit": [{"hooks": [theirs]}],
            "Stop": [{"hooks": [theirs]}],
        }});
        let before = config.to_string();
        std::fs::write(&path, &before).unwrap();
        let changes = HookChanges {
            history: HookChange::Keep,
            prompt,
        };

        let runs = change(&shared(&path, "claude-code"), WITH_PROMPT, changes).await.unwrap();

        assert_eq!(runs, HookSet::ALL);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    /// History hooks without the prompt's event, as an older `atuin` wrote them, get the prompt hook
    /// beside them from an install, and stay as they are.
    #[rstest]
    #[case::install(HookChange::Install, HookSet::ALL)]
    #[case::keep(HookChange::Keep, HookSet::HISTORY)]
    #[case::remove(HookChange::Remove, HookSet::HISTORY)]
    #[tokio::test]
    async fn older_history_hooks_get_the_prompt_hook_beside_them(
        dir: TempDir,
        #[case] prompt: HookChange,
        #[case] expected: HookSet,
    ) {
        let path = dir.path().join("settings.json");
        let theirs = json!({"type": "command", "command": "/opt/atuin/bin/atuin hook claude-code"});
        let tools = json!([{"matcher": "^Bash$", "hooks": [theirs]}]);
        std::fs::write(&path, json!({"hooks": {"PreToolUse": tools}}).to_string()).unwrap();
        let changes = HookChanges {
            history: HookChange::Keep,
            prompt,
        };

        let runs = change(&shared(&path, "claude-code"), WITH_PROMPT, changes).await.unwrap();

        assert_eq!(runs, expected);
        assert_eq!(installed(&path, "claude-code").await.unwrap(), expected);
        assert_eq!(read_json(&path)["hooks"]["PreToolUse"], tools);
    }

    /// The user's stages keep their order as Atuin's stages around them come out.
    #[rstest]
    #[tokio::test]
    async fn the_users_stages_keep_their_order(dir: TempDir) {
        let path = dir.path().join("settings.json");
        let atuin = json!({"hooks": [{"type": "command", "command": "atuin hook claude-code"}]});
        let theirs = json!({"hooks": [{"type": "command", "command": "echo hi"}]});
        let config = json!({"hooks": {
            "Notification": [theirs],
            "PreToolUse": [atuin],
            "PermissionRequest": [theirs],
            "Stop": [atuin],
            "SubagentStop": [theirs],
        }});
        std::fs::write(&path, config.to_string()).unwrap();

        let changes = HookChanges::exactly(HookSet::NONE);
        change(&shared(&path, "claude-code"), WITH_PROMPT, changes).await.unwrap();

        let left = read_json(&path);
        let stages: Vec<_> = left["hooks"].as_object().unwrap().keys().collect();
        assert_eq!(stages, ["Notification", "PermissionRequest", "SubagentStop"]);
    }

    /// The prompt hook stays where it is as the history hooks around it come out, so a user's hook
    /// after it keeps its place.
    #[rstest]
    #[tokio::test]
    async fn the_prompt_hook_stays_in_place_as_the_history_hooks_go(dir: TempDir) {
        let path = dir.path().join("settings.json");
        let config = shared(&path, "claude-code");
        change(&config, WITH_PROMPT, HookChanges::exactly(HookSet::HISTORY)).await.unwrap();
        let mut settings = read_json(&path);
        let theirs = json!({"hooks": [{"type": "command", "command": "echo hi"}]});
        settings["hooks"]["UserPromptSubmit"].as_array_mut().unwrap().push(theirs.clone());
        std::fs::write(&path, settings.to_string()).unwrap();

        change(&config, WITH_PROMPT, HookChanges::exactly(HookSet::PROMPT)).await.unwrap();

        let atuin = json!({"hooks": [this_hook("claude-code", HookStyle::Shell)]});
        assert_eq!(read_json(&path), json!({"hooks": {"UserPromptSubmit": [atuin, theirs]}}));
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
        let events = tool_events("^Bash$");

        assert!(add_hook_entries(hooks_map, events, "claude-code", &hook).unwrap());
        assert!(!add_hook_entries(hooks_map, events, "claude-code", &hook).unwrap());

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

        let events = tool_events("^Bash$");
        assert!(add_hook_entries(hooks.as_object_mut().unwrap(), events, "codex", &hook).unwrap());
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
        let events = tool_events("^Bash$");

        assert!(add_hook_entries(hooks_map, events, "copilot", &hook).unwrap());
        assert!(!add_hook_entries(hooks_map, events, "copilot", &hook).unwrap());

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

        assert_eq!(command, "& 'C:/Program Files/Atuin/atuin.exe' hook codex");
        assert!(invokes_atuin_hook(&command, "codex"));
    }

    /// Codex on Windows runs this string in PowerShell or in cmd.exe. A WinGet path is one word.
    /// A path with a space uses PowerShell's call operator. Other harnesses keep cmd.exe quotes.
    #[rstest]
    #[case::winget(
        r"C:\Users\me\AppData\Local\Microsoft\WinGet\Links\atuin.exe",
        "codex",
        "C:/Users/me/AppData/Local/Microsoft/WinGet/Links/atuin.exe hook codex"
    )]
    #[case::spaces(
        r"C:\Program Files\Atuin\atuin.exe",
        "codex",
        "& 'C:/Program Files/Atuin/atuin.exe' hook codex"
    )]
    #[case::dollar(r"C:\Tools\$apps\atuin.exe", "codex", "& 'C:/Tools/$apps/atuin.exe' hook codex")]
    #[case::backtick(r"C:\Tools\a`b\atuin.exe", "codex", "& 'C:/Tools/a`b/atuin.exe' hook codex")]
    #[case::single_quote(
        r"C:\Users\O'Brien\atuin.exe",
        "codex",
        "& 'C:/Users/O''Brien/atuin.exe' hook codex"
    )]
    #[case::curly_quote(
        r"C:\Users\O’Brien\atuin.exe",
        "codex",
        "& 'C:/Users/O’’Brien/atuin.exe' hook codex"
    )]
    #[case::claude_bare(
        r"C:\Users\me\atuin.exe",
        "claude-code",
        "C:/Users/me/atuin.exe hook claude-code"
    )]
    #[case::claude_spaces(
        r"C:\Program Files\Atuin\atuin.exe",
        "claude-code",
        r#""C:\Program Files\Atuin\atuin.exe" hook claude-code"#
    )]
    fn windows_hook_command_runs_in_powershell_and_cmd(
        #[case] executable: &str,
        #[case] harness: &str,
        #[case] expected: &str,
    ) {
        let command = windows_hook_command(executable, harness);

        assert_eq!(command, expected);
        assert!(invokes_atuin_hook(&command, harness));
    }

    /// A prompt hook set into a missing config starts from the skeleton, which Copilot needs
    /// because it rejects a file without a valid `version`.
    #[rstest]
    #[tokio::test]
    async fn prompt_hook_keeps_version_skeleton(dir: TempDir) {
        let path = dir.path().join("atuin.json");
        let config = HookConfig {
            path: &path,
            harness: "copilot",
            style: HookStyle::Exec,
            file: ConfigFile::Own {
                skeleton: json!({"version": 1}),
            },
        };

        change(&config, &tool_events("^Bash$"), HookChanges::exactly(HookSet::PROMPT))
            .await
            .unwrap();

        let hook = this_hook("copilot", HookStyle::Exec);
        assert_eq!(
            read_json(&path),
            json!({"version": 1, "hooks": {"UserPromptSubmit": [{"hooks": [hook]}]}})
        );
    }

    /// The prompt hook joins the Bash hooks and the user's own prompt hooks, once.
    #[rstest]
    #[tokio::test]
    async fn prompt_hook_merges_without_matcher(dir: TempDir) {
        let path = dir.path().join("settings.json");
        let theirs = json!({"hooks": [{"type": "command", "command": "echo hi"}]});
        let settings = json!({"model": "opus", "hooks": {"UserPromptSubmit": [theirs]}});
        std::fs::write(&path, settings.to_string()).unwrap();
        let config = shared(&path, "claude-code");
        let events = tool_events("^Bash$");
        change(&config, &events, HookChanges::exactly(HookSet::HISTORY)).await.unwrap();
        let before = read_json(&path);

        change(&config, &events, HookChanges::exactly(HookSet::ALL)).await.unwrap();
        let once = std::fs::read_to_string(&path).unwrap();
        change(&config, &events, HookChanges::exactly(HookSet::ALL)).await.unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), once);

        let after = read_json(&path);
        let hook = this_hook("claude-code", HookStyle::Shell);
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
    #[case::windows_quoted(r#""C:\Program Files\Atuin\atuin.exe" hook codex"#, true)]
    #[case::windows_bare("C:/Users/me/atuin.exe hook codex", true)]
    #[case::powershell_call(r#"& "C:/Program Files/Atuin/atuin.exe" hook codex"#, true)]
    #[case::powershell_single_quoted("& 'C:/Tools/$apps/atuin.exe' hook codex", true)]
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

    fn hook_change() -> impl Strategy<Value = HookChange> {
        prop_oneof![Just(HookChange::Install), Just(HookChange::Remove), Just(HookChange::Keep),]
    }

    proptest! {
        /// What `change` returns is what the config runs afterwards. The history hooks stay in or
        /// out as they were if the changes keep them, and the prompt hook stays in or out as it
        /// was if the changes keep both.
        #[rstest]
        fn change_returns_what_the_config_runs(
            hooks in hooks(),
            with_prompt in any::<bool>(),
            history_change in hook_change(),
            prompt_change in hook_change(),
        ) {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("settings.json");
            std::fs::write(&path, json!({"hooks": hooks}).to_string()).unwrap();
            let tools = tool_events("^Bash$");
            let history = if with_prompt { WITH_PROMPT } else { &tools };
            let changes = HookChanges {
                history: history_change,
                prompt: prompt_change,
            };
            let runtime =
                tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();

            let before = runtime.block_on(installed(&path, "claude-code")).unwrap();
            let runs = runtime
                .block_on(change(&shared(&path, "claude-code"), history, changes))
                .unwrap();

            prop_assert_eq!(runs, runtime.block_on(installed(&path, "claude-code")).unwrap());
            if history_change == HookChange::Keep {
                prop_assert_eq!(runs.history, before.history);
            }
            if prompt_change == HookChange::Keep && history_change == HookChange::Keep {
                prop_assert_eq!(runs.prompt, before.prompt);
            }
        }

        /// Adding Atuin's hooks reports a change exactly when `hooks` changed, and a second add
        /// finds nothing left to change.
        #[rstest]
        fn add_hook_entries_reports_exactly_its_changes(
            mut hooks in hooks(),
            prompt in any::<bool>(),
        ) {
            let hook = json!({"type": "command", "command": INSTALLED_COMMAND});
            let history = tool_events("^Bash$");
            let runs = HookSet { history: true, prompt };
            let before = hooks.clone();

            let changed =
                add_hook_entries(&mut hooks, events(&history, runs), "claude-code", &hook)
                    .unwrap();

            prop_assert_eq!(changed, hooks != before);
            let again =
                add_hook_entries(&mut hooks, events(&history, runs), "claude-code", &hook);
            prop_assert!(!again.unwrap());
        }

        /// Taking Atuin's hooks out reports a change exactly when `hooks` changed, and a second
        /// removal finds nothing left to take out.
        #[rstest]
        fn remove_from_stages_reports_exactly_its_changes(mut hooks in hooks()) {
            let before = hooks.clone();

            let changed = remove_from_stages(&mut hooks, every_event(), "claude-code");

            prop_assert_eq!(changed, hooks != before);
            prop_assert!(!remove_from_stages(&mut hooks, every_event(), "claude-code"));
        }
    }
}
