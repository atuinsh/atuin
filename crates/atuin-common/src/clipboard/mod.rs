//! Copying text to the clipboard.
//!
//! [`copy`] puts text on the system clipboard, where the text stays after the process that copied
//! it exits. Over SSH, and wherever the system clipboard isn't available, [`copy`] asks the
//! terminal to copy the text with OSC 52 instead.
//!
//! On X11 and Wayland, the process that owns the clipboard has to serve every paste, so on Linux a
//! detached helper process (`atuin __internal persist-clipboard`) owns it in place of the caller.

#[cfg(target_os = "linux")]
mod helper;
mod osc52;

use std::io;

#[cfg(target_os = "linux")]
pub use helper::serve_from_stdio;

/// Error returned when [`copy`] can't put text on the clipboard.
#[derive(Debug, thiserror::Error)]
pub enum CopyError {
    #[cfg(target_os = "linux")]
    #[error("couldn't start the clipboard helper")]
    Spawn(#[source] io::Error),

    #[cfg(target_os = "linux")]
    #[error("the clipboard helper exited before copying")]
    HelperExited,

    /// The error message that the clipboard helper reported.
    #[cfg(target_os = "linux")]
    #[error("{0}")]
    Helper(String),

    #[cfg(target_os = "linux")]
    #[error("the clipboard helper answered {0:?}")]
    UnexpectedAnswer(String),

    #[cfg(target_os = "linux")]
    #[error(transparent)]
    Io(#[from] io::Error),

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[error(transparent)]
    System(#[from] arboard::Error),

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    #[error("this platform doesn't have a system clipboard")]
    Unsupported,

    #[error("couldn't write to the terminal")]
    Terminal(#[source] io::Error),
}

/// Put `text` on the clipboard, where it stays after this process exits.
///
/// Over SSH, the terminal copies the text to the clipboard of the machine that it's running on.
/// Terminals that don't support OSC 52 ignore the request, so success means only that the request
/// was sent. On Linux, copying to the system clipboard starts a helper process that runs an
/// internal `atuin` command; the current running process is assumed to be `atuin`.
pub fn copy(text: &str) -> Result<(), CopyError> {
    copy_with(text, copy_to_system, osc52::copy)
}

/// Put `text` on the system clipboard.
#[cfg(target_os = "linux")]
fn copy_to_system(text: &str) -> Result<(), CopyError> {
    helper::Helper::new()?.copy(text)
}

/// Put `text` on the system clipboard.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn copy_to_system(text: &str) -> Result<(), CopyError> {
    Ok(arboard::Clipboard::new()?.set_text(text)?)
}

/// Put `text` on the system clipboard.
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn copy_to_system(_: &str) -> Result<(), CopyError> {
    Err(CopyError::Unsupported)
}

/// Copy `text` with `system`, or with `terminal` over SSH or when `system` fails.
fn copy_with(
    text: &str,
    system: impl FnOnce(&str) -> Result<(), CopyError>,
    terminal: impl FnOnce(&str) -> io::Result<()>,
) -> Result<(), CopyError> {
    // Over SSH, the system clipboard belongs to the remote machine. With X11 forwarding, a helper
    // would also keep the SSH session open until another app takes the clipboard.
    if crate::env::var_os("SSH_CONNECTION").is_none() {
        match system(text) {
            Ok(()) => return Ok(()),
            Err(e) => tracing::debug!(%e, "copying to the system clipboard failed; using OSC 52"),
        }
    }
    terminal(text).map_err(CopyError::Terminal)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use rstest::rstest;

    use super::*;

    /// What [`copy_with`] did.
    struct Copied {
        /// The copiers that were called, in order.
        calls: Vec<&'static str>,
        result: Result<(), CopyError>,
    }

    #[derive(Clone, Copy)]
    enum Outcome {
        Works,
        Fails,
    }

    fn system_error() -> CopyError {
        CopyError::Terminal(io::Error::other("no system clipboard"))
    }

    fn copy_logged(ssh_connection: Option<&str>, system: Outcome, terminal: Outcome) -> Copied {
        let env = crate::env::MockEnv::install();
        if let Some(ssh_connection) = ssh_connection {
            env.set("SSH_CONNECTION", ssh_connection);
        }
        let calls = RefCell::new(Vec::new());
        let result = copy_with(
            "text",
            |text| {
                assert_eq!(text, "text");
                calls.borrow_mut().push("system");
                match system {
                    Outcome::Works => Ok(()),
                    Outcome::Fails => Err(system_error()),
                }
            },
            |text| {
                assert_eq!(text, "text");
                calls.borrow_mut().push("terminal");
                match terminal {
                    Outcome::Works => Ok(()),
                    Outcome::Fails => Err(io::Error::other("no terminal")),
                }
            },
        );
        Copied {
            calls: calls.into_inner(),
            result,
        }
    }

    const SSH: Option<&str> = Some("192.0.2.1 50000 192.0.2.2 22");

    #[rstest]
    fn locally_the_system_clipboard_is_used() {
        let copied = copy_logged(None, Outcome::Works, Outcome::Works);
        copied.result.unwrap();
        assert_eq!(copied.calls, ["system"]);
    }

    #[rstest]
    fn when_the_system_clipboard_fails_the_terminal_copies() {
        let copied = copy_logged(None, Outcome::Fails, Outcome::Works);
        copied.result.unwrap();
        assert_eq!(copied.calls, ["system", "terminal"]);
    }

    #[rstest]
    fn over_ssh_the_terminal_copies(#[values(Outcome::Works, Outcome::Fails)] system: Outcome) {
        let copied = copy_logged(SSH, system, Outcome::Works);
        copied.result.unwrap();
        assert_eq!(copied.calls, ["terminal"]);
    }

    #[rstest]
    #[case::locally(None)]
    #[case::over_ssh(SSH)]
    fn a_terminal_failure_is_an_error(#[case] ssh_connection: Option<&str>) {
        let err = copy_logged(ssh_connection, Outcome::Fails, Outcome::Fails).result.unwrap_err();
        assert!(
            matches!(&err, CopyError::Terminal(e) if e.to_string() == "no terminal"),
            "{err:?}"
        );
    }
}
