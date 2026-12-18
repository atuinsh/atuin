use atuin_common::db::sqlite::{Access, Journaling, Sqlite};
use atuin_common::encryption::paseto_v4;
use atuin_common::path::AbsPathBuf;
use atuin_common::utils::uuid_v7;
use atuin_domain::record::{
    CmdOrigin, DecryptedData, Host, HostId, Record, RecordId, RecordIdx, RecordSeriesKey,
    RecordStatus, RecordTag, RecordVersion,
};
use rstest::{fixture, rstest};
use uuid::Uuid;

use super::{
    LegacyPageCursor, LegacyPageScope, LegacyStoreRecord, RecordMeta, SkippedCounts,
    SmallTagsMigrationStats, SqliteStore, THREADS_SCHEMA_VERSION, db, fetch_legacy_page,
};
use crate::record::{SkipReason, SkippedRecord};
use crate::settings::test_local_timeout;

mod import;
mod keys;
mod legacy;
mod maintenance;
mod open;
mod queries;
mod skipped;

#[fixture]
async fn store() -> SqliteStore {
    SqliteStore::in_memory(test_local_timeout()).await.unwrap()
}

#[fixture]
fn record() -> Record<paseto_v4::EncryptedData> {
    Record::builder()
        .host(Host::new(HostId(uuid_v7())))
        .version("v1".into())
        .tag(RecordTag::Other(uuid_v7().simple().to_string()))
        .data(DecryptedData(b"ls -la".to_vec()))
        .idx(0)
        .build()
        .encrypt(&paseto_v4::Key::generate())
}

/// Logs the record that `meta` describes without a payload row.
async fn insert_log_row(store: &SqliteStore, meta: &RecordMeta) {
    let mut tx = store.begin_log_tx().await.unwrap();
    tx.insert(meta).await.unwrap();
    tx.commit().await.unwrap();
}

/// Stores `data` and `cek` as the legacy ciphertext of the logged record `id`.
async fn insert_legacy_payload(store: &SqliteStore, id: RecordId, data: &[u8], cek: &[u8]) {
    db::query("insert into legacy_store_payloads (record_id, data, cek) values (?1, ?2, ?3)")
        .bind(id.0.as_bytes().as_slice())
        .bind(data)
        .bind(cek)
        .execute(store.sqlite().pool())
        .await
        .unwrap();
}

fn history_record(
    host: HostId,
    idx: u64,
    key: &paseto_v4::Key,
) -> Record<paseto_v4::EncryptedData> {
    Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V2)
        .tag(RecordTag::History)
        .idx(idx)
        .data(DecryptedData(b"echo hi".to_vec()))
        .build()
        .encrypt(key)
}

/// A legacy `kv` record at `idx` in the series of `host`, encrypted under `key`.
fn legacy_kv_record(
    host: HostId,
    idx: u64,
    key: &paseto_v4::Key,
) -> Record<paseto_v4::EncryptedData> {
    legacy_kv_record_with_value(host, idx, format!("v{idx}"), key)
}

/// A legacy `kv` record at `idx` in the series of `host` that sets `value`, encrypted under
/// `key`.
fn legacy_kv_record_with_value(
    host: HostId,
    idx: u64,
    value: String,
    key: &paseto_v4::Key,
) -> Record<paseto_v4::EncryptedData> {
    Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V1)
        .tag(RecordTag::Kv)
        .idx(idx)
        .timestamp(1000 + idx)
        .data(
            crate::kv::KvRecord {
                namespace: "legacy".to_owned(),
                key: format!("k{idx}"),
                value: Some(value),
            }
            .serialize()
            .unwrap(),
        )
        .build()
        .encrypt(key)
}

/// The number of rows in `legacy_store_payloads`, counting the rows of skipped records too.
async fn legacy_payload_rows(store: &SqliteStore) -> i64 {
    db::query_scalar("select count(*) from legacy_store_payloads")
        .fetch_one(store.sqlite().pool())
        .await
        .unwrap()
}

fn skipped_entry(
    host: HostId,
    tag: RecordTag,
    version: RecordVersion,
    idx: u64,
    reason: SkipReason,
) -> SkippedRecord {
    SkippedRecord {
        id: RecordId(uuid_v7()),
        idx,
        host,
        tag,
        timestamp: 1_700_000_000_000_000_000 + idx,
        version,
        reason,
    }
}

struct ReadOnlyStoreGuard {
    store: SqliteStore,
    #[cfg(unix)]
    _locked: Option<atuin_common::test_utils::ReadOnlyTree>,
    _dir: tempfile::TempDir,
}

async fn open_read_only_store(seed: impl AsyncFnOnce(&SqliteStore)) -> ReadOnlyStoreGuard {
    let dir = tempfile::tempdir().unwrap();
    let written = dir.path().join("written.db");
    let data = dir.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let path = data.join("store.db");

    {
        let writer = SqliteStore::new(&written, test_local_timeout()).await.unwrap();
        seed(&writer).await;
        let _ = writer.sqlite.info().await;
        #[derive(sqlx::FromRow)]
        struct CheckpointRow {
            log: i64,
            checkpointed: i64,
        }
        let cp: CheckpointRow = db::query_as("PRAGMA wal_checkpoint(PASSIVE)")
            .fetch_one(writer.sqlite.pool())
            .await
            .unwrap();
        assert_eq!(cp.checkpointed, cp.log, "all WAL frames must reach the main db file");
        writer.sqlite.pool().close().await;
    }
    std::fs::copy(&written, &path).unwrap();

    #[cfg(unix)]
    if let Some(locked) = atuin_common::test_utils::ReadOnlyTree::lock(&data) {
        let store = SqliteStore::new(&path, test_local_timeout()).await.unwrap();
        return ReadOnlyStoreGuard {
            store,
            _locked: Some(locked),
            _dir: dir,
        };
    }

    let store = SqliteStore::from_builder(
        Sqlite::builder(path.as_os_str()).access(Access::ReadOnly),
        test_local_timeout(),
        None,
    )
    .await
    .unwrap();
    ReadOnlyStoreGuard {
        store,
        #[cfg(unix)]
        _locked: None,
        _dir: dir,
    }
}
