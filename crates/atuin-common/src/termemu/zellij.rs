//! Control a [Zellij](https://github.com/zellij-org/zellij) session.
//!
//! [`Zellij`] runs `zellij action`, and needs Zellij 0.44.1 or later.

use std::ffi::OsStr;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::floating_pane::{FloatingPane, PaneCommand, PaneSize, RunError};
use crate::env;
use crate::executable::resolve_in_path;
use crate::os::process::{Ancestors, CommandError, CommandExt as _, exe};
use crate::units::PercentOr;

/// The Zellij session that this process is running in.
#[derive(Debug, Clone)]
pub struct Zellij {
    program: PathBuf,
}

/// When a pane closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseBehavior {
    /// Close the pane when its command exits.
    OnExit,
    /// Leave the pane open until the user closes it.
    ByUser,
}

/// How long opening a pane blocks. The user closing the pane always ends the wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockBehavior {
    /// Return once the pane is open.
    UntilOpen,
    /// Wait for the pane to close.
    UntilClosed,
    /// Wait for the command to exit.
    UntilExit,
    /// Wait for the command to exit successfully.
    UntilSuccess,
    /// Wait for the command to fail.
    UntilFailure,
}

impl CloseBehavior {
    const fn flag(self) -> Option<&'static str> {
        match self {
            Self::OnExit => Some("--close-on-exit"),
            Self::ByUser => None,
        }
    }
}

impl BlockBehavior {
    const fn flag(self) -> Option<&'static str> {
        match self {
            Self::UntilOpen => None,
            Self::UntilClosed => Some("--blocking"),
            Self::UntilExit => Some("--block-until-exit"),
            Self::UntilSuccess => Some("--block-until-exit-success"),
            Self::UntilFailure => Some("--block-until-exit-failure"),
        }
    }
}

impl Zellij {
    /// Returns [`None`] outside a Zellij pane, or if the `zellij` program can't be found.
    #[must_use]
    pub fn find_active() -> Option<Self> {
        Ancestors::of(std::process::id()).find_map(Self::served_by)
    }

    /// The Zellij session that this process is running in, if its server is the process `pid`.
    ///
    /// `pid` has to be this process or one of its ancestors.
    #[must_use]
    pub fn served_by(pid: u32) -> Option<Self> {
        env::var_nonempty("ZELLIJ")?;
        let server = exe(pid).filter(|exe| exe.file_stem() == Some(OsStr::new("zellij")))?;
        // Prefer the server's program to the one in `$PATH`, which can be another version that can't
        // talk to this session. An upgrade can have deleted the server's program.
        let program = resolve_in_path(&server).or_else(|| resolve_in_path(Path::new("zellij")))?;
        let program = program.into_owned();
        Some(Self { program })
    }

