//! Tests for the migration of legacy history.

use super::*;
use crate::record::sqlite_store::LegacyDatabase;

fn create_legacy_history_db(path: &std::path::Path, rows: &[&History]) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE history (
            id TEXT PRIMARY KEY,
            timestamp INTEGER NOT NULL,
            duration INTEGER NOT NULL,
            exit INTEGER NOT NULL,
            command TEXT NOT NULL,
            cwd TEXT NOT NULL,
            session TEXT NOT NULL,
            hostname TEXT NOT NULL,
            deleted_at INTEGER,
            author TEXT,
            intent TEXT,
            shell TEXT,
            author_kind INTEGER
        );
        CREATE INDEX idx_history_timestamp ON history (timestamp);
        BEGIN;",
    )
    .unwrap();
    for row in rows {
        conn.execute(
            "INSERT INTO history (
                id, timestamp, duration, exit, command, cwd, session, hostname,
                deleted_at, author, intent, shell, author_kind
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            rusqlite::params![
                row.id.to_string(),
                i64::conv(row.timestamp.as_nanosecond()),
                row.duration,
                row.exit,
                row.command,
                row.cwd,
                row.session,
                row.cmd_origin.as_str(),
                row.deleted_at.map(|ts| i64::conv(ts.as_nanosecond())),
                row.author,
                row.intent,
                row.shell,
                row.author_kind.map(|kind| i64::from(kind.as_u8())),
            ],
        )
        .unwrap();
    }
    conn.execute_batch("COMMIT").unwrap();
}

