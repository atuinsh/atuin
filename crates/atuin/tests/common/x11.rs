//! A private X server for tests that need the X11 clipboard.

use std::io::{BufRead as _, BufReader};
use std::process::{Child, Command, Stdio};

use rstest::fixture;

/// An Xvfb server on a free display, which is killed when this is dropped.
pub struct XServer {
    xvfb: Child,
    pub display: String,
}

impl XServer {
    /// The text on the clipboard, or `None` if nothing owns the clipboard.
    pub fn clipboard(&self) -> Option<String> {
        let output = self.xclip().arg("-o").stderr(Stdio::null()).output().unwrap();
        output.status.success().then(|| String::from_utf8(output.stdout).unwrap())
    }

    /// `xclip` on the clipboard of this display.
    pub fn xclip(&self) -> Command {
        let mut command = Command::new("xclip");
        command.args(["-selection", "clipboard"]).env("DISPLAY", &self.display);
        command
    }
}

impl Drop for XServer {
    fn drop(&mut self) {
        let _ = self.xvfb.kill();
        let _ = self.xvfb.wait();
    }
}

/// Start Xvfb, or return `None` if Xvfb or xclip isn't installed.
///
/// With `ATUIN_E2E_REQUIRE_SHELLS` set, a missing dependency fails the test.
#[fixture]
pub fn x_server() -> Option<XServer> {
    for dependency in ["Xvfb", "xclip"] {
        if !installed(dependency) {
            assert!(
                atuin_common::env::var_os("ATUIN_E2E_REQUIRE_SHELLS").is_none(),
                "missing {dependency}"
            );
            eprintln!("skipping: missing {dependency}");
            return None;
        }
    }
    // With `-displayfd`, Xvfb picks a free display and writes its number once it's ready.
    let mut xvfb = Command::new("Xvfb")
        .args(["-displayfd", "1", "-nolisten", "tcp"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to start Xvfb");
    let mut number = String::new();
    BufReader::new(xvfb.stdout.take().unwrap()).read_line(&mut number).unwrap();
    let number = number.trim();
    assert!(!number.is_empty(), "Xvfb didn't report a display");
    Some(XServer {
        xvfb,
        display: format!(":{number}"),
    })
}

fn installed(program: &str) -> bool {
    Command::new(program)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}
