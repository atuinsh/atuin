//! Line-oriented setup for `atuin threads setup`.

use std::collections::HashSet;
use std::io::{self, IsTerminal};
use std::num::NonZeroUsize;
use std::path::PathBuf;

use atuin_client::ai_session::{AiSessionDatabase, HarnessSession, sidecar_path};
use atuin_client::meta::SyncChoice;
use atuin_client::settings::{Settings, SyncMode};
use atuin_common::env::var_nonempty;
use atuin_common::executable::is_executable_with_path_search;
use atuin_common::harnesstools::mcp::{InstallMcp as _, Registration};
use atuin_common::harnesstools::session::RuntimeError;
use atuin_common::harnesstools::session::any::{
    ObservableExt as _, SessionExt as _, SessionsExt as _,
};
use atuin_common::harnesstools::{AnyHarness, Harness};
use atuin_common::sync::BlockingPool;
use eyre::{Result, WrapErr as _};
use futures_util::StreamExt as _;
use toml_edit::Value;

use super::{
    SYNC, count, import_local_threads, join_with_and, signed_in, sync_choice, threads_client,
    update_config_file,
};
#[cfg(feature = "octavo")]
use super::{ThreadUploads, hub};

const IMPORT: (&str, bool) = ("Import existing conversations? [Y/n]", true);
const SYNC_THREADS: (&str, bool) = ("Sync your threads across machines? [y/N]", false);

/// Ask a yes/no question. An empty answer takes the default, and end of input means no.
fn ask(
    (prompt, default): (&str, bool),
    mut input: impl io::BufRead,
    mut output: impl io::Write,
) -> io::Result<bool> {
    write!(output, "{prompt} ")?;
    output.flush()?;
    let mut answer = String::new();
    if input.read_line(&mut answer)? == 0 {
        return Ok(false);
    }
    let answer = answer.trim();
    Ok(answer.eq_ignore_ascii_case("y")
        || answer.eq_ignore_ascii_case("yes")
        || (answer.is_empty() && default))
}

const fn interactive_setup(stdin: bool, stdout: bool, yes: bool) -> bool {
    stdin && stdout && !yes
}

fn offer_threads_sync(settings: &Settings, login: bool, choice: SyncChoice) -> bool {
    use atuin_client::settings::{DEFAULT_SYNC_URL, SyncProtocol};

    SYNC && !settings.threads.enabled
        && !login
        && choice == SyncChoice::Enabled
        && settings.auto_sync
        && settings.daemon.sync_frequency.is_some()
        && settings.sync.mode == SyncMode::Full
        && settings.sync_address == *DEFAULT_SYNC_URL
        && settings.sync_protocol == SyncProtocol::Auto
}

fn sync_notice(settings: &Settings, login: bool) -> String {
    let mode = settings.sync.mode;
    if !mode.uploads() {
        format!("Personal sync mode is {mode}. It won't upload threads.")
    } else if !login {
        "Personal sync is signed out.".into()
    } else if settings.auto_sync && settings.daemon.sync_frequency.is_some() {
        "Personal sync automatically uploads imported and new threads with end-to-end encryption."
            .into()
    } else {
        "Manual sync uploads imported and new threads with end-to-end encryption.".into()
    }
}

#[cfg(feature = "octavo")]
async fn explain_hub() {
    match hub::users_file().await.map(|file| file.uploads()) {
        Ok((_, false)) => {
            println!("Hub thread uploads are off.");
            return;
        }
        Ok((ThreadUploads::Workspaces, true)) => {
            println!("Hub can automatically upload imported and new workspace threads.");
        }
        Ok((_, true)) => {
            println!(
                "Hub can automatically upload imported and new threads that match your rules."
            );
        }
        Err(_) => {
            println!(
                "Couldn't check Hub rules. Imported and new threads may upload automatically."
            );
        }
    }
    println!(
        "Hub can read uploads and receive MCP queries. Only live capture can trigger automatic \
         sharing."
    );
}

struct LocalAgent {
    agent: AnyHarness,
    ids: HashSet<HarnessSession>,
}

async fn discover(candidates: &[AnyHarness]) -> Vec<LocalAgent> {
    let pool = BlockingPool::new(NonZeroUsize::new(4).unwrap());
    let mut found = Vec::new();
    for &agent in candidates {
        let mut ids = HashSet::new();
        let mut partial = false;
        let local = match agent.sessions(&pool).map(|s| s.existing()) {
            Some(Ok(mut sessions)) => {
                while let Some(session) = sessions.next().await {
                    if let Ok(session) = session {
                        ids.insert(HarnessSession {
                            harness: (&agent).into(),
                            session: session.id().to_string().into(),
                        });
                    } else {
                        partial = true;
                    }
                }
                true
            }
            Some(Err(RuntimeError::Io(_))) => {
                partial = true;
                true
            }
            _ => false,
        };
        if partial {
            eprintln!("Couldn't check all {} conversations.", agent.display_name());
        }
        if local || is_executable_with_path_search(agent.program()) || agent.has_mcp_config() {
            found.push(LocalAgent { agent, ids });
        }
    }
    found
}

