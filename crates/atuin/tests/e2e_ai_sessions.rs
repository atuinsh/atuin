//! AI coding-agent sessions, end to end: captured from each agent's own transcripts by the daemon,
//! synced between machines, and resumed with `atuin threads resume` -- restored, caught up, forked,
//! switched or continued in another agent -- by the real binary, against transcripts written the
//! way each agent writes them.
//!
//! Each test checks something a user relies on that no single crate can see whole: that what an
//! agent wrote is what atuin shows and syncs, minus what it must never keep; that a session
//! written back out reads as the same session to the agent and to atuin; and that what `resume`
//! runs is the agent, on that session, where it ran.

#![cfg(all(unix, feature = "daemon", feature = "ai", feature = "sync"))]

mod common;

#[allow(dead_code, reason = "shared with the PTY tests")]
#[path = "common/agents.rs"]
mod agents;
#[allow(dead_code, reason = "shared with the PTY tests")]
#[path = "common/ai.rs"]
mod ai;
#[allow(dead_code, reason = "shared with the other e2e test binaries")]
#[path = "common/pty.rs"]
mod pty;
#[allow(dead_code, reason = "shared with the other e2e test binaries")]
#[path = "common/shell.rs"]
mod shell;

use std::path::Path;
use std::process::Stdio;

use agents::{Agent, GrokHostSession, Transcript, Turn, said, whole, word};
use ai::{Machine, SyncServer, shared_dir, succeeded};
use atuin_common::path::PathBufExt as _;
use atuin_common::quote;
use atuin_common::secrets::REDACTED;
use regex::Regex;
use rstest::{fixture, rstest};
use tempfile::TempDir;

/// A machine on its own, its daemon capturing.
#[fixture]
fn machine() -> Machine {
    let mut machine = Machine::new();
    machine.start_daemon();
    machine
}

/// Where the sessions under test ran.
#[fixture]
fn project() -> TempDir {
    shared_dir()
}

/// Whether `query` finds session `id` in `machine`'s search.
fn finds(machine: &Machine, query: &str, id: &str) -> bool {
    let found = machine.run(&["threads", "search", query, "--style", "json"]);
    let found: serde_json::Value = serde_json::from_str(&found).unwrap();
    found.as_array().unwrap().iter().any(|m| m["session"]["session_id"] == id)
}

/// The last word of `text`: the one [`agents::word`] made, found nowhere else.
fn last_word(text: &str) -> &str {
    text.split(' ').next_back().unwrap()
}

/// An agent's transcript is captured whole: listed with where it ran, its conversation in order,
/// and each tool call with what it was given and what it returned -- or, with `capture_tools`
/// off, the tool's name alone. Reasoning is kept only as a marker, a secret anywhere is redacted,
/// and search finds whole words of what was said and what a call was given, never what it
/// returned.
#[rstest]
fn capture_keeps_the_conversation_and_tool_calls(
    project: TempDir,
    #[values(
        Agent::Claude,
        Agent::Codex,
        Agent::Copilot,
        Agent::Grok,
        Agent::Hermes,
        Agent::Kiro,
        Agent::Opencode,
        Agent::Pi
    )]
    agent: Agent,
    #[values(true, false)] capture_tools: bool,
) {
    let threads = format!("enabled = true\ncapture_tools = {capture_tools}\n");
    let mut machine = Machine::with_config("", &threads);
    machine.start_daemon();
    let secret = format!("ghp_{}{}", &word()[1..], "abcd");
    let mut turns = vec![Turn::new(), Turn::new()];
    turns[1].prompt = format!("use the token {secret} for {}", word());
    turns[1].output = format!("token {secret} for {}", word());
    let transcript = Transcript::create(machine.home(), agent, project.path(), &turns);

    let mut want = said(&turns);
    want[2] = want[2].replace(&secret, REDACTED);
    machine.wait_until_said(&transcript.id, &want);

    let session = machine.session(&transcript.id).unwrap();
    assert_eq!(session["harness"], agent.harness());
    assert_eq!(session["cwd"], project.path().to_str().unwrap());

    let show = machine.show(&transcript.id);
    let calls = ai::calls_in(&show);
    assert_eq!(calls.len(), turns.len(), "one call a turn: {calls:#?}");
    for (call, turn) in calls.iter().zip(&turns) {
        assert_eq!(call.name, agent.tool());
        let output = turn.output.replace(&secret, REDACTED);
        if capture_tools {
            assert!(call.input.contains(&turn.command), "{call:#?}");
            assert!(call.output.contains(&output), "{call:#?}");
        } else {
            assert_eq!((call.input.as_str(), call.output.as_str()), ("", ""), "{call:#?}");
        }
    }
    let shown = show.to_string();
    for hidden in [&turns[0].thinking, &turns[1].thinking, &secret] {
        assert!(!shown.contains(hidden.as_str()), "{hidden:?} was captured: {shown}");
    }

    let id = &transcript.id;
    for said in [&turns[0].prompt, &turns[1].reply] {
        assert!(finds(&machine, last_word(said), id), "{said:?} didn't find the session");
    }
    // Words match whole; only the picker, searching as you type, matches a prefix.
    let prefix = &last_word(&turns[0].prompt)[..20];
    assert!(!finds(&machine, prefix, id), "{prefix:?} found the session");
    let command = last_word(&turns[0].command);
    assert_eq!(finds(&machine, command, id), capture_tools, "search for the command");
    for hidden in [&turns[0].thinking, &turns[0].output, &secret] {
        assert!(!finds(&machine, last_word(hidden), id), "{hidden:?} found the session");
    }
}

/// The history and output filters apply to the commands an agent runs as to the ones typed: one
/// history would leave out is kept by its tool's name alone, and one whose output the output
/// capture would leave out keeps what it ran, not what it printed.
#[rstest]
fn capture_applies_the_history_and_output_filters_to_agent_commands(project: TempDir) {
    let top =
        "history_filter = [\"^echo dropped-\"]\n[output]\ncommand_filter = [\"^echo quiet-\"]\n";
    let mut machine = Machine::with_config(top, "enabled = true\n");
    machine.start_daemon();
    let mut turns = vec![Turn::new(), Turn::new(), Turn::new()];
    turns[0].command = format!("echo dropped-{}", word());
    turns[1].command = format!("echo quiet-{}", word());
    let transcript = Transcript::create(machine.home(), Agent::Claude, project.path(), &turns);
    machine.wait_until_said(&transcript.id, &said(&turns));

    let calls = ai::calls_in(&machine.show(&transcript.id));
    let kept: Vec<(bool, bool)> = calls
        .iter()
        .zip(&turns)
        .map(|(call, turn)| {
            (call.input.contains(&turn.command), call.output.contains(&turn.output))
        })
        .collect();
    assert_eq!(kept, [(false, false), (true, false), (true, true)], "{calls:#?}");
    assert!(calls.iter().all(|call| call.name == Agent::Claude.tool()), "{calls:#?}");
}

/// A shell command Hermes runs is in history as the agent's, with its exit code, in the directory
/// it ran in. Hermes's atuin plugin hands each `terminal` call's start and end to `atuin hook
/// hermes` from the gateway, whose own directory is never the command's: the plugin names that
/// in the event.
#[rstest]
#[case::succeeded(0)]
#[case::failed(1)]
fn a_command_hermes_runs_is_in_history_as_its_own(
    machine: Machine,
    project: TempDir,
    #[case] exit_code: i64,
) {
    let gateway = tempfile::tempdir().unwrap();
    let session = Agent::Hermes.new_id();
    let turn = Turn::new();
    let events = agents::hermes_hook_events(
        &session,
        &turn.command,
        project.path(),
        &turn.output,
        exit_code,
    );
    for event in events {
        let sent = gateway.path().join("event.json");
        std::fs::write(&sent, event.to_string()).unwrap();
        let mut hook = machine.atuin(&["hook", "hermes"]);
        hook.current_dir(gateway.path())
            .env("PWD", gateway.path())
            .env("HERMES_HOME", machine.home().join(".hermes"))
            .stdin(std::fs::File::open(&sent).unwrap());
        succeeded(&common::Process::spawn(hook).wait());
    }

    let want = format!(
        "{}\t{exit_code}\t{}\t{}",
        turn.command,
        project.path().display(),
        Agent::Hermes.harness()
    );
    ai::wait_for("the command in history", || {
        let mut list = machine.atuin(&[
            "history",
            "list",
            "--format",
            "{command}\t{exit}\t{directory}\t{author}",
        ]);
        // Any shell session will do: the list isn't narrowed to one.
        list.env("ATUIN_SESSION", common::SESSION);
        let history = common::output(list);
        if history.lines().any(|line| line == want) {
            Ok(())
        } else {
            Err(format!("history holds:\n{history}"))
        }
    });
}

/// A transcript the agent goes on writing is followed, and one it wrote to while the daemon was
/// down is picked up where it was left: either way, every turn is in the session exactly once.
#[rstest]
fn capture_follows_a_transcript_exactly_once_across_restarts(
    mut machine: Machine,
    project: TempDir,
    #[values(
        Agent::Claude,
        Agent::Codex,
        Agent::Copilot,
        Agent::Grok,
        Agent::Hermes,
        Agent::Kiro,
        Agent::Opencode,
        Agent::Pi
    )]
    agent: Agent,
) {
    let turns: Vec<Turn> = (0..3).map(|_| Turn::new()).collect();

    let transcript = Transcript::create(machine.home(), agent, project.path(), &turns[..1]);
    machine.wait_until_said(&transcript.id, &said(&turns[..1]));

    transcript.append(project.path(), &turns[1..2]);
    machine.wait_until_said(&transcript.id, &said(&turns[..2]));

    machine.stop_daemon();
    transcript.append(project.path(), &turns[2..]);
    machine.start_daemon();
    machine.wait_until_said(&transcript.id, &said(&turns));
}

/// The daemon reads Hermes's store and lets go of it: Hermes won't vacuum, repair or change the
/// journal mode of a store another process holds open, and the daemon runs all day.
#[rstest]
fn the_daemon_lets_go_of_the_hermes_store(machine: Machine, project: TempDir) {
    let turns = [Turn::new()];
    let transcript = Transcript::create(machine.home(), Agent::Hermes, project.path(), &turns);
    machine.wait_until_said(&transcript.id, &said(&turns));

    let store = atuin_common::path::AbsPathBuf::canonicalize(&transcript.path).unwrap();
    ai::wait_for("the daemon to close the Hermes store", || {
        // `state.db` and its `-wal` and `-shm` beside it.
        let held: Vec<_> = machine
            .daemon_open_files()
            .into_iter()
            .filter(|file| file.to_string_lossy().starts_with(&*store.to_string_lossy()))
            .collect();
        if held.is_empty() {
            Ok(())
        } else {
            Err(format!("it holds {held:?}"))
        }
    });
}

