//! Control a [tmux](https://github.com/tmux/tmux) server from inside one of its panes.

use std::error::Error;
use std::ffi::OsStr;
use std::io;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

use super::floating_pane::{FloatingPane, PaneCommand, PaneSize, RunError};
use crate::env;
use crate::executable::resolve_in_path;
use crate::os::clipboard::Provider as ClipboardProvider;
use crate::os::process::{CommandError, CommandExt as _, exe};
use crate::units::PercentOr;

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

/// When a popup closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseBehavior {
    /// Close the popup when its command exits.
    OnExit,
    /// Close the popup when its command exits successfully. If the command fails, its output stays
    /// on the screen until the user closes the popup.
    OnSuccess,
    /// Leave the popup open until the user closes it.
    ByUser,
}

impl CloseBehavior {
    const fn flags(self) -> &'static [&'static str] {
        match self {
            Self::OnExit => &["-E"],
            Self::OnSuccess => &["-E", "-E"],
            Self::ByUser => &[],
        }
    }
}

impl Tmux {
    /// Returns [`None`] outside tmux, or if the `tmux` program can't be found.
    #[must_use]
    pub fn find_active() -> Option<Self> {
        let server = env::var_nonempty("TMUX")?;
        // Prefer the server's program to the one in `$PATH`, which can be another version.
        let program = server
            .to_str()
            .and_then(Self::server_pid)
            .and_then(exe)
            // In a container that was given `$TMUX`, the ID can belong to any process.
            .filter(|program| {
                program.is_absolute() && program.file_stem() == Some(OsStr::new("tmux"))
            })
            .and_then(|program| Some(resolve_in_path(&program)?.into_owned()))
            .or_else(|| Some(resolve_in_path(Path::new("tmux"))?.into_owned()))?;

        Some(Self { program })
    }

    /// The tmux server that this process is running in, if it's the process `pid`.
    #[must_use]
    pub fn served_by(pid: u32) -> Option<Self> {
        let server = env::var_nonempty("TMUX")?;
        if Self::server_pid(&server.to_string_lossy())? != pid {
            return None;
        }
        Self::find_active()
    }

    /// The process ID of the server in `$TMUX`, which holds the path of the server's socket, the
    /// process ID, and the ID of the session.
    fn server_pid(tmux: &str) -> Option<u32> {
        tmux.rsplit(',').nth(1)?.parse().ok()
    }

    /// Whether this process is running in a pane, rather than in a popup.
    #[must_use]
    pub fn is_in_pane(&self) -> bool {
        // tmux sets this in panes, and not in popups.
        env::var_nonempty("TMUX_PANE").is_some()
    }

    /// Whether a popup can open over this process.
    #[must_use]
    pub fn can_display_popup(&self) -> bool {
        // From inside a popup, `display-popup` succeeds without running its command.
        self.is_in_pane()
    }

    /// Run `command`, a program and its arguments, in a popup of the given width and height, in
    /// cells or as a share of the window. Wait for the popup to close.
    ///
    /// Requires tmux 3.2 or later. The server starts the command, so the command doesn't inherit
    /// this process's environment. A command that fails is an error.
    pub fn display_popup(
        &self,
        close: CloseBehavior,
        (width, height): (PercentOr<NonZeroU16>, PercentOr<NonZeroU16>),
        cwd: Option<&str>,
        command: impl IntoIterator<Item = String>,
    ) -> Result<(), CommandError> {
        let mut tmux = std::process::Command::new(&self.program);
        tmux.arg("display-popup").args(close.flags());
        tmux.args(["-w", &width.ceil_percent().to_string()]);
        tmux.args(["-h", &height.ceil_percent().to_string()]);
        if let Some(cwd) = cwd {
            tmux.args(["-d", &Self::escape_word(Self::escape_format(cwd))]);
        }
        tmux.arg("--").args(command.into_iter().map(Self::escape_word)).checked_output()?;
        Ok(())
    }

    /// Escape text for an option that tmux expands as a format, such as `#{session_name}`.
    fn escape_format(text: &str) -> String {
        text.replace('#', "##")
    }

