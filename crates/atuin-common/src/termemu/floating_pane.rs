//! Run a command in a pane that floats over a terminal's contents.

use std::fmt::Debug;
use std::num::NonZeroU16;
use std::process::Command;

use super::rex::Rex;
use super::tmux::Tmux;
use super::zellij::Zellij;
use crate::os::process::{Ancestors, CommandError};
use crate::units::PercentOr;

/// Opens panes that float over the terminal's contents.
pub trait FloatingPane: Debug {
    /// Run `command` in a floating pane, and wait for the pane to close. Nothing reaches this process's
    /// stdout or stderr.
    ///
    /// `Ok` says only that the multiplexer reported no error, because a multiplexer can decline to
    /// open a pane and still succeed.
    fn run_floating(&self, command: &Command, size: PaneSize) -> Result<(), RunError>;
}

impl dyn FloatingPane {
    /// The floating pane that can open over this process's terminal, if there is one.
    ///
    /// If multiplexers are nested, the innermost one opens the pane. It draws this terminal, but the
    /// variables of the outer ones can name a session that is showing elsewhere.
    #[must_use]
    pub fn detect() -> Option<Box<Self>> {
        // tmux and Zellij take the command's variables through `env`, which Windows doesn't have.
        if cfg!(unix) {
            for pid in Ancestors::of(std::process::id()) {
                if let Some(tmux) = Tmux::served_by(pid) {
                    return tmux.can_display_popup().then(|| Box::new(tmux) as _);
                }
                if let Some(zellij) = Zellij::served_by(pid) {
                    return Some(Box::new(zellij));
                }
            }
        }
        // Rex is a terminal, so the others run inside it.
        let rex = Rex::find_active()?;
        Some(Box::new(rex))
    }
}

/// Errors returned by [`FloatingPane::run_floating`].
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// The multiplexer's command-line client failed.
    #[error(transparent)]
    Client(#[from] CommandError),
    #[error("a floating pane's command must be valid Unicode")]
    NotUnicode,
}

/// The width and height of a floating pane, including its border, in cells or as a share of the
/// window.
pub type PaneSize = (PercentOr<NonZeroU16>, PercentOr<NonZeroU16>);

/// What a multiplexer needs to know of a [`Command`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PaneCommand {
    /// The program and its arguments.
    pub(super) argv: Vec<String>,
    /// The variables to set for the program.
    pub(super) env: Vec<(String, String)>,
    pub(super) cwd: Option<String>,
}

impl PaneCommand {
    /// The program and its arguments, behind an `env` that sets the variables. For a multiplexer
    /// that has no way to set them itself.
    pub(super) fn into_env_argv(self) -> impl Iterator<Item = String> {
        std::iter::once("/usr/bin/env".to_owned())
            .chain(self.env.into_iter().map(|(name, value)| format!("{name}={value}")))
            .chain(self.argv)
    }
}

impl TryFrom<&Command> for PaneCommand {
    type Error = RunError;

    fn try_from(command: &Command) -> Result<Self, Self::Error> {
        let text = |text: &std::ffi::OsStr| {
            text.to_str().map(ToOwned::to_owned).ok_or(RunError::NotUnicode)
        };
        Ok(Self {
            argv: std::iter::once(command.get_program())
                .chain(command.get_args())
                .map(text)
                .collect::<Result<_, _>>()?,
            env: command
                .get_envs()
                .filter_map(|(name, value)| Some((name, value?)))
                .map(|(name, value)| Ok((text(name)?, text(value)?)))
                .collect::<Result<_, RunError>>()?,
            cwd: command.get_current_dir().map(|dir| text(dir.as_os_str())).transpose()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::*;

    #[rstest]
    fn env_argv_sets_the_variables_before_the_program() {
        let mut command = Command::new("/bin/atuin");
        command.args(["search", "-i"]).env("ATUIN_QUERY", "it's \"q\"").env_remove("PATH");
        let argv: Vec<_> = PaneCommand::try_from(&command).unwrap().into_env_argv().collect();
        assert_eq!(argv, ["/usr/bin/env", "ATUIN_QUERY=it's \"q\"", "/bin/atuin", "search", "-i"]);
    }

    #[cfg(unix)]
    mod detect {
        use pretty_assertions::assert_eq;
        use rstest::rstest;

        use super::super::*;
        use crate::env::MockEnv;
        use crate::test_utils::FakeProgram;

        type Vars = &'static [(&'static str, &'static str)];

        /// `{pid}` stands for this process, which is the nearest of its own ancestors.
        const TMUX: Vars = &[("TMUX", "/tmp/tmux-501/default,{pid},0"), ("TMUX_PANE", "%0")];
        const TMUX_POPUP: Vars = &[("TMUX", "/tmp/tmux-501/default,{pid},0")];
        const TMUX_ELSEWHERE: Vars = &[("TMUX", "/tmp/tmux,4294967295,0"), ("TMUX_PANE", "%0")];
        const ZELLIJ: Vars = &[("ZELLIJ", "0")];
        const REX: Vars = &[("REX_BLOCK", "block:1")];
        const EMPTY: Vars = &[("TMUX", ""), ("TMUX_PANE", ""), ("ZELLIJ", ""), ("REX_BLOCK", "")];

        #[rstest]
        #[case::plain_terminal(&[], None)]
        #[case::tmux(&[TMUX], Some("Tmux"))]
        #[case::rex(&[REX], Some("Rex"))]
        #[case::tmux_in_zellij(&[TMUX, ZELLIJ], Some("Tmux"))]
        #[case::tmux_in_rex(&[TMUX, REX], Some("Tmux"))]
        #[case::tmux_elsewhere(&[TMUX_ELSEWHERE], None)]
        #[case::rex_with_tmux_elsewhere(&[TMUX_ELSEWHERE, REX], Some("Rex"))]
        #[case::in_a_tmux_popup(&[TMUX_POPUP], None)]
        #[case::in_a_tmux_popup_in_rex(&[TMUX_POPUP, REX], None)]
        #[case::empty_variables(&[EMPTY], None)]
        fn the_innermost_multiplexer_opens_the_pane(
            #[case] vars: &[Vars],
            #[case] expected: Option<&str>,
        ) {
            let tmux = FakeProgram::new("tmux", "");
            let env = MockEnv::install();
            env.set("PATH", tmux.dir());
            for &(name, value) in vars.iter().copied().flatten() {
                env.set(name, value.replace("{pid}", &std::process::id().to_string()));
            }
            let pane = <dyn FloatingPane>::detect().map(|pane| format!("{pane:?}"));
            let type_name = pane.as_deref().and_then(|pane| pane.split(' ').next());
            assert_eq!(type_name, expected);
        }
    }
}
