//! Migration of legacy history: encrypted store records and the legacy history database.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::str::FromStr;
use std::time::Duration;

use atuin_common::db;
use atuin_common::encryption::paseto_v4;
use atuin_common::path::{AbsPath, is_same_path_async};
use atuin_common::time::TimestampExt;
use atuin_domain::record::{CmdOrigin, RecordTag};
use eyre::{Result, bail};
use futures::TryStreamExt as _;
use jiff::Timestamp;
use tokio::sync::mpsc;
use tracing::instrument;

use super::codec::{
    HistoryRecord, SyncedHistoryEntry, SyncedHistoryEntryKind, decode_synced_history_record,
};
use super::rows::{
    ExistingHistoryIdRow, append_create, append_delete, apply_create_payload_in_tx,
    apply_delete_payload_in_tx,
};
use super::{APPEND_BATCH_SIZE, HistoryStore};
use crate::history::{AuthorKind, History, HistoryId, encode_history_ids_json};
use crate::legacy_migration::LegacyMigrationProgress;
use crate::packfile::record::{
    SyncedPackfileManifest, decode_synced_packfile_manifest, store_manifest_payload_in_tx,
};
use crate::record::classify::{DecryptionKey, SkipReason, SkippedRecord};
use crate::record::decode::map_parallel;
use crate::record::log::LegacyRowMigration;
use crate::record::sqlite_store::{
    LegacyDatabase, LegacyPageCursor, LegacyStoreRecord, SqliteStore,
};
use crate::settings::Settings;
use crate::sqlite_errors::{is_corrupt_sqlite_error, is_missing_file_error};

/// Number of legacy encrypted `store` rows decoded per migration page.
const MIGRATE_HISTORY_PAGE: i64 = 1000;

/// Busy timeout used when opening a legacy `history.db` for migration.
const LEGACY_DB_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Returns the path of the legacy `history.db` if the file exists and `store` hasn't imported the
/// file.
///
/// A user can point `db_path` at `records.db` or at `store.db`. Neither file is a legacy history
/// database, so the function returns `None` for those paths. The comparison covers both the raw
/// and the canonical paths.
pub async fn pending_legacy_history_db_path<'s>(
    settings: &'s Settings,
    store: &SqliteStore,
) -> Result<Option<&'s Path>> {
    let Some(legacy) = settings.db_path.file().map(AbsPath::as_path) else {
        return Ok(None);
    };
    if !tokio::fs::try_exists(legacy).await.unwrap_or(false)
        || store.legacy_database_imported(LegacyDatabase::History).await?
        || is_same_path_async(legacy, settings.store_path()).await
    {
        return Ok(None);
    }
    if let Some(records_db) = settings.record_store_path.file()
        && is_same_path_async(legacy, records_db).await
    {
        return Ok(None);
    }
    Ok(Some(legacy))
}

/// Counts of legacy records and database rows processed by [`HistoryStore::migrate_legacy_history`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HistoryMigrationStats {
    pub migrated_records: u64,
    pub skipped_records: u64,
    pub imported_legacy_rows: u64,
}

/// How far an import read a legacy `history.db` file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LegacyDbRead {
    /// The import read every row.
    Complete,
    /// SQLite reported corruption before the import read every row.
    Corrupt,
}

/// Result of importing a legacy `history.db` file into `store.db`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LegacyHistoryImport {
    imported: u64,
    read: LegacyDbRead,
}

/// Legacy history and packfile payload state found in `store.db`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyHistoryState {
    /// Neither `history` nor `packfile` rows carry legacy payloads.
    Clean,
    /// Only plaintext `packfile` rows carry legacy payloads.
    PackfilesOnly,
    /// At least one `history` row carries a legacy encrypted payload.
    EncryptedHistory,
}

enum LegacyMigrationEntry {
    History(SyncedHistoryEntry),
    Packfile(SyncedPackfileManifest),
    Skipped(SkippedRecord),
}

struct LegacyPageStats {
    migrated: u64,
    skipped: u64,
}

#[derive(Default)]
struct LegacyHistoryColumns {
    deleted_at: bool,
    author: bool,
    intent: bool,
    shell: bool,
    author_kind: bool,
}

