//! Antigravity CLI: the conversation's transcript under `brain/`, which atuin reads but never
//! writes (see the `agy` module), so a copy here is neither caught up nor switched.
//!
//! **Liveness.** The CLI holds an exclusive `flock` on `presence/<conversation>.lock` in its data
//! directory for as long as it has the conversation open, however it was started.

use std::path::Path;

use super::liveness::flock_holder;
use super::{
    AppendOptions, AppendOutcome, Liveness, LocalTip, Processes, RehydrateMessage, ReplaceOutcome,
    SessionSync, SyncError, blocking_liveness,
};
use crate::harnesstools::agy::{Agy, home};
use crate::harnesstools::resume;
use crate::path::PathBufExt as _;

const UNSUPPORTED: SyncError =
    SyncError::Unsupported("Antigravity conversations can't be written here");

/// The directory under the data directory holding a lock per open conversation.
const PRESENCE_DIR: &str = "presence";

impl SessionSync for Agy {
    async fn local_tip(&self, _id: &str) -> Result<Option<LocalTip>, SyncError> {
        Err(UNSUPPORTED)
    }

    async fn is_live(&self, id: &str, _cwd: Option<&Path>) -> Liveness {
        let (home, id) = (home(), id.to_owned());
        blocking_liveness(move || liveness(&home, &id, &Processes::here())).await
    }

    async fn append(
        &self,
        _id: &str,
        _base: &LocalTip,
        _lines: &[RehydrateMessage],
        _options: &AppendOptions<'_>,
    ) -> Result<AppendOutcome, SyncError> {
        Err(UNSUPPORTED)
    }

    async fn replace(
        &self,
        _id: &str,
        _base: &LocalTip,
        _branch: &[RehydrateMessage],
        _options: &AppendOptions<'_>,
        _backups: &Path,
    ) -> Result<ReplaceOutcome, SyncError> {
        Err(UNSUPPORTED)
    }
}

/// Whether a CLI in the data directory `home` has conversation `id` open (see the module docs).
fn liveness(home: &Path, id: &str, procs: &Processes) -> Liveness {
    if !resume::is_plain_name(id) {
        return Liveness::NotLive;
    }
    let lock = home.join(PRESENCE_DIR).joined(format!("{id}.lock"));
    flock_holder(&lock, procs)
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use rstest::rstest;

    use super::*;

    #[rstest]
    fn a_held_presence_lock_is_a_writer() {
        let home = tempfile::tempdir().unwrap();
        let id = "8141ce0a-5f2f-4a67-8f3b-3247c78f09fb";
        let procs = Processes::Unavailable;
        assert_eq!(liveness(home.path(), id, &procs), Liveness::NotLive, "no lock file");

        let lock = home.path().join(PRESENCE_DIR).joined(format!("{id}.lock"));
        std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
        std::fs::write(&lock, "").unwrap();
        assert_eq!(liveness(home.path(), id, &procs), Liveness::NotLive, "held by nothing");

        let held = File::open(&lock).unwrap();
        held.lock().unwrap();
        assert_eq!(liveness(home.path(), id, &procs), Liveness::Live { pid: None });
        drop(held);
        assert_eq!(liveness(home.path(), id, &procs), Liveness::NotLive);
    }

    #[rstest]
    #[tokio::test]
    async fn a_copy_here_is_never_written() {
        let id = "8141ce0a-5f2f-4a67-8f3b-3247c78f09fb";
        assert!(matches!(Agy.local_tip(id).await, Err(SyncError::Unsupported(_))));
    }
}
