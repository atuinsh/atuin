//! Starts the helper's process.

use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};

use futures::future::{self, BoxFuture};
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite, BufReader};
use tokio::process::ChildStderr;
use tracing::{debug, info};

use crate::desktop_capture::signing::{Signing, SigningError};

/// Maximum number of bytes read for one line of helper stderr before logging it as a chunk.
const MAX_STDERR_LINE_BYTES: usize = 16 * 1024;

/// A failure while preparing the helper executable before spawning it.
#[derive(Debug, thiserror::Error)]
pub enum PrepareError {
    #[error("could not sign the helper: {0}")]
    Signing(#[from] SigningError),
    /// The platform ties the Accessibility permission to a signed copy of the helper, and
    /// `atuin setup` hasn't created the certificate that signs the copy yet.
    #[error("`atuin setup` hasn't created the certificate that signs the helper")]
    NoCertificate,
}

/// Starts the helper's process.
pub trait Spawn: Send + Sync {
    /// Returns the program to start for the helper at `program`.
    fn prepare(&self, program: PathBuf) -> BoxFuture<'_, Result<PathBuf, PrepareError>> {
        Box::pin(future::ready(Ok(program)))
    }

    /// Starts `program` as the helper.
    fn spawn(&self, program: &Path) -> std::io::Result<HelperProcess>;
}

/// A running helper.
pub struct HelperProcess {
    pub stdin: Box<dyn AsyncWrite + Send + Unpin>,
    pub stdout: Box<dyn AsyncRead + Send + Unpin>,
    /// Resolves when the helper exits. Dropping the future kills the helper.
    pub exit: BoxFuture<'static, std::io::Result<ExitStatus>>,
}

/// Starts the helper as a child process, and logs what the helper writes to stderr.
pub struct HelperCommand {
    signing: Option<Signing>,
}

impl HelperCommand {
    /// Creates a spawner configured for the current platform.
    #[must_use]
    pub fn for_platform() -> Self {
        Self::new(Signing::for_platform())
    }

    /// Starts the helper through the signed copy that `signing` keeps, when `signing` is given.
    ///
    /// With `signing`, the helper starts only once a certificate exists. The shipped helper
    /// would add a row of its own to the system's list of programs that ask for the
    /// Accessibility permission, even though only the signed copy gets the permission.
    #[must_use]
    pub const fn new(signing: Option<Signing>) -> Self {
        Self { signing }
    }
}

impl Spawn for HelperCommand {
    fn prepare(&self, program: PathBuf) -> BoxFuture<'_, Result<PathBuf, PrepareError>> {
        match &self.signing {
            Some(signing) => Box::pin(async move {
                signing.signed_copy(&program).await?.ok_or(PrepareError::NoCertificate)
            }),
            None => Box::pin(future::ready(Ok(program))),
        }
    }

    fn spawn(&self, program: &Path) -> std::io::Result<HelperProcess> {
        let mut child = tokio::process::Command::new(program)
            .arg("capture")
            // The helper's log lines go into the daemon's log, which has colors of its own.
            .env("NO_COLOR", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let missing = || std::io::Error::other("the helper's pipes are missing");
        let stdin = child.stdin.take().ok_or_else(missing)?;
        let stdout = child.stdout.take().ok_or_else(missing)?;
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(forward_stderr(stderr));
        }
        Ok(HelperProcess {
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
            exit: Box::pin(async move { child.wait().await }),
        })
    }
}

/// Logs each line that the helper writes to stderr, bounding buffer growth when a line lacks a
/// trailing newline.
async fn forward_stderr(stderr: ChildStderr) {
    forward_stderr_lines(stderr, |chunk| {
        info!(target: "desktop_capture::helper", "{chunk}");
    })
    .await;
}

/// Reads newline-delimited chunks of at most [`MAX_STDERR_LINE_BYTES`] bytes from `stderr` and
/// passes each decoded chunk to `on_line`.
async fn forward_stderr_lines<R: AsyncRead + Unpin>(stderr: R, mut on_line: impl FnMut(&str)) {
    let mut stderr = BufReader::new(stderr);
    let mut line = Vec::new();
    loop {
        line.clear();
        match (&mut stderr).take(MAX_STDERR_LINE_BYTES as u64).read_until(b'\n', &mut line).await {
            Ok(0) => return,
            Ok(_) => {
                let text = line.strip_suffix(b"\n").unwrap_or(&line);
                let text = text.strip_suffix(b"\r").unwrap_or(text);
                let text = String::from_utf8_lossy(text);
                on_line(&text);
            }
            Err(err) => {
                debug!(?err, "stopped reading the helper's stderr");
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// With signing and without a certificate, the preparation refuses to start the helper.
    #[rstest]
    #[tokio::test]
    async fn prepare_needs_a_certificate_with_signing() {
        let dir = tempfile::tempdir().unwrap();
        let command = HelperCommand::new(Some(Signing::in_dir(dir.path().join("signing"))));

        let prepared = command.prepare(dir.path().join("helper")).await;

        assert!(matches!(prepared, Err(PrepareError::NoCertificate)), "{prepared:?}");
    }

    /// Without signing, the preparation starts the shipped helper.
    #[rstest]
    #[tokio::test]
    async fn prepare_without_signing_keeps_the_shipped_helper() {
        let shipped = PathBuf::from("/opt/atuin/helper");

        let prepared = HelperCommand::new(None).prepare(shipped.clone()).await.unwrap();

        assert_eq!(prepared, shipped);
    }

    #[rstest]
    #[tokio::test]
    async fn forward_stderr_splits_normal_lines_and_strips_line_endings() {
        let input = b"first line\nsecond line\r\nthird without newline";
        let mut logged = Vec::new();

        forward_stderr_lines(&input[..], |chunk| logged.push(chunk.to_owned())).await;

        assert_eq!(logged, ["first line", "second line", "third without newline"]);
    }

    #[rstest]
    #[tokio::test]
    async fn forward_stderr_bounds_oversized_lines_without_newlines() {
        let total = MAX_STDERR_LINE_BYTES * 2 + 123;
        let input = vec![b'x'; total];
        let mut logged = Vec::new();

        forward_stderr_lines(&input[..], |chunk| logged.push(chunk.to_owned())).await;

        assert_eq!(logged.len(), 3);
        assert!(logged.iter().all(|chunk| chunk.len() <= MAX_STDERR_LINE_BYTES));
        assert_eq!(logged.iter().map(String::len).sum::<usize>(), total);
    }
}