impl LegacyHistoryColumns {
    fn select_sql(&self) -> String {
        let mut sql =
            String::from("SELECT id, timestamp, duration, exit, command, cwd, session, hostname, ");
        sql.push_str(if self.deleted_at {
            "deleted_at, "
        } else {
            "NULL, "
        });
        sql.push_str(if self.author {
            "author, "
        } else {
            "NULL, "
        });
        sql.push_str(if self.intent {
            "intent, "
        } else {
            "NULL, "
        });
        sql.push_str(if self.shell {
            "shell, "
        } else {
            "NULL, "
        });
        sql.push_str(if self.author_kind {
            "author_kind "
        } else {
            "NULL "
        });
        sql.push_str("FROM history ORDER BY timestamp ASC, id ASC");
        sql
    }
}

/// Opens a legacy SQLite file read-only, falling back to read-write only when SQLite reports that
/// an unrecovered WAL file blocks read-only access.
fn open_legacy_sqlite(path: &Path) -> std::result::Result<rusqlite::Connection, rusqlite::Error> {
    let read_only =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = rusqlite::Connection::open_with_flags(path, read_only)?;
    conn.busy_timeout(LEGACY_DB_BUSY_TIMEOUT)?;
    match conn.query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |_| Ok(())) {
        Ok(()) | Err(rusqlite::Error::QueryReturnedNoRows) => Ok(conn),
        Err(err) if err.sqlite_error_code() == Some(rusqlite::ErrorCode::ReadOnly) => {
            drop(conn);
            let read_write = rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
            let recovered = rusqlite::Connection::open_with_flags(path, read_write)?;
            recovered.busy_timeout(LEGACY_DB_BUSY_TIMEOUT)?;
            Ok(recovered)
        }
        Err(err) => Err(err),
    }
}

fn probe_legacy_history_columns(
    conn: &rusqlite::Connection,
) -> std::result::Result<LegacyHistoryColumns, rusqlite::Error> {
    let mut columns = LegacyHistoryColumns::default();
    let mut stmt = conn.prepare("PRAGMA table_info(history)")?;
    let mut cols = stmt.query([])?;
    while let Some(row) = cols.next()? {
        match row.get_ref(1)?.as_str()? {
            "deleted_at" => columns.deleted_at = true,
            "author" => columns.author = true,
            "intent" => columns.intent = true,
            "shell" => columns.shell = true,
            "author_kind" => columns.author_kind = true,
            _ => {}
        }
    }
    Ok(columns)
}

fn decode_legacy_history_row(
    row: &rusqlite::Row<'_>,
) -> std::result::Result<Option<HistoryRecord>, rusqlite::Error> {
    let id_str = row.get_ref(0)?.as_str()?;
    let Ok(id) = HistoryId::from_str(id_str) else {
        warn!(id = id_str, "skipping legacy history row with malformed id");
        return Ok(None);
    };

    let deleted_at: Option<i64> = row.get(8)?;
    if deleted_at.is_some() {
        return Ok(Some(HistoryRecord::Delete(id)));
    }

    let timestamp: i64 = row.get(1)?;
    let duration: i64 = row.get(2)?;
    let exit: i64 = row.get(3)?;
    let command: String = row.get(4)?;
    let cwd: String = row.get(5)?;
    let session: String = row.get(6)?;
    let hostname: String = row.get(7)?;
    let author: Option<String> = row.get(9)?;
    let author = author.filter(|value| !value.trim().is_empty()).unwrap_or_else(|| {
        CmdOrigin::try_from(hostname.as_str())
            .map_or_else(|_| hostname.clone(), |origin| origin.user().to_string())
    });
    let intent: Option<String> = row.get(10)?;
    let intent = intent.filter(|value| !value.trim().is_empty());
    let shell: Option<String> = row.get(11)?;
    let author_kind: Option<i64> = row.get(12)?;
    let author_kind =
        author_kind.and_then(|kind| u8::try_from(kind).ok()).and_then(AuthorKind::from_repr);

    Ok(Some(HistoryRecord::Create(
        History::from_db()
            .id(id)
            .timestamp(Timestamp::from_unix_nanos_i64(timestamp))
            .duration(duration)
            .exit(exit)
            .command(command)
            .cwd(cwd)
            .session(session)
            .hostname(hostname)
            .author(author)
            .intent(intent)
            .deleted_at(None)
            .shell(shell)
            .author_kind(author_kind)
            .build()
            .into(),
    )))
}

