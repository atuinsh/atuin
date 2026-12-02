//! `atuin threads resume`'s picker on a terminal: choosing a session, and where to resume it, runs the
//! agent on it -- straight from the picker, and through each shell's widget, whatever
//! `enter_accept` says.

#![cfg(all(unix, feature = "daemon", feature = "ai"))]

mod common;

#[allow(dead_code, reason = "shared with the other AI session tests")]
#[path = "common/agents.rs"]
mod agents;
#[allow(dead_code, reason = "shared with the other AI session tests")]
#[path = "common/ai.rs"]
mod ai;
#[allow(dead_code, reason = "shared with the other e2e test binaries")]
#[path = "common/pty.rs"]
mod pty;
#[allow(dead_code, reason = "shared with the other e2e test binaries")]
#[path = "common/shell.rs"]
mod shell;
#[cfg(target_os = "linux")]
#[allow(dead_code, reason = "shared with the other e2e test binaries")]
#[path = "common/x11.rs"]
mod x11;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use agents::{Agent, Transcript, Turn, ran, said};
use ai::{Machine, shared_dir, target_tmp};
use pty::PtyShell;
use rstest::rstest;

/// A machine with two Claude Code sessions captured, both run in `project`: the first is the one
/// to pick.
fn two_sessions(machine: &mut Machine, project: &Path) -> (Transcript, Turn) {
    machine.start_daemon();
    let (wanted, other) = (Turn::new(), Turn::new());
    let other_session =
        Transcript::create(machine.home(), Agent::Claude, project, std::slice::from_ref(&other));
    let session =
        Transcript::create(machine.home(), Agent::Claude, project, std::slice::from_ref(&wanted));
    for (session, turn) in [(&session, &wanted), (&other_session, &other)] {
        machine.wait_until_said(&session.id, &said(std::slice::from_ref(turn)));
    }
    (session, wanted)
}

/// Search the open picker for `turn`'s session by a word of its prompt, wait until it is the
/// one shown, and accept it: the chooser opens under it on where to resume it, its keys in the
/// header.
fn pick(pty: &PtyShell, turn: &Turn) {
    let word = turn.prompt.split(' ').next_back().unwrap();
    pty.wait_for("2 threads");
    pty.send_str(word);
    pty.wait_for_screen("only the session searched for", |s| {
        s.contains(" 1 thread") && s.contains(word)
    });
    pty.send_enter();
    pty.wait_for("esc back");
}

/// The digit of the chooser's line for continuing in `agent` (under its `Continue in` rule), once
/// it is drawn.
fn line_for(pty: &PtyShell, agent: Agent) -> char {
    let line = |s: &str| {
        s.lines()
            .skip_while(|l| !l.contains("Continue in"))
            .find(|l| l.contains(agent.label()))
            .map(str::to_owned)
    };
    let screen = pty.wait_for_screen(&format!("the line for {agent:?}"), |s| line(s).is_some());
    line(&screen).unwrap().chars().find(char::is_ascii_digit).unwrap()
}

/// Whatever `enter_accept` says, the picker runs the agent in place of itself: on the session
/// chosen, in its own agent, where it ran, or -- chosen by its digit in the chooser -- on a new
/// session continuing it in another.
#[rstest]
#[case::its_own_agent(None)]
#[case::another_agent(Some(Agent::Codex))]
fn the_picker_resumes_the_session_chosen(
    #[case] into: Option<Agent>,
    #[values(false, true)] enter_accept: bool,
) {
    let project = shared_dir();
    let top = format!("enter_accept = {enter_accept}\n");
    let mut machine = Machine::with_config(&top, "enabled = true\n");
    let (session, turn) = two_sessions(&mut machine, project.path());

    let vars = BTreeMap::from([("PATH".to_owned(), machine.path_var())]);
    let pty = PtyShell::spawn(
        Path::new(env!("CARGO_BIN_EXE_atuin")),
        &["threads".to_owned(), "resume".to_owned()],
        &machine.env,
        &vars,
    );
    pick(&pty, &turn);

    let Some(into) = into else {
        pty.send_enter();
        pty.wait_for(&ran(Agent::Claude, &format!("--resume {}", session.id), project.path()));
        return;
    };
    pty.send(line_for(&pty, into).to_string().as_bytes());
    let continued = machine.wait_for_child(into, &session.id);
    assert_eq!(continued["parent_kind"], "continuation");
    let id = continued["session_id"].as_str().unwrap();
    pty.wait_for(&ran(into, &format!("resume {id}"), project.path()));
}

/// Through the shell widget, the session chosen runs in the shell at once, whatever
/// `enter_accept` says.
#[rstest]
fn the_shell_widget_resumes_the_session_chosen(
    #[files("tests/shells/*.toml")] setup: PathBuf,
    #[values(false, true)] enter_accept: bool,
) {
    let Some(setup) = shell::Setup::find(&setup) else {
        return;
    };
    let project = shared_dir();
    let top = format!("enter_accept = {enter_accept}\n");
    let mut machine = Machine::with_config(&top, "enabled = true\n");
    let (session, turn) = two_sessions(&mut machine, project.path());

    let vars = BTreeMap::from([("PATH".to_owned(), machine.path_var())]);
    let (pty, _) = setup.spawn(&machine.env, vars, "");
    // ctrl-t
    pty.send(b"\x14");
    pick(&pty, &turn);
    pty.send_enter();
    pty.wait_for_line(&ran(Agent::Claude, &format!("--resume {}", session.id), project.path()));
}

/// What happens to the `atuin` that runs the picker before the picker copies.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy)]
enum Install {
    Kept,
    /// An upgrade deleted the executable that the picker is running.
    Upgraded,
}

/// A command copied in the picker stays on the clipboard after the picker exits.
#[cfg(target_os = "linux")]
#[rstest]
fn a_copy_stays_on_the_clipboard_after_the_picker_exits(
    #[from(x11::x_server)] x_server: Option<x11::XServer>,
    #[values(Install::Kept, Install::Upgraded)] install: Install,
) {
    let Some(x) = x_server else {
        return;
    };
    let bin = tempfile::tempdir_in(target_tmp()).unwrap();
    let atuin = match install {
        Install::Kept => PathBuf::from(env!("CARGO_BIN_EXE_atuin")),
        Install::Upgraded => {
            let atuin = bin.path().join("atuin");
            std::fs::copy(env!("CARGO_BIN_EXE_atuin"), &atuin).unwrap();
            atuin
        }
    };
    let project = shared_dir();
    let mut machine = Machine::with_config("", "enabled = true\n");
    let (_, turn) = two_sessions(&mut machine, project.path());

    let vars = BTreeMap::from([
        ("PATH".to_owned(), machine.path_var()),
        ("DISPLAY".to_owned(), x.display.clone()),
    ]);
    let mut pty =
        PtyShell::spawn(&atuin, &["threads".to_owned(), "resume".to_owned()], &machine.env, &vars);
    let word = turn.prompt.split(' ').next_back().unwrap();
    pty.wait_for("2 threads");
    if let Install::Upgraded = install {
        std::fs::remove_file(&atuin).unwrap();
    }
    pty.send_str(word);
    pty.wait_for(" 1 thread");
    // ctrl-y
    pty.send(b"\x19");
    let screen = pty.wait_for("copied: ");
    let (_, line) = screen.split_once("copied: ").unwrap();
    let line = line.lines().next().unwrap().trim_end();
    // ctrl-c
    pty.send(b"\x03");
    pty.wait_for_exit();

    assert_eq!(x.clipboard().as_deref(), Some(line));
}
