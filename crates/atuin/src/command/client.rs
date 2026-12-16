use std::ffi::OsString;
use std::sync::Arc;

use atuin_client::database::Sqlite;
use atuin_client::history::store::HistoryStore;
use atuin_client::logs::FromSettings;
use atuin_client::record::sqlite_store::SqliteStore;
use atuin_client::settings::Settings;
use atuin_client::theme;
use atuin_common::encryption::paseto_v4;
use atuin_common::logs::{self, LogConfig};
use atuin_common::userio;
use atuin_common::userio::log::{Held, Nop, SINK};
use clap::{FromArgMatches as _, Subcommand};
use clap_couture::Couture;
use eyre::{Result, WrapErr};

use crate::i18n::fl;
use crate::logs::{HeldEvents, LogCtx};

#[cfg(feature = "sync")]
mod sync;

#[cfg(feature = "sync")]
mod account;

#[cfg(feature = "daemon")]
mod daemon;

#[cfg_attr(not(feature = "desktop-capture"), path = "client/desktop_capture/unavailable.rs")]
mod desktop_capture;

#[cfg(all(feature = "ai", feature = "daemon"))]
mod ai_sessions;

mod config;
mod default_config;
mod doctor;
mod dotfiles;
mod halloween;
mod history;
#[cfg(feature = "ai")]
mod hook;
mod import;
mod info;
mod init;
mod internal;
#[cfg(all(feature = "ai", feature = "daemon"))]
mod interrupt;
mod kv;
#[cfg(feature = "ai")]
mod mcp;
#[cfg(feature = "daemon")]
mod output;
mod scripts;
mod search;
mod setup;
mod stats;
mod store;
mod trick_or_treat;
#[cfg(feature = "self-update")]
mod update;
#[cfg(feature = "octavo")]
mod workspace;
mod wrapped;

#[cfg(feature = "ai")]
#[derive(Subcommand, Debug)]
pub enum Threads {
    /// Enable capture for all supported agents, connect local MCP and offer to import conversations
    ///
    #[cfg_attr(feature = "ai-harness", doc = "Setup also installs the Atuin mod where supported.")]
    /// Setup skips import when input or output is redirected unless you pass --yes.
    /// MCP can read threads across agents, shell history and saved output.
    /// Existing sync and Hub rules can automatically upload imported and new threads.
    ///
    /// For example, run `atuin threads setup claude-code` to connect and import Claude Code.
    #[cfg(feature = "daemon")]
    Setup {
        /// Limit agent integrations and historical import to this agent
        #[arg(value_parser = atuin_common::harnesstools::AnyHarness::from_name)]
        agent: Option<atuin_common::harnesstools::AnyHarness>,

        /// Import local conversations without prompting. Leave sync and Hub settings alone.
        #[arg(long)]
        yes: bool,
    },
    #[command(flatten)]
    Session(atuin_ai::commands::ThreadsCmd),
}

#[derive(Subcommand, Debug, Couture)]
#[command(infer_subcommands = true)]
#[couture(inherit = ["ai", "sync", "data", "setup", "advanced"])]
pub enum Cmd {
    // Variant order sets the `--help` command list order, so keep the commands users reach for
    // most (search, sync, stats) at the top and the plumbing/config commands lower down.
    #[command(about = fl!("cmd-search"))]
    Search(search::Cmd),

    /// Work with captured command output
    #[cfg(feature = "daemon")]
    #[command(subcommand)]
    Output(output::Cmd),

    #[cfg(feature = "desktop-capture")]
    #[command(subcommand, about = fl!("cmd-desktop-capture"))]
    DesktopCapture(desktop_capture::Cmd),

    #[command(about = fl!("cmd-stats"))]
    Stats(stats::Cmd),

    #[cfg(feature = "sync")]
    #[command(flatten)]
    Sync(sync::Cmd),

    #[command(about = fl!("cmd-account"))]
    #[cfg(feature = "sync")]
    #[couture(category = "sync")]
    Account(account::Cmd),

    /// Manipulate shell history
    #[command(subcommand)]
    History(history::Cmd),

    #[command(about = fl!("cmd-setup"))]
    #[couture(category = "setup")]
    Setup(setup::Cmd),

