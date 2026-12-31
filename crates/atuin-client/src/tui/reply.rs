//! Running `atuin` again in a floating pane, and getting its answer back.
//!
//! The `atuin` in the pane has a terminal of its own, so it answers through a file that the
//! [`Opener`] names in its environment. The file also tells the opener whether that `atuin` ever
//! started, which a multiplexer doesn't reliably say.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use atuin_common::env;
use atuin_common::os::process::current_exe;
use atuin_common::path::PathBufExt as _;
use atuin_common::termemu::floating_pane::{FloatingPane, PaneSize, RunError};
use serde::{Deserialize, Serialize};

/// The path of the file that the `atuin` in a floating pane answers in.
const REPLY_VAR: &str = "ATUIN_FLOATING_PANE";

/// The variables that a search reads and that belong to the shell rather than to the user's
/// configuration, which the multiplexer's server doesn't have.
const FORWARDED: [&str; 4] = ["PATH", "ATUIN_SESSION", "ATUIN_SHELL", "ATUIN_QUERY"];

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
        let dir = tempfile::Builder::new().prefix("atuin-pane").tempdir()?;
        let reply = dir.path().to_path_buf().joined("reply");

        let mut command = Command::new(current_exe()?);
        command.args(std::env::args_os().skip(1)).env(REPLY_VAR, &reply);
        for name in FORWARDED {
            if let Some(value) = env::var_os(name) {
                command.env(name, value);
            }
        }
        // `PWD` keeps the symbolic links in the path, which the history's directories have too.
        let cwd = atuin_common::utils::get_current_dir();
        command.current_dir(&cwd).env("PWD", cwd);

        let ran = pane.run_floating(&command, size);
        match Reply::read(&reply)? {
            None => Err(RerunError::NotStarted(ran.err())),
            Some(Reply::Started) => Ok(None),
            Some(Reply::Answer(answer)) => Ok(Some(answer)),
            Some(Reply::Failure(message)) => Err(RerunError::Failed(message)),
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
