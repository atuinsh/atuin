//! Which of Atuin's hooks setup changes in each agent, and changing them.
//!
//! Setup works out the changes that each agent's hooks need from the choices of the run, and
//! makes them in one call for each agent that the run reaches. An agent gets the history hooks for
//! agent history. An agent gets the prompt hook if desktop capture is on and Atuin's history hooks
//! or MCP server are in the agent. A hook that the run doesn't change stays as it is, even if
//! another `atuin` wrote it.

use atuin_common::harnesstools::mcp::InstallMcp as _;
use atuin_common::harnesstools::{
    AnyHarness, Harness as _, HookChange, HookChanges, HookSet, InstallHookError,
};

use super::{
    AgentChanges, Changes, Found, Status, Step, Updates, desktop, join_with_and, send, summary,
};

/// Whether desktop capture is on once setup is done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CaptureOn {
    On,
    Off,
}

impl From<bool> for CaptureOn {
    fn from(enabled: bool) -> Self {
        if enabled {
            Self::On
        } else {
            Self::Off
        }
    }
}

/// Which agents a run brings in line with what capture wants of the prompt hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PromptReach {
    /// The agents whose history hooks the run changes.
    ChangedAgents,
    /// Every agent, so that an agent that has the prompt hook without needing it loses it.
    #[cfg_attr(
        all(not(feature = "desktop-capture"), not(test)),
        expect(dead_code, reason = "only a run that sets up desktop capture reaches every agent")
    )]
    EveryAgent,
}

/// What a run does about the agents' prompt hooks, which add recent desktop activity to each
/// prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PromptHooks {
    /// Whether the agents that the run reaches get the prompt hook. With capture on, an agent gets
    /// the prompt hook if Atuin's history hooks or MCP server are in the agent.
    pub(super) capture: CaptureOn,
    pub(super) reach: PromptReach,
}

/// Makes the changes to the agents' hooks that `changes` and `prompt` call for, and says what that
/// did. `found` holds the hooks that the agents had as setup started.
pub(super) async fn apply(
    found: &Found,
    changes: &AgentChanges,
    prompt: PromptHooks,
    tx: &Updates,
) {
    let history_changes = changes.hooks.as_ref();
    if history_changes.is_some_and(|changes| !changes.add.is_empty() || !changes.remove.is_empty())
    {
        send(tx, Step::AgentHooks, Status::Running("Recording what your agents run".into()));
    }
    let mut report = Report::default();
    for &agent in AnyHarness::all() {
        let history = history_change(history_changes, agent);
        if history == HookChange::Keep && prompt.reach == PromptReach::ChangedAgents {
            continue;
        }
        let had = found.connection(agent).hooks;
        let mcp = || McpServer::read(agent);
        if let Some(target) = target(agent, had, history, prompt.capture, mcp).await {
            report.add(target, agent.change_hooks(target.changes).await);
        }
    }
    report.send(tx);
}

/// Takes the prompt hook out of every agent, for capture that turned off after [`apply`] changed
/// the agents' hooks.
#[cfg(feature = "desktop-capture")]
pub(super) async fn take_prompt_hooks_out(tx: &Updates) {
    let changes = HookChanges {
        history: HookChange::Keep,
        prompt: HookChange::Remove,
    };
    let mut report = Report::default();
    for &agent in AnyHarness::all().iter().filter(|agent| agent.offered_hooks().prompt) {
        let target = |had| Target {
            agent,
            had,
            changes,
        };
        match agent.hooks().await {
            Ok(had) if had.prompt => report.add(target(had), agent.change_hooks(changes).await),
            Ok(_) => {}
            // The prompt hook might be in a config that setup can't read.
            Err(err) => report.add(target(HookSet::NONE), Err(err)),
        }
    }
    report.send(tx);
}

/// What `changes` does to `agent`'s history hooks.
fn history_change(changes: Option<&Changes<AnyHarness>>, agent: AnyHarness) -> HookChange {
    let has = |agents: &[AnyHarness]| agents.iter().any(|a| a.name() == agent.name());
    match changes {
        Some(changes) if has(&changes.add) => HookChange::Install,
        Some(changes) if has(&changes.remove) => HookChange::Remove,
        _ => HookChange::Keep,
    }
}

/// Whether Atuin's MCP server is in an agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum McpServer {
    In,
    Out,
    /// Setup couldn't read the agent's MCP config.
    Unknown,
}