#[rstest]
#[tokio::test]
async fn migrate_legacy_history_decodes_store_and_imports_legacy_db(
    #[from(sample_history)] base: History,
) {
    let dir = tempfile::tempdir().unwrap();
    let records_path = dir.path().join("records.db");
    let legacy_path = dir.path().join("history.db");
    let legacy_wal = dir.path().join("history.db-wal");
    let legacy_shm = dir.path().join("history.db-shm");

    let store = SqliteStore::new(&records_path, test_local_timeout()).await.unwrap();
    let host_id = HostId(atuin_common::utils::uuid_v7());
    let history_store = HistoryStore::new(store.clone(), host_id);
    let db = Sqlite::from_store(&store);

    let key = paseto_v4::Key::from([0x11u8; 32]);
    let wrong_key = paseto_v4::Key::from([0x22u8; 32]);

    let mut h_v0 = history_n(10);
    h_v0.author = h_v0.cmd_origin.user().to_string();
    h_v0.intent = None;
    h_v0.shell = None;
    h_v0.author_kind = None;

    let mut h_v1 = history_n(11);
    h_v1.intent = Some("v1-intent".to_owned());
    h_v1.shell = None;
    h_v1.author_kind = None;

    let mut h_v2 = history_n(12);
    h_v2.command = "v2-deleted-secret".to_owned();
    h_v2.shell = Some("fish".to_owned());
    h_v2.author_kind = Some(AuthorKind::Agent);

    let r_v0 = Record::builder()
        .host(Host::new(host_id))
        .idx(0)
        .tag(RecordTag::History)
        .version(RecordVersion::V0)
        .data(
            HistoryRecord::Create(h_v0.clone()).serialize_for_version(&RecordVersion::V0).unwrap(),
        )
        .build()
        .encrypt(&key);
    let r_v1 = Record::builder()
        .host(Host::new(host_id))
        .idx(1)
        .tag(RecordTag::History)
        .version(RecordVersion::V1)
        .data(
            HistoryRecord::Create(h_v1.clone()).serialize_for_version(&RecordVersion::V1).unwrap(),
        )
        .build()
        .encrypt(&key);
    let r_v2 = Record::builder()
        .host(Host::new(host_id))
        .idx(2)
        .tag(RecordTag::History)
        .version(RecordVersion::V2)
        .data(HistoryRecord::Create(h_v2.clone()).serialize().unwrap())
        .build()
        .encrypt(&key);
    let r_del = Record::builder()
        .host(Host::new(host_id))
        .idx(3)
        .tag(RecordTag::History)
        .version(RecordVersion::V2)
        .data(HistoryRecord::Delete(h_v2.id).serialize().unwrap())
        .build()
        .encrypt(&key);
    let r_wrong_key = Record::builder()
        .host(Host::new(host_id))
        .idx(4)
        .tag(RecordTag::History)
        .version(RecordVersion::V2)
        .data(HistoryRecord::Create(history_n(14)).serialize().unwrap())
        .build()
        .encrypt(&wrong_key);
    let r_corrupt = Record::builder()
        .host(Host::new(host_id))
        .idx(5)
        .tag(RecordTag::History)
        .version(RecordVersion::V2)
        .data(DecryptedData(vec![0xff, 0x00, 0x01]))
        .build()
        .encrypt(&key);
    let r_unknown = Record::builder()
        .host(Host::new(host_id))
        .idx(6)
        .tag(RecordTag::History)
        .version(RecordVersion::V3)
        .data(DecryptedData(b"future".to_vec()))
        .build()
        .encrypt(&key);
    let pack_manifest = Record::builder()
        .host(Host::new(host_id))
        .idx(0)
        .tag(RecordTag::Packfile)
        .version(RecordVersion::V1)
        .data(
            crate::packfile::record::PackManifestDataV1 {
                host: host_id,
                tag: RecordTag::History,
                start_idx: 0,
                end_idx: 2,
            }
            .encode()
            .unwrap(),
        )
        .build();
    let pack_manifest_id = pack_manifest.id;

    for rec in [&r_v0, &r_v1, &r_v2, &r_del, &r_wrong_key, &r_corrupt, &r_unknown, &pack_manifest] {
        store.push_legacy_record(rec).await.unwrap();
    }

    let mut h_unsynced = history_n(20);
    h_unsynced.command = "legacy-unsynced-cmd".to_owned();
    let mut h_tombstone = history_n(21);
    h_tombstone.deleted_at = Some(base.timestamp);
    create_legacy_history_db(&legacy_path, &[&h_unsynced, &h_tombstone]);
    std::fs::write(&legacy_wal, b"stale wal").unwrap();
    std::fs::write(&legacy_shm, b"stale shm").unwrap();

    assert!(history_store.has_legacy_encrypted_history_or_packfiles().await.unwrap());

    // Migrating encrypted history rows without a key must fail before mutating state.
    assert!(history_store.migrate_legacy_history(None, Some(&legacy_path), None).await.is_err());
    assert!(legacy_path.exists());

    let stats =
        history_store.migrate_legacy_history(Some(&key), Some(&legacy_path), None).await.unwrap();
    assert_eq!(stats, HistoryMigrationStats {
        migrated_records: 5,
        skipped_records: 3,
        imported_legacy_rows: 2,
    });
    assert!(!history_store.has_legacy_encrypted_history_or_packfiles().await.unwrap());
    assert!(legacy_path.exists());
    assert!(history_store.store.legacy_database_imported(LegacyDatabase::History).await.unwrap());

    assert_eq!(db.load(h_v0.id).await.unwrap(), Some(h_v0));
    assert_eq!(db.load(h_v1.id).await.unwrap(), Some(h_v1));
    assert!(db.load(h_v2.id).await.unwrap().is_none());
    assert_eq!(db.load(h_unsynced.id).await.unwrap(), Some(h_unsynced));
    assert!(db.load(h_tombstone.id).await.unwrap().is_none());

    let blanked_v2 = load_history_entry_by_record_id(&store, r_v2.id)
        .await
        .unwrap()
        .expect("deleted v2 entry remains blanked");
    assert!(blanked_v2.command.is_empty());
    assert!(blanked_v2.cwd.is_empty());
    assert!(blanked_v2.session.is_empty());

    let skipped = store.skipped_counts().await.unwrap();
    assert_eq!(skipped.wrong_key, 1);
    assert_eq!(skipped.corrupt, 1);
    assert_eq!(skipped.unknown_version, 1);

    let uploaded_manifest =
        crate::packfile::record::load_manifest_for_upload(&store, pack_manifest_id).await.unwrap();
    assert!(uploaded_manifest.is_some());

    let second =
        history_store.migrate_legacy_history(Some(&key), Some(&legacy_path), None).await.unwrap();
    assert_eq!(second, HistoryMigrationStats::default());
}

