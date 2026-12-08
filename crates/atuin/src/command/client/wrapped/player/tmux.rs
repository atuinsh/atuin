//! Whether the film is running inside tmux, and what the terminal that shows tmux supports.

use std::ffi::{OsStr, OsString};
use std::io::Read as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use atuin_common::env;
use atuin_common::process::wait_until;

use super::timing::TMUX_QUERY_TIMEOUT;

/// Whether the film is running inside tmux.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tmux {
    Outside,
    /// Inside tmux, whose client has `client_features`, as tmux lists them in
    /// `#{client_termfeatures}`. The features are `None` if tmux didn't answer.
    Inside {
        client_features: Option<String>,
    },
}

impl Tmux {
    /// Checks the environment, and asks tmux what its client supports if the film is running in
    /// a pane of tmux.
    pub fn detect() -> Self {
        let hints = TmuxHints::from_env();
        if !hints.inside_tmux() {
            return Self::Outside;
        }
        // Only a pane of tmux can ask its own server. Over SSH, `$TERM` can name tmux on a host
        // whose tmux server is unrelated to this terminal.
        let client_features = hints.tmux.is_some().then(client_features).flatten();
        Self::Inside { client_features }
    }

    /// Whether 24-bit colors reach the terminal. tmux turns them into the nearest of 256 colors
    /// by their RGB distance, unless its client has the `RGB` feature.
    pub fn keeps_true_color(&self) -> bool {
        match self {
            Self::Outside => true,
            Self::Inside { client_features } => client_features
                .as_deref()
                .is_some_and(|features| features.split(',').any(|feature| feature == "RGB")),
        }
    }
}

/// The features of the tmux client that shows the current pane, or `None` if tmux doesn't answer
/// within [`TMUX_QUERY_TIMEOUT`].
///
/// The query is read-only.
fn client_features() -> Option<String> {
    let mut command = Command::new("tmux");
    command.args(["display-message", "-p", "#{client_termfeatures}"]);
    answer(command, TMUX_QUERY_TIMEOUT)
}

/// The standard output of `command` without trailing whitespace, or `None` if the command fails
/// or is still running after `timeout`. A command that is still running then is killed.
fn answer(mut command: Command, timeout: Duration) -> Option<String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .inspect_err(|err| tracing::debug!(%err, "tmux didn't run"))
        .ok()?;
    let status = wait_until(&mut child, Instant::now() + timeout)
        .inspect_err(|err| tracing::debug!(%err, "couldn't wait for tmux"))
        .ok()?
        .or_else(|| {
            tracing::debug!("tmux didn't answer in time");
            None
        })?;
    if !status.success() {
        tracing::debug!(%status, "tmux didn't list its client's features");
        return None;
    }
    let mut features = String::new();
    child.stdout.take()?.read_to_string(&mut features).ok()?;
    features.truncate(features.trim_end().len());
    Some(features)
}

/// The environment variables that tell whether the film is running inside tmux.
struct TmuxHints {
    /// `$TMUX`, which tmux sets in its panes.
    tmux: Option<OsString>,
    /// `$TERM`, which tmux sets to `tmux` or `tmux-256color`, and which SSH forwards.
    term: Option<OsString>,
    /// `$TERM_PROGRAM`, which tmux 3.2 and later set to `tmux`.
    term_program: Option<OsString>,
}

impl TmuxHints {
    fn from_env() -> Self {
        Self {
            tmux: env::var_os("TMUX"),
            term: env::var_os("TERM"),
            term_program: env::var_os("TERM_PROGRAM"),
        }
    }

