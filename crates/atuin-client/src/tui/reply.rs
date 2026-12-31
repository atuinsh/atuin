//! Running `atuin` again in a floating pane, and getting its answer back.
//!
//! The `atuin` in the pane has a terminal of its own, so it answers through a file that the
//! [`Opener`] names in its environment. The file also tells the opener whether that `atuin` ever
//! started, which a multiplexer doesn't reliably say.
//!
//! The multiplexer's server starts that `atuin`, with the server's environment. The opener's
//! variables reach it through another file, because every user can read the arguments of a process,
//! and `ATUIN_QUERY` holds what the user has typed. See [`Opener::adopt_environment`].

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use atuin_common::env;
use atuin_common::os::process::{CommandExt as _, current_exe};
use atuin_common::termemu::floating_pane::{FloatingPane, PaneSize, RunError};
use serde::{Deserialize, Serialize};

/// The path of the file that the `atuin` in a floating pane answers in.
const REPLY_VAR: &str = "ATUIN_FLOATING_PANE";

/// The path of the file that holds the [`Environment`] of the opener.
const ENVIRONMENT_VAR: &str = "ATUIN_FLOATING_PANE_ENVIRONMENT";

/// The opener's variables that decide what Atuin does, such as `ATUIN_CONFIG_DIR`.
#[derive(Debug, Serialize, Deserialize)]
struct Environment(Vec<(OsString, OsString)>);

impl Environment {
    /// Where programs, and Atuin's own files, are.
    const LOCATIONS: [&str; 7] =
        ["HOME", "PATH", "PWD", "TMPDIR", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_RUNTIME_DIR"];

    fn current() -> Self {
        Self(std::env::vars_os().filter(|(name, _)| Self::holds(name)).collect())
    }

    fn holds(name: &OsStr) -> bool {
        let Some(name) = name.to_str() else {
            return false;
        };
        // Variables such as `ATUIN_PTY_PROXY_SOCKET` describe the opener's terminal, and the pane is
        // another one. `ATUIN_PTY_PROXY__ENABLED` is a setting.
        let is_terminal =
            name.starts_with("ATUIN_PTY_PROXY_") && !name.starts_with("ATUIN_PTY_PROXY__");
        Self::LOCATIONS.contains(&name) || (name.starts_with("ATUIN_") && !is_terminal)
    }

    fn set(&mut self, name: &str, value: impl Into<OsString>) {
        self.0.retain(|(other, _)| other != name);
        self.0.push((name.into(), value.into()));
    }

    fn read(path: &Path) -> io::Result<Self> {
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    }

    fn write(&self, path: &Path) -> io::Result<()> {
        std::fs::write(path, serde_json::to_vec(self)?)
    }

    /// Give `command` these variables, and remove the ones that only the multiplexer's server has.
    fn apply_to(self, command: &mut Command) {
        for (name, _) in Self::current().0 {
            command.env_remove(name);
        }
        command.envs(self.0);
    }
}

/// What the `atuin` in a floating pane has said so far.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Reply {
    Started,
    Answer(String),
    Failure(String),
}