#[rstest]
#[tokio::test]
async fn migrate_legacy_history_offline_without_key_imports_legacy_db() {
    let dir = tempfile::tempdir().unwrap();
    let records_path = dir.path().join("records.db");
    let legacy_path = dir.path().join("history.db");

    let store = SqliteStore::new(&records_path, test_local_timeout()).await.unwrap();
    let host_id = HostId(atuin_common::utils::uuid_v7());
    let history_store = HistoryStore::new(store.clone(), host_id);
    let db = Sqlite::from_store(&store);

    let offline_entry = history_n(30);
    create_legacy_history_db(&legacy_path, &[&offline_entry]);

    let stats = history_store.migrate_legacy_history(None, Some(&legacy_path), None).await.unwrap();
    assert_eq!(stats, HistoryMigrationStats {
        migrated_records: 0,
        skipped_records: 0,
        imported_legacy_rows: 1,
    });
    assert!(legacy_path.exists());
    assert_eq!(db.load(offline_entry.id).await.unwrap(), Some(offline_entry));

    // `analyze` writes the number of entries in each index as the first number of its statistics.
    let analyzed: i64 = atuin_common::db::query_scalar(
        "SELECT CAST(stat AS INTEGER) FROM sqlite_stat1 WHERE tbl = 'history_entries' AND idx = \
         'idx_history_active_command_hash_timestamp'",
    )
    .fetch_one(store.sqlite().pool())
    .await
    .unwrap();
    assert_eq!(analyzed, 1);
}

/// The `history.db` import records a row if live history holds the row's id only as a pending
/// entry without a record.
///
/// For example, `history start` writes such an entry when a command starts before the import.
#[rstest]
#[tokio::test]
async fn history_db_import_records_a_row_that_is_only_pending(
    #[future(awt)] atomic_env: AtomicTestEnv,
) {
    let dir = tempfile::tempdir().unwrap();
    let legacy_path = dir.path().join("history.db");
    let finished = history_n(31);
    create_legacy_history_db(&legacy_path, &[&finished]);
    let pending = History {
        duration: -1,
        exit: -1,
        ..finished.clone()
    };
    HistoryStore::start_pending(&atomic_env.store, &pending).await.unwrap();

    let stats = atomic_env
        .history_store
        .migrate_legacy_history(None, Some(&legacy_path), None)
        .await
        .unwrap();

    assert_eq!(stats.imported_legacy_rows, 1);
    assert_eq!(atomic_env.db.load(finished.id).await.unwrap(), Some(finished));
}

