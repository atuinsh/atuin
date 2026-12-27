//! Names of shared memory objects and temp files sent to the terminal (05-kitty.md §5.3).

#[cfg(unix)]
use std::io;
use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::outgoing::FrameNo;
use crate::seed::{base36, base36_fixed};

/// The name parts that make this process's names unique: pid and a 4-character nonce.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Names {
    pid: u32,
    nonce: String,
}

impl Names {
    /// `nonce` is `base36_fixed(seed, 4)`.
    #[must_use]
    pub fn new(pid: u32, seed: u64) -> Self {
        Self {
            pid,
            nonce: base36_fixed(seed, 4),
        }
    }

    /// `/awg-<pid base36>-<nonce>-<suffix>`: at most 25 bytes for a `u32` pid and frame number in
    /// base 36 (5 + 7 + 1 + 4 + 1 + 7), 27 with an `EEXIST` retry suffix `r<n>`; macOS allows 30.
    #[must_use]
    pub fn shm(&self, suffix: &str) -> String {
        format!("/awg-{}-{}-{suffix}", base36(u64::from(self.pid)), self.nonce)
    }

    /// `tty-graphics-protocol-awg-<pid decimal>-<nonce>-<suffix>` (a file name, no directory). The
    /// pid is decimal here and base 36 in `shm`, as `tempfile::sweep` expects (05-kitty.md §5.8).
    #[must_use]
    pub fn file(&self, suffix: &str) -> String {
        format!("tty-graphics-protocol-awg-{}-{}-{suffix}", self.pid, self.nonce)
    }

    /// The suffix for frame `frame`: its number in base 36.
    #[must_use]
    pub fn frame_suffix(frame: FrameNo) -> String {
        base36(u64::from(frame.0))
    }
}

/// A shared memory object or temp file we created and the terminal may not have read yet.
/// Dropping it unlinks it; `ENOENT` (the terminal already did) is the normal case.
#[derive(Debug, PartialEq, Eq)]
pub enum MediaName {
    SharedMemory(String),
    File(PathBuf),
}

impl MediaName {
    /// Whether the terminal has removed it (the `FileRead` fence, 08-pacing.md §8.4): `shm::open`
    /// read-only, or `symlink_metadata`, failing with `ENOENT`.
    ///
    /// # Errors
    /// Any other error from those calls.
    #[cfg(unix)]
    pub fn is_gone(&self) -> io::Result<bool> {
        let found = match self {
            Self::SharedMemory(name) => shm_exists(name),
            Self::File(path) => std::fs::symlink_metadata(path).map(|_| ()),
        };
        match found {
            Ok(()) => Ok(false),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(err) => Err(err),
        }
    }

    /// The bytes kitty gets as the payload: the name or the path, base64 (standard, padded).
    #[must_use]
    pub fn payload(&self) -> String {
        match self {
            Self::SharedMemory(name) => STANDARD.encode(name),
            Self::File(path) => STANDARD.encode(path.as_os_str().as_encoded_bytes()),
        }
    }
}

impl Drop for MediaName {
    fn drop(&mut self) {
        match self {
            #[cfg(unix)]
            Self::SharedMemory(name) => {
                let _ = rustix::shm::unlink(name.as_str());
            }
            #[cfg(not(unix))]
            Self::SharedMemory(_) => {}
            Self::File(path) => {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

#[cfg(unix)]
fn shm_exists(name: &str) -> io::Result<()> {
    let fd = rustix::shm::open(name, rustix::shm::OFlags::RDONLY, rustix::shm::Mode::empty())?;
    drop(fd);
    Ok(())
}
