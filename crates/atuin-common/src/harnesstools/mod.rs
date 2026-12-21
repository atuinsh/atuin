//! Tools for interacting and operating on different AI harnesses.

use std::path::{Path, PathBuf};

use enum_dispatch::enum_dispatch;

pub mod access;
pub mod amp;
pub mod antigravity;
pub mod autolith;
pub mod ccode;
pub mod cli;
pub mod codex;
pub mod continuation;
pub mod copilot;
pub mod fork;
pub mod grok;
pub mod hermes;
mod hook_set;
mod json_hooks;
pub mod kiro;
pub mod mcp;
pub mod note;
pub mod opencode;
pub mod pi;
pub mod plugin;
pub mod rehydrate;
pub mod resume;
pub mod session;
pub mod sync;
pub mod vibe;

use amp::Amp;
use antigravity::Antigravity;
use autolith::Autolith;
use ccode::Ccode;
use codex::Codex;
use copilot::Copilot;
use grok::Grok;
use hermes::Hermes;
use kiro::Kiro;
use mcp::{InstallMcp, InstallMcpError};
use opencode::Opencode;
use pi::Pi;
use rehydrate::{RehydrateError, RehydrateMessage, RehydrateSession, Rehydrated};
use resume::{ResumeError, ResumePlan, ResumeTarget};
use session::any::{AnySessions, ObservableExt};
use sync::{
    AppendOptions, AppendOutcome, Liveness, LocalTip, ReplaceOutcome, SessionSync, SyncError,
};
use vibe::Vibe;

pub use self::hook_set::{HookChange, HookChanges, HookSet};
use crate::sync::BlockingPool;

/// Defines a generic harness trait that all implementations need to implement.
#[enum_dispatch]
pub trait Harness: std::fmt::Debug {
    /// The well-defined name of this harness.
    fn name(&self) -> &'static str;

    /// Names in addition to [`Self::name`] which are considered to be the names this harness uses.
    ///
    /// There is a default implementation -- the empty set.
    fn alias_names(&self) -> &'static [&'static str] {
        &[]
    }

    /// Whether a session written out for this harness holds the one branch it resumes, rather
    /// than every row synced of it. A harness whose transcript keeps a tree resumes the branch its
    /// last line names, and leaves the rest as it is; one whose writer makes every row it's given
    /// part of the conversation says yes, so a turn undone elsewhere isn't brought back.
    fn writes_one_branch(&self) -> bool {
        false
    }

    /// Whether a restore of a session that is a fork writes the fork's link to the session it came
    /// from, as the fork itself does. A restore is written from synced rows, which name no fork.
    /// Capture keeps the restored copy a fork either way, as it takes the parent sync stored for a
    /// session over a continuation's marker the rows carry, so the link is for the harness's own
    /// view of the session. The other harnesses' restores of forks write no link.
    fn restores_fork_links(&self) -> bool {
        false
    }

    /// The harness's name as people know it. For example, setup says "Recording commands from Grok
    /// Build".
    fn display_name(&self) -> &'static str;

    /// The command that runs the harness. It is looked up in `PATH`.
    fn program(&self) -> &'static str;

    /// The environment variables that move where the harness keeps its sessions and config, as
    /// atuin finds them. A daemon that launchd starts gets them from the shell that installed its
    /// agent; without them it would read the harness's default home.
    fn home_vars(&self) -> &'static [&'static str];

    /// The hooks of Atuin's that setup can give this harness.
    fn offered_hooks(&self) -> HookSet {
        HookSet::HISTORY
    }

    /// Makes `changes` to Atuin's hooks in this harness, and returns the hooks that it runs then.
    ///
    /// A change to a hook that the harness doesn't offer (see [`Self::offered_hooks`]) does
    /// nothing. The rest of the harness's config stays as it is.
    #[allow(async_fn_in_trait)]
    async fn change_hooks(&self, changes: HookChanges) -> Result<HookSet, InstallHookError>;

    /// Atuin's hooks that this harness runs here, as any `atuin` wrote them.
    #[allow(async_fn_in_trait)]
    async fn hooks(&self) -> Result<HookSet, InstallHookError>;

    /// How this harness itself reopens `target`: its own resume command, and whether that has to
    /// run from the session's directory. `Err` for a session the harness cannot reopen.
    fn resume_plan(&self, target: &ResumeTarget) -> Result<ResumePlan, ResumeError>;

    /// [`Self::resume_plan`], with the program and arguments replaced by the user's `template`
    /// when there is one (see [`ResumePlan::with_template`]). The harness's plan still decides
    /// whether the session can be resumed at all, and from where.
    fn resume(
        &self,
        target: &ResumeTarget,
        template: Option<&str>,
    ) -> Result<ResumePlan, ResumeError> {
        let plan = self.resume_plan(target)?;
        match template {
            Some(template) => plan.with_template(template, target),
            None => Ok(plan),
        }
    }

    /// Where the native record of session `id` is on this machine, `None` when it is not here:
    /// the transcript file, or for a harness that keeps its sessions in a database, the database
    /// holding it. Looks where the harness keeps sessions by default.
    #[allow(async_fn_in_trait)]
    async fn locate(&self, id: &str) -> Option<PathBuf>;

    /// Write `session` out as this harness's own transcript, where [`Self::locate`] (and the
    /// harness itself) will find it, and return where it went, and what it left out to fit, if
    /// anything: a session recorded on another machine, or whose transcript is gone, can then be
    /// resumed like any other. Never replaces a transcript already there
    /// ([`RehydrateError::AlreadyExists`]).
    #[allow(async_fn_in_trait)]
    async fn rehydrate(&self, session: &RehydrateSession) -> Result<Rehydrated, RehydrateError>;
}

