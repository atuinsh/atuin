//! `atuin login` with an API token from the environment, run against a fresh home.

#![cfg(all(unix, feature = "sync"))]

mod common;

use std::process::{Output, Stdio};

use common::{FreshEnv, Process};
use rstest::rstest;

/// `atuin login args` with `ATUIN_API_TOKEN` set to `token` and stdin closed.
fn login(token: &str, args: &[&str]) -> Output {
    let env = FreshEnv::new();
    let mut command = env.atuin(&[&["login"], args].concat());
    command.env("ATUIN_API_TOKEN", token).stdin(Stdio::null());
    Process::spawn(command).wait()
}

/// Each of these is refused before login contacts the Hub.
#[rstest]
#[case::from_the_environment("not-a-hub-token", &[], "start with `atapi_`")]
#[case::flag_wins("atapi_0123456789abcdef", &["--token", "not-a-hub-token"], "start with `atapi_`")]
#[case::conflicts_with_a_username("atapi_0123456789abcdef", &["-u", "u"], "cannot be used with")]
#[case::empty_is_unset("", &["-u", "u", "--reset-store"], "must be run from a terminal")]
fn login_reads_the_token_variable(
    #[case] token: &str,
    #[case] args: &[&str],
    #[case] refusal: &str,
) {
    let output = login(token, args);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains(refusal), "`atuin login` said:\n{stderr}");
}

/// People paste help output into bug reports.
#[rstest]
#[case::short("-h")]
#[case::long("--help")]
fn help_names_the_variable_without_its_value(#[case] flag: &str) {
    let token = "atapi_0123456789abcdef";
    let output = login(token, &[flag]);
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success());
    assert!(help.contains("ATUIN_API_TOKEN"), "the help was:\n{help}");
    assert!(!help.contains(token), "the help shows the token:\n{help}");
}
