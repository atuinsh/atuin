//! Tests for `atuin __internal pty-proxy-active`.

use std::process::{Command, Output, Stdio};

use rstest::{fixture, rstest};

/// A process id that no platform hands out: Linux stops at 2^22, and macOS below 100,000.
#[cfg(all(unix, feature = "pty-proxy"))]
const UNUSED_PID: u32 = 99_999_999;

/// Run the check with every standard descriptor redirected, so the answer is deterministic:
/// with no terminal to derive from, this process cannot belong to a proxy.
#[fixture]
fn output(#[default(None)] launch_of: Option<u32>) -> Output {
    let mut check = Command::new(env!("CARGO_BIN_EXE_atuin"));
    check.args(["__internal", "pty-proxy-active"]).stdin(Stdio::null());
    if let Some(pid) = launch_of {
        check.args(["--launch-of", &pid.to_string()]);
    }
    check.output().expect("failed to run atuin")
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

#[cfg(all(unix, feature = "pty-proxy"))]
#[rstest]
fn the_launch_asked_for_follows_the_answer(#[with(Some(std::process::id()))] output: Output) {
    let launch = atuin_pty_proxy::ShellLaunch::of_process(std::process::id())
        .expect("this test's own launch is readable")
        .encode()
        .expect("this test's own launch fits");

    assert_eq!(String::from_utf8_lossy(&output.stdout), format!("0\n{launch}\n"));
}

#[cfg(all(unix, feature = "pty-proxy"))]
#[rstest]
fn a_launch_that_cant_be_read_leaves_the_answer_on_its_own(
    #[with(Some(UNUSED_PID))] output: Output,
) {
    // The init takes any second line as the launch, and shows nothing from stderr.
    assert!(output.status.success(), "exit {:?}", output.status.code());
    assert_eq!(String::from_utf8_lossy(&output.stdout), "0\n");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(&format!("process {UNUSED_PID} isn't running")), "stderr: {stderr}");
}
