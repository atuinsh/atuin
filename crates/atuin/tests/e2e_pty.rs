//! Interactive shell tests against a rendered PTY screen.

#![cfg(unix)]

mod common;

#[path = "common/pty.rs"]
mod pty;
#[path = "common/shell.rs"]
mod shell;
#[path = "common/tmux.rs"]
mod tmux;
#[cfg(target_os = "linux")]
#[allow(dead_code, reason = "shared with the other e2e test binaries")]
#[path = "common/x11.rs"]
mod x11;

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use atuin_common::path::AbsPathBuf;
use common::{FreshEnv, SESSION, marker, output, wait_until};
use pty::PtyShell;
use rstest::rstest;
use shell::{PROMPT, Setup, Shell};
use tmux::Tmux;

fn run_echo_marker(pty: &PtyShell, marker: &str) {
    pty.send_line(&format!("echo {marker}"));
    pty.wait_for_line(marker);
}

fn search_for_marker(pty: &PtyShell, marker: &str, open_key: &[u8]) {
    pty.send_line("clear");
    open_search_for(pty, marker, open_key);
}

/// Unlike `search_for_marker`, runs no command first: ble.sh drops keys typed right after the
/// first command.
fn open_search_for(pty: &PtyShell, marker: &str, open_key: &[u8]) {
    pty.send(open_key);
    find_in_search(pty, marker);
}

fn find_in_search(pty: &PtyShell, marker: &str) {
    pty.wait_for(": exit");
    // Search a suffix so the full command can only match a result.
    pty.send_str(&marker[marker.len() - 12..]);
    pty.wait_for(&format!("echo {marker}"));
}

fn executed_line(screen: &str, marker: &str) -> bool {
    screen.lines().any(|l| l.trim() == marker)
}

#[rstest]
fn shell_hooks_record_history(#[files("tests/shells/*.toml")] setup: PathBuf) {
    let Some(shell) = Shell::start(&setup, None) else {
        return;
    };
    let (env, pty) = (&shell.env, &shell.pty);

    let marker = marker();
    run_echo_marker(pty, &marker);

    let command = format!("sh -c 'exit 7' # {marker}");
    pty.send_line(&command);
    let cwd = AbsPathBuf::canonicalize(env.home()).unwrap();
    let expected = format!("7\t{}\t{command}", cwd.display());
    // Fish and zsh finish history entries asynchronously.
    wait_until("completed history entry with exit status and cwd", || {
        let mut command =
            env.atuin(&["history", "list", "--format", "{exit}\t{directory}\t{command}"]);
        command.env("ATUIN_SESSION", SESSION);
        output(command).lines().any(|l| l == expected)
    });
}

#[rstest]
fn selection_returns_for_editing(
    #[files("tests/shells/*.toml")] setup: PathBuf,
    #[values((true, b'\t'), (false, b'\r'))] acceptance: (bool, u8),
) {
    let (enter_accept, key) = acceptance;
    let config = format!("enter_accept = {enter_accept}\n");
    let Some(shell) = Shell::start(&setup, Some(&config)) else {
        return;
    };
    let pty = &shell.pty;

    let marker = marker();
    run_echo_marker(pty, &marker);
    search_for_marker(pty, &marker, b"\x12");

    pty.send(&[key]);
    pty.wait_for_screen("selected command inserted at prompt", |s| {
        !s.contains(": exit")
            && !executed_line(s, &marker)
            && s.lines().any(|l| l.contains(PROMPT) && l.contains(&format!("echo {marker}")))
    });

    pty.send_str("-edited");
    pty.wait_for(&format!("echo {marker}-edited"));
    pty.send_enter();
    pty.wait_for_line(&format!("{marker}-edited"));
    assert!(!executed_line(&pty.screen(), &marker), "selection executed before editing");
}

#[rstest]
fn search_enter_accepts_and_runs(
    #[files("tests/shells/*.toml")] setup: PathBuf,
    #[values(b"\x12", b"\x1b[A")] open_key: &[u8],
) {
    let Some(shell) = Shell::start(&setup, Some("enter_accept = true\n")) else {
        return;
    };
    let pty = &shell.pty;

    let marker = marker();
    run_echo_marker(pty, &marker);
    search_for_marker(pty, &marker, open_key);

    pty.send_enter();
    pty.wait_for_screen("selected command executed", |s| {
        !s.contains(": exit") && executed_line(s, &marker)
    });
}