impl McpServer {
    async fn read(agent: AnyHarness) -> Self {
        match agent.has_mcp().await {
            Ok(true) => Self::In,
            Ok(false) => Self::Out,
            Err(err) => {
                tracing::debug!(
                    ?err,
                    agent = agent.name(),
                    "can't tell whether it has atuin's mcp"
                );
                Self::Unknown
            }
        }
    }
}

/// The changes that a run makes to one agent's hooks.
#[derive(Clone, Copy, Debug)]
struct Target {
    agent: AnyHarness,
    /// The hooks that the agent had as setup started.
    had: HookSet,
    changes: HookChanges,
}

/// The changes that the run makes to `agent`'s hooks, which `had` the hooks as setup started, or
/// `None` if the run leaves them as they are.
///
/// `history` is what the run does to the history hooks. Setup awaits `mcp`, which reads whether
/// Atuin's MCP server is in the agent now, only if the prompt hook depends on the MCP server.
async fn target(
    agent: AnyHarness,
    had: HookSet,
    history: HookChange,
    capture: CaptureOn,
    mcp: impl AsyncFnOnce() -> McpServer,
) -> Option<Target> {
    let changes = HookChanges {
        history,
        prompt: prompt_change(agent, had, history, capture, mcp).await,
    };
    (changes != HookChanges::KEEP).then_some(Target {
        agent,
        had,
        changes,
    })
}

/// What the run does to `agent`'s prompt hook. The arguments are those of [`target`].
async fn prompt_change(
    agent: AnyHarness,
    had: HookSet,
    history: HookChange,
    capture: CaptureOn,
    mcp: impl AsyncFnOnce() -> McpServer,
) -> HookChange {
    if !agent.offered_hooks().prompt {
        return HookChange::Keep;
    }
    let recording = HookChanges {
        history,
        ..HookChanges::KEEP
    }
    .after(had)
    .history;
    let wanted = match capture {
        CaptureOn::Off => false,
        CaptureOn::On if recording => true,
        CaptureOn::On => match mcp().await {
            McpServer::In => true,
            McpServer::Out => false,
            McpServer::Unknown => return HookChange::Keep,
        },
    };
    match (wanted, had.prompt) {
        // A run that installs the history hooks writes the prompt hook afresh with them.
        (true, false) => HookChange::Install,
        (true, true) if history == HookChange::Install => HookChange::Install,
        (false, true) => HookChange::Remove,
        (true | false, _) => HookChange::Keep,
    }
}

/// Whether `agent` loads new hooks only once restarted, and keeps those it loaded until then:
/// those that load them as extensions, and Kiro, which reads them as a session starts. The rest
/// read them on their next run.
const fn loads_hooks_on_restart(agent: AnyHarness) -> bool {
    matches!(
        agent,
        AnyHarness::Amp(_) | AnyHarness::Kiro(_) | AnyHarness::Opencode(_) | AnyHarness::Pi(_)
    )
}

/// What changing the agents' hooks did, for the summary.
#[derive(Debug, Default)]
struct Report {
    hooked: Vec<&'static str>,
    /// Of [`Self::hooked`], those that load the hooks once restarted.
    restart: Vec<&'static str>,
    unhooked: Vec<&'static str>,
    /// Of [`Self::unhooked`], those that keep running the hooks until restarted.
    unload: Vec<&'static str>,
    /// The agents that the history hooks couldn't go into, each with its error.
    failed: Vec<String>,
    /// The agents that the history hooks couldn't come out of, each with its error.
    stuck: Vec<String>,
    /// The agents that lost the prompt hook and kept the history hooks as they were.
    prompt_removed: Vec<&'static str>,
    prompt_failures: Vec<String>,
}

impl Report {
    /// Adds what making the changes of `target` did, which `result` says.
    fn add(&mut self, target: Target, result: Result<HookSet, InstallHookError>) {
        let Target {
            agent,
            had,
            changes,
        } = target;
        let name = agent.display_name();
        let runs = match result {
            Ok(runs) => runs,
            Err(err) => {
                let prompt_failures = &mut self.prompt_failures;
                match changes {
                    HookChanges {
                        history: HookChange::Install,
                        ..
                    } => self.failed.push(format!("{name} ({err})")),
                    HookChanges {
                        history: HookChange::Remove,
                        ..
                    } => self.stuck.push(format!("{name} ({err})")),
                    HookChanges {
                        prompt: HookChange::Install,
                        ..
                    } => prompt_failures
                        .push(format!("couldn't add the prompt hook to {name} ({err})")),
                    HookChanges { .. } => prompt_failures
                        .push(format!("couldn't take the prompt hook out of {name} ({err})")),
                }
                return;
            }
        };
        let restarts = loads_hooks_on_restart(agent);
        let history_went = had.history && !runs.history;
        match changes.history {
            HookChange::Install => {
                self.hooked.push(name);
                if restarts {
                    self.restart.push(name);
                }
            }
            HookChange::Remove if history_went => {
                self.unhooked.push(name);
                if restarts {
                    self.unload.push(name);
                }
            }
            HookChange::Remove | HookChange::Keep => {}
        }
        if had.prompt && !runs.prompt && !history_went {
            self.prompt_removed.push(name);
        }
    }

