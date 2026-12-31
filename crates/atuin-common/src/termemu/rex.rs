//! Control a [Rex](https://www.superlogical.com/rex) server from inside one of its terminals.

use std::collections::BTreeMap;
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::process::Command;

use serde::Serialize;

use super::floating_pane::{FloatingPane, PaneCommand, PaneSize, RunError};
use crate::env;
use crate::os::process::CommandExt as _;
use crate::path::PathBufExt as _;
use crate::units::PercentOr;

/// Opens a floating layer. `rex run` opens only windows and splits, so this takes a script.
const SCRIPT: &str = include_str!("rex.lua");

/// The Rex server that this process is running in.
#[derive(Debug, Clone)]
pub struct Rex;

/// The arguments of [`SCRIPT`].
#[derive(Serialize)]
struct Args {
    /// The ID of this process's session, which is the process ID of the session's leader.
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<i32>,
    command: Vec<String>,
    env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<String>,
    width: PercentOr<NonZeroU16>,
    height: PercentOr<NonZeroU16>,
}

impl Rex {
    /// Returns [`None`] outside a Rex terminal.
    #[must_use]
    pub fn find_active() -> Option<Self> {
        env::var_nonempty("REX_BLOCK").map(|_| Self)
    }

    /// The `rex` that belongs to the terminal's server, which may not be in `PATH`.
    fn client() -> Command {
        let dir = env::var_nonempty("REX_BIN_DIR").map(PathBuf::from).unwrap_or_default();
        Command::new(dir.joined("rex"))
    }
}

impl FloatingPane for Rex {
    fn run_floating(&self, command: &Command, (width, height): PaneSize) -> Result<(), RunError> {
        let command = PaneCommand::try_from(command)?;
        #[cfg(unix)]
        let session = {
            let session = rustix::process::getsid(None).expect("this process has a session");
            Some(session.as_raw_nonzero().get())
        };
        #[cfg(not(unix))]
        let session = None;
        let args = Args {
            session,
            command: command.argv,
            env: command.env.into_iter().collect(),
            cwd: command.cwd,
            width,
            height,
        };
        let args = serde_json::to_string(&args).expect("strings and numbers serialize to JSON");
        // A program can outlive the server that its variables name, and `rex` would start another.
        Self::client()
            .args(["--autostart=false", "do", "-e", SCRIPT, "--args", &args])
            .checked_output()?;
        Ok(())
    }
}
