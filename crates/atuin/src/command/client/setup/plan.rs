//! What setup sets up: the choices on its first screen and their flags, and how they depend on
//! each other.

use atuin_client::meta::SyncChoice;
use atuin_client::settings::SyncMode;
use clap::{Arg, ArgAction, ArgMatches, Command, FromArgMatches};

use super::super::init::Shell;
use super::agents::{AnyHarness, Harness};
use super::form::{Choice, Flag, Form, Needs, Visit, toggles};
use super::{
    AGENTS, DESKTOP_CAPTURE, Found, HUB, Hub, MODS, OffBecause, SYNC, Sync, THREADS, parse_sync,
};

/// Whether setup asks the user to confirm the plan before setup sets the plan up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Confirm {
    /// The first screen shows the plan, and the user confirms it there.
    Ask,
    /// Setup sets the plan up without asking, as with `--yes`, with `--only`, or when there isn't
    /// a terminal to ask on.
    Yes,
}

/// What setup asks about here, besides what this atuin was built with. What it doesn't ask
/// about, it leaves as it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "what setup asks about, each yes or no")]
pub(super) struct Asks {
    /// Agents' threads, commands and search, when there are agents here to ask about or the
    /// flags name some.
    pub(super) agents: bool,
    /// Atuin Hub, with `--hub` or `--no-hub`.
    pub(super) hub: bool,
    /// Whether Atuin holds commands or threads here already, which agents can search without
    /// capturing more.
    pub(super) searchable: bool,
    /// Whether `--only --no-shell-history` takes shell history out, of the shells named beside it.
    pub(super) unhooks: bool,
    /// Whether `--no-desktop-capture` removes what setup wrote for desktop capture. The flag
    /// removes it even when capture is already off.
    pub(super) removes_desktop_capture: bool,
    /// Whether desktop capture is off and turning it on requires running setup at the console
    /// screen.
    ///
    /// On platforms that tie capture permissions to a graphical console login, only the user at
    /// the screen can grant the permission and start a daemon that runs again at each login.
    pub(super) away_from_screen: bool,
}

/// What to set up, as chosen on the first screen and by the flags. Setup sets up its
/// [`Form::effective`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Plan {
    pub(super) asks: Asks,
    pub(super) shell: ShellHistory,
    pub(super) shells: Shells,
    pub(super) output: OutputCapture,
    pub(super) desktop_capture: DesktopCapture,
    pub(super) desktop_apps: DesktopApps,
    pub(super) threads: Threads,
    pub(super) agent_history: AgentHistory,
    pub(super) agents: Agents,
    pub(super) ctrl_r: CtrlR,
    pub(super) up_arrow: UpArrow,
    pub(super) ai_resume: AiResume,
    pub(super) mcp: Mcp,
    pub(super) mods: Mods,
    pub(super) daemon: Daemon,
    pub(super) sync: Sync,
    pub(super) sync_mode: SyncModeChoice,
    pub(super) atuin_hub: AtuinHub,
    pub(super) upload_threads: UploadThreads,
    pub(super) backfill: Backfill,
}

