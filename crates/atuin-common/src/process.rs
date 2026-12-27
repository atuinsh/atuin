//! Child processes.

use std::process::{Child, ExitStatus};
use std::time::{Duration, Instant};
use std::{io, thread};

/// How often [`wait_until`] checks whether the child has exited.
const POLL_INTERVAL: Duration = Duration::from_millis(2);

/// Waits for `child` to exit until `deadline`, and returns its exit status, or `None` if `child`
/// is still running at `deadline`.
///
/// A child that is still running at `deadline`, or that can't be waited for, is killed and
/// reaped.
///
/// # Errors
///
/// Returns the error that checking the child's status failed with.
pub fn wait_until(child: &mut Child, deadline: Instant) -> io::Result<Option<ExitStatus>> {
    let waited = loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(Some(status)),
            Ok(None) if Instant::now() < deadline => thread::sleep(POLL_INTERVAL),
            Ok(None) => break Ok(None),
            Err(err) => break Err(err),
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    waited
}

#[cfg(all(test, unix))]
mod tests {
    use std::process::Command;
    use std::time::{Duration, Instant};

    use rstest::rstest;

    use super::wait_until;

    #[rstest]
    fn a_child_that_exits_gives_its_status() {
        let mut child = Command::new("sh").args(["-c", "exit 3"]).spawn().expect("sh");
        let status = wait_until(&mut child, Instant::now() + Duration::from_secs(30));
        assert_eq!(status.expect("a status").and_then(|status| status.code()), Some(3));
    }

    /// A child that is still running at the deadline is killed and reaped.
    #[rstest]
    fn a_child_that_runs_on_is_killed_at_the_deadline() {
        let mut child = Command::new("sleep").arg("30").spawn().expect("sleep");
        let start = Instant::now();
        let status = wait_until(&mut child, start + Duration::from_millis(100));
        assert!(status.expect("no error").is_none());
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(child.try_wait().expect("a status").is_some(), "the child was reaped");
    }
}
