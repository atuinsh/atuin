//! Temp-file frames (`t=t`) and the sweep of leftovers from dead processes (05-kitty.md §5.3,
//! §5.8).

use std::fs::File;
use std::io::{self, Write as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use rustix::fs::{Mode, OFlags};

use super::MediaName;
use crate::seed::base36;

/// The start of every temp-file name: kitty and Ghostty only delete `t=t` files whose name
/// contains `tty-graphics-protocol`.
const FILE_PREFIX: &str = "tty-graphics-protocol-awg-";
/// The start of every shared memory object's name in `/dev/shm`.
const SHM_PREFIX: &str = "awg-";

#[derive(Debug, thiserror::Error)]
pub enum TempFileError {
    #[error("failed to create {path}: {source}")]
    Create {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("failed to write {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

impl TempFileError {
    /// Whether the name was taken (`EEXIST`), so another name may work.
    #[must_use]
    pub fn name_taken(&self) -> bool {
        matches!(self, Self::Create { source, .. } if source.kind() == io::ErrorKind::AlreadyExists)
    }
}

/// Creates `base/name` holding `bytes`, refusing to follow a symlink (05-kitty.md §5.3).
///
/// # Errors
/// [`TempFileError`]; `EEXIST` and a planted symlink are `TempFileError::Create`.
pub fn create(base: &Path, name: &str, bytes: &[u8]) -> Result<MediaName, TempFileError> {
    let path = base.join(name);
    let fd = rustix::fs::open(
        &path,
        OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::WRONLY | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(|err| TempFileError::Create {
        path: path.clone(),
        source: err.into(),
    })?;
    // From here on a failure drops `created`, which removes the file.
    let created = MediaName::File(path.clone());
    File::from(fd).write_all(bytes).map_err(|source| TempFileError::Write { path, source })?;
    Ok(created)
}

/// Removes leftovers of dead processes of our uid (05-kitty.md §5.8): files named
/// `tty-graphics-protocol-awg-<pid>-*` in `base`, and `awg-<pid base36>-*` in `shm_dir`.
pub fn sweep(base: &Path, shm_dir: Option<&Path>) {
    sweep_dir(base, |name| pid_in(name, FILE_PREFIX, 10));
    if let Some(dir) = shm_dir {
        sweep_dir(dir, |name| pid_in(name, SHM_PREFIX, 36));
    }
}

/// The pid in `<prefix><pid>-...`, in `radix`.
fn pid_in(name: &str, prefix: &str, radix: u32) -> Option<u32> {
    let (pid, _) = name.strip_prefix(prefix)?.split_once('-')?;
    let parsed = u32::from_str_radix(pid, radix).ok()?;
    // A leading zero or upper-case digit is not a name we wrote.
    let canonical = match radix {
        36 => base36(u64::from(parsed)),
        _ => parsed.to_string(),
    };
    (canonical == pid).then_some(parsed)
}

fn sweep_dir(dir: &Path, pid_of: impl Fn(&str) -> Option<u32>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) => {
            tracing::debug!(?err, ?dir, "leftover sweep skipped a directory");
            return;
        }
    };
    let uid = rustix::process::getuid().as_raw();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                tracing::debug!(?err, ?dir, "leftover sweep skipped an entry");
                continue;
            }
        };
        let Some(pid) = entry.file_name().to_str().and_then(&pid_of) else {
            continue;
        };
        let path = entry.path();
        if !is_dead(pid) || !owned_by(&path, uid) {
            continue;
        }
        if let Err(err) = std::fs::remove_file(&path) {
            tracing::debug!(?err, ?path, "leftover sweep failed to remove a file");
        }
    }
}

/// Whether `pid` names no process: `kill(pid, 0)` gives `ESRCH`. Another user's live process
/// gives `EPERM`, which is alive.
fn is_dead(pid: u32) -> bool {
    let Some(pid) = i32::try_from(pid).ok().and_then(rustix::process::Pid::from_raw) else {
        return false;
    };
    rustix::process::test_kill_process(pid) == Err(rustix::io::Errno::SRCH)
}

fn owned_by(path: &Path, uid: u32) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => meta.uid() == uid,
        Err(err) => {
            tracing::debug!(?err, ?path, "leftover sweep failed to stat a file");
            false
        }
    }
}