toggles! {
    /// Capturing shell history, which hooks the shells setup knows.
    ShellHistory("shell-history", "Capture") {
        on: "Capture your shell history",
        off: "Don't capture your shell history",
    }
    /// Capturing what commands print, through the pty proxy that `atuin init` starts.
    OutputCapture("output-capture", "Capture") {
        on: "Capture what your commands print",
        off: "Don't capture what your commands print",
    }
    /// Capturing what the desktop's windows show, through the daemon's desktop capture helper.
    DesktopCapture("desktop-capture", "Capture"; hidden = !DESKTOP_CAPTURE) {
        on: "Capture what your desktop's windows show",
        off: "Don't capture your desktop",
    }
    /// Capturing the agents' threads.
    Threads("threads", "Capture") {
        on: "Capture your conversations with your agents",
        off: "Don't capture your conversations with your agents",
    }
    /// Recording the commands the agents run, through their hooks.
    AgentHistory("agent-history", "Capture") {
        on: "Capture the commands your agents run",
        off: "Don't capture the commands your agents run",
    }
    CtrlR("ctrl-r", "Search") {
        on: "Search with ctrl-r",
        off: "Leave ctrl-r to your shell",
    }
    UpArrow("up-arrow", "Search") {
        on: "Search with the up arrow",
        off: "Leave the up arrow to your shell",
    }
    /// Binding ctrl-t to `atuin resume`.
    AiResume("ai-resume", "Search") {
        on: "Resume agent threads with ctrl-t",
        off: "Leave ctrl-t to your shell",
    }
    /// Letting the agents search Atuin over MCP.
    Mcp("mcp", "Search") {
        on: "Let your agents search Atuin over MCP",
        off: "Don't let your agents search Atuin over MCP",
    }
    /// Atuin's mod in the agents with Atuin's hooks.
    Mods("mods") {
        on: "Install Atuin's mod in the agents that have Atuin's hooks",
        off: "Take Atuin's mod out of your agents",
    }
    /// Running the daemon, which searches and captures in the background.
    Daemon("daemon") {
        on: "Run the daemon, which thread and output capture need",
        off: "Stop the daemon, and keep it off",
    }
    // Hidden until uploading to Atuin Hub ships. 18.24.8 shipped it as `--teams`.
    AtuinHub("hub", "Sync"; hidden = true; alias = "teams") {
        on: "Turn on Atuin Hub",
        off: "Turn off Atuin Hub",
    }
    /// Atuin Hub uploading what this machine has already, as well as what Atuin records
    /// from now on.
    Backfill("backfill", "Sync"; hidden = true) {
        on: "Upload what this machine has already to Atuin Hub",
        off: "Upload only what Atuin records from now on",
    }
}

impl Flag for Sync {
    fn args(cmd: Command) -> Command {
        cmd.arg(
            Arg::new("sync")
                .long("sync")
                .value_name("cloud|off|URL")
                .value_parser(parse_sync)
                .overrides_with("sync")
                .help("Where to sync: `cloud`, `off`, or your own server's address")
                .help_heading("Sync"),
        )
    }

    fn from_args(matches: &ArgMatches) -> Option<Self> {
        matches.get_one::<Self>("sync").cloned()
    }

    fn flag(&self) -> String {
        match self {
            Self::Cloud => "--sync cloud".to_owned(),
            Self::Server(address) => format!("--sync {address}"),
            Self::Off(_) => "--sync off".to_owned(),
        }
    }
}

/// How this machine syncs encrypted records, as set with `--sync-mode`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SyncModeChoice(pub(super) SyncMode);

fn parse_sync_mode(value: &str) -> Result<SyncMode, String> {
    SyncMode::EACH
        .into_iter()
        .find(|mode| mode.as_str() == value)
        .ok_or_else(|| "expected full, upload, download or off".to_owned())
}

impl Flag for SyncModeChoice {
    fn args(cmd: Command) -> Command {
        cmd.arg(
            Arg::new("sync-mode")
                .long("sync-mode")
                .value_name("full|upload|download|off")
                .value_parser(parse_sync_mode)
                .overrides_with("sync-mode")
                .help("How to sync encrypted records: `full`, `upload`, `download`, or `off`")
                .help_heading("Sync"),
        )
    }

    fn from_args(matches: &ArgMatches) -> Option<Self> {
        matches.get_one::<SyncMode>("sync-mode").copied().map(Self)
    }

    fn flag(&self) -> String {
        format!("--sync-mode {}", self.0.as_str())
    }
}

/// Which agent threads Atuin Hub uploads, as setup writes the user's own `atuin.lua`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ThreadUploads {
    #[default]
    All,
    /// Those started in a workspace: at or under a project's config file, `.atuin.lua` say.
    Workspaces,
    Off,
}

impl ThreadUploads {
    pub(super) const EACH: [Self; 3] = [Self::All, Self::Workspaces, Self::Off];

    /// Its value of `--upload-threads`.
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Workspaces => "workspaces",
            Self::Off => "off",
        }
    }
}

/// Which agent threads Atuin Hub uploads while it's on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct UploadThreads(pub(super) ThreadUploads);

fn parse_thread_uploads(value: &str) -> Result<ThreadUploads, String> {
    ThreadUploads::EACH
        .into_iter()
        .find(|uploads| uploads.as_str() == value)
        .ok_or_else(|| "expected all, workspaces or off".to_owned())
}

