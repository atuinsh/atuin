//! Rebuilding live history from the stored history records.

use atuin_common::db;
use eyre::Result;
use tracing::instrument;

use super::HistoryStore;

impl HistoryStore {
    /// Rebuilds live history from the stored history records.
    ///
    /// Sensitive fields on deleted entries are blanked. A live entry without a record is kept,
    /// unless a record or a delete covers its id. For example, `history start` writes a pending
    /// entry without a record when the daemon isn't running.
    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id), err)]
    pub async fn rebuild(&self) -> Result<()> {
        let mut tx = self.store.sqlite().pool().begin_with("BEGIN IMMEDIATE").await?;
        blank_deleted_entries_in_tx(&mut tx).await?;
        delete_covered_unrecorded_entries_in_tx(&mut tx).await?;
        fill_live_pick_in_tx(&mut tx).await?;
        flip_changed_live_flags_in_tx(&mut tx).await?;
        tx.commit().await?;
        self.analyze().await;
        Ok(())
    }
}

/// Blanks the sensitive columns of each deleted entry that has a record.
async fn blank_deleted_entries_in_tx(tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    db::query(blank_history_entries_sql!(
        "record_id is not null
           and (deleted_at is not null
                or history_id in (select history_id from history_deletes))
           and (command != '' or cwd != '' or intent is not null or session != '')"
    ))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Deletes each entry without a record if a record or a delete covers the entry's id.
///
/// The rebuild keeps every other entry without a record, because the records can't derive such an
/// entry again.
async fn delete_covered_unrecorded_entries_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
) -> Result<()> {
    db::query(
        "delete from history_entries
         where record_id is null
           and (exists (select 1 from history_entries r
                        where r.history_id = history_entries.history_id
                          and r.record_id is not null)
                or exists (select 1 from history_deletes d
                           where d.history_id = history_entries.history_id))",
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Fills the temporary table `live_pick` with the entries that live history holds after the
/// rebuild.
///
/// The unique constraints of `live_pick` keep the first entry that claims each id and each
/// `(timestamp, cwd, command)`, so the order of the inserts settles ties. The entries without a
/// record claim first. The recorded entries follow, finished before pending and then oldest first.
async fn fill_live_pick_in_tx(tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    db::query("drop table if exists temp.live_pick").execute(&mut **tx).await?;
    db::query(
        "create temp table live_pick (
             history_id text primary key,
             timestamp integer not null,
             cwd text not null,
             command text not null,
             entry integer not null,
             unique (timestamp, cwd, command)
         )",
    )
    .execute(&mut **tx)
    .await?;
    db::query(
        "insert into temp.live_pick
         select history_id, timestamp, cwd, command, rowid
         from history_entries
         where record_id is null",
    )
    .execute(&mut **tx)
    .await?;
    db::query(
        "insert or ignore into temp.live_pick
         select e.history_id, e.timestamp, e.cwd, e.command, e.rowid
         from history_entries e
         where e.record_id is not null
           and e.deleted_at is null
           and not exists (select 1 from history_deletes d where d.history_id = e.history_id)
         order by (e.duration < 0), e.timestamp, e.record_id",
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Sets the `live` flag of each recorded entry to whether `live_pick` holds the entry, and drops
/// `live_pick`.
///
/// Writing a flag also updates the partial indexes of live history, so this step writes only the
/// flags that change. Shell hooks wait for the write lock, so the rebuild must hold the lock only
/// briefly.
async fn flip_changed_live_flags_in_tx(tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    db::query(
        "update history_entries set live = 0
         where record_id is not null and live = 1
           and rowid not in (select entry from temp.live_pick)",
    )
    .execute(&mut **tx)
    .await?;
    db::query(
        "update history_entries set live = 1
         where record_id is not null and live = 0
           and rowid in (select entry from temp.live_pick)",
    )
    .execute(&mut **tx)
    .await?;
    db::query("drop table temp.live_pick").execute(&mut **tx).await?;
    Ok(())
}
