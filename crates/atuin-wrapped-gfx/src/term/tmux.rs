//! tmux: passthrough wrapping, and the tmux commands the probe runs (04-detection.md §4.6).

use std::process::ExitStatus;
use std::sync::Arc;
use std::time::Duration;
use std::{fmt, io};

/// How long a tmux command may take before its fact counts as unknown.
pub const DEADLINE: Duration = Duration::from_millis(500);

const ESC: u8 = 0x1b;
const OPEN: &[u8] = b"\x1bPtmux;";
const CLOSE: &[u8] = b"\x1b\\";

/// `ESC P tmux; <bytes with every ESC doubled> ESC \`.
#[must_use]
pub fn wrap(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(OPEN.len() + bytes.len() + CLOSE.len());
    out.extend_from_slice(OPEN);
    for &b in bytes {
        if b == ESC {
            out.push(ESC);
        }
        out.push(b);
    }
    out.extend_from_slice(CLOSE);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientSixel {
    Yes,
    No,
}

/// `#{window_active_clients}|#{client_termfeatures}`; each part `None` when empty or unparsable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PaneFacts {
    pub clients: Option<u16>,
    pub sixel: Option<ClientSixel>,
}

/// Parses the `display-message` output (one line, trailing newline allowed).
#[must_use]
pub fn parse_pane_facts(out: &str) -> PaneFacts {
    let line = out.strip_suffix('\n').unwrap_or(out);
    let Some((clients, features)) = line.split_once('|') else {
        return PaneFacts::default();
    };
    let sixel = (!features.is_empty()).then(|| {
        if features.split(',').any(|feature| feature == "sixel") {
            ClientSixel::Yes
        } else {
            ClientSixel::No
        }
    });
    PaneFacts {
        clients: clients.parse().ok(),
        sixel,
    }
}

/// The three tmux commands; `TmuxCommand` runs them, tests use a fake.
pub trait TmuxControl: fmt::Debug + Send + Sync {
    /// `tmux display-message -p -t <pane> '#{window_active_clients}|#{client_termfeatures}'`
    ///
    /// # Errors
    /// [`TmuxError`].
    fn pane_facts(&self, pane: &str) -> Result<PaneFacts, TmuxError>;
    /// `tmux show-options -pv -t <pane> allow-passthrough`; `None` when unset (empty output).
    ///
    /// # Errors
    /// [`TmuxError`].
    fn passthrough(&self, pane: &str) -> Result<Option<String>, TmuxError>;
    /// `tmux set-option -p -t <pane> allow-passthrough <value>`, or `set-option -p -u -t <pane>
    /// allow-passthrough` for `None`.
    ///
    /// # Errors
    /// [`TmuxError`].
    fn set_passthrough(&self, pane: &str, value: Option<&str>) -> Result<(), TmuxError>;
}

/// Puts our pane's `allow-passthrough` back when dropped (`TmuxPassthrough::EnableForPane`).
///
/// [`TmuxPassthrough::EnableForPane`]: super::TmuxPassthrough::EnableForPane
#[derive(Debug)]
pub struct PassthroughGuard {
    control: Arc<dyn TmuxControl>,
    pane: String,
    old: Option<String>,
}

impl PassthroughGuard {
    #[must_use]
    pub fn new(control: Arc<dyn TmuxControl>, pane: String, old: Option<String>) -> Self {
        Self { control, pane, old }
    }
}

impl Drop for PassthroughGuard {
    fn drop(&mut self) {
        if let Err(err) = self.control.set_passthrough(&self.pane, self.old.as_deref()) {
            tracing::debug!(?err, pane = self.pane, "failed to restore tmux allow-passthrough");
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TmuxError {
    #[error("failed to run tmux: {0}")]
    Spawn(#[source] io::Error),
    #[error("tmux did not finish within {0:?}")]
    Timeout(Duration),
    #[error("tmux exited with {0}")]
    Status(ExitStatus),
}

/// Runs `tmux` as a subprocess with a 500 ms deadline.
#[cfg(unix)]
#[derive(Debug, Clone)]
pub struct TmuxCommand {
    program: std::path::PathBuf,
}

#[cfg(unix)]
impl Default for TmuxCommand {
    fn default() -> Self {
        Self {
            program: "tmux".into(),
        }
    }
}

#[cfg(unix)]
impl TmuxCommand {
    /// Runs `tmux <args>` and returns its stdout, killing it at [`DEADLINE`].
    fn run(&self, args: &[&str]) -> Result<String, TmuxError> {
        use std::io::Read as _;
        use std::process::{Command, Stdio};
        use std::time::Instant;

        const POLL: Duration = Duration::from_millis(10);

        let mut child = Command::new(&self.program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(TmuxError::Spawn)?;
        let deadline = Instant::now().checked_add(DEADLINE);
        let status = loop {
            if let Some(status) = child.try_wait().map_err(TmuxError::Spawn)? {
                break status;
            }
            if deadline.is_none_or(|deadline| Instant::now() >= deadline) {
                // The child is abandoned either way; `wait` reaps it so no zombie stays.
                let _ = child.kill();
                let _ = child.wait();
                return Err(TmuxError::Timeout(DEADLINE));
            }
            std::thread::sleep(POLL);
        };
        if !status.success() {
            return Err(TmuxError::Status(status));
        }
        let mut out = Vec::new();
        if let Some(mut stdout) = child.stdout.take() {
            stdout.read_to_end(&mut out).map_err(TmuxError::Spawn)?;
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
}

#[cfg(unix)]
impl TmuxControl for TmuxCommand {
    fn pane_facts(&self, pane: &str) -> Result<PaneFacts, TmuxError> {
        let format = "#{window_active_clients}|#{client_termfeatures}";
        let out = self.run(&["display-message", "-p", "-t", pane, format])?;
        Ok(parse_pane_facts(&out))
    }

    fn passthrough(&self, pane: &str) -> Result<Option<String>, TmuxError> {
        let out = self.run(&["show-options", "-pv", "-t", pane, "allow-passthrough"])?;
        let value = out.trim_end_matches('\n');
        Ok((!value.is_empty()).then(|| value.to_owned()))
    }

    fn set_passthrough(&self, pane: &str, value: Option<&str>) -> Result<(), TmuxError> {
        let mut args = vec!["set-option", "-p"];
        if value.is_none() {
            args.push("-u");
        }
        args.extend(["-t", pane, "allow-passthrough"]);
        args.extend(value);
        self.run(&args).map(drop)
    }
}