/// A session renamed after its conversation is listed, and found, under its new title at once,
/// not only once another message carries it.
#[rstest]
#[case::codex(Agent::Codex, false)]
#[case::codex_restarted(Agent::Codex, true)]
#[case::hermes(Agent::Hermes, false)]
#[case::opencode(Agent::Opencode, false)]
fn a_renamed_session_is_listed_under_its_new_title(
    mut machine: Machine,
    project: TempDir,
    #[case] agent: Agent,
    #[case] restart: bool,
) {
    let turns = [Turn::new()];
    let transcript = Transcript::create(machine.home(), agent, project.path(), &turns);
    machine.wait_until_said(&transcript.id, &said(&turns));

    if restart {
        machine.stop_daemon();
        std::fs::File::open(&transcript.path)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
    }
    let title = format!("renamed {}", word());
    transcript.rename(&title);
    if restart {
        machine.start_daemon();
    }
    ai::wait_for("the session to be listed under its new title", || {
        let listed = machine.session(&transcript.id).unwrap()["title"].clone();
        if listed == title.as_str() {
            Ok(())
        } else {
            Err(format!("it is listed as {listed}"))
        }
    });
    assert!(finds(&machine, last_word(&title), &transcript.id), "the new title didn't find it");
}

#[rstest]
fn import_reads_the_latest_indexed_codex_name(project: TempDir) {
    let mut machine = Machine::with_config("", "enabled = false\n");
    let turns = [Turn::new(), Turn::new()];
    let transcript = Transcript::create(machine.home(), Agent::Codex, project.path(), &turns[..1]);
    transcript.rename("First name");
    transcript.rename("Latest name");
    transcript.append(project.path(), &turns[1..]);
    machine.start_daemon();

    machine.run(&["threads", "import"]);
    let listed = machine.session(&transcript.id).unwrap();
    assert_eq!(listed["title"], "Latest name");
    assert_eq!(machine.said(&transcript.id), said(&turns));
}

#[rstest]
fn reimport_keeps_the_indexed_codex_name(project: TempDir) {
    let mut machine = Machine::with_config("", "enabled = false\n");
    let turns = [Turn::new(), Turn::new(), Turn::new()];
    let transcript = Transcript::create(machine.home(), Agent::Codex, project.path(), &turns[..1]);
    let title = format!("Imported {}", word());
    transcript.rename(&title);
    machine.start_daemon();

    for end in 1..=turns.len() {
        if end > 1 {
            transcript.append(project.path(), &turns[end - 1..end]);
        }
        for _ in 0..2 {
            machine.run(&["threads", "import"]);
            assert_eq!(machine.session(&transcript.id).unwrap()["title"], title);
            assert_eq!(machine.said(&transcript.id), said(&turns[..end]));
            assert!(finds(&machine, last_word(&title), &transcript.id));
        }
    }
}

/// The listener starts after migration. A transcript written in the meantime is new.
#[rstest]
fn capture_includes_sessions_written_during_migration(project: TempDir) {
    let machine = Machine::new();
    let db = rusqlite::Connection::open(machine.data_dir().joined("threads.db")).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; BEGIN IMMEDIATE;").unwrap();
    let daemon = common::Process::spawn(machine.atuin(&["daemon", "start"]));
    ai::wait("daemon socket", || machine.env.socket().exists());
    assert!(machine.run(&["daemon", "status"]).contains("migrating database"));

    let turns = [Turn::new()];
    let transcript = Transcript::create(machine.home(), Agent::Claude, project.path(), &turns);
    db.execute_batch("COMMIT;").unwrap();
    machine.wait_until_said(&transcript.id, &said(&turns));
    machine.run(&["daemon", "stop"]);
    daemon.wait();
}

/// Turning capture on in the config takes effect in the running daemon, which captures the
/// sessions the agents work in from then on. One they wrote while it was off is history, left
/// alone until the agent goes on with it, and then captured whole; or until `atuin threads
/// import` brings it in.
#[rstest]
fn capture_starts_when_the_config_turns_it_on(
    project: TempDir,
    #[values(Agent::Claude, Agent::Hermes, Agent::Kiro)] agent: Agent,
) {
    let mut machine = Machine::with_config("", "enabled = false\n");
    machine.start_daemon();
    let old: Vec<Turn> = (0..2).map(|_| Turn::new()).collect();
    let resumed = Transcript::create(machine.home(), agent, project.path(), &old[..1]);
    let idle = [Turn::new()];
    let untouched = Transcript::create(machine.home(), agent, project.path(), &idle);
    // Longer than the daemon takes to see a new transcript when capturing.
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert_eq!(machine.sessions(), Vec::<serde_json::Value>::new(), "captured while off");

    let config = machine.env.config_file();
    let on = std::fs::read_to_string(&config).unwrap().replace("enabled = false", "enabled = true");
    std::fs::write(&config, on).unwrap();
    // Longer than the daemon takes to see the config change.
    std::thread::sleep(std::time::Duration::from_secs(3));
    let new = [Turn::new()];
    let started = Transcript::create(machine.home(), agent, project.path(), &new);
    machine.wait_until_said(&started.id, &said(&new));

    resumed.append(project.path(), &old[1..]);
    machine.wait_until_said(&resumed.id, &said(&old));
    assert_eq!(machine.session(&untouched.id), None, "history captured unasked");

    machine.run(&["threads", "import"]);
    machine.wait_until_said(&untouched.id, &said(&idle));
}