/// If the import can't open an existing `history.db`, the import fails and stays pending.
#[cfg(unix)]
#[rstest]
#[tokio::test]
async fn a_history_db_that_cant_be_opened_fails_the_import(
    #[future(awt)] atomic_env: AtomicTestEnv,
) {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let legacy_path = dir.path().join("history.db");
    create_legacy_history_db(&legacy_path, &[&history_n(50)]);
    std::fs::set_permissions(&legacy_path, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(&legacy_path).is_ok() {
        // The mode doesn't stop root, so the import can't fail here.
        return;
    }

    let result =
        atomic_env.history_store.migrate_legacy_history(None, Some(&legacy_path), None).await;

    assert!(result.is_err(), "{result:?}");
    assert!(!atomic_env.store.legacy_database_imported(LegacyDatabase::History).await.unwrap());
}

#[derive(Debug, Clone, Copy)]
enum CorruptLegacyDb {
    GarbageBytes,
    CorruptBtreePage,
}

#[rstest]
#[case::garbage_bytes(CorruptLegacyDb::GarbageBytes)]
#[case::corrupt_btree_page(CorruptLegacyDb::CorruptBtreePage)]
#[tokio::test]
async fn migrate_legacy_history_keeps_corrupt_legacy_db_and_marks_it_imported(
    #[case] case: CorruptLegacyDb,
) {
    let dir = tempfile::tempdir().unwrap();
    let records_path = dir.path().join("records.db");
    let legacy_path = dir.path().join("history.db");

    match case {
        CorruptLegacyDb::GarbageBytes => {
            std::fs::write(&legacy_path, b"not a sqlite database").unwrap();
        }
        CorruptLegacyDb::CorruptBtreePage => {
            let row = history_n(40);
            create_legacy_history_db(&legacy_path, &[&row]);
            let mut bytes = std::fs::read(&legacy_path).unwrap();
            let page_size = usize::from(u16::from_be_bytes([bytes[16], bytes[17]]));
            for page_start in (page_size..bytes.len()).step_by(page_size) {
                bytes[page_start] = 0xff;
            }
            std::fs::write(&legacy_path, bytes).unwrap();
        }
    }

    let store = SqliteStore::new(&records_path, test_local_timeout()).await.unwrap();
    let host_id = HostId(atuin_common::utils::uuid_v7());
    let history_store = HistoryStore::new(store, host_id);

    let stats = history_store.migrate_legacy_history(None, Some(&legacy_path), None).await.unwrap();
    assert_eq!(stats, HistoryMigrationStats::default());
    assert!(legacy_path.exists());
    assert!(history_store.store.legacy_database_imported(LegacyDatabase::History).await.unwrap());
}

#[rstest]
#[tokio::test]
async fn migrate_legacy_history_keeps_legacy_db_corrupted_after_imported_batches() {
    const ROWS: usize = APPEND_BATCH_SIZE * 3;

    let dir = tempfile::tempdir().unwrap();
    let records_path = dir.path().join("records.db");
    let legacy_path = dir.path().join("history.db");

    let rows: Vec<History> = (0..ROWS).map(history_n).collect();
    create_legacy_history_db(&legacy_path, &rows.iter().collect::<Vec<_>>());

    // Rows are stored in insertion order, so the last table leaf page holds the newest rows.
    // Breaking that page makes the timestamp-ordered import fail after committing batches.
    let mut bytes = std::fs::read(&legacy_path).unwrap();
    let page_size = usize::from(u16::from_be_bytes([bytes[16], bytes[17]]));
    const TABLE_LEAF: u8 = 0x0d;
    let last_table_leaf = (page_size..bytes.len())
        .step_by(page_size)
        .rev()
        .find(|&page_start| bytes[page_start] == TABLE_LEAF)
        .unwrap();
    bytes[last_table_leaf] = 0xff;
    std::fs::write(&legacy_path, bytes).unwrap();

    let store = SqliteStore::new(&records_path, test_local_timeout()).await.unwrap();
    let host_id = HostId(atuin_common::utils::uuid_v7());
    let history_store = HistoryStore::new(store.clone(), host_id);
    let db = Sqlite::from_store(&store);

    let stats = history_store.migrate_legacy_history(None, Some(&legacy_path), None).await.unwrap();
    let imported = usize::conv(stats.imported_legacy_rows);
    assert!(
        (APPEND_BATCH_SIZE..ROWS).contains(&imported),
        "expected a partial import, got {imported} of {ROWS} rows"
    );
    assert_eq!(db.load(rows[0].id).await.unwrap(), Some(rows[0].clone()));

    // The corrupt database is kept for recovery, and the store records that it was imported, so
    // that a later migration doesn't read it again.
    assert!(legacy_path.exists());
    assert!(history_store.store.legacy_database_imported(LegacyDatabase::History).await.unwrap());
}

/// A retry deletes a legacy history row that the migration skipped under the wrong key, so that
/// sync downloads its record again.
#[rstest]
#[tokio::test]
async fn legacy_history_skipped_under_wrong_key_is_deleted_and_queued_on_retry(
    #[from(sample_history)] history: History,
) {
    let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
    let host_id = HostId(atuin_common::utils::uuid_v7());
    let history_store = HistoryStore::new(store.clone(), host_id);
    let db = Sqlite::from_store(&store);

    let key_a = paseto_v4::Key::from([0x55u8; 32]);
    let key_b = paseto_v4::Key::from([0x66u8; 32]);
    let record = Record::builder()
        .host(Host::new(host_id))
        .idx(0)
        .tag(RecordTag::History)
        .version(RecordVersion::V2)
        .data(HistoryRecord::Create(history.clone()).serialize().unwrap())
        .build()
        .encrypt(&key_a);
    store.push_legacy_record(&record).await.unwrap();

    let stats = history_store.migrate_legacy_history(Some(&key_b), None, None).await.unwrap();
    assert_eq!(stats.skipped_records, 1);
    assert_eq!(db.load(history.id).await.unwrap(), None);

    assert_eq!(store.record_key_and_clear_wrong_key(&key_a.key_id()).await.unwrap(), 1);

    assert!(!store.contains(record.id).await.unwrap());
    assert_eq!(store.retry_series().await.unwrap(), [RecordSeriesKey::new(
        host_id,
        RecordTag::History
    )]);
    assert_eq!(
        history_store.migrate_legacy_history(Some(&key_a), None, None).await.unwrap(),
        HistoryMigrationStats::default()
    );
    assert_eq!(db.load(history.id).await.unwrap(), None);
}

#[rstest]
#[tokio::test]
async fn migrate_legacy_history_handles_old_schema_duplicates_and_read_only_store() {
    let dir = tempfile::tempdir().unwrap();
    let records_path = dir.path().join("records.db");
    let legacy_path = dir.path().join("history.db");

    let store = SqliteStore::new(&records_path, test_local_timeout()).await.unwrap();
    let host_id = HostId(atuin_common::utils::uuid_v7());
    let history_store = HistoryStore::new(store.clone(), host_id);
    let db = Sqlite::from_store(&store);

    let already_created = history_n(50);
    let already_deleted = history_n(51);
    let _ = history_store.push(&already_created).await.unwrap();
    let _ = history_store.delete(already_deleted.id).await.unwrap();

    let old_row = history_n(52);
    {
        // Minimal legacy schema predating `author`, `intent`, `shell`, and `author_kind`.
        let conn = rusqlite::Connection::open(&legacy_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE history (
                id TEXT PRIMARY KEY,
                timestamp INTEGER NOT NULL,
                duration INTEGER NOT NULL,
                exit INTEGER NOT NULL,
                command TEXT NOT NULL,
                cwd TEXT NOT NULL,
                session TEXT NOT NULL,
                hostname TEXT NOT NULL,
                deleted_at INTEGER
            );",
        )
        .unwrap();
        for row in [&already_created, &already_deleted, &old_row] {
            conn.execute(
                "INSERT INTO history (
                    id, timestamp, duration, exit, command, cwd, session, hostname, deleted_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL)",
                rusqlite::params![
                    row.id.to_string(),
                    i64::conv(row.timestamp.as_nanosecond()),
                    row.duration,
                    row.exit,
                    row.command,
                    row.cwd,
                    row.session,
                    row.cmd_origin.as_str(),
                ],
            )
            .unwrap();
        }
    }

    let stats = history_store.migrate_legacy_history(None, Some(&legacy_path), None).await.unwrap();
    assert_eq!(stats, HistoryMigrationStats {
        migrated_records: 0,
        skipped_records: 0,
        imported_legacy_rows: 1,
    });
    assert_eq!(db.load(old_row.id).await.unwrap(), Some(old_row));
    assert!(db.load(already_deleted.id).await.unwrap().is_none());

    // A migration of a clean store succeeds on a read-only copy, because the migration only
    // reads such a store.
    let ro_dir = dir.path().join("ro");
    std::fs::create_dir(&ro_dir).unwrap();
    let ro_records = ro_dir.join("records.db");
    db::query("PRAGMA wal_checkpoint(TRUNCATE)").execute(store.sqlite().pool()).await.unwrap();
    store.sqlite().pool().close().await;
    std::fs::copy(&records_path, &ro_records).unwrap();

    #[cfg(unix)]
    let _locked = atuin_common::test_utils::ReadOnlyTree::lock(&ro_dir);

    let ro_store = SqliteStore::new(&ro_records, test_local_timeout()).await.unwrap();
    let ro_history = HistoryStore::new(ro_store, host_id);
    assert!(!ro_history.has_legacy_encrypted_history_or_packfiles().await.unwrap());
    let missing_legacy = ro_dir.joined("history.db");
    assert_eq!(
        ro_history.migrate_legacy_history(None, Some(&missing_legacy), None).await.unwrap(),
        HistoryMigrationStats::default()
    );
}

