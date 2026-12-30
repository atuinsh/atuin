//! Running one test in a child process of the test binary.
//!
//! A test that depends on process-wide state, such as the terminal guard's hold or the process
//! group, runs in a child, so that the other tests of the binary can't change that state while it
//! runs.

use std::process::Command;

/// The environment variable that names the test that a child process runs.
const CHILD: &str = "ATUIN_TEST_CHILD";

/// Whether this process is the child that runs `test`.
///
/// `test` is the test's full path, as `concat!(module_path!(), "::name")` gives it.
pub fn is_child(test: &str) -> bool {
    atuin_common::env::var_os(CHILD).is_some_and(|child| child == test)
}

/// A command that runs only `test` in a child process, in which [`is_child`] holds for `test`.
pub fn command(test: &str) -> Command {
    // The name that the test harness knows a test by lacks the crate prefix.
    let (_, name) = test.split_once("::").expect("a crate prefix");
    let mut command = Command::new(std::env::current_exe().expect("the test binary"));
    command.args(["--exact", name, "--test-threads=1"]).env(CHILD, test);
    command
}
