//! `atuin scripts` run through the real binary.

#![cfg(unix)]

mod common;

use common::{FreshEnv, Process};
use rstest::{fixture, rstest};

#[fixture]
fn env() -> FreshEnv {
    FreshEnv::new()
}

/// A script's name is how every other command finds it, so a second script can't take it.
#[rstest]
fn a_taken_name_is_an_error(env: FreshEnv) {
    std::fs::write(env.home().join("first.sh"), "echo first\n").unwrap();
    std::fs::write(env.home().join("second.sh"), "echo second\n").unwrap();
    env.run(&["scripts", "new", "greet", "--script", "first.sh"]);

    let out =
        Process::spawn(env.atuin(&["scripts", "new", "greet", "--script", "second.sh"])).wait();

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "stderr: {stderr}");
    assert!(stderr.contains("A script named 'greet' already exists"), "stderr: {stderr}");
    let script = env.run(&["scripts", "get", "greet", "--script"]);
    assert_eq!(script, "#!/usr/bin/env bash\necho first\n");
}