    #[command(about = fl!("cmd-init"))]
    #[couture(category = "setup")]
    Init(init::Cmd),

    /// Import shell history from file
    #[command(subcommand)]
    #[couture(category = "setup")]
    Import(import::Cmd),

    #[command(about = fl!("cmd-doctor"))]
    #[couture(category = "setup")]
    Doctor,

    #[cfg(feature = "self-update")]
    #[command(about = fl!("cmd-update"))]
    #[couture(category = "setup")]
    Update(update::Cmd),

    /// Get or set small key-value pairs
    #[command(subcommand)]
    #[couture(category = "data")]
    Kv(kv::Cmd),

    /// Manage the atuin data store
    #[command(subcommand)]
    #[couture(category = "data")]
    Store(store::Cmd),

    /// List legacy synced dotfiles data
    #[command(subcommand)]
    #[couture(category = "data")]
    Dotfiles(dotfiles::Cmd),

    /// Manage your scripts with Atuin
    #[command(subcommand)]
    #[couture(category = "data")]
    Scripts(scripts::Cmd),

    #[cfg(feature = "ai")]
    #[command(about = fl!("cmd-hook"))]
    #[couture(category = "advanced")]
    Hook(hook::Cmd),

    /// `atuin threads`, as it was called before, and what old shell init scripts call.
    #[cfg(feature = "ai")]
    #[command(subcommand, hide = true)]
    #[couture(category = "ai")]
    Ai(atuin_ai::commands::Command),

    /// Search, read and resume your coding agents' captured threads
    #[cfg(feature = "ai")]
    #[command(subcommand)]
    #[couture(category = "ai")]
    Threads(Threads),

    /// Manage who can open your threads on Atuin Hub
    #[cfg(feature = "ai")]
    #[command(subcommand)]
    #[couture(category = "ai")]
    Hub(atuin_ai::commands::HubCmd),

    /// Pick a captured coding-agent thread and resume it (short for `atuin threads resume`)
    #[cfg(feature = "ai")]
    #[couture(category = "ai")]
    Resume(atuin_ai::commands::ResumeCmd),

    #[cfg(feature = "ai")]
    #[command(about = fl!("cmd-mcp"))]
    #[couture(category = "ai")]
    Mcp(mcp::Cmd),

    /// Control daemon-native background interrupts across AI coding agents
    #[cfg(all(feature = "ai", feature = "daemon"))]
    #[command(subcommand)]
    #[couture(category = "ai")]
    Interrupt(interrupt::Cmd),

    #[command(about = fl!("cmd-wrapped"))]
    Wrapped {
        #[arg(help = fl!("arg-wrapped-year"))]
        year: Option<i32>,

        #[arg(long, value_enum, default_value_t, help = fl!("arg-wrapped-mode"))]
        mode: wrapped::Mode,

        /// Play the film on a synthetic user's facts (debug builds only)
        #[arg(long, hide = true)]
        demo: Option<wrapped::DemoProfile>,

        /// Print how the terminal age came about instead of playing the film (debug builds only)
        #[arg(long, hide = true, conflicts_with = "explain_quotes")]
        explain_age: bool,

        /// Print the candidates for the manners quotes instead of playing the film (debug builds
        /// only)
        #[arg(long, hide = true, conflicts_with_all = ["demo", "explain_age"])]
        explain_quotes: bool,
    },

    #[command(about = fl!("cmd-trick-or-treat"), hide = true)]
    TrickOrTreat(trick_or_treat::Cmd),

    #[command(about = fl!("cmd-default-config"))]
    #[couture(category = "advanced")]
    DefaultConfig,

    /// Get, set, or print values in your atuin config file
    #[command(subcommand)]
    #[couture(category = "setup")]
    Config(config::Cmd),

    #[cfg(feature = "octavo")]
    #[command(subcommand, about = fl!("cmd-workspace"))]
    #[couture(category = "setup")]
    Workspace(workspace::Cmd),

    #[command(about = fl!("cmd-info"))]
    #[couture(category = "advanced")]
    Info,

