use std::fs::File;
use std::path::PathBuf;
use std::time::Duration;

use atuin_common::fs::lock::{LockError, LockMode, LockOptions};

/// The lock a client holds while it replaces or starts the service, issued by
/// [`Pidfile::startup_lock`](crate::service::pidfile::Pidfile::startup_lock).
#[derive(Debug)]
pub(super) struct StartupLock {
    path: PathBuf,
    timeout: Duration,
}

#[derive(Debug, thiserror::Error)]
#[error("failed to acquire daemon startup lock at {}: {lock}", .path.display())]
pub struct StartupLockError {
    path: PathBuf,
    lock: LockError,
}

impl StartupLockError {
    /// Whether another client holds the lock.
    pub(super) const fn is_contended(&self) -> bool {
        matches!(self.lock, LockError::WouldBlock)
    }
}

impl StartupLock {
    pub(super) const fn new(path: PathBuf, timeout: Duration) -> Self {
        Self { path, timeout }
    }

    const OPTIONS: LockOptions = LockOptions {
        create: true,
        mode: LockMode::Exclusive,
    };

    /// Wait for the lock, which is held until the returned file is dropped.
    pub(super) async fn acquire(&self) -> Result<File, StartupLockError> {
        Self::OPTIONS.wait(&self.path, self.timeout).await.map_err(|lock| self.error(lock))
    }

    /// Take the lock if no other client holds it. The lock is held until the returned file is
    /// dropped.
    pub(super) fn try_acquire(&self) -> Result<File, StartupLockError> {
        Self::OPTIONS.try_open(&self.path).map_err(|lock| self.error(lock))
    }

    fn error(&self, lock: LockError) -> StartupLockError {
        StartupLockError {
            path: self.path.clone(),
            lock,
        }
    }
}
