//! Tests for `atuin __internal persist-clipboard`, the helper that keeps copied text on the clipboard
//! after the process that copied it exits. The tests run the helper on a private Xvfb display and
//! read the clipboard with `xclip`.
#![cfg(target_os = "linux")]

#[allow(dead_code, reason = "shared with the other e2e test binaries")]
#[path = "common/x11.rs"]
mod x11;

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use rstest::rstest;
use x11::{XServer, x_server};

const TIMEOUT: Duration = Duration::from_secs(10);

/// A clipboard helper on `display`, or with no display when `display` is `None`, which has been
/// given `text` and has answered with its first line.
struct Helper {
    child: Child,
    answer: String,
    /// The rest of the helper's stdout, after `answer`.
    stdout: BufReader<ChildStdout>,
}

impl Helper {
    fn start(display: Option<&str>, text: &str) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_atuin"));
        command
            .args(["__internal", "persist-clipboard"])
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(display) = display {
            command.env("DISPLAY", display);
        }
        let mut child = command.spawn().expect("failed to start atuin");
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(text.as_bytes()).unwrap();
        drop(stdin);
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut answer = String::new();
        stdout.read_line(&mut answer).unwrap();
        answer.truncate(answer.trim_end().len());
        Self {
            child,
            answer,
            stdout,
        }
    }

    /// Start a helper on `display` and assert that it has copied `text`.
    fn copied(display: &str, text: &str) -> Self {
        let helper = Self::start(Some(display), text);
        assert_eq!(helper.answer, "ok");
        helper
    }

    fn exit_status(&mut self) -> Option<ExitStatus> {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait().unwrap() {
                return Some(status);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[rstest]
#[case::plain("text")]
#[case::multi_line("first\nsecond\n")]
#[case::non_ascii("ünïcödé ✓")]
fn the_text_is_on_the_clipboard(x_server: Option<XServer>, #[case] text: &str) {
    let Some(x) = x_server else {
        return;
    };
    let _helper = Helper::copied(&x.display, text);

    assert_eq!(x.clipboard().as_deref(), Some(text));
}

#[rstest]
fn the_helper_runs_in_its_own_session(x_server: Option<XServer>) {
    let Some(x) = x_server else {
        return;
    };
    let helper = Helper::copied(&x.display, "text");
    let pid = helper.child.id();

    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    // The fields after the parenthesized command name are state, ppid, pgrp and session.
    let fields = stat.rsplit_once(')').unwrap().1;
    let session: u32 = fields.split_whitespace().nth(3).unwrap().parse().unwrap();

    assert_eq!(session, pid);
}

#[rstest]
fn the_helper_exits_once_another_app_takes_the_clipboard(x_server: Option<XServer>) {
    let Some(x) = x_server else {
        return;
    };
    let mut helper = Helper::copied(&x.display, "text");

    let mut other = x.xclip().arg("-i").stdin(Stdio::piped()).spawn().unwrap();
    other.stdin.take().unwrap().write_all(b"other").unwrap();
    assert!(other.wait().unwrap().success());

    let status = helper.exit_status().expect("the helper is still running");
    assert!(status.success(), "{status}");
}

#[rstest]
fn the_helper_keeps_serving_while_the_x_server_runs(x_server: Option<XServer>) {
    let Some(x) = x_server else {
        return;
    };
    let mut helper = Helper::copied(&x.display, "text");

    // Longer than the three failed checks in a row that make the helper exit, if the checks were
    // failing.
    std::thread::sleep(Duration::from_millis(4500));

    assert!(helper.child.try_wait().unwrap().is_none(), "the helper exited");
    assert_eq!(x.clipboard().as_deref(), Some("text"));
}

#[rstest]
fn the_helper_exits_once_the_x_server_exits(x_server: Option<XServer>) {
    let Some(x) = x_server else {
        return;
    };
    let mut helper = Helper::copied(&x.display, "text");

    drop(x);

    assert!(helper.exit_status().is_some(), "the helper is still running");
}

#[rstest]
fn without_a_display_the_helper_reports_an_error_and_exits() {
    let mut helper = Helper::start(None, "text");

    assert_eq!(helper.answer, "err");
    let mut message = String::new();
    helper.stdout.read_to_string(&mut message).unwrap();
    assert!(!message.trim().is_empty());
    let status = helper.exit_status().expect("the helper is still running");
    assert!(!status.success());
}
