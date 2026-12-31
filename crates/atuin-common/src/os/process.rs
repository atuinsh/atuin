use std::io;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::Duration;

#[cfg(windows)]
use windows_sys::Win32::System::Threading::{
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};

use crate::futures::Backoff;
#[cfg(unix)]
use crate::os::unix;
#[cfg(windows)]
use crate::os::windows;
use crate::path::AbsPathBuf;

/// Extension trait for [`Command`].
pub trait CommandExt {
    /// Make the child process not inherit any file descriptors or handles except the standard
    /// streams, like Python's `close_fds`.
    ///
    /// On Windows, the child process can't use redirected standard streams either.
    fn close_fds(&mut self) -> &mut Self;

    /// A command that runs this process's executable, even if an upgrade has replaced or deleted the
    /// file on Linux.
    fn current_exe() -> io::Result<Self>
    where
        Self: Sized;

    /// Run the command like [`Command::output`], and return an error if the command fails.
    fn checked_output(&mut self) -> Result<Output, CommandError>;
}

impl CommandExt for Command {
    fn close_fds(&mut self) -> &mut Self {
        #[cfg(unix)]
        {
            unix::process::close_fds(self)
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;

            self.inherit_handles(false)
        }
    }

    fn current_exe() -> io::Result<Self> {
        let exe = current_exe()?;
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;

            const SELF_EXE: &str = "/proc/self/exe";

            if std::fs::exists(SELF_EXE).unwrap_or(false) {
                let mut command = Self::new(SELF_EXE);
                // The process tree shows the child as `atuin`.
                command.arg0(exe);
                return Ok(command);
            }
        }
        Ok(Self::new(exe))
    }

    fn checked_output(&mut self) -> Result<Output, CommandError> {
        let output = self.output();
        let program = || self.get_program().to_string_lossy().into_owned();
        let output = output.map_err(|source| CommandError::Spawn {
            program: program(),
            source,
        })?;
        if output.status.success() {
            return Ok(output);
        }
        Err(CommandError::Failed {
            program: program(),
            output,
        })
    }
}

/// Errors returned by [`CommandExt::checked_output`].
#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    #[error("could not run `{program}`: {source}")]
    Spawn {
        program: String,
        source: io::Error,
    },
    #[error(
        "`{program}` failed ({}): {}",
        .output.status,
        String::from_utf8_lossy(&.output.stderr).trim(),
    )]
    Failed {
        program: String,
        output: Output,
    },
}

/// How often to check whether a process has exited while waiting out the graceful-shutdown period.
pub(crate) const EXIT_BACKOFF: Backoff = Backoff::Exponential {
    initial: Duration::from_millis(10),
    max: Duration::from_millis(200),
    factor: NonZeroU32::new(2).unwrap(),
};

/// The absolute path to the running executable.
///
/// On Linux, this works without `/proc`.
///
/// # Errors
///
/// If the OS can't say where the running executable is.
pub fn current_exe() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe();
    // Without `/proc`, std can't read `/proc/self/exe`. `AT_EXECFN` is the path the executable was
    // run from.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let exe = exe.or_else(|_| {
        use std::os::unix::ffi::OsStrExt as _;

        let execfn = std::ffi::OsStr::from_bytes(rustix::param::linux_execfn().to_bytes());
        std::io::Result::Ok(PathBuf::from(execfn))
    });
    let exe = exe?;
    // `AT_EXECFN` is relative if the executable was run by a relative path. A caller can hand the
    // path to a process with another working directory, so the path is made absolute here.
    if exe.is_absolute() {
        return Ok(exe);
    }
    AbsPathBuf::from_current_dir(exe).map(PathBuf::from)
}

/// The file name of the running executable, by which the user calls it. Returns `None` when the
/// OS can't say where the running executable is.
#[must_use]
pub fn current_exe_name() -> Option<String> {
    let exe = current_exe().ok()?;
    Some(exe.file_name()?.to_string_lossy().into_owned())
}

/// The path of the executable that a process is running.
///
/// Returns `None` when the process cannot be inspected.
#[must_use]
pub fn exe(pid: u32) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        unix::process::exe(unix::process::pid_from_u32(pid)?)
    }
    #[cfg(windows)]
    {
        windows::process::Handle::open(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?.exe().ok()
    }
}

