//! Maintenance of the whole store: verify, purge, and compact.

use std::time::Duration;

use atuin_common::db;
use eyre::{Result, eyre};
use tracing::instrument;

use super::SqliteStore;
use super::skipped::RetryRows;

impl SqliteStore {
    /// Vacuums the record store database and checkpoints the WAL to reclaim disk space.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn compact(&self) -> Result<()> {
        // Vacuum writes the whole file through the WAL; checkpoint so the space is freed now,
        // not whenever the next checkpoint happens to run. A checkpoint blocked by a reader
        // reports `busy` in its result row rather than failing, so check it and retry briefly.
        db::query("vacuum").execute(self.sqlite.pool()).await?;

        for attempt in 0..10 {
            let busy: i64 = db::query_scalar("pragma wal_checkpoint(truncate)")
                .fetch_one(self.sqlite.pool())
                .await?;

            if busy == 0 {
                return Ok(());
            }

            debug!("wal checkpoint busy (attempt {attempt}); retrying");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        warn!(
            "could not checkpoint the wal after compacting; space is reclaimed on a later \
             checkpoint"
        );

        Ok(())
    }

    /// Verifies that the store holds zero `wrong_key` or `corrupt` skipped rows and zero
    /// unmigrated legacy payloads for tags that this build handles.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn verify(&self) -> Result<()> {
        let counts = self.skipped_counts().await?;
        if counts.wrong_key > 0 || counts.corrupt > 0 {
            return Err(eyre!(
                "store contains skipped records: wrong_key={}, corrupt={}",
                counts.wrong_key,
                counts.corrupt
            ));
        }

        let legacy = self.legacy_payload_count().await?;
        if legacy > 0 {
            return Err(eyre!("store contains {legacy} unmigrated legacy payload records"));
        }

        Ok(())
    }

    /// Retries `wrong_key` and `corrupt` skipped rows.
    ///
    /// The rows are deleted, and their series are recorded for retry, so that the next sync
    /// downloads their records again. Preserves `unknown_version` skipped rows and all decoded
    /// records.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn purge(&self) -> Result<()> {
        let mut tx = self.sqlite.pool().begin_with("BEGIN IMMEDIATE").await?;
        let _ = Self::retry_rows_in_tx(&mut tx, RetryRows::Unreadable).await?;
        tx.commit().await?;

        Ok(())
    }

    /// Compacts the store if zero unmigrated legacy payloads that this build handles remain and
    /// the store has free pages.
    ///
    /// Legacy migration passes call this method after they change rows, so that the pass that
    /// drains the last legacy payloads returns the space of the moved ciphertext. Failures are
    /// logged as warnings, because a store that isn't compacted still works.
    pub(crate) async fn compact_after_legacy_migration(&self) {
        let compact = match self.has_reclaimable_legacy_space().await {
            Ok(compact) => compact,
            Err(err) => {
                warn!(?err, "failed to check whether to compact the store after legacy migration");
                return;
            }
        };
        if !compact {
            return;
        }

        info!("compacting the record store after legacy migration");
        if let Err(err) = self.compact().await {
            warn!(?err, "failed to compact the store after legacy migration");
        }
    }

    async fn has_reclaimable_legacy_space(&self) -> Result<bool> {
        if self.is_read_only() || self.has_any_legacy_payloads().await? {
            return Ok(false);
        }

        let free_pages: i64 =
            db::query_scalar("pragma freelist_count").fetch_one(self.sqlite.pool()).await?;
        Ok(free_pages > 0)
    }
}