#[rstest]
fn empty_history_search_can_be_cancelled(#[files("tests/shells/*.toml")] setup: PathBuf) {
    let Some(shell) = Shell::start(&setup, None) else {
        return;
    };
    let pty = &shell.pty;
    pty.send_ctrl_r();
    pty.wait_for(": exit");
    pty.send(&[0x03]);
    // Wait for the line editor to actually resume (cursor back on the prompt, raw
    // mode) before typing. The search UI draws inline *below* the original prompt,
    // so a screen-only check for a prompt line can match that leftover prompt while
    // atuin is still tearing down and swallow the next command's keystrokes.
    pty.wait_for_prompt();
    assert!(!pty.screen().contains(": exit"), "search UI still visible after cancel");
    run_echo_marker(pty, &marker());
}

#[rstest]
fn selection_preserves_multiline_and_shell_quoting(
    #[files("tests/shells/*.toml")] setup: PathBuf,
    #[values(false, true)] enter_accept: bool,
) {
    let config = format!("enter_accept = {enter_accept}\n");
    let Some(shell) = Shell::start(&setup, Some(&config)) else {
        return;
    };
    let (env, pty) = (&shell.env, &shell.pty);
    let marker = marker();
    let expected = format!("{marker} café $HOME; \"quoted\"\nsecond line");
    let command = format!("printf '%s' '{expected}' > result.txt");
    env.record(&command, SESSION, env.home());

    pty.send_ctrl_r();
    pty.wait_for(": exit");
    pty.send_str(&marker[marker.len() - 12..]);
    pty.wait_for("printf");
    pty.send_enter();
    if !enter_accept {
        pty.wait_for_screen("multiline selection at prompt", |s| {
            !s.contains(": exit") && s.contains("printf") && s.contains("result.txt")
        });
        assert!(!env.home().join("result.txt").exists());
        pty.send(shell.config.multiline_accept.as_bytes());
    }
    wait_until("selected command's exact output", || {
        std::fs::read_to_string(env.home().join("result.txt")).is_ok_and(|s| s == expected)
    });
}

#[rstest]
fn search_survives_terminal_resize(#[files("tests/shells/*.toml")] setup: PathBuf) {
    let Some(shell) = Shell::start(&setup, Some("enter_accept = true\n")) else {
        return;
    };
    let pty = &shell.pty;
    let marker = marker();
    run_echo_marker(pty, &marker);
    pty.send_line("clear");
    pty.send_ctrl_r();
    pty.wait_for(": exit");
    pty.resize(12, 60);
    pty.send_str(&marker[marker.len() - 12..]);
    pty.wait_for(&format!("echo {marker}"));
    pty.send_enter();
    pty.wait_for_screen("selected command executed after resize", |s| {
        !s.contains(": exit") && executed_line(s, &marker)
    });
}

#[rstest]
fn filter_switching_changes_results(#[files("tests/shells/*.toml")] setup: PathBuf) {
    assert_filters_switch(&setup, true);
}

/// The search picks the filters that it switches between in the same way for every shell, so one
/// shell setup is enough here.
#[rstest]
fn filter_switching_skips_workspace_outside_a_repository(
    #[files("tests/shells/bash-preexec.toml")] setup: PathBuf,
) {
    assert_filters_switch(&setup, false);
}