    /// Whether any of the variables says that the film might be running inside tmux.
    fn inside_tmux(&self) -> bool {
        let term_is_tmux = |term: &OsString| term.as_encoded_bytes().starts_with(b"tmux");
        self.tmux.is_some()
            || self.term.as_ref().is_some_and(term_is_tmux)
            || self.term_program.as_deref() == Some(OsStr::new("tmux"))
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::process::Command;

    use rstest::rstest;

    use super::{TmuxHints, answer};
    use crate::command::client::wrapped::player::timing::TMUX_QUERY_TIMEOUT;

    #[rstest]
    fn missing_program_has_no_answer() {
        let command = Command::new("atuin-wrapped-test-no-such-program");
        assert_eq!(answer(command, TMUX_QUERY_TIMEOUT), None);
    }

    /// Answers from commands that `sh` runs.
    #[cfg(unix)]
    mod shell {
        use std::process::Command;
        use std::time::{Duration, Instant};

        use rstest::{fixture, rstest};
        use tempfile::TempDir;

        use super::super::answer;
        use crate::command::client::wrapped::player::timing::TMUX_QUERY_TIMEOUT;

        /// A command that runs `script` in `sh`, with `$1` set to `argument`.
        fn sh(script: &str, argument: &str) -> Command {
            let mut command = Command::new("sh");
            command.args(["-c", script, "sh", argument]);
            command
        }

        #[fixture]
        fn dir() -> TempDir {
            tempfile::tempdir().expect("a temporary directory")
        }

        #[rstest]
        #[case::features("printf '256,RGB,title \\n'", Some("256,RGB,title"))]
        #[case::empty("true", Some(""))]
        #[case::failure("echo RGB; exit 1", None)]
        fn answer_cases(#[case] script: &str, #[case] expected: Option<&str>) {
            assert_eq!(answer(sh(script, ""), TMUX_QUERY_TIMEOUT).as_deref(), expected);
        }

        /// A query that hangs gives up at the timeout, and its process doesn't outlive the query.
        #[rstest]
        fn hanging_query_is_killed_at_the_timeout(dir: TempDir) {
            let pid_file = dir.path().join("pid");
            let pid_path = pid_file.to_str().expect("a UTF-8 temporary path");
            let command = sh("echo $$ > \"$1\"; exec sleep 30", pid_path);

            // The deadline leaves the shell time to write its pid, even on a loaded machine.
            let deadline = Duration::from_secs(3);
            let start = Instant::now();
            assert_eq!(answer(command, deadline), None);
            let waited = start.elapsed();
            assert!(waited >= deadline, "{waited:?}");
            assert!(waited < deadline + Duration::from_secs(1), "{waited:?}");

            let pid = std::fs::read_to_string(&pid_file).expect("the shell wrote its pid");
            let pid = pid.trim();
            let alive = Command::new("kill").args(["-0", pid]).status().expect("kill ran");
            assert!(!alive.success(), "process {pid} is still running");
        }
    }

    #[rstest]
    #[case::plain_terminal(None, Some("xterm-256color"), None, false)]
    #[case::nothing_set(None, None, None, false)]
    #[case::other_program(None, Some("xterm-kitty"), Some("kitty"), false)]
    #[case::tmux_pane(
        Some("/tmp/tmux-1000/default,1234,0"),
        Some("tmux-256color"),
        Some("tmux"),
        true
    )]
    #[case::tmux_variable_only(Some("/tmp/tmux-1000/default,1234,0"), Some("xterm"), None, true)]
    #[case::empty_tmux_variable(Some(""), Some("xterm"), None, true)]
    #[case::ssh_from_tmux(None, Some("tmux-256color"), None, true)]
    #[case::tmux_term(None, Some("tmux"), None, true)]
    #[case::tmux_program_only(None, Some("xterm-256color"), Some("tmux"), true)]
    #[case::screen_term(None, Some("screen-256color"), None, false)]
    fn tmux_is_recognized(
        #[case] tmux: Option<&str>,
        #[case] term: Option<&str>,
        #[case] term_program: Option<&str>,
        #[case] expected: bool,
    ) {
        let hints = TmuxHints {
            tmux: tmux.map(OsString::from),
            term: term.map(OsString::from),
            term_program: term_program.map(OsString::from),
        };
        assert_eq!(hints.inside_tmux(), expected);
    }
}
