//! The sync engine handle.

mod worker;

use std::sync::Arc;

use atuin_client::legacy_migration::LegacyMigrationTask;
use tokio::task::JoinHandle;
use worker::Worker;

use crate::daemon::DaemonHandle;
use crate::history_journal::HistoryJournal;
use crate::search::SharedSearchIndex;

/// Owns the background sync task.
#[derive(Debug)]
pub struct SyncEngine {
    task: JoinHandle<()>,
}

impl SyncEngine {
    /// Spawns the background sync loop, which starts syncing once `migration` has ended.
    ///
    /// Sync uploads only migrated records. Before each sync, the loop migrates any legacy data
    /// that is still pending.
    #[must_use]
    pub fn spawn(
        migration: LegacyMigrationTask,
        handle: DaemonHandle,
        journal: Arc<HistoryJournal>,
        index: Arc<SharedSearchIndex>,
    ) -> Self {
        let worker = Worker::new(handle, journal, index);
        Self {
            task: tokio::spawn(worker.run_after(migration)),
        }
    }
}

impl Drop for SyncEngine {
    fn drop(&mut self) {
        self.task.abort();
    }
}
