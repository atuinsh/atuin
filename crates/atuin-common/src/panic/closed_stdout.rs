//! A quiet exit when the reader of stdout has gone away.

use std::panic::PanicHookInfo;

/// Ends the process quietly when `print!` panics because the reader of stdout has gone away, as in
/// `atuin doctor | head -1`.
#[derive(Debug, Clone, Copy)]
pub struct ExitOnClosedStdout;

impl ExitOnClosedStdout {
    /// What a shell reports for a program that `SIGPIPE` ended: 128 + 13.
    pub const EXIT_CODE: i32 = 141;

    /// How the message of the panic ends, after the description of the error.
    const BROKEN_PIPE: &[&str] = if cfg!(windows) {
        // `ERROR_BROKEN_PIPE` and `ERROR_NO_DATA`.
        &["(os error 109)", "(os error 232)"]
    } else {
        // `EPIPE`.
        &["(os error 32)"]
    };

    /// Install the panic hook that does this. Other panics go to the hook before it.
    ///
    /// Call this before anything else installs a hook. The hooks installed later, which restore the
    /// terminal, then run before the process exits.
    pub fn install() {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info: &PanicHookInfo<'_>| {
            if info.payload_as_str().is_some_and(Self::caused) {
                std::process::exit(Self::EXIT_CODE);
            }
            previous(info);
        }));
    }

    /// Whether a closed stdout caused the panic with this message.
    fn caused(message: &str) -> bool {
        message.starts_with("failed printing to stdout: ")
            && Self::BROKEN_PIPE.iter().any(|error| message.ends_with(error))
    }
}

#[cfg(test)]
mod tests {
    use std::process::Stdio;
    use std::time::Duration;

    use rstest::rstest;
    use tokio::io::{AsyncBufReadExt as _, BufReader};

    use super::*;

    #[rstest]
    #[cfg_attr(unix, case::closed("failed printing to stdout: Broken pipe (os error 32)", true))]
    #[cfg_attr(
        windows,
        case::closed("failed printing to stdout: The pipe is being closed. (os error 232)", true)
    )]
    #[case::disk_full("failed printing to stdout: No space left on device (os error 28)", false)]
    #[case::another_pipe("the daemon failed: Broken pipe (os error 32)", false)]
    #[case::another_panic("index out of bounds", false)]
    fn only_a_closed_stdout_is_quiet(#[case] message: &str, #[case] quiet: bool) {
        assert_eq!(ExitOnClosedStdout::caused(message), quiet);
    }

    const READY: &str = "ready for stdout to close";

    /// The child process of [`a_closed_stdout_ends_the_process_quietly`].
    #[rstest]
    #[ignore = "another test runs this in a child process"]
    fn prints_after_stdin_closes() {
        ExitOnClosedStdout::install();
        println!("{READY}");
        std::io::copy(&mut std::io::stdin(), &mut std::io::sink()).unwrap();
        println!("nobody reads this");
    }

    #[rstest]
    #[tokio::test]
    async fn a_closed_stdout_ends_the_process_quietly() {
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "panic::closed_stdout::tests::prints_after_stdin_closes"])
            .args(["--ignored", "--nocapture"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();

        let out = tokio::time::timeout(Duration::from_secs(30), async {
            while !stdout.next_line().await.unwrap().unwrap().contains(READY) {}
            drop(stdout);
            drop(stdin);
            child.wait_with_output().await.unwrap()
        })
        .await
        .unwrap();

        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(ExitOnClosedStdout::EXIT_CODE), "stderr: {stderr}");
        assert_eq!(stderr, "");
    }
}