/// The path of the executable that the parent of this process is running.
///
/// Returns `None` when the parent process cannot be inspected, or on non-Unix platforms.
#[must_use]
pub fn parent_exe() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        unix::process::parent_exe()
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// The IDs of a process and its ancestors, nearest first.
#[derive(Debug, Clone)]
pub struct Ancestors {
    next: Option<u32>,
    remaining: usize,
}

impl Ancestors {
    /// Ends the iteration if process IDs were reused in a way that makes a loop.
    const MAX: usize = 64;

    /// The ancestors of the process `pid`, starting with `pid` itself.
    #[must_use]
    pub const fn of(pid: u32) -> Self {
        Self {
            next: Some(pid),
            remaining: Self::MAX,
        }
    }

    fn parent(pid: u32) -> Option<u32> {
        let pid = sysinfo::Pid::from_u32(pid);
        let mut system = sysinfo::System::new().ok()?;
        system.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::Some(&[pid]),
            true,
            sysinfo::ProcessRefreshKind::nothing(),
        );
        system.process(pid)?.parent().map(sysinfo::Pid::as_u32)
    }
}

impl Iterator for Ancestors {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        self.remaining = self.remaining.checked_sub(1)?;
        let pid = self.next?;
        self.next = Self::parent(pid);
        Some(pid)
    }
}

/// Gracefully (and then forcefully) terminate the process.
///
/// TODO(taylordotfish): On Unix, if the process doesn't exist, this function returns [`Ok`], but on
/// Windows, it returns an error. This should be unified.
pub async fn force_terminate(pid: u32, timeout: Duration) -> Result<(), std::io::Error> {
    #[cfg(unix)]
    {
        let Some(pid) = unix::process::pid_from_u32(pid) else {
            // Return `Ok` if the PID doesn't fit in a pid_t, the same behavior as if the process
            // doesn't exist (`unix::process::force_terminate` handles `ESRCH` by returning `Ok`).
            return Ok(());
        };
        unix::process::force_terminate(pid, timeout).await
    }

    #[cfg(windows)]
    {
        windows::process::Handle::open(pid, PROCESS_TERMINATE | PROCESS_SYNCHRONIZE)?
            .force_stop(timeout)
            .await
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// The name of a test binary starts with the name of its crate.
    #[rstest]
    fn the_running_executable_has_a_name() {
        let name = current_exe_name().expect("the test binary has a path");
        assert!(name.starts_with("atuin_common"), "{name}");
    }

    #[rstest]
    fn a_process_has_an_executable() {
        let exe = exe(std::process::id()).expect("this process has an executable");
        assert_eq!(
            AbsPathBuf::canonicalize(exe).unwrap(),
            AbsPathBuf::canonicalize(current_exe().unwrap()).unwrap()
        );
    }

    #[cfg(unix)]
    #[rstest]
    fn ancestors_start_at_the_process_and_go_up() {
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let ancestors: Vec<_> = Ancestors::of(child.id()).collect();
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(ancestors[..2], [child.id(), std::process::id()]);
        assert!(ancestors.len() < Ancestors::MAX, "{ancestors:?}");
    }

    #[cfg(unix)]
    #[rstest]
    fn checked_output_returns_what_a_successful_command_printed() {
        let output = Command::new("sh").args(["-c", "echo out; echo err >&2"]).checked_output();
        let output = output.unwrap();
        assert_eq!((&*output.stdout, &*output.stderr), (&b"out\n"[..], &b"err\n"[..]));
    }

    #[cfg(unix)]
    #[rstest]
    #[case::failed("sh", "`sh` failed (exit status: 3): no luck")]
    #[case::missing(
        "/no/such/program",
        "could not run `/no/such/program`: No such file or directory (os error 2)"
    )]
    fn checked_output_says_why_a_command_failed(#[case] program: &str, #[case] expected: &str) {
        let error = Command::new(program).args(["-c", "echo no luck >&2; exit 3"]).checked_output();
        assert_eq!(error.unwrap_err().to_string(), expected);
    }

    #[cfg(unix)]
    #[rstest]
    fn parent_exe_returns_a_path_on_unix() {
        let parent = parent_exe().expect("the test runner process has an executable");
        assert!(!parent.as_os_str().is_empty());
    }
}