/// Whether atuin's own file is at `path`.
async fn own_file_exists(path: &Path) -> Result<bool, InstallHookError> {
    Ok(tokio::fs::try_exists(path).await?)
}

/// Writes `contents` to atuin's own file at `path`, unless the file holds them already.
async fn write_own_file(path: &Path, contents: &str) -> Result<(), InstallHookError> {
    if tokio::fs::read_to_string(path).await.is_ok_and(|existing| existing == contents) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(path, contents).await?;
    Ok(())
}

/// Remove atuin's own file at `path`, if it is there.
async fn remove_own_file(path: &Path) -> Result<(), InstallHookError> {
    match tokio::fs::remove_file(path).await {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err.into()),
        _ => Ok(()),
    }
}

#[enum_dispatch(Harness, SessionSync, ObservableExt, InstallMcp)]
#[derive(Debug, Clone, Copy)]
pub enum AnyHarness {
    Amp(Amp),
    ClaudeCode(Ccode),
    Codex(Codex),
    Copilot(Copilot),
    Grok(Grok),
    Hermes(Hermes),
    Antigravity(Antigravity),
    Autolith(Autolith),
    Kiro(Kiro),
    Opencode(Opencode),
    Pi(Pi),
    Vibe(Vibe),
}

#[derive(Debug, thiserror::Error)]
pub enum HarnessLookupError {
    #[error("unknown harness. known harnesses: {0:?}")]
    Unknown(Vec<&'static str>),
}

/// Error returned when installing a harness's hooks fails.
#[derive(Debug, thiserror::Error)]
pub enum InstallHookError {
    #[error("unexpected io error")]
    Io(
        #[from]
        #[source]
        std::io::Error,
    ),