    #[cfg(feature = "daemon")]
    #[command(about = fl!("cmd-daemon"))]
    #[couture(category = "advanced")]
    Daemon(daemon::Cmd),

    /// Internal subcommands, not for direct use by users.
    #[command(
        subcommand,
        hide = true,
        name = "__internal",
        help_template = "error: this command is not meant to be accessed directly",
        disable_help_flag = true,
        disable_help_subcommand = true
    )]
    Internal(internal::Cmd),

    /// We want to exclude the `__internal` subcommand from Clap's `infer_subcommands`; otherwise,
    /// a user could access it simply by typing `atuin _`. However, Clap has no way to disable
    /// `infer_subcommands` for a single command. As a workaround, we define a dummy command with
    /// the same name but with an extra understore, which forces `__internal` to be typed out in
    /// entirety, since any prefix of the name would be ambiguous.
    #[command(
        hide = true,
        name = "__internal_",
        disable_help_flag = true,
        disable_help_subcommand = true
    )]
    InternalDecoy,
}

/// Where a command that keeps messages for the user off stderr shows them instead.
enum Quiet {
    /// Nowhere.
    Drop,
    /// In its TUI, which takes them from the [`Held`] sink.
    Hold,
}

impl Cmd {
    /// Parse `args`, which start with `history`, with only the `history` commands.
    ///
    /// Gives `None` if they don't parse or ask for help, since only the full command tree renders
    /// errors and help as the user expects them.
    pub fn try_parse_history(args: &[OsString]) -> Option<Self> {
        let history = history::Cmd::augment_subcommands(clap::Command::new("history"));
        let matches = history.try_get_matches_from(args).ok()?;
        history::Cmd::from_arg_matches(&matches).ok().map(Self::History)
    }

    pub fn run(self) -> Result<()> {
        // `atuin threads` and `atuin resume` are `atuin ai`'s, so they run exactly as those do.
        #[cfg(feature = "ai")]
        match self {
            Self::Ai(atuin_ai::commands::Command::Inline { args }) => {
                atuin_ai::commands::inline(&args);
                return Ok(());
            }
            Self::Threads(Threads::Session(cmd)) => return Self::Ai(cmd.into()).run(),
            #[cfg(feature = "daemon")]
            Self::Threads(Threads::Setup { agent, yes }) => {
                // Loading settings creates a config file. Validate the agents first.
                return tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(setup::threads::run(agent, yes));
            }
            Self::Resume(cmd) => return Self::Ai(atuin_ai::commands::Command::Resume(cmd)).run(),
            _ => {}
        }

        // Daemonize before creating the async runtime – fork() inside a live
        // tokio runtime corrupts its internal state.
        #[cfg(feature = "daemon")]
        if let Self::Daemon(ref cmd) = self
            && cmd.should_daemonize()
        {
            atuin_daemon::service::Subproc::daemonize()?;
        }

        // The resume picker's search, transcript and detail workers run alongside its UI.
        #[cfg(feature = "ai")]
        let use_multi_thread_runtime = matches!(&self, Self::Ai(_));
        #[cfg(not(feature = "ai"))]
        let use_multi_thread_runtime = false;

        // A session's login runs `desktop-capture login`, which must never fail the login, even
        // when the settings do not load.
        let at_login = self.is_desktop_capture_login();

        let future = match self.run_inner() {
            Ok(Some(future)) => future,
            // The command was handled synchronously.
            Ok(None) => return Ok(()),
            Err(_) if at_login => return Ok(()),
            Err(err) => return Err(err),
        };

        let runtime = if use_multi_thread_runtime {
            tokio::runtime::Builder::new_multi_thread()
        } else {
            tokio::runtime::Builder::new_current_thread()
        }
        .enable_all()
        .build()
        .unwrap();

        let res = runtime.block_on(future);
        runtime.shutdown_timeout(std::time::Duration::from_millis(50));
        res
    }