    /// Whether the current tab's floating panes are showing.
    pub fn are_floating_panes_visible(&self) -> Result<bool, CommandError> {
        match self.action("are-floating-panes-visible").checked_output() {
            Ok(_) => Ok(true),
            // Zellij 0.46 prints `false` to stderr, although its help says stdout.
            Err(CommandError::Failed { output, .. })
                if [&output.stdout, &output.stderr].iter().any(|s| s.trim_ascii() == b"false") =>
            {
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    /// Hide the current tab's floating panes, if they are showing.
    pub fn hide_floating_panes(&self) -> Result<(), CommandError> {
        /// The exit status if the panes were hidden already.
        const ALREADY_HIDDEN: i32 = 2;

        match self.action("hide-floating-panes").checked_output() {
            Ok(_) => Ok(()),
            Err(CommandError::Failed { output, .. })
                if output.status.code() == Some(ALREADY_HIDDEN) =>
            {
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// Run `command`, a program and its arguments, in a new floating pane of the given width and
    /// height, in cells or as a share of the tab.
    ///
    /// Zellij's server starts the command, so the command doesn't inherit this process's
    /// environment. With [`BlockBehavior::UntilExit`], a command that fails is an error.
    pub fn new_floating_pane(
        &self,
        name: &str,
        close: CloseBehavior,
        block: BlockBehavior,
        (width, height): (PercentOr<NonZeroU16>, PercentOr<NonZeroU16>),
        cwd: Option<&Path>,
        command: impl IntoIterator<Item = impl AsRef<OsStr>>,
    ) -> Result<(), CommandError> {
        let mut zellij = self.action("new-pane");
        zellij
            .arg("--floating")
            .arg(format!("--name={name}"))
            .args(close.flag())
            .args(block.flag());
        zellij.args(["--width", &width.ceil_percent().to_string()]);
        zellij.args(["--height", &height.ceil_percent().to_string()]);
        if let Some(cwd) = cwd {
            zellij.arg("--cwd").arg(cwd);
        }
        zellij.arg("--").args(command).checked_output()?;

        Ok(())
    }

    fn action(&self, name: &str) -> Command {
        let mut command = Command::new(&self.program);
        command.args(["action", name]);
        command
    }
}

impl FloatingPane for Zellij {
    fn run_floating(&self, command: &Command, size: PaneSize) -> Result<(), RunError> {
        let mut command = PaneCommand::try_from(command)?;
        let cwd = command.cwd.take();

        // Zellij shows and hides a tab's floating panes together. Opening one would leave the
        // others on the screen, and one of them focused, after it closed.
        let others_hidden = matches!(self.are_floating_panes_visible(), Ok(false));
        let ran = self.new_floating_pane(
            // An empty name replaces a title that would show the whole command, with the query.
            "",
            CloseBehavior::OnExit,
            BlockBehavior::UntilExit,
            size,
            cwd.as_deref().map(Path::new),
            command.into_env_argv(),
        );

        if others_hidden && let Err(error) = self.hide_floating_panes() {
            tracing::warn!(%error, "could not hide Zellij's floating panes again");
        }

        Ok(ran?)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::os::process::current_exe;
    use crate::path::AbsPathBuf;
    use crate::test_utils::FakeProgram;

    fn zellij(fake: &FakeProgram) -> Zellij {
        Zellij {
            program: fake.path(),
        }
    }

    /// Runs in a copy of the test binary, whose name decides whether it's a server.
    #[rstest]
    #[ignore = "`a_session_is_found_by_the_name_of_its_server` runs this"]
    fn prints_the_program_of_its_session() {
        let zellij = Zellij::served_by(std::process::id());
        println!("program: {:?}", zellij.map(|zellij| zellij.program));
    }

    #[rstest]
    #[case::in_a_pane("zellij", "0", true)]
    #[case::outside("zellij", "", false)]
    #[case::in_another_program("bash", "0", false)]
    fn a_session_is_found_by_the_name_of_its_server(
        #[case] name: &str,
        #[case] variable: &str,
        #[case] expected: bool,
    ) {
        let exe = current_exe().unwrap();
        // The system's temporary directory can be mounted `noexec`, as in CI.
        let dir = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
        let program = AbsPathBuf::canonicalize(dir.path()).unwrap().as_path().join(name);
        std::fs::copy(&exe, &program).unwrap();
        let output = Command::new(&program)
            .args(["--exact", "termemu::zellij::tests::prints_the_program_of_its_session"])
            .args(["--ignored", "--nocapture"])
            .env("ZELLIJ", variable)
            .checked_output()
            .unwrap();
        let output = String::from_utf8(output.stdout).unwrap();
        let expected = format!("program: {:?}\n", expected.then_some(program));
        assert!(output.contains(&expected), "{output}");
    }

    #[rstest]
    #[case::visible("echo true", Some(true))]
    #[case::hidden_as_zellij_0_46_says_it("echo false >&2; exit 2", Some(false))]
    #[case::hidden_as_the_help_says_it("echo false; exit 1", Some(false))]
    #[case::unknown_command("echo 'unrecognized subcommand' >&2; exit 2", None)]
    fn visibility_is_read_from_the_answer(#[case] script: &str, #[case] expected: Option<bool>) {
        let fake = FakeProgram::new("zellij", script);
        assert_eq!(zellij(&fake).are_floating_panes_visible().ok(), expected);
    }

    #[rstest]
    #[case::hidden("", true)]
    #[case::hidden_already("exit 2", true)]
    #[case::missing_tab("exit 1", false)]
    fn hiding_hidden_panes_succeeds(#[case] script: &str, #[case] expected: bool) {
        let fake = FakeProgram::new("zellij", script);
        assert_eq!(zellij(&fake).hide_floating_panes().is_ok(), expected);
    }

    #[rstest]
    fn a_pane_opens_with_every_option() {
        let fake = FakeProgram::new("zellij", "");
        let size = ("12.5%".parse().unwrap(), "24".parse().unwrap());
        let (close, block) = (CloseBehavior::OnExit, BlockBehavior::UntilExit);
        let cwd = Some(Path::new("/a dir"));
        let command = ["echo", "--name", "a b"];
        zellij(&fake).new_floating_pane("search", close, block, size, cwd, command).unwrap();
        assert_eq!(fake.args(), [
            "action",
            "new-pane",
            "--floating",
            "--name=search",
            "--close-on-exit",
            "--block-until-exit",
            "--width",
            "13%",
            "--height",
            "24",
            "--cwd",
            "/a dir",
            "--",
            "echo",
            "--name",
            "a b",
        ]);
    }

    #[rstest]
    fn a_pane_opens_with_only_what_it_needs() {
        let fake = FakeProgram::new("zellij", "");
        let size = ("80%".parse().unwrap(), "60%".parse().unwrap());
        let (close, block) = (CloseBehavior::ByUser, BlockBehavior::UntilOpen);
        zellij(&fake).new_floating_pane("", close, block, size, None, ["top"]).unwrap();
        assert_eq!(fake.args(), [
            "action",
            "new-pane",
            "--floating",
            "--name=",
            "--width",
            "80%",
            "--height",
            "60%",
            "--",
            "top",
        ]);
    }
}