fn assert_filters_switch(setup: &Path, workspace: bool) {
    let Some(shell) = Shell::start(
        setup,
        Some(
            "filter_mode = 'global'\nworkspaces = true\n[search]\nfilters = ['global', 'host', \
             'session', 'workspace', 'directory']\n",
        ),
    ) else {
        return;
    };
    let (env, pty) = (&shell.env, &shell.pty);
    let root = env.home().join("project");
    let cwd = root.join("current");
    let sibling = root.join("sibling");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&sibling).unwrap();
    if workspace {
        let mut git = std::process::Command::new("git");
        git.env_clear().envs(env.env_vars());
        git.args(["init", "--quiet"]).arg(&root);
        output(git);
    }
    pty.send_line("cd project/current");
    pty.send_line("echo $ATUIN_SESSION > session.txt");
    let session_file = cwd.join("session.txt");
    wait_until("shell session ID", || {
        std::fs::read_to_string(&session_file).is_ok_and(|s| !s.trim().is_empty())
    });
    let session = std::fs::read_to_string(session_file).unwrap();
    let marker = marker();
    let names = ["current", "directory", "workspace", "host", "global"];
    let commands = names.map(|name| format!("echo {marker}-{name}"));
    env.record(&commands[0], session.trim(), &cwd);
    env.record(&commands[1], SESSION, &cwd);
    env.record(&commands[2], SESSION, &sibling);
    env.record(&commands[3], SESSION, env.home());
    let mut remote = env.atuin(&["history", "start", "--", &commands[4]]);
    remote.env("ATUIN_SESSION", SESSION).env("ATUIN_HOST_NAME", "e2e-other-host");
    let id = output(remote);
    env.run(&["history", "end", "--exit", "0", id.trim()]);

    pty.send_line("clear");
    pty.send_ctrl_r();
    pty.wait_for(": exit");
    let query = &marker[marker.len() - 12..];
    pty.send_str(query);
    let mut modes = vec![("GLOBAL", 5), ("HOST", 4), ("SESSION", 1)];
    if workspace {
        modes.push(("WORKSPACE", 3));
    }
    modes.extend([("DIRECTORY", 2), ("GLOBAL", 5)]);
    for (index, (mode, count)) in modes.into_iter().enumerate() {
        if index > 0 {
            pty.send_ctrl_r();
        }
        pty.wait_for_screen(&format!("{mode} filter results"), |screen| {
            screen.lines().any(|line| line.contains(mode) && line.contains(query))
                && commands
                    .iter()
                    .enumerate()
                    .all(|(i, command)| screen.contains(command) == (i < count))
        });
    }
    pty.send(&[0x03]);
    pty.wait_for_screen("filter search closed", |s| !s.contains(": exit"));
    run_echo_marker(pty, &format!("{marker}-resumed"));
}

/// The `atuin threads resume` widget hands its pick back through a pipe, as the history widgets do,
/// and must not hand that pipe down: a process `atuin` leaves running (one an import started)
/// would hold it open, and the prompt would hang until it exited. Stands in for `atuin` with a
/// function that leaves one behind, with its standard error elsewhere.
#[rstest]
fn ai_resume_widget_returns_while_a_process_it_left_runs(
    #[files("tests/shells/*.toml")] setup: PathBuf,
) {
    let Some(shell) = Shell::start(&setup, None) else {
        return;
    };
    let pty = &shell.pty;
    let bind = match shell.config.shell.as_str() {
        "bash" => r"atuin-bind '\C-t' atuin-ai-resume",
        "zsh" => "bindkey '^T' atuin-ai-resume",
        // Fish's widget closes the descriptor itself (`3>&-`), and the stand-in below is a
        // POSIX function fish can't run.
        _ => return,
    };

    let marker = marker();
    // The process left behind is a program, as `atuin`'s are: `env sleep`, not `sleep`, which
    // ble.sh makes a shell function. A subshell left running that function would keep the
    // function's saved copies of the pipe (close-on-exec, but never exec'd), which `atuin`
    // itself, a program, never has.
    pty.send_line(&format!(
        "atuin() {{ if [ \"$1\" = threads ]; then (env sleep 60 2>/dev/null &); echo \
         \"__atuin_accept__:echo {marker}-resumed\" >&2; else command atuin \"$@\"; fi; }}"
    ));
    pty.send_line(bind);
    pty.send_line("clear");
    pty.send(&[0x14]);
    // Within the wait's timeout, well before the process left behind exits.
    pty.wait_for_line(&format!("{marker}-resumed"));
}

const CTRL_A: &[u8] = b"\x01";
const CTRL_O: &[u8] = b"\x0f";
const CTRL_T: &[u8] = b"\x14";

/// Binds `ctrl-t` in every mode a shell setup can start the TUI in, and in the inspector.
fn bind_ctrl_t(action: &str) -> String {
    ["emacs", "vim-insert", "inspector"]
        .map(|keymap| format!("[keymap.{keymap}]\n\"ctrl-t\" = \"{action}\"\n"))
        .concat()
}

/// `directory<TAB>command` for every history entry.
fn history_lines(env: &FreshEnv) -> String {
    let mut command = env.atuin(&["history", "list", "--format", "{directory}\t{command}"]);
    command.env("ATUIN_SESSION", SESSION);
    output(command)
}