#[rstest]
#[tokio::test]
async fn migrate_legacy_history_migrates_plaintext_packfiles_without_key(
    #[future(awt)] atomic_env: AtomicTestEnv,
) {
    let valid = Record::builder()
        .host(Host::new(atomic_env.host_id))
        .idx(0)
        .tag(RecordTag::Packfile)
        .version(RecordVersion::V1)
        .data(
            crate::packfile::record::PackManifestDataV1 {
                host: atomic_env.host_id,
                tag: RecordTag::History,
                start_idx: 0,
                end_idx: 1,
            }
            .encode()
            .unwrap(),
        )
        .build();
    let unsupported = Record::builder()
        .host(Host::new(atomic_env.host_id))
        .idx(1)
        .tag(RecordTag::Packfile)
        .version(RecordVersion::V2)
        .data(atuin_domain::record::EncryptedData {
            raw: "002{}".to_owned(),
            cek: String::new(),
        })
        .build();
    let corrupt = Record::builder()
        .host(Host::new(atomic_env.host_id))
        .idx(2)
        .tag(RecordTag::Packfile)
        .version(RecordVersion::V1)
        .data(atuin_domain::record::EncryptedData {
            raw: "001{not-json".to_owned(),
            cek: String::new(),
        })
        .build();

    for rec in [&valid, &unsupported, &corrupt] {
        atomic_env.store.push_legacy_record(rec).await.unwrap();
    }

    let stats = atomic_env.history_store.migrate_legacy_history(None, None, None).await.unwrap();
    assert_eq!(stats, HistoryMigrationStats {
        migrated_records: 1,
        skipped_records: 2,
        imported_legacy_rows: 0,
    });
    assert!(!atomic_env.history_store.has_legacy_encrypted_history_or_packfiles().await.unwrap());

    let counts = atomic_env.store.skipped_counts().await.unwrap();
    assert_eq!(counts.unknown_version, 1);
    assert_eq!(counts.corrupt, 1);

    let uploaded = crate::packfile::record::load_manifest_for_upload(&atomic_env.store, valid.id)
        .await
        .unwrap();
    assert!(uploaded.is_some());
}

