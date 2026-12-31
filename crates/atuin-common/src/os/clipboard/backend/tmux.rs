use std::error::Error;
use std::io::{self, Read as _, Write as _};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use super::Backend;
use crate::process::wait_until;

const TIMEOUT: Duration = Duration::from_secs(2);

pub struct Tmux;

#[derive(Debug, thiserror::Error)]
enum TmuxError {
    #[error("couldn't run tmux")]
    Run(#[from] io::Error),
    #[error("tmux didn't finish within {TIMEOUT:?}")]
    TimedOut,
    #[error("tmux failed with {status}: {stderr}")]
    Failed {
        status: ExitStatus,
        stderr: String,
    },
}

impl Backend for Tmux {
    fn name(&self) -> &'static str {
        "tmux"
    }

    fn copy(&mut self, text: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
        let mut command = Command::new("tmux");
        command.args(["load-buffer", "-w", "-"]);
        Ok(Self::run(command, text)?)
    }
}

impl Tmux {
    fn run(mut command: Command, text: &str) -> Result<(), TmuxError> {
        let mut child =
            command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn()?;
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let mut stderr = child.stderr.take().expect("stderr is piped");

        // A long text fills the pipe, so a tmux that hangs would block the write. Killing tmux at
        // the deadline ends the write.
        let status = std::thread::scope(|scope| {
            scope.spawn(move || {
                // Writing fails if tmux exits without reading all of the text. The exit status
                // then says what went wrong.
                let _ = stdin.write_all(text.as_bytes());
            });
            wait_until(&mut child, Instant::now() + TIMEOUT)
        })?
        .ok_or(TmuxError::TimedOut)?;
        if status.success() {
            return Ok(());
        }

        let mut message = String::new();
        stderr.read_to_string(&mut message)?;
        message.truncate(message.trim_end().len());
        Err(TmuxError::Failed {
            status,
            stderr: message,
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use rstest::rstest;

    use super::*;

    fn sh(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    #[rstest]
    #[case::plain("text")]
    #[case::multi_line("first\nsecond\n")]
    #[case::non_ascii("ünïcödé ✓")]
    fn tmux_receives_the_text_intact(#[case] text: &str) {
        let dir = tempfile::tempdir().unwrap();
        let received = dir.path().join("received");
        Tmux::run(sh(&format!("cat >'{}'", received.display())), text).unwrap();
        assert_eq!(std::fs::read_to_string(received).unwrap(), text);
    }

    #[rstest]
    fn a_tmux_failure_is_reported_with_its_message() {
        let err = Tmux::run(sh("echo 'unknown option -- w' >&2; exit 1"), "text").unwrap_err();
        assert!(
            matches!(&err, TmuxError::Failed { status, stderr }
                if status.code() == Some(1) && stderr == "unknown option -- w"),
            "{err:?}"
        );
    }

    #[rstest]
    fn a_missing_tmux_is_an_error() {
        let err = Tmux::run(Command::new("/nonexistent/tmux"), "text").unwrap_err();
        assert!(matches!(err, TmuxError::Run(_)), "{err:?}");
    }

    #[rstest]
    fn a_tmux_that_hangs_times_out() {
        let text = "x".repeat(1 << 20);
        let err = Tmux::run(sh("exec sleep 30"), &text).unwrap_err();
        assert!(matches!(err, TmuxError::TimedOut), "{err:?}");
    }
}