fn read_legacy_history_batches(
    legacy_path: &Path,
    sender: &mpsc::Sender<Vec<HistoryRecord>>,
) -> std::result::Result<(), rusqlite::Error> {
    let conn = open_legacy_sqlite(legacy_path)?;

    let has_table: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'history')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(());
    }

    let columns = probe_legacy_history_columns(&conn)?;
    let sql = columns.select_sql();
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let mut batch = Vec::with_capacity(APPEND_BATCH_SIZE);

    while let Some(row) = rows.next()? {
        let Some(record) = decode_legacy_history_row(row)? else {
            continue;
        };

        batch.push(record);
        if batch.len() >= APPEND_BATCH_SIZE {
            let next_batch = std::mem::replace(&mut batch, Vec::with_capacity(APPEND_BATCH_SIZE));
            if sender.blocking_send(next_batch).is_err() {
                return Ok(());
            }
        }
    }

    if !batch.is_empty() {
        let _ = sender.blocking_send(batch);
    }

    Ok(())
}

impl HistoryStore {
    /// Inspects `store` for legacy `history` and `packfile` payloads that still need migration.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn legacy_state(store: &SqliteStore) -> Result<LegacyHistoryState> {
        if store.has_legacy_payload_in_tag(&RecordTag::History).await? {
            Ok(LegacyHistoryState::EncryptedHistory)
        } else if store.has_legacy_payload_in_tag(&RecordTag::Packfile).await? {
            Ok(LegacyHistoryState::PackfilesOnly)
        } else {
            Ok(LegacyHistoryState::Clean)
        }
    }

    /// Returns whether the store contains legacy `history` or `packfile` rows that still hold
    /// payload bytes.
    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id), err)]
    pub async fn has_legacy_encrypted_history_or_packfiles(&self) -> Result<bool> {
        Ok(Self::legacy_state(&self.store).await? != LegacyHistoryState::Clean)
    }

    /// Migrates legacy encrypted history rows, legacy packfile manifests, and an optional legacy
    /// `history.db` file into `store.db`.
    ///
    /// Returns an error if legacy encrypted history rows exist and `key` is `None`.
    ///
    /// Imports the rows of `legacy_history_db` that never synced, if the file exists. The store
    /// then records the import, so that later migrations skip the file. A file that is gone when
    /// the import opens it counts as imported. For example, another process can import the file
    /// and move it into `legacy/` after this function found the file.
    ///
    /// Each page of legacy records advances `progress`.
    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id), err)]
    pub async fn migrate_legacy_history(
        &self,
        key: Option<&paseto_v4::Key>,
        legacy_history_db: Option<&Path>,
        progress: Option<&LegacyMigrationProgress>,
    ) -> Result<HistoryMigrationStats> {
        let mut stats = HistoryMigrationStats::default();

        let has_legacy_history = self.store.has_legacy_payload_in_tag(&RecordTag::History).await?;
        let has_legacy_packfile =
            self.store.has_legacy_payload_in_tag(&RecordTag::Packfile).await?;

        if has_legacy_history && key.is_none() {
            bail!("encryption key is required to migrate legacy encrypted history records");
        }

        if has_legacy_history || has_legacy_packfile {
            let key = key.cloned().map(DecryptionKey::new);
            let mut cursor = None;
            loop {
                let page = self
                    .store
                    .fetch_legacy_history_or_packfile_page(cursor.as_ref(), MIGRATE_HISTORY_PAGE)
                    .await?;
                let Some(next_cursor) = LegacyPageCursor::after_page(&page) else {
                    break;
                };
                cursor = Some(next_cursor);

                if key.is_none()
                    && page.iter().any(|row| {
                        matches!(
                            row,
                            LegacyStoreRecord::Encrypted(record)
                                if record.tag != RecordTag::Packfile
                        )
                    })
                {
                    bail!("encryption key is required to migrate legacy encrypted history records");
                }

                let key_owned = key.clone();
                let decoded = map_parallel(page, move |legacy_row| match legacy_row {
                    LegacyStoreRecord::Encrypted(record) if record.tag == RecordTag::Packfile => {
                        LegacyMigrationEntry::Packfile(decode_synced_packfile_manifest(record))
                    }
                    LegacyStoreRecord::Encrypted(record) => {
                        let active_key = key_owned
                            .as_ref()
                            .expect("key presence was checked for non-packfile rows");
                        LegacyMigrationEntry::History(decode_synced_history_record(
                            record, active_key,
                        ))
                    }
                    LegacyStoreRecord::Malformed(meta) => LegacyMigrationEntry::Skipped(
                        SkippedRecord::from_meta(meta, SkipReason::Corrupt),
                    ),
                })
                .await;

                let page_stats = self.apply_legacy_migration_page(&decoded).await?;
                stats.migrated_records += page_stats.migrated;
                stats.skipped_records += page_stats.skipped;
                if let Some(progress) = progress {
                    progress.advance(decoded.len() as u64);
                }
            }
        }

        if let Some(legacy_path) = legacy_history_db
            && tokio::fs::try_exists(legacy_path).await?
        {
            let import = self.import_legacy_history_db(legacy_path).await?;
            stats.imported_legacy_rows = import.imported;
            if import.read == LegacyDbRead::Corrupt {
                warn!(
                    path = %legacy_path.display(),
                    "the legacy history database is corrupt, so its import stopped early; the \
                     database will be kept in the legacy/ folder beside it for manual recovery"
                );
            }
            self.store.mark_legacy_database_imported(LegacyDatabase::History).await?;
        }

        if stats.migrated_records > 0 || stats.imported_legacy_rows > 0 {
            self.analyze().await;
        }

        if stats.migrated_records > 0 || stats.skipped_records > 0 {
            self.store.compact_after_legacy_migration().await;
        }

        Ok(stats)
    }

    async fn apply_legacy_migration_page(
        &self,
        entries: &[LegacyMigrationEntry],
    ) -> Result<LegacyPageStats> {
        let mut tx = self.store.begin_log_tx().await?;
        let mut stats = LegacyPageStats {
            migrated: 0,
            skipped: 0,
        };

        for entry in entries {
            match entry {
                LegacyMigrationEntry::History(SyncedHistoryEntry(
                    SyncedHistoryEntryKind::Create { meta, history },
                )) => {
                    if tx.clear_legacy_payload(meta.id).await? == LegacyRowMigration::Migrated {
                        let _ = apply_create_payload_in_tx(tx.payloads(), meta.id, history).await?;
                        stats.migrated += 1;
                    }
                }
                LegacyMigrationEntry::History(SyncedHistoryEntry(
                    SyncedHistoryEntryKind::Delete { meta, history_id },
                )) => {
                    if tx.clear_legacy_payload(meta.id).await? == LegacyRowMigration::Migrated {
                        let _ =
                            apply_delete_payload_in_tx(tx.payloads(), meta.id, *history_id).await?;
                        stats.migrated += 1;
                    }
                }
                LegacyMigrationEntry::Packfile(SyncedPackfileManifest::Decoded {
                    meta,
                    manifest,
                }) => {
                    if tx.clear_legacy_payload(meta.id).await? == LegacyRowMigration::Migrated {
                        store_manifest_payload_in_tx(tx.payloads(), meta.id, manifest).await?;
                        stats.migrated += 1;
                    }
                }
                LegacyMigrationEntry::History(SyncedHistoryEntry(
                    SyncedHistoryEntryKind::Skipped(skipped),
                ))
                | LegacyMigrationEntry::Packfile(SyncedPackfileManifest::Skipped(skipped))
                | LegacyMigrationEntry::Skipped(skipped) => {
                    if tx.skip_legacy_payload(skipped.id, skipped.reason).await?
                        == LegacyRowMigration::Migrated
                    {
                        stats.skipped += 1;
                    }
                }
            }
        }

        tx.commit().await?;
        Ok(stats)
    }

    /// Imports the rows of the legacy `history.db` at `legacy_path` that `store.db` lacks.
    ///
    /// Keeps the rows that were imported before SQLite reported corruption, and reports the
    /// corruption in [`LegacyHistoryImport::read`]. A file that doesn't exist reads as complete
    /// and empty.
    async fn import_legacy_history_db(&self, legacy_path: &Path) -> Result<LegacyHistoryImport> {
        let path: PathBuf = legacy_path.to_path_buf();
        let (sender, mut receiver) = mpsc::channel::<Vec<HistoryRecord>>(2);

        let reader_handle =
            tokio::task::spawn_blocking(move || {
                match read_legacy_history_batches(&path, &sender) {
                    Ok(()) => Ok(LegacyDbRead::Complete),
                    Err(err) if is_missing_file_error(&err, &path) => {
                        debug!(
                            path = %path.display(),
                            "the legacy history database is gone, so the import counts the \
                             database as imported"
                        );
                        Ok(LegacyDbRead::Complete)
                    }
                    Err(err) if is_corrupt_sqlite_error(&err) => {
                        warn!(
                            ?err,
                            path = %path.display(),
                            "stopped reading corrupt legacy history database during migration"
                        );
                        Ok(LegacyDbRead::Corrupt)
                    }
                    Err(err) => Err(err),
                }
            });

        let mut imported = 0u64;
        let mut write_err = None;
        let mut json_buf = String::new();

        while let Some(batch) = receiver.recv().await {
            match self.import_legacy_history_batch(batch, &mut json_buf).await {
                Ok(count) => imported += count,
                Err(err) => {
                    write_err = Some(err);
                    break;
                }
            }
        }

        drop(receiver);
        let reader_result = reader_handle.await?;
        if let Some(err) = write_err {
            return Err(err);
        }
        let read = reader_result?;

        Ok(LegacyHistoryImport { imported, read })
    }

    async fn import_legacy_history_batch(
        &self,
        batch: Vec<HistoryRecord>,
        json_buf: &mut String,
    ) -> Result<u64> {
        if batch.is_empty() {
            return Ok(0);
        }

        encode_history_ids_json(
            batch.iter().map(|record| match record {
                HistoryRecord::Create(history) => history.id,
                HistoryRecord::Delete(id) => *id,
            }),
            json_buf,
        );

        let mut append = self.begin_append().await?;

        let mut existing_entries = HashSet::new();
        let mut existing_deletes = HashSet::new();
        {
            // Only records count as imported, so an entry without a record gets its record from
            // the import. For example, `history start` writes a pending entry without a record.
            let mut rows = pin!(
                db::query_as::<_, ExistingHistoryIdRow>(
                    "select history_id, 0 as is_delete from history_entries
                     where history_id in (select value from json_each(?1))
                       and record_id is not null
                     union all
                     select history_id, 1 as is_delete from history_deletes
                     where history_id in (select value from json_each(?1))",
                )
                .bind(json_buf.as_str())
                .fetch(&mut **append.tx())
            );
            while let Some(row) = rows.try_next().await? {
                if row.is_delete {
                    existing_deletes.insert(row.history_id);
                } else {
                    existing_entries.insert(row.history_id);
                }
            }
        }

        let mut imported = 0u64;

        for record in batch {
            match &record {
                HistoryRecord::Create(history) => {
                    if existing_entries.contains(&history.id)
                        || existing_deletes.contains(&history.id)
                    {
                        continue;
                    }
                }
                HistoryRecord::Delete(id) => {
                    if existing_deletes.contains(id) {
                        continue;
                    }
                }
            }

            match record {
                HistoryRecord::Create(history) => {
                    let _ = append_create(&mut append, &history).await?;
                    existing_entries.insert(history.id);
                }
                HistoryRecord::Delete(id) => {
                    let _ = append_delete(&mut append, id).await?;
                    existing_deletes.insert(id);
                }
            }
            imported += 1;
        }

        // Dropping an append that appended nothing rolls it back.
        if imported > 0 {
            append.commit().await?;
        }

        Ok(imported)
    }
}

#[cfg(test)]
mod tests {
    use atuin_domain::record::HostId;
    use rstest::rstest;

    use super::{HistoryStore, LegacyDbRead, LegacyHistoryImport};
    use crate::record::sqlite_store::SqliteStore;
    use crate::settings::test_local_timeout;

    /// A `history.db` that is gone when the import opens it reads as complete and empty.
    ///
    /// For example, another process can import the file and move it into `legacy/` after the
    /// caller found the file.
    #[rstest]
    #[tokio::test]
    async fn a_history_db_that_is_gone_reads_as_complete_and_empty() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let history_store = HistoryStore::new(store, HostId(atuin_common::utils::uuid_v7()));
        let dir = tempfile::tempdir().unwrap();

        let import = history_store.import_legacy_history_db(&dir.path().join("history.db")).await;

        assert_eq!(import.unwrap(), LegacyHistoryImport {
            imported: 0,
            read: LegacyDbRead::Complete,
        });
    }
}