impl Reply {
    /// Returns [`None`] if nothing was said.
    fn read(path: &Path) -> io::Result<Option<Self>> {
        match std::fs::read(path) {
            Ok(reply) => Ok(Some(serde_json::from_slice(&reply)?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn write(&self, path: &Path) -> io::Result<()> {
        std::fs::write(path, serde_json::to_vec(self)?)
    }
}

/// The `atuin` that runs this one in a floating pane, and waits for its answer.
#[derive(Debug)]
pub struct Opener {
    reply: PathBuf,
}

impl Opener {
    /// Run this process's `atuin` command again in `pane`, and wait for its answer.
    ///
    /// Returns [`None`] if the pane closed before `atuin` answered. For example, the user can close
    /// it with the multiplexer's own key.
    pub fn rerun(pane: &dyn FloatingPane, size: PaneSize) -> Result<Option<String>, RerunError> {
        // Only this user can read the directory.
        let dir = tempfile::Builder::new().prefix("atuin-pane").tempdir()?;
        let reply = dir.path().join("reply");
        let environment_path = dir.path().join("environment");

        // `PWD` keeps the symbolic links in the path, which the history's directories have too.
        let cwd = atuin_common::utils::get_current_dir();
        let mut environment = Environment::current();
        environment.set("PWD", &cwd);
        environment.set(REPLY_VAR, &reply);
        environment.write(&environment_path)?;

        let mut command = Command::new(current_exe()?);
        command
            .args(std::env::args_os().skip(1))
            .env(ENVIRONMENT_VAR, environment_path)
            .current_dir(cwd);

        let ran = pane.run_floating(&command, size);
        match Reply::read(&reply)? {
            None => Err(RerunError::NotStarted(ran.err())),
            Some(Reply::Started) => Ok(None),
            Some(Reply::Answer(answer)) => Ok(Some(answer)),
            Some(Reply::Failure(message)) => Err(RerunError::Failed(message)),
        }
    }

    /// Start this process again with its opener's environment, if it has just started in a floating
    /// pane that Atuin opened.
    ///
    /// Call this before anything reads the environment.
    pub fn adopt_environment() -> io::Result<()> {
        let Some(path) = env::var_nonempty(ENVIRONMENT_VAR) else {
            return Ok(());
        };
        let environment = Environment::read(Path::new(&path))?;
        // The opener deletes the file too, but only once the pane closes.
        let _ = std::fs::remove_file(path);

        let mut command = Command::current_exe()?;
        command.args(std::env::args_os().skip(1));
        environment.apply_to(&mut command);
        // Without this variable, the new process carries on past this function.
        command.env_remove(ENVIRONMENT_VAR);

        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;

            Err(command.exec())
        }
        #[cfg(not(unix))]
        {
            let status = command.status()?;
            std::process::exit(status.code().unwrap_or(1));
        }
    }

    /// Returns [`None`] if this process doesn't run in a floating pane that Atuin opened.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        env::var_nonempty(REPLY_VAR).map(|reply| Self {
            reply: reply.into(),
        })
    }

    /// Tell the opener that the pane works, so that it doesn't do the work itself instead.
    pub fn started(&self) -> io::Result<()> {
        Reply::Started.write(&self.reply)
    }

    pub fn answer(self, answer: String) -> io::Result<()> {
        Reply::Answer(answer).write(&self.reply)
    }

    /// Hand the opener an error to report, because the pane closes along with this process.
    pub fn fail(self, message: String) -> io::Result<()> {
        Reply::Failure(message).write(&self.reply)
    }
}

/// Errors returned by [`Opener::rerun`].
#[derive(Debug, thiserror::Error)]
pub enum RerunError {
    /// `atuin` never ran in the pane, so the caller can still do the work itself.
    #[error("the pane did not open: {}", .0.as_ref().map_or_else(
        || "the multiplexer gave no reason".to_owned(),
        ToString::to_string,
    ))]
    NotStarted(#[source] Option<RunError>),
    /// The `atuin` in the pane failed with this message.
    #[error("{0}")]
    Failed(String),
    #[error("could not exchange files with the floating pane: {0}")]
    Io(#[from] io::Error),
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::location("XDG_CONFIG_HOME", true)]
    #[case::setting("ATUIN_DAEMON__ENABLED", true)]
    #[case::setting_of_the_proxy("ATUIN_PTY_PROXY__ENABLED", true)]
    #[case::terminal_of_the_proxy("ATUIN_PTY_PROXY_SOCKET", false)]
    #[case::multiplexer("TMUX_PANE", false)]
    fn the_environment_leaves_out_the_terminal(#[case] name: &str, #[case] expected: bool) {
        assert_eq!(Environment::holds(OsStr::new(name)), expected);
    }
}