impl Flag for UploadThreads {
    fn args(cmd: Command) -> Command {
        cmd.arg(
            Arg::new("upload-threads")
                .long("upload-threads")
                .value_name("all|workspaces|off")
                .value_parser(parse_thread_uploads)
                .overrides_with("upload-threads")
                // Hidden until uploading to Atuin Hub ships.
                .hide(true)
                .help(
                    "Which agent threads Atuin Hub uploads: all, those started in a workspace, or \
                     none",
                )
                .help_heading("Sync"),
        )
    }

    fn from_args(matches: &ArgMatches) -> Option<Self> {
        matches.get_one::<ThreadUploads>("upload-threads").copied().map(Self)
    }

    fn flag(&self) -> String {
        format!("--upload-threads {}", self.0.as_str())
    }
}

/// Whether `desktop_capture.apps` already lists at least one application.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ListedApps {
    /// The config already lists at least one application.
    #[cfg_attr(
        not(feature = "desktop-capture"),
        expect(dead_code, reason = "only desktop capture reads the config's list")
    )]
    Populated,
    /// The config does not list specific applications.
    #[default]
    Empty,
}

/// Which applications desktop capture reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DesktopApps {
    /// Every application, which setup proposes.
    All,
    /// Those that `desktop_capture.apps` lists, which may be none. When desktop capture is off,
    /// setup leaves the list as it is.
    #[default]
    Listed,
}

impl DesktopApps {
    const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Listed => "listed",
        }
    }
}

/// What the config says about desktop capture, as setup found it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FoundDesktop {
    /// Whether capture is on.
    pub(super) capture: bool,
    /// Which applications the first screen offers.
    pub(super) apps: DesktopApps,
    pub(super) listed: ListedApps,
}

impl Default for FoundDesktop {
    /// Capture is off and doesn't list any application, as in a config without its section.
    fn default() -> Self {
        Self {
            capture: false,
            apps: DesktopApps::All,
            listed: ListedApps::Empty,
        }
    }
}

fn parse_desktop_apps(value: &str) -> Result<DesktopApps, String> {
    [DesktopApps::All, DesktopApps::Listed]
        .into_iter()
        .find(|apps| apps.as_str() == value)
        .ok_or_else(|| "expected all or listed".to_owned())
}

impl Flag for DesktopApps {
    fn args(cmd: Command) -> Command {
        cmd.arg(
            Arg::new("desktop-apps")
                .long("desktop-apps")
                .value_name("all|listed")
                .value_parser(parse_desktop_apps)
                .overrides_with("desktop-apps")
                .help(
                    "Which applications desktop capture reads: all of them, or those that \
                     `desktop_capture.apps` lists",
                )
                .help_heading("Capture")
                .hide(!DESKTOP_CAPTURE),
        )
    }

    fn from_args(matches: &ArgMatches) -> Option<Self> {
        matches.get_one::<Self>("desktop-apps").copied()
    }

    fn flag(&self) -> String {
        format!("--desktop-apps {}", self.as_str())
    }
}

/// The shells setup hooks into: those `atuin init` knows that setup can write the rc file of.
pub(super) const HOOKABLE: [Shell; 4] = [Shell::Zsh, Shell::Bash, Shell::Fish, Shell::PowerShell];

/// The shells setup hooks into, of [`HOOKABLE`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Shells(pub(super) Vec<Shell>);

/// The agents setup hooks into and connects to Atuin's MCP server.
#[derive(Clone, Debug, Default)]
pub(super) struct Agents(pub(super) Vec<AnyHarness>);

impl PartialEq for Agents {
    fn eq(&self, other: &Self) -> bool {
        self.0.iter().map(Harness::name).eq(other.0.iter().map(Harness::name))
    }
}

impl Eq for Agents {}

fn parse_shell(name: &str) -> Result<Shell, String> {
    HOOKABLE.into_iter().find(|shell| shell.name() == name).ok_or_else(|| {
        let names: Vec<_> = HOOKABLE.iter().map(|shell| shell.name()).collect();
        format!("setup hooks into {}", names.join(", "))
    })
}

fn parse_agent(name: &str) -> Result<AnyHarness, String> {
    AnyHarness::from_name(name).map_err(|e| e.to_string())
}