/// The second Antigravity app may start for the first time while the daemon is already
/// capturing the first one's sessions.
#[rstest]
#[case::cli_first("antigravity-cli", "antigravity")]
#[case::desktop_first("antigravity", "antigravity-cli")]
fn antigravity_imports_and_watches_both_apps(#[case] first: &str, #[case] second: &str) {
    let mut machine = Machine::new();
    std::os::unix::fs::symlink("/usr/bin/false", machine.home().join("bin").joined("agy")).unwrap();
    let gemini = machine.home().join(".gemini");
    let write = |app: &str, id: &str, text: &str| {
        let logs = gemini.join(app).joined("brain").joined(id).joined(".system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        let path = logs.joined("transcript_full.jsonl");
        let line = serde_json::json!({
            "step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT", "status": "DONE",
            "created_at": "2026-11-20T04:35:43Z", "content": text,
        });
        std::fs::write(&path, format!("{line}\n")).unwrap();
        path
    };
    let old = write(first, "older", "past conversation");
    std::fs::File::open(old).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
    machine.start_daemon();
    assert!(machine.sessions().is_empty());
    machine.run(&["threads", "import", "--harness", "antigravity"]);
    assert_eq!(machine.said("older"), ["past conversation"]);

    for app in [first, second] {
        let id = atuin_common::utils::uuid_v7().to_string();
        let text = word();
        write(app, &id, &text);
        machine.wait_until_said(&id, std::slice::from_ref(&text));
        assert_eq!(machine.session(&id).unwrap()["harness"], "antigravity");
        assert!(finds(&machine, &text, &id));

        let (stdout, stderr) = succeeded(&machine.resume(&[&id, "--print"], machine.home()));
        let agy = if app == "antigravity" {
            "agy --app_data_dir=antigravity"
        } else {
            "agy"
        };
        assert!(
            stdout.trim().ends_with(&format!("{agy} --conversation {id}")),
            "{stdout} {stderr}"
        );
    }

    let repeat = machine.run(&["threads", "import", "--harness", "agy", "--style", "json"]);
    let repeat: serde_json::Value = serde_json::from_str(&repeat).unwrap();
    assert_eq!(repeat["summary"]["sessions"], 3);
    assert_eq!(repeat["summary"]["imported"], 0);
    assert_eq!(repeat["summary"]["failed"], 0);
}

/// Grok Build 2.0 ("unified") keeps each session in its agent host's store, whose directory may
/// appear only once the daemon runs: captured as its turns land, each call with what it was given
/// and returned and its reasoning kept only as a marker, and resumed as itself where it ran.
#[rstest]
fn a_grok_build_2_session_is_captured_and_resumes(machine: Machine, project: TempDir) {
    let turns = [Turn::new()];
    let mut session = GrokHostSession::create(machine.home(), project.path(), &turns);
    machine.wait_until_said(&session.id, &said(&turns));
    let show = machine.show(&session.id);
    assert_eq!(machine.session(&session.id).unwrap()["harness"], "grok");
    let calls = ai::calls_in(&show);
    assert_eq!(calls.len(), 1, "{calls:#?}");
    assert_eq!(calls[0].name, "Shell");
    assert!(calls[0].input.contains(&turns[0].command), "{calls:#?}");
    assert!(calls[0].output.contains(&turns[0].output), "{calls:#?}");
    assert!(!show.to_string().contains(&turns[0].thinking), "reasoning was captured: {show}");

    let more = [Turn::new()];
    session.append(&more);
    machine.wait_until_said(&session.id, &said(&[turns, more].concat()));

    let (stdout, stderr) = succeeded(&machine.resume(&[&session.id, "--print"], machine.home()));
    let want = format!(
        "cd -- {} && grok --resume {}",
        quote::sh(project.path().to_str().unwrap()),
        session.id
    );
    assert_eq!(stdout.trim(), want, "{stderr}");
}

/// A Grok Build 2.0 session restored on another machine and gone on with there catches up on the
/// machine it came from: the rows are written into its agent host's store, which reads them back
/// as the rows they are.
#[rstest]
fn a_grok_build_2_session_gone_on_with_elsewhere_catches_up_where_it_came_from(project: TempDir) {
    let server = SyncServer::start();
    let (there, here) = Machine::pair_syncing(&server, 1, "enabled = true\n");
    let mut turns = vec![Turn::new()];
    let original = GrokHostSession::create(there.home(), project.path(), &turns);
    here.wait_until_said(&original.id, &said(&turns));
    succeeded(&here.resume(&[&original.id, "--print"], here.home()));
    let restored = Transcript::find(here.home(), Agent::Grok, &original.id).unwrap();

    turns.push(Turn::new());
    restored.append(project.path(), &turns[1..]);
    there.wait_until_said(&original.id, &said(&turns));
    // Refused while Grok Build holds the session's writer lock, as it does while it runs it.
    let writers = there.home().join(".grok/agent-host/session-writers");
    std::fs::create_dir_all(&writers).unwrap();
    let lock = std::fs::File::create(writers.joined(format!("{}.lock", original.id))).unwrap();
    lock.lock().unwrap();
    let stderr = ai::failed(&there.resume(&[&original.id, "--print"], there.home()));
    assert!(stderr.contains("running this session"), "{stderr}");
    assert!(!ai::holds_in_order(&original.read(), &said(&turns)), "caught up while held");
    drop(lock);
    let (stdout, stderr) = succeeded(&there.resume(&[&original.id, "--print"], there.home()));
    let caught_up =
        Regex::new(&format!(r"^atuin: caught up: \d+ messages? from {}\n$", here.short_host()));
    assert!(caught_up.unwrap().is_match(&stderr), "{stderr}");
    assert!(stdout.contains(&format!("grok --resume {}", original.id)), "{stdout}");
    assert!(ai::holds_in_order(&original.read(), &said(&turns)), "not caught up");

    let (_, stderr) = succeeded(&there.resume(&[&original.id, "--print"], there.home()));
    assert_eq!(stderr, "", "caught up twice");
    let messages = there.show(&original.id)["messages"].to_string();
    assert_eq!(messages.matches(turns[1].reply.as_str()).count(), 1, "read back twice");
}

/// A Grok Build 2.0 session that went another way than its copy on another machine switches to
/// the copy's branch when asked: its store is cut back to where they parted and the branch
/// written after it, the store as it was kept whole as a backup.
#[rstest]
fn a_diverged_grok_build_2_session_switches_to_the_other_branch(project: TempDir) {
    let server = SyncServer::start();
    let (there, here) = Machine::pair_syncing(&server, 1, "enabled = true\n");
    let turns = vec![Turn::new()];
    let mut original = GrokHostSession::create(there.home(), project.path(), &turns);
    here.wait_until_said(&original.id, &said(&turns));
    succeeded(&here.resume(&[&original.id, "--print"], here.home()));
    let restored = Transcript::find(here.home(), Agent::Grok, &original.id).unwrap();

    let (ours, theirs) = (Turn::new(), Turn::new());
    original.append(std::slice::from_ref(&ours));
    restored.append(project.path(), std::slice::from_ref(&theirs));
    ai::wait("both branches", || {
        let show = there.show(&original.id).to_string();
        show.contains(&theirs.reply) && show.contains(&ours.reply)
    });

    let (_, stderr) =
        succeeded(&there.resume(&[&original.id, "--switch", "--print"], there.home()));
    assert!(
        stderr.starts_with(&format!("atuin: switched to {}'s branch: ", here.short_host())),
        "{stderr}"
    );
    let backup = stderr
        .split("(your copy is at ")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .unwrap_or_else(|| panic!("no backup named: {stderr}"));
    assert!(std::fs::read(backup).unwrap().starts_with(b"SQLite format 3\0"), "{backup}");
    let text = original.read();
    let switched = [said(&turns), said(std::slice::from_ref(&theirs))].concat();
    assert!(ai::holds_in_order(&text, &switched), "not switched:\n{text}");
    assert!(!text.contains(&ours.reply), "our branch is still in it:\n{text}");
}

/// The command `atuin threads resume --print` prints to resume `transcript` in its own agent, from
/// `cwd`.
fn resume_line(transcript: &Transcript, cwd: &Path) -> String {
    let id = transcript.id.as_str();
    let resume_arg = format!("--resume={id}");
    let profile = agents::hermes_profile(&transcript.path);
    let args = match transcript.agent {
        Agent::Claude => vec!["--resume", id],
        Agent::Codex => vec!["resume", id],
        Agent::Copilot => vec![resume_arg.as_str()],
        Agent::Grok => vec!["--resume", id],
        Agent::Hermes => vec!["-p", profile.as_deref().unwrap_or("default"), "--resume", id],
        Agent::Kiro => vec!["chat", "--resume-id", id],
        Agent::Opencode => vec!["--session", id],
        Agent::Pi => vec!["--session", transcript.path.to_str().unwrap()],
    };
    let mut line =
        format!("cd -- {} && {}", quote::sh(cwd.to_str().unwrap()), transcript.agent.program());
    for arg in args {
        line.push(' ');
        line.push_str(&quote::sh(arg));
    }
    line
}

/// A subagent isn't a session to resume, but the session it works for, which is listed as its
/// parent: naming the subagent resumes that, saying so.
#[rstest]
fn a_subagent_resumes_as_the_session_it_works_for(
    machine: Machine,
    project: TempDir,
    #[values(Agent::Claude, Agent::Copilot, Agent::Hermes, Agent::Kiro)] agent: Agent,
) {
    let turns = [Turn::new()];
    let parent = Transcript::create(machine.home(), agent, project.path(), &turns);
    let subagent = match agent {
        Agent::Claude => Transcript::claude_subagent(&parent, project.path(), &[Turn::new()]),
        Agent::Hermes => Transcript::hermes_subagent(&parent, project.path(), &[Turn::new()]),
        Agent::Kiro => Transcript::kiro_subagent(&parent, &[Turn::new()]),
        _ => Transcript::copilot_subagent(&parent, &[Turn::new()]),
    };
    machine.wait_until_said(&parent.id, &said(&turns));
    let session = machine.wait_for_child(agent, &parent.id);
    assert_eq!(session["session_id"], subagent.id.as_str());
    assert_eq!(session["parent_kind"], "subagent");

    let (stdout, stderr) = succeeded(&machine.resume(&[&subagent.id, "--print"], machine.home()));
    assert_eq!(stdout.trim(), resume_line(&parent, project.path()));
    assert!(stderr.contains(&format!("{} is a subagent", subagent.id)), "{stderr}");
}

/// Without a terminal (an agent, a script) the picker can't open: it says so, and how to resume a
/// session without it.
#[rstest]
#[case::no_query(&[])]
#[case::a_query(&["picker"])]
fn the_picker_needs_a_terminal(machine: Machine, #[case] args: &[&str]) {
    let stderr = ai::failed(&machine.resume(args, machine.home()));
    assert_eq!(stderr.lines().next().unwrap(), NEEDS_A_TERMINAL);
}

const NEEDS_A_TERMINAL: &str = "Error: the picker needs a terminal; to resume without one, name \
                                the thread: `atuin threads resume <id>` (`atuin threads list` \
                                lists them)";

/// Nor with only stdout on a terminal, and that not its own (`setsid -w atuin threads resume
/// </dev/null` in a terminal): there's no terminal to read keys from.
#[rstest]
fn the_picker_needs_a_terminal_to_read_keys_from(machine: Machine) {
    use std::os::unix::process::CommandExt;

    use rustix::fs::{Mode, OFlags};
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};

    let pty = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    grantpt(&pty).unwrap();
    unlockpt(&pty).unwrap();
    let name = ptsname(&pty, Vec::new()).unwrap();
    let terminal = rustix::fs::open(name.as_c_str(), OFlags::RDWR | OFlags::NOCTTY, Mode::empty());
    let mut command = machine.atuin(&["threads", "resume"]);
    command.current_dir(machine.home()).stdin(Stdio::null()).stdout(terminal.unwrap());
    // SAFETY: `setsid` is async-signal-safe and touches no memory of this process.
    unsafe {
        command.pre_exec(|| rustix::process::setsid().map(drop).map_err(Into::into));
    }
    let stderr = ai::failed(&command.output().unwrap());
    assert_eq!(stderr.lines().next().unwrap(), NEEDS_A_TERMINAL);
}

/// A session whose transcript is on this machine resumes in its agent where it ran, named by the
/// agent's id, by its atuin id, by enough of the start or end of that, and is left as it was. How a name is
/// resolved is the same for every agent; where its transcript is, and how it resumes, isn't.
#[rstest]
#[case::claude(Agent::Claude, "agent id")]
#[case::codex(Agent::Codex, "agent id")]
#[case::copilot(Agent::Copilot, "agent id")]
#[case::grok(Agent::Grok, "agent id")]
#[case::hermes(Agent::Hermes, "agent id")]
#[case::kiro(Agent::Kiro, "agent id")]
#[case::opencode(Agent::Opencode, "agent id")]
#[case::pi(Agent::Pi, "agent id")]
#[case::by_atuin_id(Agent::Opencode, "atuin id")]
#[case::by_atuin_id_prefix(Agent::Opencode, "atuin id prefix")]
#[case::by_short_id(Agent::Opencode, "short id")]
fn a_local_session_resumes_in_its_agent_where_it_ran(
    machine: Machine,
    project: TempDir,
    #[case] agent: Agent,
    #[case] named_by: &str,
) {
    let turns = [Turn::new()];
    let transcript = Transcript::create(machine.home(), agent, project.path(), &turns);
    machine.wait_until_said(&transcript.id, &said(&turns));
    let before = std::fs::read(&transcript.path).unwrap();

    let atuin_id =
        machine.session(&transcript.id).unwrap()["atuin_id"].as_str().unwrap().to_owned();
    let name = match named_by {
        "agent id" => transcript.id.clone(),
        "atuin id" => atuin_id,
        // Its end, as the UI shows it.
        "short id" => atuin_id[atuin_id.len() - 8..].to_owned(),
        // Past the timestamp the id starts with, which sessions started together share.
        _ => atuin_id[..16].to_owned(),
    };
    let (stdout, stderr) = succeeded(&machine.resume(&[&name, "--print"], machine.home()));
    assert_eq!(stdout.trim(), resume_line(&transcript, project.path()), "{stderr}");
    assert_eq!(std::fs::read(&transcript.path).unwrap(), before, "the transcript changed");
}