    /// Escape an argument that ends in `;`, where tmux would start another tmux command.
    fn escape_word(mut word: String) -> String {
        if word.ends_with(';') {
            word.insert(word.len() - 1, '\\');
        }
        word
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

impl FloatingPane for Tmux {
    fn run_floating(
        &self,
        command: &std::process::Command,
        size: PaneSize,
    ) -> Result<(), RunError> {
        let mut command = PaneCommand::try_from(command)?;
        let cwd = command.cwd.take();
        self.display_popup(
            // Leaves the message of a command that crashed on the screen.
            CloseBehavior::OnSuccess,
            size,
            cwd.as_deref(),
            command.into_env_argv(),
        )?;
        Ok(())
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
    #[tokio::test]
    async fn a_buffer_holds_the_text_intact() {
        let text = "ünïcödé ✓\nsecond\n";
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
    #[case::features("printf '256,RGB,title \\n'", "256,RGB,title")]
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

    #[rstest]
    #[case::pane(Some("%0"), true)]
    #[case::popup(None, false)]
    fn popups_open_only_from_a_pane(#[case] pane: Option<&str>, #[case] expected: bool) {
        let fake = FakeProgram::new("tmux", "");
        let env = MockEnv::install();
        env.set("PATH", fake.dir());
        env.set("TMUX", format!("/tmp/tmux-501/default,{},0", std::process::id()));
        if let Some(pane) = pane {
            env.set("TMUX_PANE", pane);
        }
        let tmux = Tmux::served_by(std::process::id()).unwrap();
        assert_eq!(tmux.can_display_popup(), expected);
        // This test isn't called `tmux`, so the program comes from `$PATH`.
        assert_eq!(tmux.program, fake.path());
    }

    #[rstest]
    #[case::outside(None)]
    #[case::empty(Some(""))]
    #[case::not_an_ancestor(Some("/tmp/tmux-501/default,4294967295,0"))]
    fn a_server_that_did_not_start_this_process_is_not_active(#[case] tmux: Option<&str>) {
        let fake = FakeProgram::new("tmux", "");
        let env = MockEnv::install();
        env.set("PATH", fake.dir());
        if let Some(tmux) = tmux {
            env.set("TMUX", tmux);
        }
        assert!(Tmux::served_by(std::process::id()).is_none());
    }

    #[rstest]
    #[case::plain("/tmp/tmux-501/default,123,0", Some(123))]
    #[case::comma_in_the_socket("/tmp/a,b/default,123,0", Some(123))]
    #[case::only_a_socket("/tmp/tmux-501/default", None)]
    fn the_server_is_named_by_the_variable(#[case] tmux: &str, #[case] pid: Option<u32>) {
        assert_eq!(Tmux::server_pid(tmux), pid);
    }

    #[rstest]
    #[case::on_exit(CloseBehavior::OnExit, &["-E"])]
    #[case::on_success(CloseBehavior::OnSuccess, &["-E", "-E"])]
    #[case::by_user(CloseBehavior::ByUser, &[])]
    fn a_popup_opens_with_every_option(#[case] close: CloseBehavior, #[case] flags: &[&str]) {
        let fake = FakeProgram::new("tmux", "");
        let tmux = Tmux {
            program: fake.path(),
        };
        let size = ("12.5%".parse().unwrap(), "24".parse().unwrap());
        let command = ["echo", "-E", "a b;"].map(ToOwned::to_owned);
        tmux.display_popup(close, size, Some("/a #{b}"), command).unwrap();
        let expected = [&["display-popup"], flags, &[
            "-w", "13%", "-h", "24", "-d", "/a ##{b}", "--", "echo", "-E", r"a b\;",
        ]];
        assert_eq!(fake.args(), expected.concat());
    }

    #[rstest]
    #[case::plain("echo foo", "echo foo")]
    #[case::separator("echo foo;", r"echo foo\;")]
    #[case::escaped_separator(r"find . -exec ls {} \;", r"find . -exec ls {} \\;")]
    #[case::two_separators("a;;", r"a;\;")]
    #[case::separator_inside("a; b", "a; b")]
    #[case::only_a_separator(";", r"\;")]
    #[case::empty("", "")]
    fn a_word_never_ends_the_tmux_command(#[case] word: &str, #[case] expected: &str) {
        assert_eq!(Tmux::escape_word(word.to_owned()), expected);
    }
}
