//! Bookkeeping for the encryption key: verified key ids and key changes.

use atuin_common::db;
use atuin_common::encryption::paseto_v4;
use eyre::Result;
use tracing::instrument;

use super::SqliteStore;
use super::skipped::RetryRows;
use crate::record::classify::SkipReason;

impl SqliteStore {
    /// Returns whether the remote's records have confirmed `key_id` as the account's key.
    ///
    /// A store that switches to another key is unverified until [`Self::mark_key_verified`]
    /// records the new key.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn is_key_verified(&self, key_id: &paseto_v4::PaserkV4KeyId) -> Result<bool> {
        let verified = db::query("select 1 from store_meta where id = 0 and verified_key_id = ?1")
            .bind(key_id.to_string())
            .fetch_optional(self.sqlite.pool())
            .await?
            .is_some();

        Ok(verified)
    }

    /// Records that the remote's records have confirmed `key_id` as the account's key.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn mark_key_verified(&self, key_id: &paseto_v4::PaserkV4KeyId) -> Result<()> {
        db::query("update store_meta set verified_key_id = ?1 where id = 0")
            .bind(key_id.to_string())
            .execute(self.sqlite.pool())
            .await?;

        Ok(())
    }

    async fn set_last_key_id_in_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        key_id: &str,
    ) -> Result<()> {
        db::query(
            "insert into store_meta (id, last_key_id) values (0, ?1) on conflict(id) do update \
             set last_key_id = excluded.last_key_id",
        )
        .bind(key_id)
        .execute(&mut **tx)
        .await?;

        Ok(())
    }

    /// Records the active `key_id` and clears `wrong_key` rows when `key_id` changes from a
    /// previously recorded key.
    ///
    /// Returns `Ok(0)` without writing when the stored key id already matches `key_id`.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn note_key_and_clear_wrong_key(
        &self,
        key_id: &paseto_v4::PaserkV4KeyId,
    ) -> Result<u64> {
        let current = key_id.to_string();
        let stored: Option<String> =
            db::query_scalar("select last_key_id from store_meta where id = 0")
                .fetch_optional(self.sqlite.pool())
                .await?
                .flatten();
        if stored.as_deref() == Some(current.as_str()) {
            return Ok(0);
        }

        let mut tx = self.sqlite.pool().begin_with("BEGIN IMMEDIATE").await?;

        let stored: Option<String> =
            db::query_scalar("select last_key_id from store_meta where id = 0")
                .fetch_optional(&mut *tx)
                .await?
                .flatten();

        let deleted = match stored.as_deref() {
            Some(existing) if existing == current => {
                tx.rollback().await?;
                return Ok(0);
            }
            None => 0,
            Some(_) => {
                Self::retry_rows_in_tx(&mut tx, RetryRows::Reason(SkipReason::WrongKey)).await?
            }
        };

        Self::set_last_key_id_in_tx(&mut tx, &current).await?;
        tx.commit().await?;

        Ok(deleted)
    }

    /// Records `key_id` as the active key and clears all `wrong_key` rows.
    ///
    /// Every series that had a `wrong_key` row deleted is queued for retry on the next sync. The
    /// key update and `wrong_key` clearing are applied atomically even when an earlier key was
    /// never recorded. This method returns the number of deleted rows.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn record_key_and_clear_wrong_key(
        &self,
        key_id: &paseto_v4::PaserkV4KeyId,
    ) -> Result<u64> {
        let current = key_id.to_string();
        let mut tx = self.sqlite.pool().begin_with("BEGIN IMMEDIATE").await?;
        let deleted =
            Self::retry_rows_in_tx(&mut tx, RetryRows::Reason(SkipReason::WrongKey)).await?;
        Self::set_last_key_id_in_tx(&mut tx, &current).await?;
        tx.commit().await?;

        Ok(deleted)
    }
}