async fn estimate(settings: &Settings, agents: &[LocalAgent]) -> Result<usize> {
    let known = if agents.iter().any(|a| !a.ids.is_empty()) {
        AiSessionDatabase::open_read_only(sidecar_path(settings)).await?.session_handles().await?
    } else {
        HashSet::new()
    };
    Ok(show_estimate(agents, &known, io::stdout().lock())?)
}

fn show_estimate(
    agents: &[LocalAgent],
    known: &HashSet<HarnessSession>,
    mut out: impl io::Write,
) -> io::Result<usize> {
    let mut counts = Vec::new();
    let mut total = 0;
    for local in agents {
        let n = local.ids.difference(known).count();
        if n > 0 {
            total += n;
            counts.push(format!("{} {}", local.agent.display_name(), count(n)));
        }
    }
    if total == 0 {
        writeln!(out, "No new local conversations found.")?;
    } else {
        writeln!(
            out,
            "{} local {} available (estimate) — {}",
            count(total),
            noun(total),
            counts.join(", ")
        )?;
    }
    Ok(total)
}

const fn noun(n: usize) -> &'static str {
    if n == 1 {
        "conversation"
    } else {
        "conversations"
    }
}

/// Each config file's MCP edit with the agents that read the file.
type Registrations = Vec<(PathBuf, Vec<&'static str>, Registration)>;

/// The MCP edits to save, and the agents whose existing registration setup keeps.
async fn prepare_registrations(
    agents: &[LocalAgent],
) -> Result<(Registrations, Vec<&'static str>)> {
    let mut registrations: Registrations = Vec::new();
    let mut kept = Vec::new();
    for local in agents {
        let name = local.agent.display_name();
        // Pi and omp share one file when `PI_CODING_AGENT_DIR` is set, so edit it once.
        let path = local.agent.mcp_config_path();
        if let Some((_, names, _)) = registrations.iter_mut().find(|(p, ..)| *p == path) {
            names.push(name);
            continue;
        }
        let context = || format!("Cannot configure MCP for {name} in {}", path.display());
        match Registration::prepare(local.agent).await.wrap_err_with(context)? {
            Some(edit) => registrations.push((path, vec![name], edit)),
            None => kept.push(name),
        }
    }
    Ok((registrations, kept))
}

async fn enable_capture(
    settings: &Settings,
    registrations: Registrations,
    kept: &[&str],
) -> Result<()> {
    let mut changes = Vec::new();
    if !settings.daemon.enabled {
        changes.push(("daemon.enabled", Value::from(true)));
        changes.push(("daemon.autostart", Value::from(true)));
    }
    if !settings.threads.enabled {
        changes.push(("threads.enabled", Value::from(true)));
    }
    if !changes.is_empty() {
        update_config_file(changes).await?;
    }
    let mut added = Vec::new();
    for (path, names, edit) in registrations {
        let context = || format!("Cannot save MCP for {} in {}", names[0], path.display());
        edit.save().await.wrap_err_with(context)?;
        added.extend(names);
    }
    if !added.is_empty() {
        println!("Registered MCP for {}.", join_with_and(&added));
    }
    if !kept.is_empty() {
        println!("Kept existing MCP settings for {}.", join_with_and(kept));
    }
    Ok(())
}

#[cfg(feature = "ai-harness")]
async fn install_mods(agents: &[LocalAgent]) {
    let mut add = Vec::new();
    let mut unsupported = Vec::new();
    for local in agents {
        let agent = local.agent;
        let name = agent.display_name();
        let Some(plugin) = agent.with_plugin() else {
            unsupported.push(name);
            continue;
        };
        match plugin.is_registered() {
            Ok(true) => {
                println!("Kept existing mod settings for {name}.");
                continue;
            }
            Err(error) => {
                println!("Skipped the mod for {name}. {error}");
                continue;
            }
            Ok(false) => {}
        }
        if !is_executable_with_path_search(agent.program()) {
            println!("Skipped the mod for {name}. `{}` is missing from PATH.", agent.program());
            continue;
        }
        // The Codex plugin launches server.mjs with Node and uses explicit resource management.
        if matches!(agent, AnyHarness::Codex(_)) {
            let node = tokio::process::Command::new("node")
                .args(["--input-type=module", "-e", "using stack = new DisposableStack()"])
                .stdin(std::process::Stdio::null())
                .output()
                .await;
            if !node.is_ok_and(|output| output.status.success()) {
                println!(
                    "Skipped the Codex mod. It needs Node.js with explicit resource management."
                );
                continue;
            }
            println!("Codex supports the mod's status line but has no /atuin pane.");
        }
        add.push(agent);
    }
    if !unsupported.is_empty() {
        println!("The Atuin mod is unsupported in {}.", join_with_and(&unsupported));
    }
    if !add.is_empty() {
        println!("The mod can search Hub using words from failed commands' output.");
        let (mut done, mut failures) = (Vec::new(), Vec::new());
        super::install_plugins(&add, &mut done, &mut failures).await;
        for message in done.into_iter().chain(failures) {
            println!("Mod: {message}.");
        }
    }
}

pub(in super::super) async fn run(agent: Option<AnyHarness>, yes: bool) -> Result<()> {
    for variable in ["ATUIN_THREADS__ENABLED", "ATUIN_DAEMON__ENABLED"] {
        if let Some(value) = var_nonempty(variable)
            && !value.eq_ignore_ascii_case("true")
            && value != "1"
            && !value.eq_ignore_ascii_case("yes")
        {
            eyre::bail!("Unset {variable} to let setup enable Threads and the daemon.");
        }
    }
    let candidates = if agent.is_some() {
        agent.as_slice()
    } else {
        AnyHarness::all()
    };
    let agents = discover(candidates).await;
    if agents.is_empty() {
        if let Some(agent) = agent {
            eyre::bail!(
                "Could not find {}. Check `{}` on PATH or its sessions directory.",
                agent.display_name(),
                agent.program()
            );
        }
        eyre::bail!(
            "No supported agents found. Install an agent such as Claude Code or Codex first."
        );
    }
    let (registrations, kept) = prepare_registrations(&agents).await?;

    let settings = Settings::new()?;
    let interactive = interactive_setup(io::stdin().is_terminal(), io::stdout().is_terminal(), yes);
    let login = signed_in(&settings).await;
    println!(
        "Capture covers all supported agents. Resuming a conversation can capture it in full."
    );
    println!("Local MCP can read threads across agents, shell history and saved output.");
    if agents.iter().any(|local| matches!(local.agent, AnyHarness::Amp(_))) {
        println!("Amp has no local transcripts. Live capture needs the separate Amp plugin.");
    }
    if SYNC {
        println!("{}", sync_notice(&settings, login));
    }
    #[cfg(feature = "octavo")]
    explain_hub().await;
    enable_capture(&settings, registrations, &kept).await?;
    #[cfg(feature = "ai-harness")]
    install_mods(&agents).await;
    let mut client = threads_client(|_| {})
        .await
        .wrap_err("Could not reach the daemon. Check `atuin daemon status` and rerun setup.")?;
    if estimate(&settings, &agents).await? > 0 {
        if yes || (interactive && ask(IMPORT, io::stdin().lock(), io::stdout().lock())?) {
            let summary = import_local_threads(&mut client, agent.as_ref().map(Into::into)).await?;
            let n = summary.conversations;
            println!("Imported {} {}.", count(n), noun(n));
            if summary.failed > 0 {
                eyre::bail!(
                    "Import was incomplete. Check the transcripts and run `atuin threads import`."
                );
            }
        } else {
            let scope = agent.map_or_else(String::new, |a| format!(" {}", a.name()));
            println!("Skipped import. Run `atuin threads setup{scope} --yes` to import later.");
        }
    }
    println!(
        "Capture is on. Restart your agent and ask “What did we work on in my last Atuin thread?”"
    );
    if interactive && offer_threads_sync(&settings, login, sync_choice(&settings).await) {
        println!(
            "Atuin Cloud automatically syncs threads, shell history, scripts, key-value data and \
             saved aliases and variables, all end-to-end encrypted."
        );
        if ask(SYNC_THREADS, io::stdin().lock(), io::stdout().lock())? {
            println!(
                "Run `atuin register` for a new account or `atuin login` with your existing \
                 encryption key to start sync."
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case("", false, false)]
    #[case("\n", true, false)]
    #[case("n\n", false, false)]
    #[case("Y\n", true, true)]
    #[case("yes\n", true, true)]
    #[case("maybe\n", false, false)]
    fn threads_setup_answers(#[case] input: &str, #[case] import: bool, #[case] sync: bool) {
        for (question, expected) in [(IMPORT, import), (SYNC_THREADS, sync)] {
            let mut output = Vec::new();
            assert_eq!(ask(question, input.as_bytes(), &mut output).unwrap(), expected);
            assert!(String::from_utf8(output).unwrap().contains('?'));
        }
    }

    #[rstest]
    #[case(true, true, false, true)]
    #[case(false, true, false, false)]
    #[case(true, false, false, false)]
    #[case(true, true, true, false)]
    fn threads_setup_interactive(
        #[case] stdin: bool,
        #[case] stdout: bool,
        #[case] yes: bool,
        #[case] expected: bool,
    ) {
        assert_eq!(interactive_setup(stdin, stdout, yes), expected);
    }

    #[cfg(feature = "sync")]
    #[rstest]
    #[case(false, false, SyncMode::Full, true, true)]
    #[case(true, false, SyncMode::Full, true, false)]
    #[case(false, true, SyncMode::Full, true, false)]
    #[case(false, false, SyncMode::Download, true, false)]
    #[case(false, false, SyncMode::Off, true, false)]
    #[case(false, false, SyncMode::Full, false, false)]
    fn threads_setup_sync(
        #[case] capture: bool,
        #[case] login: bool,
        #[case] mode: SyncMode,
        #[case] auto: bool,
        #[case] expected: bool,
    ) {
        let mut settings = Settings::utc();
        settings.threads.enabled = capture;
        settings.auto_sync = auto;
        settings.sync.mode = mode;
        assert_eq!(offer_threads_sync(&settings, login, SyncChoice::Enabled), expected);
        assert!(!offer_threads_sync(&settings, login, SyncChoice::Disabled));
        settings.sync_address = "https://example.org".parse().unwrap();
        assert!(!offer_threads_sync(&settings, login, SyncChoice::Enabled));
    }

    #[rstest]
    #[case(false, true, SyncMode::Full, "signed out")]
    #[case(true, true, SyncMode::Upload, "automatically")]
    #[case(true, true, SyncMode::Full, "automatically")]
    #[case(true, false, SyncMode::Full, "Manual")]
    #[case(true, true, SyncMode::Download, "won't upload")]
    #[case(true, true, SyncMode::Off, "won't upload")]
    fn threads_setup_disclosure(
        #[case] login: bool,
        #[case] auto: bool,
        #[case] mode: SyncMode,
        #[case] expected: &str,
    ) {
        let mut settings = Settings::utc();
        settings.auto_sync = auto;
        settings.sync.mode = mode;
        assert!(sync_notice(&settings, login).contains(expected));
    }

    #[rstest]
    #[tokio::test]
    #[expect(clippy::future_not_send, reason = "the mock environment belongs to this thread")]
    async fn threads_setup_finds_kimi_and_preserves_the_user_config() {
        use atuin_common::env::MockEnv;
        use serde_json::json;

        let home = tempfile::tempdir().unwrap();
        let env = MockEnv::install();
        env.set("KIMI_CODE_HOME", home.path());
        let main = home.path().join("sessions/wd_demo/session_demo/agents/main");
        std::fs::create_dir_all(&main).unwrap();
        std::fs::write(main.join("wire.jsonl"), b"").unwrap();
        let agent = AnyHarness::from_name("kimi-code").unwrap();
        let agents = discover(&[agent]).await;
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].ids.len(), 1);
        assert!(agent.offered_hooks().is_empty());
        assert!(agent.with_plugin().is_none());

        let path = home.path().join("mcp.json");
        let original = json!({"custom":true,"mcpServers":{"other":{"command":"keep"}}});
        std::fs::write(&path, original.to_string()).unwrap();
        let (mut edits, kept) = prepare_registrations(&agents).await.unwrap();
        assert!(kept.is_empty());
        let (_, _, edit) = edits.pop().unwrap();
        edit.save().await.unwrap();
        let read =
            || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(read()["mcpServers"]["atuin"]["args"], json!(["mcp"]));
        let (edits, kept) = prepare_registrations(&agents).await.unwrap();
        assert!(edits.is_empty());
        assert_eq!(kept, ["Kimi Code"]);
        assert!(agent.uninstall_mcp().await.unwrap());
        assert_eq!(read(), original);
    }

    #[rstest]
    #[case("claude-code", 0)]
    #[case("codex", 1)]
    fn threads_setup_counts_only_unseen_conversations(#[case] name: &str, #[case] expected: usize) {
        let agent = AnyHarness::from_name(name).unwrap();
        let id = |agent: &AnyHarness| HarnessSession {
            harness: agent.into(),
            session: "shared".to_owned().into(),
        };
        let known = HashSet::from([id(&AnyHarness::from_name("claude-code").unwrap())]);
        let agents = [LocalAgent {
            agent,
            ids: HashSet::from([id(&agent), id(&agent)]),
        }];
        let mut out = Vec::new();
        assert_eq!(show_estimate(&agents, &known, &mut out).unwrap(), expected);
        let out = String::from_utf8(out).unwrap();
        assert_eq!(out.contains("Codex 1"), expected == 1);
        assert_eq!(out.contains("No new local conversations"), expected == 0);
    }
}