impl Flag for Shells {
    fn args(cmd: Command) -> Command {
        cmd.arg(
            Arg::new("shells")
                .long("shells")
                .value_name("SHELL")
                .value_delimiter(',')
                .action(ArgAction::Append)
                .value_parser(parse_shell)
                .help("The shells to hook into: zsh, bash, fish and powershell")
                .help_heading("Capture"),
        )
    }

    fn from_args(matches: &ArgMatches) -> Option<Self> {
        matches.get_many::<Shell>("shells").map(|shells| Self(shells.copied().collect()))
    }

    fn flag(&self) -> String {
        let names: Vec<_> = self.0.iter().map(|shell| shell.name()).collect();
        format!("--shells {}", names.join(","))
    }
}

impl Flag for Agents {
    fn args(cmd: Command) -> Command {
        let names: Vec<_> = AnyHarness::all().iter().map(Harness::name).collect();
        cmd.arg(
            Arg::new("agents")
                .long("agents")
                .value_name("AGENT")
                .value_delimiter(',')
                .action(ArgAction::Append)
                .value_parser(parse_agent)
                .help(format!("The agents to hook into and connect, of {}", names.join(", ")))
                .help_heading("Capture"),
        )
    }

    fn from_args(matches: &ArgMatches) -> Option<Self> {
        matches.get_many::<AnyHarness>("agents").map(|agents| Self(agents.copied().collect()))
    }

    fn flag(&self) -> String {
        let names: Vec<_> = self.0.iter().map(Harness::name).collect();
        format!("--agents {}", names.join(","))
    }
}

impl Form for Plan {
    fn visit(&mut self, visit: &mut impl Visit<Self>) {
        visit.field(&mut self.shell);
        visit.field(&mut self.shells);
        visit.field(&mut self.output);
        visit.field(&mut self.desktop_capture);
        visit.field(&mut self.desktop_apps);
        visit.field(&mut self.threads);
        visit.field(&mut self.agent_history);
        visit.field(&mut self.agents);
        visit.field(&mut self.ctrl_r);
        visit.field(&mut self.up_arrow);
        visit.field(&mut self.ai_resume);
        visit.field(&mut self.mcp);
        visit.field(&mut self.mods);
        visit.field(&mut self.daemon);
        visit.field(&mut self.sync);
        visit.field(&mut self.sync_mode);
        visit.field(&mut self.atuin_hub);
        visit.field(&mut self.upload_threads);
        visit.field(&mut self.backfill);
    }
}

/// Whether setup asks about the agents here.
const fn agents(plan: &Plan) -> Result<(), &'static str> {
    if !AGENTS {
        Err("this atuin was built without agent support")
    } else if plan.asks.agents {
        Ok(())
    } else {
        Err("there's no coding agent on this machine")
    }
}

const fn needs(on: bool, needs: Needs) -> Result<(), Needs> {
    if on {
        Ok(())
    } else {
        Err(needs)
    }
}

const SHELL_HISTORY: Needs = Needs {
    what: "shell history",
    flags: "`--shell-history`",
};

const THREADS_ON: Needs = Needs {
    what: "threads",
    flags: "`--threads`",
};

const DAEMON: Needs = Needs {
    what: "the daemon",
    flags: "`--daemon`",
};

const SYNCING: Needs = Needs {
    what: "sync",
    flags: "`--sync cloud`, or your own server's address",
};

const AT_SCREEN: Needs = Needs {
    what: "you to run setup at this computer's screen",
    flags: "log in there, then run `atuin setup` in a terminal there",
};

const DESKTOP_CAPTURE_ON: Needs = Needs {
    what: "desktop capture",
    flags: "`--desktop-capture`",
};

const AGENT_HISTORY: Needs = Needs {
    what: "agent history",
    flags: "`--agent-history`",
};

const CONNECTED_AGENT: Needs = Needs {
    what: "a connected agent",
    flags: "`--agents`",
};

const SOMETHING_TO_SEARCH: Needs = Needs {
    what: if DESKTOP_CAPTURE {
        "history, threads, or desktop capture to search"
    } else {
        "history or threads to search"
    },
    flags: if DESKTOP_CAPTURE {
        "`--shell-history`, `--agent-history`, `--threads`, or `--desktop-capture`"
    } else {
        "`--shell-history`, `--agent-history` or `--threads`"
    },
};

