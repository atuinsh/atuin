//! Tests for `atuin __internal persist-clipboard`, the server that keeps copied text on the clipboard
//! after the process that copied it exits. The tests run the server on a private Xvfb display and
//! read the clipboard with `xclip`.
#![cfg(target_os = "linux")]

#[allow(dead_code, reason = "shared with the other e2e test binaries")]
#[path = "common/x11.rs"]
mod x11;

use std::io::{BufReader, Write as _};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use atuin_common::os::clipboard::persistent::Answer;
use rstest::rstest;
use x11::{XServer, x_server};

const TIMEOUT: Duration = Duration::from_secs(10);

struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Option<BufReader<ChildStdout>>,
}

impl Server {
    fn start(display: Option<&str>) -> Self {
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
        Self {
            stdin: child.stdin.take(),
            stdout: child.stdout.take().map(BufReader::new),
            child,
        }
    }

    /// A server on `display` that has copied `text`, and whose client has exited.
    fn copied(display: &str, text: &str) -> Self {
        let mut server = Self::start(Some(display));
        assert!(matches!(server.copy(text), Answer::Copied));
        server.disconnect();
        server.settle();
        server
    }

    /// Wait until the server has noticed that its client has exited, and has gone to sleep.
    fn settle(&self) {
        let deadline = Instant::now() + TIMEOUT;
        let mut before = self.wakeups();
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(300));
            let now = self.wakeups();
            if now == before {
                return;
            }
            before = now;
        }
        panic!("the server keeps waking up");
    }

    /// How many times each of the server's threads has gone to sleep.
    fn wakeups(&self) -> Vec<String> {
        std::fs::read_dir(format!("/proc/{}/task", self.child.id()))
            .unwrap()
            .filter_map(|task| std::fs::read_to_string(task.unwrap().path().join("status")).ok())
            .filter_map(|status| {
                let line = status.lines().find(|line| line.starts_with("voluntary_ctxt_switches"));
                line.map(str::to_owned)
            })
            .collect()
    }

    fn copy(&mut self, text: &str) -> Answer {
        // Without a display, the server answers and exits without reading the text.
        let _ = rmp_serde::encode::write(self.stdin.as_mut().unwrap(), text);
        rmp_serde::from_read(self.stdout.as_mut().unwrap()).unwrap()
    }

    fn disconnect(&mut self) {
        self.stdin = None;
        self.stdout = None;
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

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn copy_in_another_app(x: &XServer) {
    let mut other = x.xclip().arg("-i").stdin(Stdio::piped()).spawn().unwrap();
    other.stdin.take().unwrap().write_all(b"other").unwrap();
    assert!(other.wait().unwrap().success());
}

#[rstest]
#[case::plain("text")]
#[case::multi_line("first\nsecond\n")]
#[case::non_ascii("ünïcödé ✓")]
fn the_text_is_on_the_clipboard(x_server: Option<XServer>, #[case] text: &str) {
    let Some(x) = x_server else {
        return;
    };
    let _server = Server::copied(&x.display, text);

    assert_eq!(x.clipboard().as_deref(), Some(text));
}

#[rstest]
fn each_copy_replaces_the_one_before(x_server: Option<XServer>) {
    let Some(x) = x_server else {
        return;
    };
    let mut server = Server::start(Some(&x.display));

    for text in (0..50).map(|n| format!("text {n}")) {
        assert!(matches!(server.copy(&text), Answer::Copied));
    }
    server.disconnect();

    server.settle();
    assert_eq!(x.clipboard().as_deref(), Some("text 49"));
}

#[rstest]
fn the_text_stays_if_the_client_dies_before_reading_the_answer(x_server: Option<XServer>) {
    let Some(x) = x_server else {
        return;
    };
    let mut server = Server::start(Some(&x.display));
    server.stdout = None;
    rmp_serde::encode::write(server.stdin.as_mut().unwrap(), "text").unwrap();

    server.disconnect();
    server.settle();

    assert_eq!(x.clipboard().as_deref(), Some("text"));
}

#[rstest]
fn the_text_stays_if_the_client_dies_while_sending_another(x_server: Option<XServer>) {
    let Some(x) = x_server else {
        return;
    };
    let mut server = Server::start(Some(&x.display));
    assert!(matches!(server.copy("text"), Answer::Copied));
    let request = rmp_serde::to_vec("another").unwrap();
    server.stdin.as_mut().unwrap().write_all(&request[..3]).unwrap();

    server.disconnect();
    server.settle();

    assert_eq!(x.clipboard().as_deref(), Some("text"));
}

#[rstest]
fn a_connected_server_copies_again_after_another_app(x_server: Option<XServer>) {
    let Some(x) = x_server else {
        return;
    };
    let mut server = Server::start(Some(&x.display));
    assert!(matches!(server.copy("first"), Answer::Copied));
    copy_in_another_app(&x);
    assert_eq!(x.clipboard().as_deref(), Some("other"));

    assert!(matches!(server.copy("second"), Answer::Copied));

    assert_eq!(x.clipboard().as_deref(), Some("second"));
}

#[rstest]
fn the_server_leaves_text_alone_that_another_app_copied_before_the_client_exited(
    x_server: Option<XServer>,
) {
    let Some(x) = x_server else {
        return;
    };
    let mut server = Server::start(Some(&x.display));
    assert!(matches!(server.copy("text"), Answer::Copied));
    copy_in_another_app(&x);

    server.disconnect();

    let status = server.exit_status().expect("the server is still running");
    assert!(status.success(), "{status}");
    assert_eq!(x.clipboard().as_deref(), Some("other"));
}

#[rstest]
fn the_server_runs_in_its_own_session(x_server: Option<XServer>) {
    let Some(x) = x_server else {
        return;
    };
    let server = Server::copied(&x.display, "text");
    let pid = server.child.id();

    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    // The fields after the parenthesized command name are state, ppid, pgrp and session.
    let fields = stat.rsplit_once(')').unwrap().1;
    let session: u32 = fields.split_whitespace().nth(3).unwrap().parse().unwrap();

    assert_eq!(session, pid);
}

#[rstest]
fn the_server_exits_once_another_app_takes_the_clipboard(x_server: Option<XServer>) {
    let Some(x) = x_server else {
        return;
    };
    let mut server = Server::copied(&x.display, "text");

    copy_in_another_app(&x);

    let status = server.exit_status().expect("the server is still running");
    assert!(status.success(), "{status}");
    assert_eq!(x.clipboard().as_deref(), Some("other"));
}

#[rstest]
fn the_server_sleeps_until_the_text_is_pasted(x_server: Option<XServer>) {
    let Some(x) = x_server else {
        return;
    };
    let mut server = Server::copied(&x.display, "text");

    let before = server.wakeups();
    std::thread::sleep(Duration::from_secs(3));

    assert_eq!(server.wakeups(), before);
    assert!(server.child.try_wait().unwrap().is_none(), "the server exited");
    assert_eq!(x.clipboard().as_deref(), Some("text"));
}

#[rstest]
fn the_server_exits_once_the_x_server_exits(x_server: Option<XServer>) {
    let Some(x) = x_server else {
        return;
    };
    let mut server = Server::copied(&x.display, "text");

    drop(x);

    assert!(server.exit_status().is_some(), "the server is still running");
}

#[rstest]
fn without_a_display_the_server_reports_an_error_and_exits() {
    let mut server = Server::start(None);

    assert!(matches!(server.copy("text"), Answer::Failed(_)));

    server.disconnect();
    assert!(server.exit_status().is_some(), "the server is still running");
}