    /// Says what the history hooks did on their own line, and what the prompt hooks did on the
    /// line of desktop capture, which the prompt hook serves.
    fn send(self, tx: &Updates) {
        let mut done = Vec::new();
        if !self.hooked.is_empty() {
            done.push(format!("recording commands from {}", join_with_and(&self.hooked)));
        }
        if !self.restart.is_empty() {
            done.push(format!("restart {} to load the hooks", join_with_and(&self.restart)));
        }
        if !self.unhooked.is_empty() {
            done.push(format!("took the hooks out of {}", join_with_and(&self.unhooked)));
        }
        if !self.unload.is_empty() {
            done.push(format!("restart {} to stop recording there", join_with_and(&self.unload)));
        }
        let mut failures = Vec::new();
        if !self.failed.is_empty() {
            failures.push(format!("couldn't hook into {}", self.failed.join(", ")));
        }
        if !self.stuck.is_empty() {
            failures.push(format!("couldn't take the hooks out of {}", self.stuck.join(", ")));
        }
        if let Some(status) = summary(done, failures) {
            send(tx, Step::AgentHooks, status);
        }

        let mut done = Vec::new();
        if !self.prompt_removed.is_empty() {
            let removed = join_with_and(&self.prompt_removed);
            done.push(format!("took the prompt hook out of {removed}"));
        }
        if let Some(status) = summary(done, self.prompt_failures) {
            desktop::report_prompt_hooks(status, tx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use atuin_common::env::MockEnv;
    use atuin_common::harnesstools::ccode::Ccode;
    use atuin_common::harnesstools::copilot::Copilot;
    use atuin_common::harnesstools::grok::Grok;
    use atuin_common::harnesstools::pi::Pi;
    use atuin_common::harnesstools::vibe::Vibe;
    use atuin_common::path::PathBufExt as _;
    use rstest::{fixture, rstest};
    use serde_json::json;
    use tokio::sync::mpsc;

    use super::super::connections;
    use super::super::tests::found;
    use super::*;

    const CLAUDE: AnyHarness = AnyHarness::ClaudeCode(Ccode);
    const COPILOT: AnyHarness = AnyHarness::Copilot(Copilot);

    const fn changes(history: HookChange, prompt: HookChange) -> HookChanges {
        HookChanges { history, prompt }
    }

    /// An agent gets the history hooks for agent history, and the prompt hook if capture is on and
    /// Atuin's history hooks or MCP server are in the agent. A hook that the run doesn't need to
    /// change stays as it is.
    #[rstest]
    #[case::mcp_alone(
        CLAUDE,
        HookSet::NONE,
        HookChange::Keep,
        CaptureOn::On,
        McpServer::In,
        Some(changes(HookChange::Keep, HookChange::Install))
    )]
    #[case::mcp_unknown(
        COPILOT,
        HookSet::PROMPT,
        HookChange::Keep,
        CaptureOn::On,
        McpServer::Unknown,
        None
    )]
    #[case::prompt_alone(
        COPILOT,
        HookSet::PROMPT,
        HookChange::Keep,
        CaptureOn::On,
        McpServer::Out,
        Some(changes(HookChange::Keep, HookChange::Remove))
    )]
    #[case::history_off_without_mcp(
        CLAUDE,
        HookSet::ALL,
        HookChange::Remove,
        CaptureOn::On,
        McpServer::Out,
        Some(changes(HookChange::Remove, HookChange::Remove))
    )]
    #[case::history_off_beside_mcp(
        COPILOT,
        HookSet::ALL,
        HookChange::Remove,
        CaptureOn::On,
        McpServer::In,
        Some(changes(HookChange::Remove, HookChange::Keep))
    )]
    #[case::history_on(
        COPILOT,
        HookSet::NONE,
        HookChange::Install,
        CaptureOn::On,
        McpServer::Out,
        Some(changes(HookChange::Install, HookChange::Install))
    )]
    #[case::history_on_again(
        COPILOT,
        HookSet::ALL,
        HookChange::Install,
        CaptureOn::On,
        McpServer::Out,
        Some(changes(HookChange::Install, HookChange::Install))
    )]
    #[case::history_on_capture_off(
        COPILOT,
        HookSet::NONE,
        HookChange::Install,
        CaptureOn::Off,
        McpServer::In,
        Some(changes(HookChange::Install, HookChange::Keep))
    )]
    #[case::history_kept_capture_off(
        CLAUDE,
        HookSet::ALL,
        HookChange::Keep,
        CaptureOn::Off,
        McpServer::In,
        Some(changes(HookChange::Keep, HookChange::Remove))
    )]
    #[case::history_kept_capture_on(
        COPILOT,
        HookSet::ALL,
        HookChange::Keep,
        CaptureOn::On,
        McpServer::Out,
        None
    )]
    #[case::nothing(CLAUDE, HookSet::NONE, HookChange::Keep, CaptureOn::On, McpServer::Out, None)]
    #[case::no_prompt_hook_offered(
        AnyHarness::Grok(Grok),
        HookSet::NONE,
        HookChange::Keep,
        CaptureOn::On,
        McpServer::In,
        None
    )]
    #[case::plugin_kept(
        AnyHarness::Pi(Pi::PI),
        HookSet::HISTORY,
        HookChange::Keep,
        CaptureOn::On,
        McpServer::In,
        None
    )]
    #[case::prompt_hook_alone_offered(
        AnyHarness::Vibe(Vibe),
        HookSet::NONE,
        HookChange::Keep,
        CaptureOn::On,
        McpServer::In,
        Some(changes(HookChange::Keep, HookChange::Install))
    )]
    #[tokio::test]
    async fn each_agent_gets_the_changes_that_the_run_calls_for(
        #[case] agent: AnyHarness,
        #[case] had: HookSet,
        #[case] history: HookChange,
        #[case] capture: CaptureOn,
        #[case] mcp: McpServer,
        #[case] expected: Option<HookChanges>,
    ) {
        let target = target(agent, had, history, capture, async || mcp).await;

        assert_eq!(target.map(|target| target.changes), expected);
    }

    /// Setup reads the MCP config only if the prompt hook depends on the MCP server: capture is on,
    /// the agent offers the prompt hook, and the agent won't have the history hooks.
    #[rstest]
    #[case::capture_off(COPILOT, HookChange::Keep, CaptureOn::Off, false)]
    #[case::recording(COPILOT, HookChange::Install, CaptureOn::On, false)]
    #[case::no_prompt_hook_offered(AnyHarness::Grok(Grok), HookChange::Keep, CaptureOn::On, false)]
    #[case::not_recording(COPILOT, HookChange::Remove, CaptureOn::On, true)]
    #[tokio::test]
    async fn the_mcp_config_is_read_only_when_it_matters(
        #[case] agent: AnyHarness,
        #[case] history: HookChange,
        #[case] capture: CaptureOn,
        #[case] read: bool,
    ) {
        let reads = AtomicUsize::new(0);
        let mcp = async || {
            reads.fetch_add(1, Ordering::Relaxed);
            McpServer::Out
        };

        target(agent, HookSet::HISTORY, history, capture, mcp).await;

        assert_eq!(reads.into_inner(), usize::from(read));
    }

    /// History hooks that come out take their prompt hook with them, which the summary tells only
    /// as the history hooks coming out. A prompt hook that comes out on its own is told as itself.
    #[rstest]
    #[case::with_history(CLAUDE, HookSet::ALL, HookChanges::exactly(HookSet::NONE), HookSet::NONE, &["Claude Code"], &[])]
    #[case::alone(COPILOT, HookSet::PROMPT, HookChanges { history: HookChange::Keep, prompt: HookChange::Remove }, HookSet::NONE, &[], &["Copilot"])]
    #[case::beside_history(COPILOT, HookSet::ALL, HookChanges { history: HookChange::Keep, prompt: HookChange::Remove }, HookSet::HISTORY, &[], &["Copilot"])]
    #[case::held_by_history(CLAUDE, HookSet::ALL, HookChanges { history: HookChange::Keep, prompt: HookChange::Remove }, HookSet::ALL, &[], &[])]
    fn the_summary_tells_what_came_out(
        #[case] agent: AnyHarness,
        #[case] had: HookSet,
        #[case] changes: HookChanges,
        #[case] runs: HookSet,
        #[case] unhooked: &[&str],
        #[case] prompt_removed: &[&str],
    ) {
        let mut report = Report::default();

        report.add(
            Target {
                agent,
                had,
                changes,
            },
            Ok(runs),
        );

        assert_eq!(report.unhooked, unhooked);
        assert_eq!(report.prompt_removed, prompt_removed);
    }

    /// A home of its own that the agents' configs resolve into, for as long as it lives.
    struct AgentHome {
        dir: tempfile::TempDir,
        _env: MockEnv,
    }

    #[fixture]
    fn agent_home() -> AgentHome {
        let dir = tempfile::tempdir().unwrap();
        let env = MockEnv::install();
        env.set("HOME", dir.path());
        AgentHome { dir, _env: env }
    }

    impl AgentHome {
        /// Copilot's file of Atuin's hooks in this home.
        fn copilot_hooks(&self) -> PathBuf {
            self.dir.path().join(".copilot").joined("hooks").joined("atuin.json")
        }
    }

    /// Gives `agent` Atuin's MCP server, as its config would hold it.
    fn add_mcp_server(agent: AnyHarness) {
        let mcp = json!({"mcpServers": {"atuin": {"command": "atuin", "args": ["mcp"]}}});
        let path = agent.mcp_config_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, mcp.to_string()).unwrap();
    }

    /// Runs [`apply`] as setup would after finding the agents as they are now.
    async fn apply_to_the_agents_here(changes: &AgentChanges, prompt: PromptHooks) {
        assert!(
            atuin_common::env::mocked_vars().is_some(),
            "a test changes the agents' hooks only in a mock home",
        );
        let mut found = found();
        found.connections = connections().await;
        let (tx, _rx) = mpsc::unbounded_channel();
        apply(&found, changes, prompt, &tx).await;
    }

    const NO_CHANGES: AgentChanges = AgentChanges {
        hooks: None,
        mods: None,
        mcp: None,
    };

    const fn every_agent(capture: CaptureOn) -> PromptHooks {
        PromptHooks {
            capture,
            reach: PromptReach::EveryAgent,
        }
    }

    /// The agents whose prompt hook is a hook of its own, one of each kind of config.
    const PROMPT_HOOK_AGENTS: [AnyHarness; 2] = [CLAUDE, COPILOT];

    /// An agent with Atuin's MCP server alone gets the prompt hook alone if capture is on, and
    /// loses the prompt hook once capture is off.
    #[rstest]
    #[tokio::test]
    #[expect(clippy::future_not_send, reason = "the mock environment belongs to this thread")]
    async fn an_mcp_server_alone_gets_the_prompt_hook(
        #[from(agent_home)] AgentHome { .. }: AgentHome,
    ) {
        PROMPT_HOOK_AGENTS.into_iter().for_each(add_mcp_server);

        apply_to_the_agents_here(&NO_CHANGES, every_agent(CaptureOn::On)).await;
        for agent in PROMPT_HOOK_AGENTS {
            assert_eq!(agent.hooks().await.unwrap(), HookSet::PROMPT, "{}", agent.name());
        }

        apply_to_the_agents_here(&NO_CHANGES, every_agent(CaptureOn::Off)).await;
        for agent in PROMPT_HOOK_AGENTS {
            assert_eq!(agent.hooks().await.unwrap(), HookSet::NONE, "{}", agent.name());
        }
    }

    /// An agent that the run means to connect gets the prompt hook only if the MCP server went in.
    /// For example, the server doesn't go in when the agent's CLI isn't in `PATH`.
    #[rstest]
    #[tokio::test]
    #[expect(clippy::future_not_send, reason = "the mock environment belongs to this thread")]
    async fn a_skipped_mcp_server_brings_no_prompt_hook(
        #[from(agent_home)] AgentHome { .. }: AgentHome,
    ) {
        let changes = AgentChanges {
            mcp: Some(Changes {
                add: vec![COPILOT],
                remove: Vec::new(),
            }),
            ..NO_CHANGES
        };

        apply_to_the_agents_here(&changes, every_agent(CaptureOn::On)).await;

        assert_eq!(COPILOT.hooks().await.unwrap(), HookSet::NONE);
    }

    /// A prompt hook in an agent without Atuin's history hooks or MCP server comes out.
    #[rstest]
    #[tokio::test]
    #[expect(clippy::future_not_send, reason = "the mock environment belongs to this thread")]
    async fn the_prompt_hook_alone_is_taken_out(#[from(agent_home)] AgentHome { .. }: AgentHome) {
        COPILOT.change_hooks(HookChanges::exactly(HookSet::PROMPT)).await.unwrap();

        apply_to_the_agents_here(&NO_CHANGES, every_agent(CaptureOn::On)).await;

        assert_eq!(COPILOT.hooks().await.unwrap(), HookSet::NONE);
    }

    /// A prompt hook stays in an agent whose MCP config setup can't read.
    #[rstest]
    #[tokio::test]
    #[expect(clippy::future_not_send, reason = "the mock environment belongs to this thread")]
    async fn an_unreadable_mcp_config_keeps_the_prompt_hook(
        #[from(agent_home)] AgentHome { .. }: AgentHome,
    ) {
        COPILOT.change_hooks(HookChanges::exactly(HookSet::PROMPT)).await.unwrap();
        let path = COPILOT.mcp_config_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "{").unwrap();

        apply_to_the_agents_here(&NO_CHANGES, every_agent(CaptureOn::On)).await;

        assert_eq!(COPILOT.hooks().await.unwrap(), HookSet::PROMPT);
    }

    /// Turning agent history off keeps the prompt hook in an agent with Atuin's MCP server.
    #[rstest]
    #[tokio::test]
    #[expect(clippy::future_not_send, reason = "the mock environment belongs to this thread")]
    async fn the_mcp_server_keeps_the_prompt_hook_as_the_history_hooks_go(
        #[from(agent_home)] AgentHome { .. }: AgentHome,
    ) {
        for agent in PROMPT_HOOK_AGENTS {
            add_mcp_server(agent);
            agent.change_hooks(HookChanges::exactly(HookSet::ALL)).await.unwrap();
        }
        let changes = AgentChanges {
            hooks: Some(Changes {
                add: Vec::new(),
                remove: PROMPT_HOOK_AGENTS.to_vec(),
            }),
            ..NO_CHANGES
        };

        apply_to_the_agents_here(&changes, every_agent(CaptureOn::On)).await;

        for agent in PROMPT_HOOK_AGENTS {
            assert_eq!(agent.hooks().await.unwrap(), HookSet::PROMPT, "{}", agent.name());
        }
    }

    /// A run that changes only capture leaves history hooks as another `atuin` wrote them, and adds
    /// the prompt hook beside them.
    #[rstest]
    #[tokio::test]
    #[expect(clippy::future_not_send, reason = "the mock environment belongs to this thread")]
    async fn capture_leaves_another_atuins_history_hooks_as_they_are(agent_home: AgentHome) {
        let theirs =
            json!({"type": "command", "exec": "/opt/atuin/bin/atuin", "args": ["hook", "copilot"]});
        let stage = json!([{"matcher": "^Bash$", "hooks": [theirs]}]);
        let hooks = json!({"version": 1, "hooks": {"PreToolUse": stage, "PostToolUse": stage}});
        let path = agent_home.copilot_hooks();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, hooks.to_string()).unwrap();

        apply_to_the_agents_here(&NO_CHANGES, every_agent(CaptureOn::On)).await;

        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(after["hooks"]["PreToolUse"], stage);
        assert_eq!(after["hooks"]["PostToolUse"], stage);
        assert_eq!(COPILOT.hooks().await.unwrap(), HookSet::ALL);
    }

    /// Claude Code's history hooks run the prompt hook already, so capture that changes leaves
    /// them as they are.
    #[rstest]
    #[tokio::test]
    #[expect(clippy::future_not_send, reason = "the mock environment belongs to this thread")]
    async fn claude_codes_history_hooks_stay_as_capture_changes(agent_home: AgentHome) {
        CLAUDE.change_hooks(HookChanges::exactly(HookSet::HISTORY)).await.unwrap();
        let settings = agent_home.dir.path().join(".claude").joined("settings.json");
        let before = std::fs::read_to_string(&settings).unwrap();

        for capture in [CaptureOn::On, CaptureOn::Off] {
            apply_to_the_agents_here(&NO_CHANGES, every_agent(capture)).await;
            assert_eq!(std::fs::read_to_string(&settings).unwrap(), before);
        }
    }
}