/// A Hermes session kept in a profile's own store (`hermes -p <profile>`) is captured beside the
/// root store's, and resumes in that profile.
#[rstest]
fn a_hermes_profile_session_resumes_in_its_profile(project: TempDir) {
    let mut machine = Machine::new();
    agents::install_hermes_profile(machine.home(), "work");
    machine.start_daemon();
    let turns = [Turn::new()];
    let root = Transcript::create(machine.home(), Agent::Hermes, project.path(), &turns);
    let other = [Turn::new()];
    let profiled = Transcript::hermes_in_profile(machine.home(), "work", project.path(), &other);
    machine.wait_until_said(&root.id, &said(&turns));
    machine.wait_until_said(&profiled.id, &said(&other));

    let more = [Turn::new()];
    profiled.append(project.path(), &more);
    machine.wait_until_said(&profiled.id, &[said(&other), said(&more)].concat());

    let (stdout, stderr) = succeeded(&machine.resume(&[&profiled.id, "--print"], machine.home()));
    assert_eq!(stdout.trim(), resume_line(&profiled, project.path()), "{stderr}");
    assert!(stdout.contains(" -p work "), "{stdout}");
}

/// Two machines of one account, and a session captured on the first, on the second written back
/// out from sync by resuming it there: what the second's agent would open.
struct Restored {
    _server: SyncServer,
    project: TempDir,
    here: Machine,
    there: Machine,
    turns: Vec<Turn>,
    /// The session on the machine it was captured on.
    original: Transcript,
    /// Its transcript written back out on the other.
    restored: Transcript,
}

fn restored(agent: Agent) -> Restored {
    let server = SyncServer::start();
    let project = project();
    let (there, here) = Machine::pair(&server);
    let turns = vec![Turn::new(), Turn::new()];
    let original = Transcript::create(there.home(), agent, project.path(), &turns);
    there.wait_until_said(&original.id, &said(&turns));
    here.wait_until_said(&original.id, &said(&turns));
    assert!(Transcript::find(here.home(), agent, &original.id).is_none());

    let (stdout, stderr) = succeeded(&here.resume(&[&original.id, "--print"], here.home()));
    let restored = Transcript::find(here.home(), agent, &original.id)
        .unwrap_or_else(|| panic!("nothing restored: {stdout} {stderr}"));
    assert_eq!(stdout.trim(), resume_line(&restored, project.path()), "{stderr}");
    // Where it ran is here too, and the status says what was written all the same.
    assert!(stderr.contains("atuin: restored the thread from sync\n"), "{stderr}");
    assert!(!stderr.lines().any(|line| line.contains("locked")), "{stderr}");
    Restored {
        _server: server,
        project,
        here,
        there,
        turns,
        original,
        restored,
    }
}

/// A session captured on one machine is listed on another, under the same atuin id, and resuming
/// it there writes it back out as its agent's own transcript: the conversation and its tool calls
/// as they were, without the reasoning sync never held. The agent going on with it
/// there carries on the same session -- nothing in it read twice -- which syncs back.
#[rstest]
fn a_session_from_another_machine_restores_as_the_same_session(
    #[values(
        Agent::Claude,
        Agent::Codex,
        Agent::Copilot,
        Agent::Grok,
        Agent::Hermes,
        Agent::Kiro,
        Agent::Pi
    )]
    agent: Agent,
) {
    let Restored {
        _server,
        project,
        here,
        there,
        turns,
        original,
        restored,
    } = restored(agent);
    assert_eq!(
        here.session(&original.id).unwrap()["atuin_id"],
        there.session(&original.id).unwrap()["atuin_id"]
    );

    let text = restored.read();
    assert!(ai::holds_in_order(&text, &whole(&turns)), "the session isn't all there:\n{text}");
    assert!(!text.contains("[ran a shell command]"), "a tool call became a note:\n{text}");
    for turn in &turns {
        assert!(!text.contains(&turn.thinking), "the reasoning was restored:\n{text}");
    }
    let said = said(&turns);

    let more = vec![Turn::new()];
    restored.append(project.path(), &more);
    let all = [said, agents::said(&more)].concat();
    here.wait_until_said(&original.id, &all);
    there.wait_until_said(&original.id, &all);
}

/// A session `atuin sync` brings down is listed as soon as it returns, though the daemon running
/// beside it never syncs itself.
#[rstest]
fn a_session_synced_by_hand_is_listed_at_once(project: TempDir) {
    let server = SyncServer::start();
    let (there, here) = Machine::pair_syncing(&server, 0, "enabled = true\n");
    let turns = [Turn::new()];
    let original = Transcript::create(there.home(), Agent::Claude, project.path(), &turns);
    there.wait_until_said(&original.id, &said(&turns));

    let downloaded = Regex::new(r"\d+/(\d+) up/down").unwrap();
    ai::wait_for("a sync to download the session", || {
        let (_, synced) = succeeded(&common::Process::spawn(here.atuin(&["sync"])).wait());
        match downloaded.captures(&synced) {
            Some(counts) if &counts[1] != "0" => Ok(()),
            _ => Err(synced),
        }
    });
    let host = there.host_id().replace('-', "");
    assert_eq!(there.session(&original.id).unwrap()["host"], host, "not its own machine's");
    let listed = here.session(&original.id).expect("not listed once synced");
    assert_eq!(listed["host"], host, "not the other machine's");
}