const HUB_ON: Needs = Needs {
    what: "Atuin Hub",
    flags: "`--hub`",
};

const BEYOND_WORKSPACES: Needs = Needs {
    what: "threads from outside workspaces",
    flags: "`--upload-threads all`",
};

impl Choice<Plan> for ShellHistory {}

impl Choice<Plan> for OutputCapture {
    fn asked(_: &Plan) -> Result<(), &'static str> {
        if cfg!(all(feature = "pty-proxy", feature = "daemon", unix)) {
            Ok(())
        } else {
            Err("this atuin was built without output capture")
        }
    }

    fn allowed(plan: &Plan) -> Result<(), Needs> {
        needs(plan.shell.0, SHELL_HISTORY)?;
        needs(plan.daemon.0, DAEMON)
    }
}

/// Desktop capture needs the daemon, because the daemon stores what capture reads. Setup asks about
/// desktop capture only where the desktop has an accessibility API that capture reads.
impl Choice<Plan> for DesktopCapture {
    fn asked(_: &Plan) -> Result<(), &'static str> {
        if DESKTOP_CAPTURE {
            Ok(())
        } else {
            Err("this atuin was built without desktop capture")
        }
    }

    fn allowed(plan: &Plan) -> Result<(), Needs> {
        needs(!plan.asks.away_from_screen, AT_SCREEN)?;
        needs(plan.daemon.0, DAEMON)
    }
}

impl Choice<Plan> for DesktopApps {
    fn asked(plan: &Plan) -> Result<(), &'static str> {
        DesktopCapture::asked(plan)
    }

    fn allowed(plan: &Plan) -> Result<(), Needs> {
        needs(plan.desktop_capture.0, DESKTOP_CAPTURE_ON)
    }
}

impl Choice<Plan> for Threads {
    fn asked(plan: &Plan) -> Result<(), &'static str> {
        if !THREADS {
            return Err("this atuin was built without the daemon that captures threads");
        }
        agents(plan)
    }

    fn allowed(plan: &Plan) -> Result<(), Needs> {
        needs(plan.daemon.0, DAEMON)
    }
}

/// The agents' commands come from the hooks of those connected.
impl Choice<Plan> for AgentHistory {
    fn asked(plan: &Plan) -> Result<(), &'static str> {
        agents(plan)
    }

    fn allowed(plan: &Plan) -> Result<(), Needs> {
        needs(!plan.agents.0.is_empty(), CONNECTED_AGENT)
    }
}

/// The keys search shell history.
impl Choice<Plan> for CtrlR {
    fn allowed(plan: &Plan) -> Result<(), Needs> {
        needs(plan.shell.0, SHELL_HISTORY)
    }
}

impl Choice<Plan> for UpArrow {
    fn allowed(plan: &Plan) -> Result<(), Needs> {
        needs(plan.shell.0, SHELL_HISTORY)
    }
}

/// Ctrl-T needs threads because it resumes captured threads, and shell history because
/// `atuin init` binds it.
impl Choice<Plan> for AiResume {
    fn asked(_: &Plan) -> Result<(), &'static str> {
        if cfg!(feature = "ai") {
            Ok(())
        } else {
            Err("this atuin was built without agent support")
        }
    }

    fn allowed(plan: &Plan) -> Result<(), Needs> {
        needs(plan.threads.0, THREADS_ON)?;
        needs(plan.shell.0, SHELL_HISTORY)
    }
}

/// The connected agents search what Atuin holds or captures, so there has to be some.
impl Choice<Plan> for Mcp {
    fn asked(plan: &Plan) -> Result<(), &'static str> {
        agents(plan)
    }

    fn allowed(plan: &Plan) -> Result<(), Needs> {
        needs(!plan.agents.0.is_empty(), CONNECTED_AGENT)?;
        let captures =
            plan.shell.0 || plan.agent_history.0 || plan.threads.0 || plan.desktop_capture.0;
        needs(captures || plan.asks.searchable, SOMETHING_TO_SEARCH)
    }
}

/// The mod goes in the agents with Atuin's hooks.
impl Choice<Plan> for Mods {
    fn asked(plan: &Plan) -> Result<(), &'static str> {
        if !MODS {
            return Err("this atuin was built without Atuin's mod");
        }
        agents(plan)
    }

    fn allowed(plan: &Plan) -> Result<(), Needs> {
        needs(plan.agent_history.0, AGENT_HISTORY)
    }
}

