//! Regression coverage for broken-pipe output handling.
//!
//! `atuin key` (and every other CLI output site that uses `println!`) must not
//! panic when stdout is a pipe whose reader has already exited. On Unix the
//! process should keep the default SIGPIPE disposition and be terminated by the
//! signal, matching the behavior of standard Unix command-line tools
//! (see atuinsh/atuin#4645 and the review of the narrow fix in #4647).

#![cfg(unix)]

mod common;

use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;
use std::{fs, io};

use atuin_common::encryption::paseto_v4::Key;
use atuin_common::path::PathBufExt as _;
use common::FreshEnv;
use rstest::{fixture, rstest};

/// SIGPIPE on Linux and macOS.
const SIGPIPE: i32 = 13;

#[fixture]
fn env() -> FreshEnv {
    let env = FreshEnv::new();
    fs::create_dir_all(env.data_dir()).unwrap();
    // A fixed valid key so `atuin key` reaches its output path without setup.
    Key::from([0_u8; 32]).try_write_path(&env.data_dir().joined("key")).unwrap();
    env
}

#[rstest]
fn key_output_succeeds_when_pipe_is_read(env: FreshEnv) {
    let output = env.atuin(&["key"]).output().unwrap();
    assert!(
        output.status.success(),
        "normal key output should succeed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(!output.stdout.is_empty(), "expected the key to be printed");
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("panicked"),
        "normal output must not panic"
    );
}

#[rstest]
#[case(false)]
#[case(true)]
fn key_closed_pipe_terminates_by_sigpipe(env: FreshEnv, #[case] base64: bool) {
    let (reader, writer) = io::pipe().unwrap();
    // Close the read end before spawning so the first write has no reader.
    // This makes the failure deterministic instead of relying on timing.
    drop(reader);

    let mut args = vec!["key"];
    if base64 {
        args.push("--base64");
    }

    let output = env
        .atuin(&args)
        .stdout(writer)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
        .wait_with_output()
        .unwrap();

    assert_eq!(
        output.status.signal(),
        Some(SIGPIPE),
        "a closed-pipe write must use the default SIGPIPE disposition; base64={base64} code={:?} \
         stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("panicked"),
        "a broken pipe must terminate by signal, not a Rust panic: {}",
        String::from_utf8_lossy(&output.stderr),
    );
}