#[rstest]
fn thread_deletion_syncs_and_survives_recapture_and_rebuild(project: TempDir) {
    let server = SyncServer::start();
    let mut first = Machine::registered(&server);
    let key = first.run(&["key", "--base64"]);
    let second = Machine::logged_in(&server, &first, key.trim());
    let turns = [Turn::new(), Turn::new()];
    let thread = Transcript::create(first.home(), Agent::Claude, project.path(), &turns);
    let one = Transcript::create(first.home(), Agent::Pi, project.path(), &turns);
    let two = Transcript::create(first.home(), Agent::Pi, project.path(), &turns);
    for id in [&thread.id, &one.id, &two.id] {
        first.wait_until_said(id, &said(&turns));
    }
    first.run(&["sync"]);
    second.run(&["sync"]);
    let id = &thread.id;
    second.wait_until_said(id, &said(&turns));
    let show = second.show(id);
    let message = show["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "user" && m.to_string().contains(&turns[0].prompt))
        .unwrap();
    let full = message["id"].as_str().unwrap();
    let suffix = &full[full.len() - 8..];
    assert!(second.run(&["threads", "show", id]).contains(suffix));
    second.run(&["threads", "delete", id, "--message", full, "--dry-run"]);
    assert_eq!(second.show(id), show);
    second.run(&["threads", "delete", id, "--message", suffix, "--yes"]);
    let preview = second.run(&[
        "threads",
        "delete",
        "--workspace",
        project.path().to_str().unwrap(),
        "--harness",
        "pi",
        "--dry-run",
    ]);
    assert!(preview.contains("Would delete 2 threads"), "{preview}");
    assert_eq!(second.sessions().len(), 3);
    second.run(&["threads", "delete", &one.id, &two.id, &one.id, "--yes"]);
    let verify = |machine: &Machine| {
        assert_eq!(machine.sessions().len(), 1);
        assert_eq!(machine.said(id), &said(&turns)[1..]);
        assert!(!finds(machine, last_word(&turns[0].prompt), id));
        assert!(finds(machine, last_word(&turns[1].prompt), id));
    };
    verify(&second);
    second.run(&["sync"]);
    first.run(&["sync"]);
    verify(&first);
    first.stop_daemon();
    one.append(project.path(), &[Turn::new()]);
    first.start_daemon();
    first.run(&["threads", "import"]);
    verify(&first);
    first.run(&["store", "rebuild", "threads"]);
    verify(&first);
    let fresh = Machine::logged_in(&server, &first, key.trim());
    fresh.run(&["sync"]);
    verify(&fresh);
}

#[rstest]
fn thread_deletion_checks_the_entire_selection_before_writing(machine: Machine, project: TempDir) {
    let turns = [Turn::new()];
    let thread = Transcript::create(machine.home(), Agent::Claude, project.path(), &turns);
    machine.wait_until_said(&thread.id, &said(&turns));
    for args in [
        vec!["--yes"],
        vec!["latest"],
        vec!["latest", "missing", "--yes"],
        vec!["latest", "--harness", "pi", "--yes"],
        vec!["--all", "--harness", "pi", "--yes"],
        vec!["--all", "--message", "00000000", "--yes"],
        vec!["--all", "--dry-run", "--yes"],
        vec!["latest", "--message", "bad", "--yes"],
        vec!["latest", "--message", "00000000000000000000000000000000", "--yes"],
        vec!["latest", &thread.id, "--message", "00000000", "--yes"],
    ] {
        let mut command = vec!["threads", "delete"];
        command.extend(args);
        ai::failed(&machine.atuin(&command).output().unwrap());
        assert_eq!(machine.said(&thread.id), said(&turns));
    }
    let preview = machine.run(&["threads", "delete", "--all", "--dry-run"]);
    assert!(preview.contains("Would delete thread"), "{preview}");
    let empty = machine.run(&["threads", "delete", "--before", "1970-01-01T00:00:00Z", "--yes"]);
    assert!(empty.contains("No matching threads"), "{empty}");
    assert_eq!(machine.said(&thread.id), said(&turns));
    machine.run(&["threads", "delete", "latest", "--yes"]);
    assert!(machine.sessions().is_empty());
    machine.run(&["threads", "import"]);
    assert!(machine.sessions().is_empty());
}

/// A copy behind the session's other machine catches up with it as it resumes, saying so, and
/// once caught up resumes as it is.
#[rstest]
fn a_copy_behind_another_machine_catches_up_as_it_resumes(
    #[values(Agent::Claude, Agent::Codex, Agent::Copilot, Agent::Grok, Agent::Kiro, Agent::Pi)]
    agent: Agent,
) {
    let Restored {
        _server,
        project,
        here,
        there,
        mut turns,
        original,
        restored,
    } = restored(agent);
    turns.push(Turn::new());
    original.append(project.path(), &turns[2..]);
    here.wait_until_said(&original.id, &said(&turns));

    let (stdout, stderr) = succeeded(&here.resume(&[&original.id, "--print"], here.home()));
    assert_eq!(stdout.trim(), resume_line(&restored, project.path()));
    let caught_up =
        Regex::new(&format!(r"^atuin: caught up: \d+ messages? from {}\n$", there.short_host()));
    assert!(caught_up.unwrap().is_match(&stderr), "{stderr}");
    let text = restored.read();
    assert!(ai::holds_in_order(&text, &said(&turns)), "not caught up:\n{text}");

    let (_, stderr) = succeeded(&here.resume(&[&original.id, "--print"], here.home()));
    assert_eq!(stderr, "", "caught up twice");
    assert_eq!(restored.read(), text);
}

/// A session restored on another machine and gone on with there catches up on the machine it
/// came from, though its last turn ran a tool capture kept without its input (a note in the
/// restored copy): the copy goes on from the turn's last row, as the original does.
#[rstest]
fn a_session_gone_on_with_elsewhere_catches_up_where_it_came_from(
    #[values(Agent::Claude, Agent::Copilot, Agent::Grok, Agent::Kiro, Agent::Pi)] agent: Agent,
    project: TempDir,
) {
    let server = SyncServer::start();
    let (there, here) =
        Machine::pair_syncing(&server, 1, "enabled = true\ncapture_tools = false\n");
    let mut turns = vec![Turn::new()];
    let original = Transcript::create(there.home(), agent, project.path(), &turns);
    here.wait_until_said(&original.id, &said(&turns));
    succeeded(&here.resume(&[&original.id, "--print"], here.home()));
    let restored = Transcript::find(here.home(), agent, &original.id).unwrap();
    assert!(restored.read().contains("[ran a shell command]"));

    turns.push(Turn::new());
    restored.append(project.path(), &turns[1..]);
    there.wait_until_said(&original.id, &said(&turns));
    let (_, stderr) = succeeded(&there.resume(&[&original.id, "--print"], there.home()));
    let caught_up =
        Regex::new(&format!(r"^atuin: caught up: \d+ messages? from {}\n$", here.short_host()));
    assert!(caught_up.unwrap().is_match(&stderr), "{stderr}");
    assert!(ai::holds_in_order(&original.read(), &said(&turns)), "not caught up");
}

/// Where a copy and the session's other machine went different ways, resuming it is a choice:
/// it fails saying so, and naming the flags that choose. `--as-is` resumes the copy untouched,
/// `--fork` forks the newest branch into a new session, and `--switch` puts the copy on the
/// other machine's branch, keeping it whole as a backup.
#[rstest]
fn a_diverged_copy_resumes_only_as_chosen(
    #[values(Agent::Claude, Agent::Codex, Agent::Copilot, Agent::Grok, Agent::Kiro, Agent::Pi)]
    agent: Agent,
) {
    let Restored {
        _server,
        project,
        here,
        there,
        turns,
        original,
        restored,
    } = restored(agent);
    // Theirs is the newest, which a copy elsewhere would catch up to.
    let (ours, theirs) = (Turn::new(), Turn::new());
    restored.append(project.path(), std::slice::from_ref(&ours));
    original.append(project.path(), std::slice::from_ref(&theirs));
    ai::wait("both branches", || {
        let show = here.show(&original.id).to_string();
        show.contains(&theirs.reply) && show.contains(&ours.reply)
    });
    let copy = restored.read();
    let resume =
        |flags: &[&str]| here.resume(&[&[original.id.as_str()][..], flags].concat(), here.home());

    let stderr = ai::failed(&resume(&["--print"]));
    assert!(
        stderr.contains(&format!("this copy went another way than {}'s", there.short_host())),
        "{stderr}"
    );
    for flag in ["--as-is", "--fork", "--switch"] {
        assert!(stderr.contains(flag), "{flag} not offered: {stderr}");
    }
    assert_eq!(restored.read(), copy);

    let (stdout, _) = succeeded(&resume(&["--as-is", "--print"]));
    assert_eq!(stdout.trim(), resume_line(&restored, project.path()));
    assert_eq!(restored.read(), copy);

    let (_, stderr) = succeeded(&resume(&["--fork", "--print"]));
    assert!(stderr.contains(&format!("forked into a new {} session", agent.label())), "{stderr}");
    let fork = here.wait_for_child(agent, &original.id);
    assert_eq!(fork["parent_kind"], "fork");
    let fork_id = fork["session_id"].as_str().unwrap();
    let newest = [said(&turns), said(std::slice::from_ref(&theirs))].concat();
    here.wait_until_holds(fork_id, &newest);
    assert_eq!(restored.read(), copy);

    let (_, stderr) = succeeded(&resume(&["--switch", "--print"]));
    let backup = stderr
        .split("(your copy is at ")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .unwrap_or_else(|| panic!("no backup named: {stderr}"));
    assert!(
        stderr.starts_with(&format!("atuin: switched to {}'s branch: ", there.short_host())),
        "{stderr}"
    );
    assert!(
        Path::new(backup)
            .starts_with(here.data_dir().joined("ai/switched").joined(agent.harness())),
        "{backup}"
    );
    assert_eq!(std::fs::read_to_string(backup).unwrap(), copy, "the backup isn't the copy");
    let text = restored.read();
    let theirs_now = [said(&turns), said(std::slice::from_ref(&theirs))].concat();
    assert!(ai::holds_in_order(&text, &theirs_now), "not switched:\n{text}");
    assert!(!text.contains(&ours.reply), "our branch is still in it:\n{text}");
}

/// A fork of a continuation, restored on another machine and gone on with there, stays a fork of
/// the continuation on both machines. The fork's first rows carry the continuation's marker,
/// which names the session it continued; capture there keeps the parent sync stored for the fork.
/// opencode is left out: its stand-in can't import a restore.
#[rstest]
fn a_restored_fork_stays_a_fork(
    project: TempDir,
    #[values(
        Agent::Claude,
        Agent::Codex,
        Agent::Copilot,
        Agent::Grok,
        Agent::Hermes,
        Agent::Kiro,
        Agent::Pi
    )]
    agent: Agent,
) {
    let server = SyncServer::start();
    let (there, here) = Machine::pair(&server);
    let turns = vec![Turn::new()];
    let from = if agent == Agent::Claude {
        Agent::Codex
    } else {
        Agent::Claude
    };
    let original = Transcript::create(there.home(), from, project.path(), &turns);
    there.wait_until_said(&original.id, &said(&turns));

    succeeded(&there.resume(&[&original.id, "--in", agent.program(), "--print"], there.home()));
    let continued = there.wait_for_child(agent, &original.id);
    let continued = continued["session_id"].as_str().unwrap().to_owned();
    there.wait_until_holds(&continued, &said(&turns));
    succeeded(&there.resume(&[&continued, "--fork", "--print"], there.home()));
    let fork = there.wait_for_child(agent, &continued);
    assert_eq!(fork["parent_kind"], "fork");
    let fork = fork["session_id"].as_str().unwrap().to_owned();
    here.wait_until_holds(&fork, &said(&turns));

    let (_, stderr) = succeeded(&here.resume(&[&fork, "--print"], here.home()));
    assert!(stderr.contains("restored the thread from sync"), "{stderr}");
    let restored = Transcript::find(here.home(), agent, &fork).unwrap();
    let more = Turn::new();
    restored.append(project.path(), std::slice::from_ref(&more));
    let all = [said(&turns), said(std::slice::from_ref(&more))].concat();
    here.wait_until_holds(&fork, &all);
    there.wait_until_holds(&fork, &all);

    for machine in [&here, &there] {
        let session = machine.session(&fork).unwrap();
        assert_eq!(session["parent_kind"], "fork", "{session:#}");
        assert_eq!(session["parent"]["session_id"], continued.as_str(), "{session:#}");
    }
}

/// A pi fork of a continuation, restored on another machine and gone on with there while capture
/// was off, is imported there as the fork it is: its first prompt opens with the continuation's
/// marker, and the parent sync stored for the fork stands over it, on both machines.
#[rstest]
fn an_imported_restored_fork_stays_a_fork(project: TempDir) {
    let server = SyncServer::start();
    let (there, here) = Machine::pair_as(&server, 1, ["enabled = true\n", "enabled = false\n"]);
    let turns = vec![Turn::new()];
    let original = Transcript::create(there.home(), Agent::Claude, project.path(), &turns);
    there.wait_until_said(&original.id, &said(&turns));
    succeeded(&there.resume(&[&original.id, "--in", "pi", "--print"], there.home()));
    let continued = there.wait_for_child(Agent::Pi, &original.id);
    let continued = continued["session_id"].as_str().unwrap().to_owned();
    there.wait_until_holds(&continued, &said(&turns));
    succeeded(&there.resume(&[&continued, "--fork", "--print"], there.home()));
    let fork = there.wait_for_child(Agent::Pi, &continued);
    let fork = fork["session_id"].as_str().unwrap().to_owned();
    here.wait_until_holds(&fork, &said(&turns));

    let (_, stderr) = succeeded(&here.resume(&[&fork, "--print"], here.home()));
    assert!(stderr.contains("restored the thread from sync"), "{stderr}");
    let restored = Transcript::find(here.home(), Agent::Pi, &fork).unwrap();
    let more = Turn::new();
    restored.append(project.path(), std::slice::from_ref(&more));
    here.run(&["threads", "import"]);
    let all = [said(&turns), said(std::slice::from_ref(&more))].concat();
    here.wait_until_holds(&fork, &all);
    there.wait_until_holds(&fork, &all);

    for machine in [&here, &there] {
        let session = machine.session(&fork).unwrap();
        assert_eq!(session["parent_kind"], "fork", "{session:#}");
        assert_eq!(session["parent"]["session_id"], continued.as_str(), "{session:#}");
    }
}

/// A Hermes session `/undo`ne and gone on with is restored on another machine without the undone
/// turn: Hermes's import makes every row it's given live, so the copy holds the branch Hermes
/// resumed, as its own store does.
#[rstest]
fn an_undone_hermes_turn_stays_out_of_a_restore(project: TempDir) {
    let server = SyncServer::start();
    let (there, here) = Machine::pair(&server);
    let turns = vec![Turn::new(), Turn::new()];
    let original = Transcript::create(there.home(), Agent::Hermes, project.path(), &turns);
    there.wait_until_said(&original.id, &said(&turns));
    original.undo_hermes();
    let again = Turn::new();
    original.append(project.path(), std::slice::from_ref(&again));
    let kept = [said(&turns[..1]), said(std::slice::from_ref(&again))].concat();
    // The thread holds every turn, the undone one a dead end of its own.
    let all = [said(&turns), said(std::slice::from_ref(&again))].concat();
    here.wait_until_said(&original.id, &all);
    let undone = &turns[1];

    let (_, stderr) = succeeded(&here.resume(&[&original.id, "--print"], here.home()));
    assert!(stderr.contains("restored the thread from sync"), "{stderr}");
    let text = Transcript::find(here.home(), Agent::Hermes, &original.id).unwrap().read();
    assert!(ai::holds_in_order(&text, &kept), "the kept turns aren't there:\n{text}");
    for gone in [&undone.prompt, &undone.reply, &undone.command] {
        assert!(!text.contains(gone.as_str()), "the undone turn came back:\n{text}");
    }
}