    /// Run the command, returning a future for commands that require async.
    ///
    /// If the command was able to be handled synchronously, returns `Ok(None)`. Otherwise, returns
    /// `Ok(Some(future))` where `future` will run the command when awaited. Returns `Err` on error.
    fn run_inner(self) -> Result<Option<impl Future<Output = Result<()>>>> {
        let run_internal = if let Self::Internal(cmd) = &self {
            match cmd.run()? {
                Some(func) => Some(func),
                None => return Ok(None),
            }
        } else {
            None
        };

        // Before the settings load, so what loading them tells the user goes there too.
        let messages = Held::default();
        let sink = self.quiet().map(|quiet| match quiet {
            Quiet::Drop => SINK.push(Nop),
            Quiet::Hold => SINK.push(messages.clone()),
        });

        // Logging is set up from the settings, so what loading them logs waits for it.
        let (settings, held) = HeldEvents::hold(Settings::new);
        let settings = settings.wrap_err("could not load client settings")?;
        #[cfg(feature = "desktop-capture")]
        if self.is_desktop_capture_login()
            && (!settings.desktop_capture.enabled || !settings.daemon.enabled)
        {
            drop(sink);
            return Ok(None);
        }
        let logging = self
            .log_config(&settings)
            .map_or_else(LogCtx::without_logs, |config| LogCtx::try_enable("atuin", &config))
            .wrap_err("failed to enable logging")?;
        held.emit();

        Ok(Some(async move {
            let result = if let Some(func) = run_internal {
                func(settings).await
            } else {
                Box::pin(self.run_async(settings, messages)).await
            };
            // Dropping the guard flushes and shuts down the OTEL exporter, so it must outlive the
            // command rather than this function.
            #[allow(
                clippy::drop_non_drop,
                reason = "LogCtx has drop glue only with OTEL compiled in"
            )]
            drop(logging);
            drop(sink);
            result
        }))
    }

    #[allow(clippy::too_many_lines)]
    async fn run_async(self, mut settings: Settings, messages: Held) -> Result<()> {
        tracing::trace!(command = ?self, "client command");
        let mut theme_manager = theme::ThemeManager::default();

        // Skip initializing any databases for history
        // This is a pretty hot path, as it runs before and after every single command the user
        // runs
        match self {
            Self::History(history) => return history.run(&Arc::new(settings)).await,
            #[cfg(feature = "ai")]
            Self::Hook(hook) => return hook.run(&Arc::new(settings)).await,
            #[cfg(all(feature = "ai", feature = "daemon"))]
            Self::Interrupt(cmd) => return cmd.run(&Arc::new(settings)).await,
            Self::Init(init) => return init.run(&settings).await,
            Self::Doctor => return doctor::run(&settings).await,
            #[cfg(feature = "self-update")]
            Self::Update(update) => return update.run(&settings).await,
            Self::Config(config) => return config.run(&Arc::new(settings)).await,
            #[cfg(feature = "octavo")]
            Self::Workspace(workspace) => return workspace.run(),
            // Opens the databases itself, once no other daemon can be using them.
            #[cfg(feature = "daemon")]
            Self::Daemon(cmd) => return cmd.run(Arc::new(settings)).await,
            #[cfg(feature = "desktop-capture")]
            Self::DesktopCapture(cmd) => return cmd.run(&settings).await,
            Self::InternalDecoy => {
                userio::log::error!("client-internal-decoy");
                std::process::exit(1);
            }
            _ => {}
        }

        let db_path = &settings.db_path;
        let record_store_path = &settings.record_store_path;

        let db = Sqlite::new(db_path, settings.local_timeout).await?;
        let sqlite_store = SqliteStore::new(record_store_path, settings.local_timeout).await?;

        let theme_name = settings.theme.name.clone();
        let theme = theme_manager.load_theme(theme_name.as_str());

        match self {
            Self::Setup(setup) => setup.run(&Arc::new(settings), &db, &sqlite_store).await,
            Self::Import(import) => {
                import.run(&db).await?;
                // Sync sends the record store, and the importers only write the history database.
                let key = paseto_v4::Key::try_load_or_generate(&settings.key_path)?;
                let history = HistoryStore::new(sqlite_store, settings.host_id().await?, key);
                history.init_store(&db, &settings).await
            }
            Self::Stats(stats) => stats.run(&db, &settings, theme).await,
            Self::Search(search) => {
                Box::pin(search.run(db, settings, sqlite_store, theme, &messages)).await
            }

            #[cfg(feature = "daemon")]
            Self::Output(cmd) => cmd.run(&db, &settings, theme).await,

            #[cfg(feature = "sync")]
            Self::Sync(sync) => sync.run(&Arc::new(settings), &db, sqlite_store).await,

            #[cfg(feature = "sync")]
            Self::Account(account) => account.run(&Arc::new(settings), sqlite_store).await,

            Self::Kv(kv) => kv.run(&settings, &sqlite_store).await,

            Self::Store(store) => store.run(&Arc::new(settings), &db, sqlite_store).await,

            Self::Dotfiles(dotfiles) => dotfiles.run(&settings, sqlite_store).await,

            Self::Scripts(scripts) => scripts.run(&settings, sqlite_store, &db).await,

            Self::Info => {
                info::run(&settings).await;
                Ok(())
            }

            Self::DefaultConfig => {
                default_config::run();
                Ok(())
            }

            Self::Wrapped {
                year,
                mode,
                demo,
                explain_age,
                explain_quotes,
            } => {
                if explain_quotes {
                    wrapped::explain_quotes(year, &settings).await
                } else if explain_age {
                    wrapped::explain_age(year, demo, &db, Arc::new(settings)).await
                } else {
                    wrapped::run(year, mode, demo, &db, Arc::new(settings)).await
                }
            }

            Self::TrickOrTreat(cmd) => cmd.run(&db, &settings).await,

            Self::History(_)
            | Self::Init(_)
            | Self::Doctor
            | Self::Config(_)
            | Self::Internal(_)
            | Self::InternalDecoy => {
                unreachable!()
            }

            #[cfg(feature = "self-update")]
            Self::Update(_) => unreachable!(),

            #[cfg(feature = "daemon")]
            Self::Daemon(_) => unreachable!(),

            #[cfg(feature = "desktop-capture")]
            Self::DesktopCapture(_) => unreachable!(),

            #[cfg(feature = "octavo")]
            Self::Workspace(_) => unreachable!(),

            #[cfg(feature = "ai")]
            Self::Hook(_) | Self::Threads(_) | Self::Resume(_) => unreachable!(),

            #[cfg(all(feature = "ai", feature = "daemon"))]
            Self::Interrupt(_) => unreachable!(),

            #[cfg(feature = "ai")]
            Self::Ai(cli) => {
                // Resume is what threads are for, so while capture is off it offers to turn it
                // on, every time.
                #[cfg(feature = "daemon")]
                if let atuin_ai::commands::Command::Resume(cmd) = &cli
                    && !settings.threads.enabled
                    && cmd.is_interactive()
                    && let Some(mut term) = ai_sessions::Terminal::tty()
                {
                    match ai_sessions::offer(&settings, &mut term).await {
                        ai_sessions::Offer::Enabled(enabled) => settings = *enabled,
                        // Threads captured before capture was turned off can still be resumed.
                        ai_sessions::Offer::Declined
                            if !atuin_ai::commands::has_anything_to_resume(&settings).await =>
                        {
                            return Ok(());
                        }
                        ai_sessions::Offer::Declined => {}
                        ai_sessions::Offer::Cancelled => return Ok(()),
                    }
                }

                // Resume reads the threads database itself, which a daemon of an older build
                // keeps at an older schema: replace one, as history does, when Atuin manages it.
                #[cfg(feature = "daemon")]
                if matches!(cli, atuin_ai::commands::Command::Resume(_))
                    && settings.daemon.enabled
                    && settings.daemon.autostart
                    && let Err(e) = daemon::ready_client(&settings).await
                {
                    tracing::debug!(?e, "couldn't make the daemon ready before resuming");
                }

                // Threads commands talk to the daemon: start or replace it as history does,
                // instead of failing against a stopped or stale one.
                #[cfg(feature = "daemon")]
                if matches!(cli, atuin_ai::commands::Command::Threads(_)) {
                    daemon::ready_client(&settings).await?;
                }

                Box::pin(atuin_ai::commands::run(cli, settings)).await
            }

            #[cfg(feature = "ai")]
            Self::Hub(cmd) => {
                // Hub commands talk to the daemon, as threads commands do.
                #[cfg(feature = "daemon")]
                daemon::ready_client(&settings).await?;

                cmd.run(settings).await
            }

            #[cfg(feature = "ai")]
            Self::Mcp(cmd) => cmd.run(&db, settings).await,
        }
    }

    /// Where the command shows messages for the user, if not on stderr: a shell hook stays quiet,
    /// and a widget answers the shell there.
    fn quiet(&self) -> Option<Quiet> {
        match self {
            Self::History(cmd) if cmd.is_hook() => Some(Quiet::Drop),
            Self::Search(cmd) if cmd.is_interactive() => Some(Quiet::Hold),
            #[cfg(feature = "ai")]
            Self::Ai(cmd) if cmd.is_widget() => Some(Quiet::Drop),
            Self::Internal(_) => Some(Quiet::Drop),
            _ if self.is_desktop_capture_login() => Some(Quiet::Drop),
            _ => None,
        }
    }

    fn log_config(&self, settings: &Settings) -> Option<LogConfig> {
        match self {
            Self::History(cmd) => cmd.log_config(),

            Self::Search(cmd) if cmd.is_interactive() => {
                Some(LogConfig::from_settings(&settings.logs, &settings.logs.search))
            }

            #[cfg(feature = "daemon")]
            Self::Daemon(cmd) => Some(LogConfig {
                file: logs::FileConfig::from_settings(&settings.logs, &settings.logs.daemon),
                stderr: cmd.show_logs().then(logs::StderrConfig::verbose),
            }),

            #[cfg(feature = "ai")]
            Self::Ai(cmd) => cmd.log_config(settings),

            Self::Internal(cmd) => cmd.log_config(),

            Self::Wrapped { .. } => Some(wrapped::log_config()),

            _ if self.is_desktop_capture_login() => None,

            _ => Some(LogConfig::stderr_only()),
        }
    }

    /// Returns whether this is the `desktop-capture login` that a session's login runs.
    const fn is_desktop_capture_login(&self) -> bool {
        match self {
            #[cfg(feature = "desktop-capture")]
            Self::DesktopCapture(cmd) => cmd.is_login(),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use rstest::rstest;

    use super::{Cmd, wrapped};

    const SECRET: &str = "hunter2-s3cr3t";

    #[derive(Parser, Debug)]
    struct Cli {
        #[command(subcommand)]
        cmd: Cmd,
    }

    #[rstest]
    #[cfg_attr(feature = "sync", case::login(&["login", "-u", "u", "--password", SECRET]))]
    #[cfg_attr(feature = "sync", case::login_key(&["login", "-u", "u", "--key", SECRET]))]
    #[cfg_attr(feature = "sync", case::login_totp(&["login", "-u", "u", "--totp-code", SECRET]))]
    #[cfg_attr(feature = "sync", case::register(&["register", "-u", "u", "--password", SECRET]))]
    #[cfg_attr(feature = "sync", case::account_login(&["account", "login", "--password", SECRET]))]
    #[cfg_attr(feature = "sync", case::delete(&["account", "delete", "--password", SECRET]))]
    #[cfg_attr(
        feature = "sync",
        case::change_current(&["account", "change-password", "--current-password", SECRET])
    )]
    #[cfg_attr(
        feature = "sync",
        case::change_new(&["account", "change-password", "--new-password", SECRET])
    )]
    #[case::rekey(&["store", "rekey", SECRET])]
    fn debug_redacts_argv_secrets(#[case] args: &[&str]) {
        let cli = Cli::try_parse_from(std::iter::once("atuin").chain(args.iter().copied()))
            .expect("the argv parses");
        assert!(!format!("{:?}", cli.cmd).contains(SECRET));
    }

    /// `--style` decides the whole output, so a flag that shapes the template output conflicts.
    #[rstest]
    #[case::list_human(&["history", "list", "--style", "json", "--human"])]
    #[case::list_cmd_only(&["history", "list", "--style", "json", "--cmd-only"])]
    #[case::list_format(&["history", "list", "--style", "json", "--format", "{command}"])]
    #[case::list_print0(&["history", "list", "--style", "ndjson", "--print0"])]
    #[case::last_human(&["history", "last", "--style", "json", "--human"])]
    #[case::last_cmd_only(&["history", "last", "--style", "json", "--cmd-only"])]
    #[case::last_format(&["history", "last", "--style", "json", "--format", "{command}"])]
    #[case::search_interactive(&["search", "--style", "json", "--interactive"])]
    #[case::search_human(&["search", "--style", "json", "--human"])]
    #[case::search_cmd_only(&["search", "--style", "json", "--cmd-only"])]
    #[case::search_format(&["search", "--style", "json", "--format", "{command}"])]
    #[case::search_print0(&["search", "--style", "ndjson", "--print0"])]
    #[case::search_delete(&["search", "--style", "json", "--delete", "ls"])]
    #[case::search_delete_it_all(&["search", "--style", "json", "--delete-it-all"])]
    fn style_conflicts_with_template_flags(#[case] args: &[&str]) {
        let err = Cli::try_parse_from(std::iter::once("atuin").chain(args.iter().copied()))
            .expect_err("the flags conflict");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    /// The debug flags of `atuin wrapped` that print instead of playing the film exclude each
    /// other, and only `--explain-age` combines with `--demo`.
    #[rstest]
    #[case::explain_age(&["wrapped", "--explain-age"], None)]
    #[case::explain_quotes(&["wrapped", "--explain-quotes"], None)]
    #[case::age_with_demo(&["wrapped", "--explain-age", "--demo", "typical"], None)]
    #[case::both_explanations(
        &["wrapped", "--explain-age", "--explain-quotes"],
        Some(clap::error::ErrorKind::ArgumentConflict)
    )]
    #[case::quotes_with_demo(
        &["wrapped", "--explain-quotes", "--demo", "typical"],
        Some(clap::error::ErrorKind::ArgumentConflict)
    )]
    fn wrapped_explain_flags(
        #[case] args: &[&str],
        #[case] expected: Option<clap::error::ErrorKind>,
    ) {
        let parsed = Cli::try_parse_from(std::iter::once("atuin").chain(args.iter().copied()));
        assert_eq!(parsed.err().map(|err| err.kind()), expected);
    }

    #[rstest]
    #[case::auto(&["wrapped"], Ok(wrapped::Mode::Auto))]
    #[case::gfx(&["wrapped", "--mode", "gfx"], Ok(wrapped::Mode::Gfx))]
    #[case::tui(&["wrapped", "--mode", "tui"], Ok(wrapped::Mode::Tui))]
    #[case::unknown(&["wrapped", "--mode", "cells"], Err(clap::error::ErrorKind::InvalidValue))]
    fn wrapped_mode(
        #[case] args: &[&str],
        #[case] expected: Result<wrapped::Mode, clap::error::ErrorKind>,
    ) {
        let parsed = Cli::try_parse_from(std::iter::once("atuin").chain(args.iter().copied()));
        let mode = parsed.map_err(|err| err.kind()).map(|cli| match cli.cmd {
            Cmd::Wrapped { mode, .. } => mode,
            _ => panic!("`atuin wrapped` parses as the wrapped command"),
        });
        assert_eq!(mode, expected);
    }

    /// `atuin resume`, `atuin threads resume` and (as it was) `atuin ai resume` take the same.
    #[cfg(feature = "ai")]
    #[rstest]
    #[case::short(&["resume"])]
    #[case::threads(&["threads", "resume"])]
    #[case::ai(&["ai", "resume"])]
    fn resume_parses_everywhere(#[case] command: &[&str]) {
        let args = std::iter::once(&"atuin").chain(command).chain(&["0199abcdef", "--in", "codex"]);
        Cli::try_parse_from(args).expect("the argv parses");
    }

    /// `atuin ai session` is still `atuin threads`.
    #[cfg(feature = "ai")]
    #[rstest]
    fn ai_session_is_still_threads() {
        let cli = Cli::try_parse_from(["atuin", "ai", "session", "list", "--style", "json"])
            .expect("the argv parses");
        assert!(
            matches!(cli.cmd, Cmd::Ai(atuin_ai::commands::Command::Threads(_))),
            "{:?}",
            cli.cmd
        );
    }
}