#[rstest]
#[case::accept("accept-cd", false)]
#[case::return_from_inspector("return-cd", true)]
fn cd_action_changes_to_entry_directory(
    #[files("tests/shells/*.toml")] setup: PathBuf,
    #[case] action: &str,
    #[case] inspect: bool,
) {
    let Some(shell) = Shell::start(&setup, Some(&bind_ctrl_t(action))) else {
        return;
    };
    let (env, pty) = (&shell.env, &shell.pty);
    let marker = marker();
    // The trailing `\` quotes differently in POSIX shells and fish.
    let dir = env.home().join(r#"a b'c"d\e!$x\"#);
    std::fs::create_dir(&dir).unwrap();
    env.record(&format!("echo {marker}"), SESSION, &dir);

    open_search_for(pty, &marker, b"\x12");
    if inspect {
        pty.send(CTRL_O);
        pty.wait_for("[r] Runs");
    }
    pty.send(CTRL_T);
    if action == "return-cd" {
        pty.wait_for_screen("cd inserted at prompt", |s| {
            !s.contains(": exit") && s.lines().any(|l| l.contains(PROMPT) && l.contains("cd "))
        });
        // A line starting with `&&` is a syntax error, so this runs only if the `cd` is still
        // on the command line.
        pty.send_str(" && pwd > cwd.txt");
        pty.send_enter();
    } else {
        pty.wait_for_prompt();
        pty.send_line("pwd > cwd.txt");
    }
    // Relative path: the file lands in the entry's directory only if the `cd` ran.
    wait_until("shell moved to the entry's directory", || dir.join("cwd.txt").exists());
    wait_until("cd recorded in history", || {
        history_lines(env).lines().any(|l| l.contains("\tcd -- "))
    });
}

#[rstest]
#[case::accept_from_inspector(b'g', true)]
#[case::return_cd(b'G', false)]
fn cd_default_prefix_bindings(
    #[files("tests/shells/*.toml")] setup: PathBuf,
    #[case] key: u8,
    #[case] inspect: bool,
) {
    let Some(shell) = Shell::start(&setup, None) else {
        return;
    };
    let (env, pty) = (&shell.env, &shell.pty);
    let marker = marker();
    let dir = env.home().join("prefixed");
    std::fs::create_dir(&dir).unwrap();
    env.record(&format!("echo {marker}"), SESSION, &dir);

    open_search_for(pty, &marker, b"\x12");
    if inspect {
        pty.send(CTRL_O);
        pty.wait_for("[r] Runs");
    }
    pty.send(CTRL_A);
    pty.send(&[key]);
    if key == b'G' {
        pty.wait_for_screen("cd inserted at prompt", |s| {
            !s.contains(": exit") && s.lines().any(|l| l.contains(PROMPT) && l.contains("cd "))
        });
        pty.send_str(" && pwd > cwd.txt");
        pty.send_enter();
    } else {
        pty.wait_for_prompt();
        pty.send_line("pwd > cwd.txt");
    }
    wait_until("shell moved to the entry's directory", || dir.join("cwd.txt").exists());
}

#[rstest]
fn cd_action_extends_command_chain(#[files("tests/shells/*.toml")] setup: PathBuf) {
    let config = format!("command_chaining = true\n{}", bind_ctrl_t("accept-cd"));
    let Some(shell) = Shell::start(&setup, Some(&config)) else {
        return;
    };
    let (env, pty) = (&shell.env, &shell.pty);
    let marker = marker();
    let dir = env.home().join("chained");
    std::fs::create_dir(&dir).unwrap();
    env.record(&format!("echo {marker}"), SESSION, &dir);

    pty.send_str("true &&");
    open_search_for(pty, &marker, b"\x12");
    pty.send(CTRL_T);
    // Chaining returns the extended line for editing instead of running it.
    pty.wait_for_screen("cd appended to the chain", |s| {
        !s.contains(": exit")
            && s.lines().any(|l| l.contains(PROMPT) && l.contains("true && cd -- "))
    });
    pty.send_str(" && pwd > cwd.txt");
    pty.send_enter();
    wait_until("chained cd ran", || dir.join("cwd.txt").exists());
}

#[rstest]
fn cd_action_without_directory_returns_original(#[files("tests/shells/*.toml")] setup: PathBuf) {
    // Imported entries are tagged `zsh`; `shells = "all"` keeps them visible from every shell.
    let config = format!("[search]\nshells = \"all\"\n{}", bind_ctrl_t("accept-cd"));
    let Some(shell) = Shell::start(&setup, Some(&config)) else {
        return;
    };
    let (env, pty) = (&shell.env, &shell.pty);
    let marker = marker();
    // Imported entries have no directory; atuin stores `unknown`.
    let histfile = env.home().join("imported_history");
    std::fs::write(&histfile, format!(": 1700000000:0;echo {marker}\n")).unwrap();
    let mut import = env.atuin(&["import", "zsh"]);
    import.env("HISTFILE", &histfile);
    output(import);

    open_search_for(pty, &marker, b"\x12");
    pty.send(CTRL_T);
    pty.wait_for_prompt();
    // Text left on the command line would prefix this command and break the exact match below.
    run_echo_marker(pty, &format!("{marker}-after"));
    wait_until("follow-up command recorded", || {
        history_lines(env).lines().any(|l| l.ends_with(&format!("\techo {marker}-after")))
    });
    let commands = history_lines(env);
    assert!(!commands.contains("\tcd "), "cd recorded:\n{commands}");
    // The imported entry is the only one without a directory; a run would record the shell's cwd.
    let ran = format!("\techo {marker}");
    assert!(
        !commands.lines().any(|l| l.ends_with(&ran) && !l.starts_with("unknown\t")),
        "entry ran:\n{commands}"
    );
}

/// A command copied in search stays on the clipboard after search exits.
#[cfg(target_os = "linux")]
#[rstest]
fn a_copy_stays_on_the_clipboard_after_search_exits(
    #[files("tests/shells/*.toml")] setup: PathBuf,
    #[from(x11::x_server)] x_server: Option<x11::XServer>,
) {
    let Some(setup) = shell::Setup::find(&setup) else {
        return;
    };
    let Some(x) = x_server else {
        return;
    };
    let env = FreshEnv::new();
    env.run(&["store", "status"]);
    let vars = BTreeMap::from([("DISPLAY".to_owned(), x.display.clone())]);
    let (pty, _) = setup.spawn(&env, vars, "");

    let marker = marker();
    run_echo_marker(&pty, &marker);
    search_for_marker(&pty, &marker, b"\x12");
    // ctrl-y
    pty.send(b"\x19");
    pty.wait_for_prompt();

    assert_eq!(x.clipboard(), Some(format!("echo {marker}")));
}

/// Over SSH, search copies with OSC 52, which reaches the clipboard of the machine that the
/// terminal is running on.
#[rstest]
fn over_ssh_a_copy_in_search_reaches_the_terminal(#[files("tests/shells/*.toml")] setup: PathBuf) {
    let vars =
        BTreeMap::from([("SSH_CONNECTION".to_owned(), "192.0.2.1 50000 192.0.2.2 22".to_owned())]);
    assert_search_copies_with_osc52(&setup, vars);
}

/// On Linux without X11 or Wayland, search copies with OSC 52.
#[cfg(target_os = "linux")]
#[rstest]
fn without_a_display_server_a_copy_in_search_reaches_the_terminal(
    #[files("tests/shells/*.toml")] setup: PathBuf,
) {
    assert_search_copies_with_osc52(&setup, BTreeMap::new());
}

#[rstest]
fn over_ssh_inside_tmux_a_copy_in_search_reaches_the_terminal() {
    let env = FreshEnv::new();
    env.run(&["store", "status"]);
    let marker = marker();
    env.record(&format!("echo {marker}"), SESSION, env.home());
    let vars = BTreeMap::from([
        ("ATUIN_SESSION".to_owned(), SESSION.to_owned()),
        ("SSH_CONNECTION".to_owned(), "192.0.2.1 50000 192.0.2.2 22".to_owned()),
    ]);
    let Some(tmux) = Tmux::start(&env, vars, &[env!("CARGO_BIN_EXE_atuin"), "search", "-i"]) else {
        return;
    };

    find_in_search(&tmux.pty, &marker);
    // ctrl-y
    tmux.pty.send(b"\x19");

    assert_eq!(tmux.pty.wait_for_osc52_copy(), format!("echo {marker}"));
}

fn assert_search_copies_with_osc52(setup: &Path, vars: BTreeMap<String, String>) {
    let Some(setup) = shell::Setup::find(setup) else {
        return;
    };
    let env = FreshEnv::new();
    env.run(&["store", "status"]);
    let (pty, _) = setup.spawn(&env, vars, "");

    let marker = marker();
    run_echo_marker(&pty, &marker);
    search_for_marker(&pty, &marker, b"\x12");
    // ctrl-y
    pty.send(b"\x19");

    assert_eq!(pty.wait_for_osc52_copy(), format!("echo {marker}"));
}

/// Start the shell at `setup` in a pane of a fake tmux, whose `display-popup` notes its arguments
/// in `$HOME/popup`, one per line, and then runs the shell code `popup`.
fn start_in_tmux(
    setup: &Path,
    settings: &str,
    vars: &[(&str, &str)],
    popup: &str,
) -> Option<Shell> {
    let setup = Setup::find(setup)?;
    let env = FreshEnv::new();
    env.write_config(settings);
    let tmux = env.home().join("bin/tmux");
    let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >\"$HOME/popup\"\n{popup}\n");
    std::fs::write(&tmux, script).unwrap();
    std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Search looks for the server among its ancestors, and this process starts the shell.
    let server = format!("/tmp/atuin-e2e-tmux,{},0", std::process::id());
    let vars = [("TMUX", &*server), ("TMUX_PANE", "%0")]
        .iter()
        .chain(vars)
        .map(|&(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    Some(Shell::spawn(setup, env, vars))
}

/// Runs the popup's command on the terminal itself, in an environment that has only what the
/// command brings along, as a tmux server's might. Notes the command's exit status in
/// `$HOME/popup-status`.
const SHOW_POPUP: &str = r#"while [ "$1" != -- ]; do shift; done; shift
env -i HOME="$HOME" TERM="$TERM" "$@" </dev/tty >/dev/tty 2>/dev/tty
echo "$?" >"$HOME/popup-status""#;

const POPUP_SETTINGS: &str =
    "enter_accept = false\n[popup]\nenabled = true\nwidth = \"42%\"\nheight = \"24\"\n";

#[rstest]
fn a_popup_returns_the_selection_to_the_prompt(#[files("tests/shells/*.toml")] setup: PathBuf) {
    let vars = [("ATUIN_FILTER_MODE", "session")];
    let Some(shell) = start_in_tmux(&setup, POPUP_SETTINGS, &vars, SHOW_POPUP) else {
        return;
    };
    let pty = &shell.pty;

    let marker = marker();
    run_echo_marker(pty, &marker);
    pty.send_line("clear");
    let query = &marker[marker.len() - 12..];
    pty.send_str(query);
    pty.wait_for(&format!("{PROMPT} {query}"));
    pty.send_ctrl_r();
    pty.wait_for_screen("a search for the typed text, with the shell's own settings", |s| {
        s.contains(": exit") && s.contains("SESSION") && s.contains(&format!("echo {marker}"))
    });
    let args = std::fs::read_to_string(shell.env.home().join("popup")).unwrap();
    assert!(args.contains("\n-w\n42%\n-h\n24\n"), "popup not sized from the settings:\n{args}");
    assert!(!args.contains(query), "other users can read the typed text:\n{args}");

    pty.send_enter();
    pty.wait_for_screen("selected command inserted at prompt", |s| {
        !s.contains(": exit")
            && s.lines().any(|l| l.contains(PROMPT) && l.contains(&format!("echo {marker}")))
    });
    let status = std::fs::read_to_string(shell.env.home().join("popup-status")).unwrap();
    assert_eq!(status, "0\n", "the search in the popup failed");
}

/// tmux succeeds without showing a popup to iTerm2's integration, and fails before version 3.2.
#[rstest]
fn search_opens_in_the_terminal_when_the_popup_does_not(
    #[files("tests/shells/bash-preexec.toml")] setup: PathBuf,
    #[values("exit 0", "echo 'unknown command: display-popup' >&2; exit 1")] popup: &str,
) {
    let Some(shell) = start_in_tmux(&setup, POPUP_SETTINGS, &[], popup) else {
        return;
    };
    shell.pty.send_ctrl_r();
    shell.pty.wait_for(": exit");
    assert!(shell.env.home().join("popup").exists(), "search never tried a popup");
}

#[rstest]
#[case::disabled("[popup]\nenabled = false\n", &[])]
#[case::opted_out("[popup]\nenabled = true\n", &[("ATUIN_TMUX_POPUP", "false")])]
fn search_opens_no_popup_unless_asked(
    #[files("tests/shells/bash-preexec.toml")] setup: PathBuf,
    #[case] settings: &str,
    #[case] vars: &[(&str, &str)],
) {
    let Some(shell) = start_in_tmux(&setup, settings, vars, SHOW_POPUP) else {
        return;
    };
    shell.pty.send_ctrl_r();
    shell.pty.wait_for(": exit");
    assert!(!shell.env.home().join("popup").exists(), "search opened in a popup");
}