/// A Hermes copy is never caught up or switched, since Hermes takes only new sessions. A copy
/// behind the session's other machine, or gone another way, resumes only as chosen. `--as-is`
/// resumes it untouched, and `--fork` writes the newest branch as a new Hermes session.
/// `--switch` is never offered.
#[rstest]
#[case::behind(false)]
#[case::diverged(true)]
fn a_hermes_copy_is_forked_rather_than_caught_up(#[case] diverged: bool) {
    let Restored {
        _server,
        project,
        here,
        there: _there,
        turns,
        original,
        restored,
    } = restored(Agent::Hermes);
    let theirs = Turn::new();
    if diverged {
        restored.append(project.path(), &[Turn::new()]);
    }
    original.append(project.path(), std::slice::from_ref(&theirs));
    ai::wait("their turn here", || here.show(&original.id).to_string().contains(&theirs.reply));
    let copy = restored.read();
    let resume =
        |flags: &[&str]| here.resume(&[&[original.id.as_str()][..], flags].concat(), here.home());

    let stderr = ai::failed(&resume(&["--print"]));
    for flag in ["--as-is", "--fork"] {
        assert!(stderr.contains(flag), "{flag} not offered: {stderr}");
    }
    assert!(!stderr.contains("--switch"), "a switch offered: {stderr}");
    assert_eq!(restored.read(), copy, "the copy was written to");

    let (stdout, _) = succeeded(&resume(&["--as-is", "--print"]));
    assert_eq!(stdout.trim(), resume_line(&restored, project.path()));

    let (_, stderr) = succeeded(&resume(&["--fork", "--print"]));
    assert!(stderr.contains("forked into a new Hermes Agent session"), "{stderr}");
    let fork = here.wait_for_child(Agent::Hermes, &original.id);
    assert_eq!(fork["parent_kind"], "fork");
    let newest = [said(&turns), said(std::slice::from_ref(&theirs))].concat();
    here.wait_until_holds(fork["session_id"].as_str().unwrap(), &newest);
    assert_eq!(restored.read(), copy, "the copy was written to");
}

/// Continuing a session that went different ways on two machines in another agent carries the
/// branch `--branch` names, never both interleaved; without one named, it continues nothing,
/// listing the branches to name.
#[rstest]
#[case::claude_to_codex(Agent::Claude, Agent::Codex)]
#[case::codex_to_claude(Agent::Codex, Agent::Claude)]
#[case::pi_to_codex(Agent::Pi, Agent::Codex)]
#[case::copilot_to_claude(Agent::Copilot, Agent::Claude)]
#[case::grok_to_codex(Agent::Grok, Agent::Codex)]
#[case::kiro_to_claude(Agent::Kiro, Agent::Claude)]
#[case::hermes_to_claude(Agent::Hermes, Agent::Claude)]
fn continuing_a_diverged_session_carries_one_branch(#[case] from: Agent, #[case] to: Agent) {
    let Restored {
        _server,
        project,
        here,
        there,
        turns,
        original,
        restored,
    } = restored(from);
    // Theirs is the newest.
    let (ours, theirs) = (Turn::new(), Turn::new());
    restored.append(project.path(), std::slice::from_ref(&ours));
    original.append(project.path(), std::slice::from_ref(&theirs));
    ai::wait("both branches", || {
        let show = here.show(&original.id).to_string();
        show.contains(&theirs.reply) && show.contains(&ours.reply)
    });

    let args = [original.id.as_str(), "--in", to.program(), "--print"];
    let stderr = ai::failed(&here.resume(&args, here.home()));
    assert!(
        stderr.contains("it went 2 ways: name the branch to continue with `--branch`:"),
        "{stderr}"
    );
    assert!(stderr.contains(&there.short_host()) && stderr.contains("this machine"), "{stderr}");

    let theirs_by = there.short_host();
    for (branch, kept, dropped) in [(&*theirs_by, &theirs, &ours), ("this", &ours, &theirs)] {
        let args = [&args[..], &["--branch", branch]].concat();
        let (stdout, stderr) = succeeded(&here.resume(&args, here.home()));
        let continued = Transcript::find(here.home(), to, last_word(stdout.trim()))
            .unwrap_or_else(|| panic!("nothing continued: {stdout} {stderr}"));
        let text = continued.read();
        let want = [said(&turns), said(std::slice::from_ref(kept))].concat();
        assert!(ai::holds_in_order(&text, &want), "{branch:?}: not carried over:\n{text}");
        assert!(!text.contains(&dropped.reply), "{branch:?}: the other branch came too:\n{text}");
    }
}

/// Forking writes the session out as a new one of its agent, with the whole conversation, linked
/// to it as a fork, and resumes that; the original is left as it was.
#[rstest]
fn forking_a_session_leaves_it_and_links_the_fork(
    machine: Machine,
    project: TempDir,
    #[values(
        Agent::Claude,
        Agent::Codex,
        Agent::Copilot,
        Agent::Grok,
        Agent::Hermes,
        Agent::Kiro,
        Agent::Pi
    )]
    agent: Agent,
) {
    let turns = vec![Turn::new(), Turn::new()];
    let original = Transcript::create(machine.home(), agent, project.path(), &turns);
    machine.wait_until_said(&original.id, &said(&turns));
    let before = original.read();

    let (stdout, stderr) =
        succeeded(&machine.resume(&[&original.id, "--fork", "--print"], machine.home()));
    assert_eq!(stderr.trim(), format!("atuin: forked into a new {} session", agent.label()));
    let fork = machine.wait_for_child(agent, &original.id);
    assert_eq!(fork["parent_kind"], "fork");
    let fork =
        Transcript::find(machine.home(), agent, fork["session_id"].as_str().unwrap()).unwrap();
    assert_eq!(stdout.trim(), resume_line(&fork, project.path()));
    machine.wait_until_holds(&fork.id, &said(&turns));
    assert_eq!(original.read(), before, "the original changed");
}

/// Continuing a session in another agent writes it out as a new session of that agent, which
/// carries the conversation on, each shell command now that agent's own shell tool with what it
/// printed, and only the reasoning left out. With nothing turned into notes, the status line just
/// says where it continues. It is linked to the original as its continuation, and resumed.
///
/// Each agent is a source and a target at least once, except that opencode is only a source: its
/// stand-in can't import a session. The unit tests of `atuin_common`'s `continuation` cover every
/// pair.
#[rstest]
#[case::claude_to_codex(Agent::Claude, Agent::Codex)]
#[case::claude_to_copilot(Agent::Claude, Agent::Copilot)]
#[case::claude_to_kiro(Agent::Claude, Agent::Kiro)]
#[case::codex_to_claude(Agent::Codex, Agent::Claude)]
#[case::copilot_to_pi(Agent::Copilot, Agent::Pi)]
#[case::claude_to_grok(Agent::Claude, Agent::Grok)]
#[case::grok_to_codex(Agent::Grok, Agent::Codex)]
#[case::hermes_to_claude(Agent::Hermes, Agent::Claude)]
#[case::claude_to_hermes(Agent::Claude, Agent::Hermes)]
#[case::kiro_to_claude(Agent::Kiro, Agent::Claude)]
#[case::opencode_to_codex(Agent::Opencode, Agent::Codex)]
#[case::pi_to_claude(Agent::Pi, Agent::Claude)]
fn continuing_in_another_agent_carries_the_conversation(
    machine: Machine,
    project: TempDir,
    #[case] from: Agent,
    #[case] to: Agent,
) {
    let turns = vec![Turn::new(), Turn::new()];
    let original = Transcript::create(machine.home(), from, project.path(), &turns);
    machine.wait_until_said(&original.id, &said(&turns));

    let (stdout, stderr) = succeeded(
        &machine.resume(&[&original.id, "--in", to.program(), "--print"], machine.home()),
    );
    assert_eq!(stderr.trim(), format!("atuin: continuing in {}", to.label()));
    let continued = machine.wait_for_child(to, &original.id);
    assert_eq!(continued["parent_kind"], "continuation");
    assert_eq!(continued["parent"]["harness"], from.harness());
    let continued =
        Transcript::find(machine.home(), to, continued["session_id"].as_str().unwrap()).unwrap();
    assert_eq!(stdout.trim(), resume_line(&continued, project.path()));

    machine.wait_until_holds(&continued.id, &said(&turns));
    let calls = ai::calls_in(&machine.show(&continued.id));
    assert_eq!(calls.len(), turns.len(), "one call a turn: {calls:#?}");
    for (call, turn) in calls.iter().zip(&turns) {
        assert_eq!(call.name, to.tool(), "{call:#?}");
        assert!(call.input.contains(&turn.command), "{call:#?}");
        assert!(call.output.contains(&turn.output), "{call:#?}");
    }
    let text = continued.read();
    for turn in &turns {
        assert!(!text.contains(&turn.thinking), "the reasoning was carried over:\n{text}");
    }
}

/// The index is the record store's to rebuild: what every session says, and how sessions link,
/// is the same after `atuin store rebuild ai-session` as before.
#[rstest]
fn rebuilding_the_index_reproduces_it(machine: Machine, project: TempDir) {
    let mut ids = Vec::new();
    let turns = [Turn::new()];
    for agent in Agent::ALL {
        let transcript = Transcript::create(machine.home(), agent, project.path(), &turns);
        machine.wait_until_said(&transcript.id, &said(&turns));
        ids.push(transcript.id);
    }
    // A continuation, for the link between sessions.
    succeeded(&machine.resume(&[&ids[0], "--in", "codex", "--print"], machine.home()));
    let continued = machine.wait_for_child(Agent::Codex, &ids[0]);
    ids.push(continued["session_id"].as_str().unwrap().to_owned());
    machine.wait_until_holds(&ids[Agent::ALL.len()], &said(&turns));

    let index = |machine: &Machine| -> Vec<serde_json::Value> {
        ids.iter().map(|id| machine.show(id)).collect()
    };
    let before = index(&machine);
    let shown = common::messages(machine.atuin(&["store", "rebuild", "threads"]));
    assert!(shown.contains("rebuilding"), "{shown}");
    // `threads` commands wait for the rebuild.
    assert_eq!(index(&machine), before);
}

