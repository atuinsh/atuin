//! Tests for `atuin __internal pty-proxy-active`.

use std::process::{Command, Output, Stdio};

use rstest::{fixture, rstest};

/// Run the check with every standard descriptor redirected, so the answer is deterministic:
/// with no terminal to derive from, this process cannot belong to a proxy.
#[fixture]
fn output() -> Output {
    Command::new(env!("CARGO_BIN_EXE_atuin"))
        .args(["__internal", "pty-proxy-active"])
        .stdin(Stdio::null())
        .output()
        .expect("failed to run atuin")
}

#[rstest]
fn a_check_that_ran_exits_zero_even_when_the_answer_is_no(output: Output) {
    // The exit status reports whether the check ran, not what it found. Shell integration relies
    // on that distinction: an atuin too old to know this command exits non-zero, and treating
    // that as "no proxy here" makes the shell exec a proxy whose shell repeats the mistake.
    assert!(
        output.status.success(),
        "exit {:?}, stderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[rstest]
fn the_answer_is_reported_on_stdout(output: Output) {
    let answer = String::from_utf8_lossy(&output.stdout);

    assert_eq!(
        answer.trim(),
        if cfg!(feature = "pty-proxy") {
            "0"
        } else {
            "-1"
        },
        "with no terminal there is no proxy to be attached to"
    );
}

/// How the parent of the check received the command that runs the check.
#[cfg(all(unix, feature = "pty-proxy"))]
enum Invocation {
    CommandFlag,
    Script,
    /// The shell reads the command from stdin. The shell runs without `-i` because job control
    /// would stop the shell on `SIGTTIN` when the tests have a controlling terminal.
    Stdin,
}

/// Run the check from a `/bin/sh` whose `argv[0]` is `fish`, so the check sees a `fish` parent.
///
/// The fish preamble sets `ATUIN_SHELL=fish` for the check, and the check inspects the parent only
/// if that variable is set.
#[cfg(all(unix, feature = "pty-proxy"))]
#[rstest]
#[case::command_flag(Invocation::CommandFlag, Some("fish"), "-1")]
#[case::script(Invocation::Script, Some("fish"), "-1")]
#[case::stdin(Invocation::Stdin, Some("fish"), "0")]
#[case::command_flag_from_another_shell(Invocation::CommandFlag, Some("bash"), "0")]
#[case::command_flag_without_atuin_shell(Invocation::CommandFlag, None, "0")]
fn a_fish_parent_that_runs_code_from_its_args_blocks_the_proxy(
    #[case] invocation: Invocation,
    #[case] atuin_shell: Option<&str>,
    #[case] expected: &str,
) {
    use std::io::Write as _;
    use std::os::unix::process::CommandExt as _;

    // The trailing `:` keeps the shell from exec-ing into `atuin` in place of running it as a child.
    const CHECK: &str = "\"$ATUIN\" __internal pty-proxy-active; :\n";

    let dir = tempfile::tempdir().expect("failed to create a temporary directory");
    let mut sh = Command::new("/bin/sh");
    sh.arg0("fish").env("ATUIN", env!("CARGO_BIN_EXE_atuin"));
    match atuin_shell {
        Some(shell) => sh.env("ATUIN_SHELL", shell),
        None => sh.env_remove("ATUIN_SHELL"),
    };
    match invocation {
        Invocation::CommandFlag => sh.args(["-c", CHECK]),
        Invocation::Script => {
            let script = dir.path().join("script.fish");
            std::fs::write(&script, CHECK).expect("failed to write the script");
            sh.arg(script)
        }
        Invocation::Stdin => &mut sh,
    };

    let mut child = sh
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to run sh");
    let mut stdin = child.stdin.take().expect("sh has no stdin");
    // A shell with arguments ignores stdin, so that shell may exit before the write.
    let _ = stdin.write_all(CHECK.as_bytes());
    drop(stdin);
    let output = child.wait_with_output().expect("failed to wait for sh");

    assert!(output.status.success(), "exit {:?}", output.status.code());
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected);
}