impl Choice<Plan> for Shells {
    fn allowed(plan: &Plan) -> Result<(), Needs> {
        needs(plan.shell.0 || plan.asks.unhooks, SHELL_HISTORY)
    }
}

/// The agents setup connects: it hooks into each and connects it to Atuin's MCP server. Thread
/// capture is one for every agent.
impl Choice<Plan> for Agents {
    fn asked(plan: &Plan) -> Result<(), &'static str> {
        agents(plan)
    }
}

impl Choice<Plan> for Daemon {
    fn asked(_: &Plan) -> Result<(), &'static str> {
        if cfg!(feature = "daemon") {
            Ok(())
        } else {
            Err("this atuin was built without the daemon")
        }
    }
}

impl Choice<Plan> for Sync {
    fn asked(_: &Plan) -> Result<(), &'static str> {
        if SYNC {
            Ok(())
        } else {
            Err("this atuin was built without sync")
        }
    }
}

impl Choice<Plan> for SyncModeChoice {
    fn asked(plan: &Plan) -> Result<(), &'static str> {
        Sync::asked(plan)
    }
}

/// Atuin Hub uploads as the account sync signs in to, from the daemon.
impl Choice<Plan> for AtuinHub {
    fn asked(plan: &Plan) -> Result<(), &'static str> {
        if !HUB {
            Err("this atuin was built without uploads to Atuin Hub")
        } else if plan.asks.hub {
            Ok(())
        } else {
            Err("setup asks about Atuin Hub only with `--hub`")
        }
    }

    fn allowed(plan: &Plan) -> Result<(), Needs> {
        needs(!matches!(plan.sync, Sync::Off(_)), SYNCING)?;
        needs(plan.daemon.0, DAEMON)
    }
}

impl Choice<Plan> for UploadThreads {
    fn asked(plan: &Plan) -> Result<(), &'static str> {
        AtuinHub::asked(plan)
    }

    fn allowed(plan: &Plan) -> Result<(), Needs> {
        needs(plan.atuin_hub.0, HUB_ON)
    }
}

/// Setup asks about the backfill along with Atuin Hub, and allows the backfill only when
/// uploads aren't limited to workspaces.
///
/// TODO(taylordotfish, cc @markovejnovic): The backfill was limited this way because it uploaded
/// other machines' threads too, and this machine can't tell whether another machine's thread
/// started in a workspace. The backfill now uploads only this machine's threads, and the daemon can
/// tell whether each of those started in a workspace, so that reason no longer holds. Reconsider
/// offering the backfill with workspace-only uploads.
impl Choice<Plan> for Backfill {
    fn asked(plan: &Plan) -> Result<(), &'static str> {
        AtuinHub::asked(plan)
    }

    fn allowed(plan: &Plan) -> Result<(), Needs> {
        needs(plan.atuin_hub.0, HUB_ON)?;
        needs(plan.upload_threads.0 != ThreadUploads::Workspaces, BEYOND_WORKSPACES)
    }
}

impl Plan {
    /// What's set up here now, as far as `found` says, asking what `asks` says: the shells that
    /// load Atuin, and the agents it's in. Where none does, or it's in none, those here.
    pub(super) fn from_current_state(found: &Found, asks: Asks) -> Self {
        let shells = if found.inits.is_empty() {
            found.shells.clone()
        } else {
            found.inits.clone()
        };
        let connected = found.connected();
        let agents = if connected.is_empty() {
            found.agents()
        } else {
            connected
        };
        Self {
            asks,
            shell: ShellHistory(found.hooked || !found.inits.is_empty()),
            shells: Shells(shells),
            output: OutputCapture(found.output),
            desktop_capture: DesktopCapture(found.desktop_capture),
            desktop_apps: found.desktop_apps,
            threads: Threads(found.threads),
            agent_history: AgentHistory(!found.hooked_agents().is_empty()),
            agents: Agents(agents),
            ctrl_r: CtrlR(found.keys.ctrl_r),
            up_arrow: UpArrow(found.keys.up_arrow),
            ai_resume: AiResume(found.keys.ai_resume),
            mcp: Mcp(!found.mcp_agents().is_empty()),
            mods: Mods(found.mods()),
            daemon: Daemon(found.daemon),
            sync: found.syncing().unwrap_or_default(),
            sync_mode: SyncModeChoice(found.sync_mode),
            atuin_hub: AtuinHub(found.hub),
            upload_threads: UploadThreads(found.upload_threads),
            backfill: Backfill::default(),
        }
    }