/// A message bigger than gRPC takes by default (4 MiB: a pasted log, a huge file) reads back
/// whole.
#[rstest]
fn a_huge_message_reads_back(machine: Machine, project: TempDir) {
    let mut turns = [Turn::new()];
    turns[0].prompt = format!("{} {}", "x".repeat(9 << 19), turns[0].prompt);
    let transcript = Transcript::create(machine.home(), Agent::Claude, project.path(), &turns);
    machine.wait_until_said(&transcript.id, &said(&turns));
}

#[rstest]
#[case::none(&["threads", "setup"], "No supported agents")]
#[case::unknown(&["threads", "setup", "unknown-agent"], "unknown-agent")]
#[case::missing(&["threads", "setup", "claude-code"], "Claude Code")]
fn threads_setup_rejects_an_unavailable_agent(#[case] args: &[&str], #[case] expected: &str) {
    let env = common::FreshEnv::new();
    let result = env.atuin(args).env("PATH", env.home().join("bin")).output().unwrap();
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success());
    assert!(error.contains(expected), "{error}");
    assert!(!env.config_file().exists());
    assert!(!env.socket().exists());
}

struct SetupHome(common::FreshEnv);

impl SetupHome {
    fn existing(&self, agent: Agent) -> Transcript {
        let home = self.0.home();
        let transcript = Transcript::create(home, agent, home, &[Turn::new()]);
        // Live capture allows two seconds of clock skew when checking modification times.
        std::fs::File::options()
            .write(true)
            .open(&transcript.path)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        transcript
    }
}

impl Drop for SetupHome {
    fn drop(&mut self) {
        if self.0.socket().exists() {
            let _ = self.0.atuin(&["daemon", "stop"]).output();
        }
    }
}

#[fixture]
fn setup_home() -> SetupHome {
    SetupHome(common::FreshEnv::new())
}

#[rstest]
#[case::selected(&["threads", "setup", "--yes", "claude-code"], false)]
#[case::all(&["threads", "setup", "--yes"], true)]
fn threads_setup_imports_and_connects(
    setup_home: SetupHome,
    #[case] args: &[&str],
    #[case] both: bool,
) {
    use std::fs;
    let env = &setup_home.0;
    let home = env.home();
    let claude = setup_home.existing(Agent::Claude);
    let codex = setup_home.existing(Agent::Codex);
    let config = "auto_sync = false\nsearch_mode = 'prefix'\nbind_ctrl_r = \
                  false\n[threads]\ncapture_tools = false\n";
    env.write_config(config);
    let init = home.join(".zshrc");
    fs::write(&init, "eval \"$(atuin init zsh --disable-ctrl-r)\"").unwrap();
    let hooks = home.join(".claude/settings.json");
    fs::write(&hooks, r#"{"hooks":{"Stop":[]}}"#).unwrap();
    let mcp = home.join(".claude.json");
    fs::write(&mcp, r#"{"mcpServers":{"other":{"command":"keep"}}}"#).unwrap();
    for run in 0..2 {
        let mut cmd = env.atuin(args);
        cmd.env("PATH", home.join("bin"));
        let out = common::output(cmd);
        assert!(out.contains("Restart") && out.contains('?'), "{out}");
        assert!(!out.contains("[Y/n]") && !out.contains("[y/N]"), "{out}");
        assert!(!out.contains("record"), "{out}");
        if run == 0 {
            assert!(out.contains("Claude Code 1"), "{out}");
            assert_eq!(out.contains("Codex 1"), both, "{out}");
            assert!(
                out.contains(if both {
                    "Imported 2 conversations"
                } else {
                    "Imported 1 conversation"
                }),
                "{out}"
            );
        } else {
            assert!(out.contains("No new local conversations"), "{out}");
        }
        assert!(env.socket().exists());
        let sessions = env.run(&["threads", "list", "--style", "json"]);
        assert!(sessions.contains(&claude.id), "{sessions}");
        assert_eq!(sessions.contains(&codex.id), both, "{sessions}");
        let servers: serde_json::Value = serde_json::from_slice(&fs::read(&mcp).unwrap()).unwrap();
        assert_eq!(servers["mcpServers"]["other"]["command"], "keep");
        assert_eq!(servers["mcpServers"]["atuin"]["args"][0], "mcp");
        assert_eq!(home.join(".codex/config.toml").exists(), both);
        assert_eq!(fs::read_to_string(&hooks).unwrap(), r#"{"hooks":{"Stop":[]}}"#);
        assert_eq!(
            fs::read_to_string(&init).unwrap(),
            "eval \"$(atuin init zsh --disable-ctrl-r)\""
        );
        let saved = fs::read_to_string(env.config_file()).unwrap();
        assert!(saved.starts_with(config), "{saved}");
        assert_eq!(saved.matches("enabled = true").count(), 2, "{saved}");
        assert!(!env.atuin_home().joined("atuin.lua").exists());
    }

    let live = Transcript::create(home, Agent::Codex, home, &[Turn::new()]);
    ai::wait_for("ongoing Codex capture", || {
        let sessions = env.run(&["threads", "list", "--style", "json"]);
        assert_eq!(sessions.contains(&codex.id), both, "{sessions}");
        if sessions.contains(&live.id) {
            Ok(())
        } else {
            Err(sessions)
        }
    });
}

#[rstest]
#[case::selected(&["threads", "setup", "claude-code"], false)]
#[case::all(&["threads", "setup"], true)]
fn threads_setup_reports_an_unavailable_managed_daemon(#[case] args: &[&str], #[case] both: bool) {
    let env = common::FreshEnv::new();
    Agent::Claude.install(env.home());
    Agent::Codex.install(env.home());
    env.write_config("search_mode = 'prefix'\n[daemon]\nenabled = true\nautostart = false\n");
    let result = env.atuin(args).env("PATH", env.home().join("bin")).output().unwrap();
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success());
    assert!(error.contains("daemon"), "{error}");
    let out = String::from_utf8_lossy(&result.stdout);
    for scope in ["all supported agents", "MCP", "shell history", "output", "sync", "Claude Code"] {
        assert!(out.contains(scope), "{out}");
    }
    assert_eq!(out.contains("Hub"), cfg!(feature = "octavo"), "{out}");
    assert_eq!(out.contains("Codex"), both, "{out}");
    assert!(!out.contains("Restart"));
    assert!(env.home().join(".claude.json").is_file());
    assert_eq!(env.home().join(".codex/config.toml").is_file(), both);
    let saved = std::fs::read_to_string(env.config_file()).unwrap();
    assert!(saved.contains("[threads]\nenabled = true"), "{saved}");
    assert!(
        saved.contains("autostart = false") && saved.contains("search_mode = 'prefix'"),
        "{saved}"
    );
}

#[rstest]
#[case::syntax("invalid = [")]
#[case::shape("mcp_servers = 3")]
#[case::invalid_server("mcp_servers.atuin = 2")]
fn threads_setup_validates_every_mcp_config_before_writing(#[case] config: &str) {
    let env = common::FreshEnv::new();
    Agent::Claude.install(env.home());
    Agent::Codex.install(env.home());
    let path = env.home().join(".codex/config.toml");
    std::fs::write(&path, config).unwrap();
    let result =
        env.atuin(&["threads", "setup"]).env("PATH", env.home().join("bin")).output().unwrap();
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success());
    assert!(error.contains("Codex") && error.contains("config.toml"), "{error}");
    assert!(!env.config_file().exists());
    assert!(!env.home().join(".claude.json").exists());
    assert!(!env.socket().exists());
    assert_eq!(std::fs::read_to_string(path).unwrap(), config);
}

#[rstest]
#[case("amp", ".config/amp/settings.json", "{}")]
#[case("agy", ".gemini/config/mcp_config.json", "{}")]
#[case("claude", ".claude.json", r#"{"mcpServers":{"other":{"command":"keep"}}}"#)]
#[case("codex", ".codex/config.toml", "# keep\n")]
#[case("copilot", ".copilot/mcp-config.json", "{}")]
#[case("grok", ".grok/config.toml", "# keep\n")]
#[case("hermes", ".hermes/config.yaml", "# keep\nmcp_servers:\n  other: {}\n")]
#[case("kiro-cli", ".kiro/settings/mcp.json", "{}")]
#[case("opencode", ".config/opencode/opencode.json", "{ // keep\n}")]
#[case("pi", ".pi/agent/mcp.json", "{}")]
#[case("omp", ".omp/agent/mcp.json", "{}")]
#[case("vibe", ".vibe/config.toml", "# keep\n")]
#[case("vibe", ".vibe/config.toml", "mcp_servers = [] # keep\n")]
#[case("hermes", ".hermes/config.yaml", "mcp_servers: {} # keep\n")]
#[case("codex", ".codex/config.toml", "mcp_servers = { other = { command = 'keep' } }\n")]
fn threads_setup_writes_local_mcp_once(
    #[case] program: &str,
    #[case] path: &str,
    #[case] original: &str,
) {
    use std::fs;
    let env = common::FreshEnv::new();
    env.write_config("[daemon]\nenabled = true\nautostart = false\n");
    let bin = env.home().join("bin");
    std::os::unix::fs::symlink("/usr/bin/false", bin.join(program)).unwrap();
    let config = env.home().join(path);
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, original).unwrap();
    let run = |expected: &str| {
        let result = env.atuin(&["threads", "setup"]).env("PATH", &bin).output().unwrap();
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains("daemon"), "{error}");
        let out = String::from_utf8_lossy(&result.stdout);
        assert!(out.contains(expected), "{out}");
        if program == "amp" {
            assert!(out.contains("no local transcripts") && out.contains("plugin"), "{out}");
        }
        let saved = fs::read_to_string(&config).unwrap();
        assert!(saved.contains("atuin") && saved.contains("mcp"), "{saved}");
        if original.contains("keep") {
            assert!(saved.contains("keep"), "{saved}");
        }
        saved
    };
    assert_eq!(run("Registered MCP"), run("Kept existing MCP"));
}

