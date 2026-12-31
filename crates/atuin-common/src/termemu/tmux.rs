//! Control a [tmux](https://github.com/tmux/tmux) server from inside one of its panes.

use std::error::Error;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

use crate::env;
use crate::executable::resolve_in_path;
use crate::os::clipboard::Provider as ClipboardProvider;
use crate::os::process::exe;

/// The tmux server that this process is running in.
#[derive(Debug, Clone)]
pub struct Tmux {
    program: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum TmuxError {
    #[error("couldn't run tmux")]
    Run(#[from] io::Error),
    #[error("tmux didn't finish within {0:?}")]
    TimedOut(Duration),
    #[error("tmux failed with {status}: {stderr}")]
    Failed {
        status: ExitStatus,
        stderr: String,
    },
}

impl Tmux {
    /// Returns [`None`] outside tmux, or if the `tmux` program can't be found.
    #[must_use]
    pub fn find_active() -> Option<Self> {
        let server = env::var_nonempty("TMUX")?;
        // Prefer the server's program to the one in `$PATH`, which can be another version.
        let program = server
            .to_str()
            // The value is the socket's path, the server's process ID and the session's ID.
            .and_then(|server| server.rsplit(',').nth(1)?.parse().ok())
            .and_then(exe)
            // In a container that was given `$TMUX`, the ID can belong to any process.
            .filter(|program| {
                program.is_absolute() && program.file_stem() == Some(OsStr::new("tmux"))
            })
            .and_then(|program| Some(resolve_in_path(&program)?.into_owned()))
            .or_else(|| Some(resolve_in_path(Path::new("tmux"))?.into_owned()))?;

        Some(Self { program })
    }

    pub async fn load_buffer(&self, text: &str, timeout: Duration) -> Result<(), TmuxError> {
        // `-w` also sends the text to the terminal's clipboard.
        self.run(&["load-buffer", "-w", "-"], text, timeout).await.map(drop)
    }

    /// The features of the terminal that shows the current pane, separated by commas.
    ///
    /// For example, `256,RGB,title`.
    pub async fn client_features(&self, timeout: Duration) -> Result<String, TmuxError> {
        let features =
            self.run(&["display-message", "-p", "#{client_termfeatures}"], "", timeout).await?;
        Ok(String::from_utf8_lossy(&features).trim_end().to_owned())
    }

    async fn run(
        &self,
        args: &[&str],
        input: &str,
        timeout: Duration,
    ) -> Result<Vec<u8>, TmuxError> {
        let mut child = Command::new(&self.program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let write = async move {
            let _ = stdin.write_all(input.as_bytes()).await;
        };

        let ran = async { tokio::join!(write, child.wait_with_output()).1 };
        let output = tokio::time::timeout(timeout, ran)
            .await
            .map_err(|_| TmuxError::TimedOut(timeout))??;

        if output.status.success() {
            return Ok(output.stdout);
        }

        Err(TmuxError::Failed {
            status: output.status,
            stderr: String::from_utf8_lossy(&output.stderr).trim_end().to_owned(),
        })
    }
}

#[async_trait]
impl ClipboardProvider for Tmux {
    fn name(&self) -> &'static str {
        "tmux"
    }

    async fn copy(&mut self, text: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
        const TIMEOUT: Duration = Duration::from_secs(2);

        Ok(self.load_buffer(text, TIMEOUT).await?)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::Instant;

    use rstest::rstest;

    use super::*;
    use crate::env::MockEnv;
    use crate::test_utils::FakeProgram;

    const TIMEOUT: Duration = Duration::from_secs(2);

    /// Process 1 isn't tmux, so the program comes from `$PATH`.
    const SERVER: &str = "/tmp/tmux-501/default,1,0";

    impl From<&FakeProgram> for Tmux {
        fn from(fake: &FakeProgram) -> Self {
            Self {
                program: fake.path(),
            }
        }
    }

    #[rstest]
    #[case::inside(Some(SERVER), true)]
    #[case::without_a_process_id(Some("/tmp/tmux-501/default"), true)]
    #[case::outside(None, false)]
    #[case::empty_variable(Some(""), false)]
    fn an_active_server_sets_the_variable(#[case] variable: Option<&str>, #[case] expected: bool) {
        let fake = FakeProgram::new("tmux", "");
        let env = MockEnv::install();
        env.set("PATH", fake.dir());
        if let Some(variable) = variable {
            env.set("TMUX", variable);
        }
        let program = Tmux::find_active().map(|tmux| tmux.program);
        assert_eq!(program, expected.then(|| fake.path()));
    }

    #[rstest]
    fn without_the_program_there_is_no_active_server() {
        let env = MockEnv::install();
        env.set("PATH", "/nonexistent");
        env.set("TMUX", SERVER);
        assert!(Tmux::find_active().is_none());
    }

    #[rstest]
    #[case::plain("text")]
    #[case::multi_line("first\nsecond\n")]
    #[case::non_ascii("ünïcödé ✓")]
    #[tokio::test]
    async fn a_buffer_holds_the_text_intact(#[case] text: &str) {
        let dir = tempfile::tempdir().unwrap();
        let received = dir.path().join("received");
        let fake = FakeProgram::new("tmux", &format!("cat >'{}'", received.display()));
        Tmux::from(&fake).load_buffer(text, TIMEOUT).await.unwrap();
        assert_eq!(fake.args(), ["load-buffer", "-w", "-"]);
        assert_eq!(std::fs::read_to_string(received).unwrap(), text);
    }

    #[rstest]
    #[tokio::test]
    async fn a_failure_is_reported_with_its_message() {
        let fake = FakeProgram::new("tmux", "echo 'unknown option -- w' >&2; exit 1");
        let err = Tmux::from(&fake).load_buffer("text", TIMEOUT).await.unwrap_err();
        assert!(
            matches!(&err, TmuxError::Failed { status, stderr }
                if status.code() == Some(1) && stderr == "unknown option -- w"),
            "{err:?}"
        );
    }

    #[rstest]
    #[tokio::test]
    async fn a_missing_program_is_an_error() {
        let tmux = Tmux {
            program: "/nonexistent/tmux".into(),
        };
        let err = tmux.load_buffer("text", TIMEOUT).await.unwrap_err();
        assert!(matches!(err, TmuxError::Run(_)), "{err:?}");
    }

    #[rstest]
    #[case::features("printf '256,RGB,title \\n'", "256,RGB,title")]
    #[case::none("", "")]
    #[case::not_utf_8("printf 'RGB,\\377'", "RGB,\u{fffd}")]
    #[tokio::test]
    async fn client_features_are_what_tmux_prints(#[case] script: &str, #[case] expected: &str) {
        let fake = FakeProgram::new("tmux", script);
        let features = Tmux::from(&fake).client_features(TIMEOUT).await.unwrap();
        assert_eq!(features, expected);
        assert_eq!(fake.args(), ["display-message", "-p", "#{client_termfeatures}"]);
    }

    #[rstest]
    #[tokio::test]
    async fn a_tmux_that_hangs_is_killed_at_the_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let pid = dir.path().join("pid");
        let script = format!("echo $$ >'{}'; exec sleep 30", pid.display());
        let fake = FakeProgram::new("tmux", &script);

        let start = Instant::now();
        let err = Tmux::from(&fake).load_buffer(&"x".repeat(1 << 20), TIMEOUT).await.unwrap_err();
        let waited = start.elapsed();

        assert!(matches!(err, TmuxError::TimedOut(TIMEOUT)), "{err:?}");
        assert!((TIMEOUT..TIMEOUT * 2).contains(&waited), "{waited:?}");
        let pid = std::fs::read_to_string(pid).unwrap();
        let is_running = async || {
            let kill = Command::new("kill").args(["-0", pid.trim()]).output().await.unwrap();
            kill.status.success()
        };
        // Tokio reaps the killed process in the background.
        tokio::time::timeout(TIMEOUT, async {
            while is_running().await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("process {pid} is still running"));
    }
}