    /// The choices that setup proposes for anything that a flag doesn't set.
    ///
    /// The proposal starts from what's set up on this machine and changes it as follows:
    ///
    /// - Shell history is on.
    /// - The daemon is on, unless the user turned it off.
    /// - The MCP server is on whenever this machine has a coding agent.
    /// - Agent history, thread capture and Atuin's mod are on when Atuin isn't in any agent yet.
    ///   Once Atuin is in an agent, all three stay as they are.
    /// - Sync stays as it is when this machine is signed in. Otherwise, sync is off when `confirm`
    ///   is [`Confirm::Yes`], when the user turned it off in an earlier setup, or when this build
    ///   lacks sync. In every other case, sync uses the configured server, or Atuin Cloud when
    ///   there isn't one.
    /// - Atuin for Teams is on when its flag is given.
    ///
    /// Everything else stays as it is, including output capture and the key bindings. Pass
    /// [`Confirm::Yes`] when nobody is there to sign in.
    #[must_use]
    pub(super) fn proposal(self, found: &Found, confirm: Confirm) -> Self {
        let agents = agents(&self).is_ok();
        let fresh = agents && found.connections.is_empty();
        let sync = match found.syncing() {
            // Left as it is, rather than signing them out.
            Some(syncing) => syncing,
            None if confirm == Confirm::Yes => Sync::Off(OffBecause::NobodyToSignIn),
            None if !SYNC || found.sync_choice == SyncChoice::Disabled => {
                Sync::Off(OffBecause::Chosen)
            }
            None => found.server.clone().map_or(Sync::Cloud, Sync::Server),
        };
        Self {
            shell: ShellHistory(true),
            threads: if fresh {
                Threads(true)
            } else {
                self.threads
            },
            agent_history: if fresh {
                AgentHistory(true)
            } else {
                self.agent_history
            },
            mods: if fresh {
                Mods(true)
            } else {
                self.mods
            },
            mcp: Mcp(agents),
            daemon: Daemon(!found.daemon_off),
            sync,
            atuin_hub: AtuinHub(self.asks.hub),
            ..self
        }
    }

    /// What setup does about Atuin Hub, `None` when it leaves it as it is.
    pub(super) fn hub(&self) -> Option<Hub> {
        AtuinHub::asked(self).ok()?;
        Some(if self.atuin_hub.0 {
            Hub::On {
                backfill: self.backfill.0,
            }
        } else {
            Hub::Off
        })
    }

    /// Whether setup waits for its imports: turning Atuin Hub on restarts the daemon, which
    /// would stop one going in the background, and its upload takes in only what's imported.
    pub(super) fn waits_for_imports(&self) -> bool {
        matches!(self.hub(), Some(Hub::On { .. }))
    }

    /// Whether the plan turns on any capture, agent connection, or sync.
    ///
    /// The plan's other choices, such as the keys and Atuin's mod, each need one of these.
    pub(super) const fn has_any_enabled(&self) -> bool {
        self.shell.0
            || self.output.0
            || self.desktop_capture.0
            || self.threads.0
            || self.agent_history.0
            || self.mcp.0
            || !matches!(self.sync, Sync::Off(_))
    }
}

/// The flags of the plan's choices, which [`Form::set_from`] reads.
#[derive(Clone, Debug)]
pub(super) struct Choices(ArgMatches);

impl Choices {
    pub(super) const fn matches(&self) -> &ArgMatches {
        &self.0
    }
}

impl FromArgMatches for Choices {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        Ok(Self(matches.clone()))
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        self.0 = matches.clone();
        Ok(())
    }
}

impl clap::Args for Choices {
    fn augment_args(cmd: Command) -> Command {
        Plan::args(cmd)
    }

    fn augment_args_for_update(cmd: Command) -> Command {
        Plan::args(cmd)
    }
}