#[rstest]
fn threads_setup_registers_a_shared_pi_config_once() {
    use std::fs;
    let env = common::FreshEnv::new();
    env.write_config("[daemon]\nenabled = true\nautostart = false\n");
    let bin = env.home().join("bin");
    for program in ["pi", "omp"] {
        std::os::unix::fs::symlink("/usr/bin/false", bin.join(program)).unwrap();
    }
    let shared = env.home().join("shared");
    fs::create_dir_all(&shared).unwrap();
    fs::write(shared.join("mcp.json"), "{}").unwrap();
    let result = env
        .atuin(&["threads", "setup"])
        .env("PATH", &bin)
        .env("PI_CODING_AGENT_DIR", &shared)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("daemon") && !error.contains("Cannot save"), "{error}");
    let out = String::from_utf8_lossy(&result.stdout);
    assert!(out.contains("Registered MCP for") && out.contains(" and "), "{out}");
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(shared.join("mcp.json")).unwrap()).unwrap();
    assert_eq!(saved["mcpServers"]["atuin"]["args"][0], "mcp");
}

#[rstest]
fn threads_setup_rejects_disabled_capture(
    #[values("ATUIN_THREADS__ENABLED", "ATUIN_DAEMON__ENABLED")] variable: &str,
) {
    let env = common::FreshEnv::new();
    Agent::Claude.install(env.home());
    let result =
        env.atuin(&["threads", "setup", "claude-code"]).env(variable, "false").output().unwrap();
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success());
    assert!(error.contains(variable), "{error}");
    assert!(!env.config_file().exists());
    assert!(!env.home().join(".claude.json").exists());
}

#[rstest]
fn threads_setup_redirected(setup_home: SetupHome) {
    let env = &setup_home.0;
    let transcript = setup_home.existing(Agent::Claude);
    let mut cmd = env.atuin(&["threads", "setup"]);
    cmd.env("PATH", env.home().join("bin"));
    let out = common::output(cmd);
    assert!(out.contains("Claude Code 1") && out.contains("estimate"), "{out}");
    assert!(!out.contains("[Y/n]") && !out.contains("[y/N]"), "{out}");
    assert!(!env.run(&["threads", "list", "--style", "json"]).contains(&transcript.id));
    assert!(env.home().join(".claude.json").exists());
}

#[rstest]
#[case("n", "y", false, true)]
#[case("", "", true, false)]
fn threads_setup_terminal(
    setup_home: SetupHome,
    #[case] import: &str,
    #[case] sync: &str,
    #[case] imported: bool,
    #[case] handoff: bool,
) {
    let env = &setup_home.0;
    let transcript = setup_home.existing(Agent::Claude);
    let spawn = || {
        pty::PtyShell::spawn(
            Path::new(env!("CARGO_BIN_EXE_atuin")),
            &["threads".into(), "setup".into()],
            env,
            &std::collections::BTreeMap::from([
                ("PATH".into(), env.home().join("bin").display().to_string()),
                ("ATUIN_AUTO_SYNC".into(), "true".into()),
            ]),
        )
    };
    let mut term = spawn();
    let screen = term.wait_for("Import existing conversations? [Y/n]");
    assert!(screen.contains("Claude Code 1") && screen.contains("sync"), "{screen}");
    term.send_str(import);
    term.send_enter();
    let screen = term.wait_for("Sync your threads across machines? [y/N]");
    assert!(screen.contains("shell history") && screen.contains("encrypted"), "{screen}");
    term.send_str(sync);
    term.send_enter();
    assert!(term.wait_for_exit().success());
    assert_eq!(term.screen().contains("atuin login"), handoff);
    assert!(env.home().join(".claude.json").exists());
    assert!(!env.atuin_home().joined("atuin.lua").exists());
    assert_eq!(env.run(&["threads", "list", "--style", "json"]).contains(&transcript.id), imported);
    if imported {
        let mut again = spawn();
        assert!(again.wait_for_exit().success());
        assert!(!again.screen().contains("[y/N]") && !again.screen().contains("[Y/n]"));
    } else {
        let live = Transcript::create(env.home(), Agent::Claude, env.home(), &[Turn::new()]);
        ai::wait_for("capture after declining import", || {
            let sessions = env.run(&["threads", "list", "--style", "json"]);
            assert!(!sessions.contains(&transcript.id), "{sessions}");
            sessions.contains(&live.id).then_some(()).ok_or(sessions)
        });
    }
}

#[rstest]
fn threads_setup_detects_config_and_preserves_custom_sync() {
    let env = common::FreshEnv::new();
    let config = "sync_address = 'https://example.invalid'\n[sync]\nmode = \
                  'download'\n[daemon]\nenabled = true\nautostart = false\n";
    env.write_config(config);
    std::fs::write(env.home().join(".claude.json"), "{}").unwrap();
    let result =
        env.atuin(&["threads", "setup"]).env("PATH", env.home().join("bin")).output().unwrap();
    let out = String::from_utf8_lossy(&result.stdout);
    assert!(out.contains("Claude Code") && out.contains("download"), "{out}");
    assert!(std::fs::read_to_string(env.home().join(".claude.json")).unwrap().contains("atuin"));
    assert!(std::fs::read_to_string(env.config_file()).unwrap().starts_with(config));
}

#[cfg(feature = "octavo")]
#[rstest]
fn threads_setup_discloses_existing_hub_uploads() {
    let env = common::FreshEnv::new();
    env.write_config("[daemon]\nenabled = true\nautostart = false\n");
    let policy = "-- atuin:version=1\natuin.config = { upload = { threads = true } }\n";
    let path = env.atuin_home().joined("atuin.lua");
    std::fs::write(&path, policy).unwrap();
    Agent::Claude.install(env.home());
    let result = env
        .atuin(&["threads", "setup", "--yes"])
        .env("PATH", env.home().join("bin"))
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&result.stdout);
    assert!(
        out.contains("Hub can automatically upload imported and new")
            && out.contains("MCP queries"),
        "{out}"
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), policy);
}

#[rstest]
#[case::all(&["threads", "setup"], true)]
#[case::yes(&["threads", "setup", "--yes"], true)]
#[case::pi(&["threads", "setup", "pi", "--yes"], false)]
fn threads_setup_mods(#[case] args: &[&str], #[case] all: bool) {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    let env = common::FreshEnv::new();
    let home = env.home();
    let bin = home.join("bin");
    for name in ["claude", "codex", "opencode", "pi", "omp", "node"] {
        let program = bin.join(name);
        fs::write(&program, r#"#!/bin/sh
echo "$0 $*" >> calls
case "$0 $1 $2" in
    *"pi install "*) printf '{"packages":["%s"]}' "$2" > .pi/agent/settings.json ;;
    *"codex plugin add") printf '\n[plugins."atuin@atuin-local"]\nenabled = true\n' >> .codex/config.toml ;;
    *"opencode --version "*) echo 2.0.0 ;;
esac
"#).unwrap();
        fs::set_permissions(program, fs::Permissions::from_mode(0o755)).unwrap();
    }
    env.write_config(
        "[daemon]\nenabled = true\nautostart = false\n[threads]\ncapture_tools = false\n",
    );
    fs::create_dir_all(home.join(".pi/agent")).unwrap();
    let hooks = home.join(".claude/settings.json");
    fs::create_dir_all(hooks.parent().unwrap()).unwrap();
    let original = r#"{"hooks":{"PreToolUse":[{"matcher":"keep"}]}}"#;
    fs::write(&hooks, original).unwrap();
    let config = home.join(".config/opencode/opencode.json");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, r#"{"plugins":["keep"]}"#).unwrap();
    let run = || {
        let result = env.atuin(args).env("PATH", &bin).output().unwrap();
        assert!(String::from_utf8_lossy(&result.stderr).contains("daemon"));
        let out = String::from_utf8(result.stdout).unwrap();
        let mods = cfg!(feature = "ai-harness");
        assert_eq!(home.join(".pi/agent/modkit/atuin/settings.json").exists(), mods, "{out}");
        assert_eq!(home.join(".codex/modkit/atuin/settings.json").exists(), mods && all, "{out}");
        assert_eq!(home.join(".claude.json").exists(), all);
        assert_eq!(fs::read_to_string(&hooks).unwrap(), original);
        assert!(!home.join(".codex/hooks.json").exists());
        assert!(!home.join(".pi/agent/extensions/atuin.ts").exists());
        assert!(!home.join(".config/opencode/plugins/atuin.ts").exists());
        assert!(!home.join(".zshrc").exists());
        let saved = fs::read_to_string(env.config_file()).unwrap();
        assert!(saved.contains("capture_tools = false") && !saved.contains("[shell]"), "{saved}");
        let json: serde_json::Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        assert_eq!(json["plugins"][0], "keep");
        assert_eq!(
            json["plugins"].as_array().unwrap().len(),
            1 + usize::from(all && mods),
            "{out}"
        );
        if mods && all {
            assert!(out.contains("omp") && out.contains("unsupported"), "{out}");
            assert!(json["mcp"]["atuin"].is_object());
        }
        json
    };
    assert_eq!(run(), run());
    let calls = fs::read_to_string(home.join("calls")).unwrap_or_default();
    assert_eq!(
        calls.contains("claude plugin install atuin@atuin-local"),
        all && cfg!(feature = "ai-harness"),
        "{calls}"
    );
    assert_eq!(
        calls.matches("/pi install ").count(),
        usize::from(cfg!(feature = "ai-harness")),
        "{calls}"
    );
    assert_eq!(
        calls.matches("/codex plugin add ").count(),
        usize::from(all && cfg!(feature = "ai-harness")),
        "{calls}"
    );
    assert!(!calls.contains("omp ") && !calls.contains("history"), "{calls}");
}

#[cfg(feature = "ai-harness")]
#[rstest]
fn threads_setup_skips_disabled_or_unavailable_mods() {
    use std::fs;
    let env = common::FreshEnv::new();
    env.write_config("[daemon]\nenabled = true\nautostart = false\n");
    let bin = env.home().join("bin");
    for name in ["claude", "codex", "opencode"] {
        std::os::unix::fs::symlink("/usr/bin/false", bin.join(name)).unwrap();
    }
    let settings = env.home().join(".claude/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let disabled = r#"{"enabledPlugins":{"atuin@atuin-local":false}}"#;
    fs::write(&settings, disabled).unwrap();
    let result = env.atuin(&["threads", "setup", "--yes"]).env("PATH", bin).output().unwrap();
    let out = String::from_utf8(result.stdout).unwrap();
    assert!(out.contains("Node") && out.contains("Codex"), "{out}");
    assert!(out.contains("couldn't install") && out.contains("opencode"), "{out}");
    assert_eq!(fs::read_to_string(settings).unwrap(), disabled);
    assert!(!env.atuin_home().joined("integrations/ai-harness").exists());
    assert!(env.home().join(".codex/config.toml").exists());
}
