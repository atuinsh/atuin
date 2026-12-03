//! The records that a migration marked to reload, because an older build projected them under an
//! unknown harness.
//!
//! A replay never rewrites a row that it already has, so a harness that a newer build learns
//! can't reach the rows that an older build already projected. A migration marks the records of
//! those rows in `reload_records` instead of emptying the projection. A reprojection with capture
//! held off then forgets the sessions that hold the marked rows, and replays only the marked
//! records. The watermarks are left as they are.

use atuin_common::db::{self};
use atuin_domain::record::RecordId;
use uuid::Uuid;

use super::{AiSessionDatabase, DbError};

impl AiSessionDatabase {
    /// Whether any record is marked to reload.
    pub async fn has_records_to_reload(&self) -> Result<bool, DbError> {
        let found: bool = db::query_scalar("SELECT EXISTS (SELECT 1 FROM reload_records)")
            .fetch_one(self.db.pool())
            .await?;
        Ok(found)
    }

    /// The records that are marked to reload, in id order.
    pub async fn records_to_reload(&self) -> Result<Vec<RecordId>, DbError> {
        let ids: Vec<Vec<u8>> = db::query_scalar("SELECT id FROM reload_records ORDER BY id")
            .fetch_all(self.db.pool())
            .await?;
        // A mark that isn't a record id has nothing to replay, so it is passed over.
        Ok(ids.iter().filter_map(|id| Uuid::from_slice(id).ok()).map(RecordId).collect())
    }

    /// Delete every session that holds the row of a record marked to reload, and mark each row
    /// that the forget deletes.
    ///
    /// The marks stay until [`Self::reloaded`] clears them, so a reprojection after a crash will
    /// forget those sessions and replay their records again. The watermarks are left as they are,
    /// because the reload replays only the marked records. The forget is one invalidation, and
    /// bumps the [`Generation`](super::Generation).
    pub async fn forget_reloading(&self) -> Result<(), DbError> {
        self.write(Self::forget_reloading_in).await
    }

    /// Clear the marks of `ids`, once their records have been replayed.
    pub async fn reloaded(&self, ids: &[RecordId]) -> Result<(), DbError> {
        let mut tx = self.db.pool().begin_with("BEGIN IMMEDIATE").await?;
        for id in ids {
            db::query("DELETE FROM reload_records WHERE id = ?")
                .bind(id.0.as_bytes().as_slice())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