    #[error(transparent)]
    Executable(#[from] crate::atuin_exe::LaunchPathError),

    #[error("could not parse the existing config as JSON")]
    Json(
        #[from]
        #[source]
        serde_json::Error,
    ),

    #[error("the config has an unexpected shape: {0}")]
    Malformed(&'static str),

    #[error("the atuin executable path is not valid UTF-8: {}", .0.display())]
    NonUtf8Executable(PathBuf),

    #[error("could not shell-quote the atuin executable path {}", .path.display())]
    UnquotableExecutable {
        path: PathBuf,
        #[source]
        source: shlex::QuoteError,
    },
}

/// The text of the agent plugin at `path` under `res/harnesstools`, as the build script wrote it:
/// with the prompt hook only if the `prompt-hook` feature is on.
macro_rules! plugin_text {
    ($path:literal) => {
        include_str!(concat!(env!("OUT_DIR"), "/harnesstools/", $path))
    };
}
use plugin_text;

/// The line of a TypeScript plugin that names atuin, for [`plugin_with_executable`].
const TS_ATUIN_LINE: &str = r#"const ATUIN = "atuin";"#;

/// `plugin` with `executable` in place of the `"atuin"` on its one `line`.
///
/// The path goes in as a JSON string, which is also a string literal in JavaScript, TypeScript and
/// Python.
///
/// # Panics
///
/// If `plugin` lacks `line`, or `line` lacks `"atuin"`: the plugin would run whatever `atuin` the
/// harness finds in its `PATH`.
fn plugin_with_executable(
    plugin: &str,
    line: &str,
    executable: &Path,
) -> Result<String, InstallHookError> {
    const ATUIN: &str = r#""atuin""#;

    let path = executable
        .to_str()
        .ok_or_else(|| InstallHookError::NonUtf8Executable(executable.to_owned()))?;
    let (before, after) =
        plugin.split_once(line).expect("the plugin has the line that names atuin");
    let (line_before, line_after) = line.split_once(ATUIN).expect("the line names atuin");

    let mut named = Vec::with_capacity(plugin.len() + path.len());
    named.extend_from_slice(before.as_bytes());
    named.extend_from_slice(line_before.as_bytes());
    serde_json::to_writer(&mut named, path).expect("a string is JSON");
    named.extend_from_slice(line_after.as_bytes());
    named.extend_from_slice(after.as_bytes());
    Ok(String::from_utf8(named).expect("JSON is UTF-8"))
}

impl AnyHarness {
    /// Try to create a [`Self`] object from the given name.
    pub fn from_name(name: &str) -> Result<Self, HarnessLookupError> {
        Self::all()
            .iter()
            .find(|harness| {
                std::iter::once(harness.name())
                    .chain(harness.alias_names().iter().copied())
                    .any(|candidate| candidate == name)
            })
            .copied()
            .ok_or_else(|| {
                HarnessLookupError::Unknown(Self::all().iter().map(Harness::name).collect())
            })
    }

    /// Every known harness.
    #[must_use]
    pub fn all() -> &'static [Self] {
        &[
            Self::Amp(Amp),
            Self::ClaudeCode(Ccode),
            Self::Codex(Codex),
            Self::Copilot(Copilot),
            Self::Grok(Grok),
            Self::Hermes(Hermes),
            Self::Antigravity(Antigravity),
            Self::Autolith(Autolith),
            Self::Kiro(Kiro),
            Self::Opencode(Opencode),
            Self::Pi(Pi::PI),
            Self::Pi(Pi::OMP),
            Self::Vibe(Vibe),
        ]
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::num::NonZeroUsize;

    use rstest::{fixture, rstest};

    use super::*;
    use crate::env::MockEnv;
    use crate::harnesstools::session::any::SessionsExt as _;
    use crate::path::PathBufExt as _;

    /// Each agent's hooks are found once installed, and not once taken out. Hermes's need its CLI
    /// and opencode's its version, so their own tests have them.
    #[rstest]
    #[case("amp")]
    #[case("antigravity")]
    #[case("claude-code")]
    #[case("codex")]
    #[case("copilot")]
    #[case("grok")]
    #[case("kiro")]
    #[case("pi")]
    #[case("omp")]
    #[tokio::test]
    async fn hooks_come_out_as_they_went_in(#[case] name: &str) {
        let home = tempfile::tempdir().unwrap();
        let env = MockEnv::install();
        env.set("HOME", home.path());
        let harness = AnyHarness::from_name(name).unwrap();

        assert_eq!(harness.hooks().await.unwrap(), HookSet::NONE);
        let runs = harness.change_hooks(HookChanges::exactly(HookSet::HISTORY)).await.unwrap();
        assert!(runs.history);
        assert_eq!(harness.hooks().await.unwrap(), runs);
        assert_eq!(
            harness.change_hooks(HookChanges::exactly(HookSet::NONE)).await.unwrap(),
            HookSet::NONE
        );
        assert_eq!(harness.hooks().await.unwrap(), HookSet::NONE);
    }

    /// Autolith offers no hooks, so every change to Atuin's hooks leaves it as it was.
    #[rstest]
    #[tokio::test]
    async fn autolith_offers_no_hooks_and_ignores_changes() {
        let harness = AnyHarness::from_name("autolith").unwrap();
        assert_eq!(harness.offered_hooks(), HookSet::NONE);
        for hooks in [HookSet::HISTORY, HookSet::PROMPT, HookSet::ALL] {
            let runs = harness.change_hooks(HookChanges::exactly(hooks)).await.unwrap();
            assert_eq!(runs, HookSet::NONE);
            assert_eq!(harness.hooks().await.unwrap(), HookSet::NONE);
        }
    }

    /// A home for the harnesses, which their configs resolve into for as long as it lives.
    struct Home {
        dir: tempfile::TempDir,
        _env: MockEnv,
    }

    #[fixture]
    fn home() -> Home {
        let dir = tempfile::tempdir().unwrap();
        let env = MockEnv::install();
        env.set("HOME", dir.path());
        Home { dir, _env: env }
    }

    /// The config file of the hooks of Claude Code or Codex, under the home `home`.
    fn hook_config(harness: AnyHarness, home: &Path) -> PathBuf {
        match harness {
            AnyHarness::ClaudeCode(_) => home.join(".claude").joined("settings.json"),
            AnyHarness::Codex(_) => home.join(".codex").joined("hooks.json"),
            _ => unreachable!("only Claude Code's and Codex's history hooks include the prompt's"),
        }
    }

    fn read_json(path: &Path) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// The prompt hook goes in without the history hooks, and comes out on its own.
    #[rstest]
    #[tokio::test]
    async fn the_prompt_hook_goes_in_alone(
        home: Home,
        #[values(AnyHarness::ClaudeCode(Ccode), AnyHarness::Codex(Codex))] harness: AnyHarness,
    ) {
        let path = hook_config(harness, home.dir.path());

        assert_eq!(
            harness.change_hooks(HookChanges::exactly(HookSet::PROMPT)).await.unwrap(),
            HookSet::PROMPT
        );

        let config = read_json(&path);
        let events: Vec<_> = config["hooks"].as_object().unwrap().keys().collect();
        assert_eq!(events, ["UserPromptSubmit"]);
        assert_eq!(harness.hooks().await.unwrap(), HookSet::PROMPT);
        harness.change_hooks(HookChanges::exactly(HookSet::NONE)).await.unwrap();
        assert_eq!(read_json(&path)["hooks"], serde_json::json!({}));
    }

    /// The history hooks of Claude Code and Codex hold the prompt's event, so they run the prompt
    /// hook without it, and taking the prompt hook out leaves them as they are.
    #[rstest]
    #[tokio::test]
    async fn the_history_hooks_keep_their_prompt_event(
        home: Home,
        #[values(AnyHarness::ClaudeCode(Ccode), AnyHarness::Codex(Codex))] harness: AnyHarness,
    ) {
        let path = hook_config(harness, home.dir.path());
        assert_eq!(
            harness.change_hooks(HookChanges::exactly(HookSet::ALL)).await.unwrap(),
            HookSet::ALL
        );
        let before = std::fs::read_to_string(&path).unwrap();

        assert_eq!(
            harness.change_hooks(HookChanges::exactly(HookSet::HISTORY)).await.unwrap(),
            HookSet::ALL
        );

        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        assert_eq!(harness.hooks().await.unwrap(), HookSet::ALL);
    }

    /// The build script takes out every line that marks a prompt hook block, and keeps the blocks
    /// only with the `prompt-hook` feature.
    #[rstest]
    #[case::amp(plugin_text!("amp/atuin.ts"), "UserPromptSubmit")]
    #[case::hermes(plugin_text!("hermes/__init__.py"), "pre_llm_call")]
    #[case::hermes_manifest(plugin_text!("hermes/plugin.yaml"), "pre_llm_call")]
    #[case::opencode_2(plugin_text!("opencode/atuin.v2.ts"), "synthetic(")]
    #[case::pi(plugin_text!("pi/atuin.ts"), "UserPromptSubmit")]
    fn each_plugin_has_the_prompt_hook_only_with_the_feature(
        #[case] plugin: &str,
        #[case] prompt_event: &str,
    ) {
        assert!(!plugin.contains("atuin:prompt-hook"), "{plugin}");
        assert_eq!(plugin.contains(prompt_event), cfg!(feature = "prompt-hook"), "{plugin}");
    }

    #[rstest]
    #[case::plain("/opt/atuin", r#"const ATUIN = "/opt/atuin";"#)]
    #[case::quotes(r#"/opt/"q"\atuin"#, r#"const ATUIN = "/opt/\"q\"\\atuin";"#)]
    fn plugin_with_executable_names_the_path_as_a_string(
        #[case] executable: &str,
        #[case] line: &str,
    ) {
        let plugin = format!("before();\n{TS_ATUIN_LINE}\nspawn(ATUIN);\n");
        let named = plugin_with_executable(&plugin, TS_ATUIN_LINE, Path::new(executable)).unwrap();
        assert_eq!(named, format!("before();\n{line}\nspawn(ATUIN);\n"));
    }

    #[rstest]
    #[should_panic(expected = "the plugin has the line that names atuin")]
    fn plugin_with_executable_refuses_a_plugin_without_the_line() {
        let _ = plugin_with_executable("spawn(\"atuin\");", TS_ATUIN_LINE, Path::new("/opt/atuin"));
    }

    /// Each harness declares exactly the variables atuin reads to find its sessions and config:
    /// a launchd agent inherits only the declared ones, so one left out would be read unset.
    #[rstest]
    fn each_harness_declares_the_variables_that_find_it() {
        let pool = BlockingPool::new(NonZeroUsize::MIN);
        for harness in AnyHarness::all() {
            let home = tempfile::tempdir().unwrap();
            let env = MockEnv::install();
            env.set("HOME", home.path());

            let _ = harness.mcp_config_path();
            let _ = harness.sessions(&pool).map(|sessions| sessions.last_active());

            let mut read = env.read();
            // Every harness's default home is under it, and the daemon always has it.
            read.remove("HOME");
            let declared: BTreeSet<_> = harness.home_vars().iter().map(|&v| v.to_owned()).collect();
            assert_eq!(read, declared, "{}", harness.name());
        }
    }
}