#[rstest]
#[tokio::test]
async fn migrate_legacy_history_handles_pre_deleted_at_schema() {
    let dir = tempfile::tempdir().unwrap();
    let records_path = dir.path().join("records.db");
    let legacy_path = dir.path().join("history.db");

    let store = SqliteStore::new(&records_path, test_local_timeout()).await.unwrap();
    let host_id = HostId(atuin_common::utils::uuid_v7());
    let history_store = HistoryStore::new(store.clone(), host_id);
    let db = Sqlite::from_store(&store);

    let expected = history_n(70);
    {
        // Minimal pre-March-2023 schema with only the original 8 columns.
        let conn = rusqlite::Connection::open(&legacy_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE history (
                id TEXT PRIMARY KEY,
                timestamp INTEGER NOT NULL,
                duration INTEGER NOT NULL,
                exit INTEGER NOT NULL,
                command TEXT NOT NULL,
                cwd TEXT NOT NULL,
                session TEXT NOT NULL,
                hostname TEXT NOT NULL
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO history (
                id, timestamp, duration, exit, command, cwd, session, hostname
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                expected.id.to_string(),
                i64::conv(expected.timestamp.as_nanosecond()),
                expected.duration,
                expected.exit,
                expected.command,
                expected.cwd,
                expected.session,
                expected.cmd_origin.as_str(),
            ],
        )
        .unwrap();
    }

    let stats = history_store.migrate_legacy_history(None, Some(&legacy_path), None).await.unwrap();
    assert_eq!(stats, HistoryMigrationStats {
        migrated_records: 0,
        skipped_records: 0,
        imported_legacy_rows: 1,
    });
    assert!(legacy_path.exists());
    assert_eq!(db.load(expected.id).await.unwrap(), Some(expected));
}

#[rstest]
#[tokio::test]
async fn migrate_legacy_history_applies_soft_delete_tombstone_over_existing_create(
    #[from(sample_history)] base: History,
) {
    let dir = tempfile::tempdir().unwrap();
    let records_path = dir.path().join("records.db");
    let legacy_path = dir.path().join("history.db");

    let store = SqliteStore::new(&records_path, test_local_timeout()).await.unwrap();
    let host_id = HostId(atuin_common::utils::uuid_v7());
    let history_store = HistoryStore::new(store.clone(), host_id);
    let db = Sqlite::from_store(&store);

    let mut entry = history_n(80);
    entry.command = "export LEGACY_SECRET=1".to_owned();
    entry.cwd = "/secret/legacy".to_owned();
    entry.intent = Some("rotate token".to_owned());
    let pushed = history_store.push(&entry).await.unwrap();
    assert_eq!(db.load(entry.id).await.unwrap(), Some(entry.clone()));

    let mut tombstone = entry.clone();
    tombstone.deleted_at = Some(base.timestamp);
    create_legacy_history_db(&legacy_path, &[&tombstone]);

    let stats = history_store.migrate_legacy_history(None, Some(&legacy_path), None).await.unwrap();
    assert_eq!(stats, HistoryMigrationStats {
        migrated_records: 0,
        skipped_records: 0,
        imported_legacy_rows: 1,
    });
    assert!(legacy_path.exists());
    assert!(db.load(entry.id).await.unwrap().is_none());

    let delete_count: i64 =
        db::query_scalar("select count(*) from history_deletes where history_id = ?1")
            .bind(entry.id)
            .fetch_one(store.sqlite().pool())
            .await
            .unwrap();
    assert_eq!(delete_count, 1);

    let blanked = load_history_entry_by_record_id(&store, pushed.record_id)
        .await
        .unwrap()
        .expect("existing history_entries row remains");
    assert_eq!(blanked.id, entry.id);
    assert!(blanked.command.is_empty());
    assert!(blanked.cwd.is_empty());
    assert!(blanked.intent.is_none());
    assert!(blanked.session.is_empty());
}
