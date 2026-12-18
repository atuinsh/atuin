//! Tests for legacy payloads and their migration.

use super::*;
use crate::record::stored::StoredState;

#[rstest]
#[tokio::test]
async fn migrate_legacy_small_tags_decodes_valid_and_classifies_failures(
    #[future(awt)] store: SqliteStore,
) {
    use crate::dotfiles::{Alias, AliasRecord, AliasStore, Var, VarRecord, VarStore};
    use crate::kv::{KvRecord, KvStore};
    use crate::scripts::{Script, ScriptRecord, ScriptStore};

    let key = paseto_v4::Key::generate();
    let other_key = paseto_v4::Key::generate();
    let host = HostId(uuid_v7());

    let push_legacy = |tag: RecordTag,
                       version: RecordVersion,
                       idx: u64,
                       ts: u64,
                       payload: DecryptedData,
                       enc_key: &paseto_v4::Key| {
        Record::builder()
            .host(Host::new(host))
            .version(version)
            .tag(tag)
            .idx(idx)
            .timestamp(ts)
            .data(payload)
            .build()
            .encrypt(enc_key)
    };

    // KV: V0 set, V1 set, V1 set + delete, WrongKey, V2 unknown version, malformed CEK blob.
    let kv_v0 = push_legacy(
        RecordTag::Kv,
        RecordVersion::V0,
        0,
        100,
        KvRecord {
            namespace: "legacy".to_owned(),
            key: "v0_key".to_owned(),
            value: Some("v0_val".to_owned()),
        }
        .serialize_for_version(&RecordVersion::V0)
        .unwrap(),
        &key,
    );
    let kv_v1_set = push_legacy(
        RecordTag::Kv,
        RecordVersion::V1,
        1,
        101,
        KvRecord {
            namespace: "app".to_owned(),
            key: "k1".to_owned(),
            value: Some("v1".to_owned()),
        }
        .serialize()
        .unwrap(),
        &key,
    );
    let kv_v1_deleted_set = push_legacy(
        RecordTag::Kv,
        RecordVersion::V1,
        2,
        102,
        KvRecord {
            namespace: "app".to_owned(),
            key: "gone".to_owned(),
            value: Some("temp".to_owned()),
        }
        .serialize()
        .unwrap(),
        &key,
    );
    let kv_v1_delete = push_legacy(
        RecordTag::Kv,
        RecordVersion::V1,
        3,
        103,
        KvRecord {
            namespace: "app".to_owned(),
            key: "gone".to_owned(),
            value: None,
        }
        .serialize()
        .unwrap(),
        &key,
    );
    let kv_wrong_key = push_legacy(
        RecordTag::Kv,
        RecordVersion::V1,
        4,
        104,
        KvRecord {
            namespace: "app".to_owned(),
            key: "secret".to_owned(),
            value: Some("other".to_owned()),
        }
        .serialize()
        .unwrap(),
        &other_key,
    );
    let kv_unknown_ver = push_legacy(
        RecordTag::Kv,
        RecordVersion::V2,
        5,
        105,
        DecryptedData(b"future kv v2".to_vec()),
        &key,
    );

    // Scripts: Create, Update, Create + Delete, plus corrupt msgpack (oversized tags_len).
    let script_a = Script::builder()
        .name("deploy".to_owned())
        .description("old".to_owned())
        .shebang("#!/bin/sh".to_owned())
        .tags(vec!["ops".to_owned()])
        .script("echo old".to_owned())
        .build();
    let mut script_a_updated = script_a.clone();
    script_a_updated.name = "release".to_owned();
    script_a_updated.description = "new".to_owned();
    script_a_updated.tags = vec!["ci".to_owned(), "ops".to_owned()];
    script_a_updated.script = "echo new".to_owned();
    let script_b =
        Script::builder().name("cleanup".to_owned()).script("rm -rf /tmp/demo".to_owned()).build();

    let script_create_a = push_legacy(
        RecordTag::Script,
        RecordVersion::V0,
        0,
        200,
        ScriptRecord::Create(script_a).serialize().unwrap(),
        &key,
    );
    let script_update_a = push_legacy(
        RecordTag::Script,
        RecordVersion::V0,
        1,
        201,
        ScriptRecord::Update(script_a_updated.clone()).serialize().unwrap(),
        &key,
    );
    let script_create_b = push_legacy(
        RecordTag::Script,
        RecordVersion::V0,
        2,
        202,
        ScriptRecord::Create(script_b.clone()).serialize().unwrap(),
        &key,
    );
    let script_delete_b = push_legacy(
        RecordTag::Script,
        RecordVersion::V0,
        3,
        203,
        ScriptRecord::Delete(script_b.id).serialize().unwrap(),
        &key,
    );
    // Valid outer ScriptRecord::Create frame whose inner Script declares 0xffff_ffff tags.
    let corrupt_inner_script: Vec<u8> = vec![
        0x96, 0xd9, 36, b'0', b'1', b'9', b'5', b'c', b'8', b'2', b'5', b'-', b'a', b'3', b'5',
        b'f', b'-', b'7', b'9', b'8', b'2', b'-', b'b', b'd', b'b', b'0', b'-', b'1', b'6', b'1',
        b'6', b'8', b'8', b'8', b'1', b'c', b'b', b'c', b'6', 0xa0, 0xa0, 0xa0, 0xdd, 0xff, 0xff,
        0xff, 0xff,
    ];
    let mut corrupt_script_payload = Vec::new();
    rmp::encode::write_u8(&mut corrupt_script_payload, 0).unwrap();
    rmp::encode::write_bin(&mut corrupt_script_payload, &corrupt_inner_script).unwrap();
    let script_corrupt = push_legacy(
        RecordTag::Script,
        RecordVersion::V0,
        4,
        204,
        DecryptedData(corrupt_script_payload),
        &key,
    );

    // Aliases: Create, Create, Delete.
    let alias_create_k = push_legacy(
        RecordTag::ConfigShellAlias,
        RecordVersion::V0,
        0,
        300,
        AliasRecord::Create(Alias {
            name: "k".to_owned(),
            value: "kubectl".to_owned(),
        })
        .serialize()
        .unwrap(),
        &key,
    );
    let alias_create_gp = push_legacy(
        RecordTag::ConfigShellAlias,
        RecordVersion::V0,
        1,
        301,
        AliasRecord::Create(Alias {
            name: "gp".to_owned(),
            value: "git push".to_owned(),
        })
        .serialize()
        .unwrap(),
        &key,
    );
    let alias_delete_gp = push_legacy(
        RecordTag::ConfigShellAlias,
        RecordVersion::V0,
        2,
        302,
        AliasRecord::Delete("gp".to_owned()).serialize().unwrap(),
        &key,
    );

    // Vars: Create (export), Create (shell), Delete.
    let var_create_editor = push_legacy(
        RecordTag::DotfilesVar,
        RecordVersion::V0,
        0,
        400,
        VarRecord::Create(Var {
            name: "EDITOR".to_owned(),
            value: "vim".to_owned(),
            export: true,
        })
        .serialize()
        .unwrap(),
        &key,
    );
    let var_create_tmp = push_legacy(
        RecordTag::DotfilesVar,
        RecordVersion::V0,
        1,
        401,
        VarRecord::Create(Var {
            name: "TMP".to_owned(),
            value: "1".to_owned(),
            export: false,
        })
        .serialize()
        .unwrap(),
        &key,
    );
    let var_delete_tmp = push_legacy(
        RecordTag::DotfilesVar,
        RecordVersion::V0,
        2,
        402,
        VarRecord::Delete("TMP".to_owned()).serialize().unwrap(),
        &key,
    );

    let history = history_record(host, 0, &key);

    let valid_ids = [
        kv_v0.id,
        kv_v1_set.id,
        kv_v1_deleted_set.id,
        kv_v1_delete.id,
        script_create_a.id,
        script_update_a.id,
        script_create_b.id,
        script_delete_b.id,
        alias_create_k.id,
        alias_create_gp.id,
        alias_delete_gp.id,
        var_create_editor.id,
        var_create_tmp.id,
        var_delete_tmp.id,
    ];

    for rec in [
        &kv_v0,
        &kv_v1_set,
        &kv_v1_deleted_set,
        &kv_v1_delete,
        &kv_wrong_key,
        &kv_unknown_ver,
        &script_create_a,
        &script_update_a,
        &script_create_b,
        &script_delete_b,
        &script_corrupt,
        &alias_create_k,
        &alias_create_gp,
        &alias_delete_gp,
        &var_create_editor,
        &var_create_tmp,
        &var_delete_tmp,
        &history,
    ] {
        store.push_legacy_record(rec).await.unwrap();
    }

    // Also seed a legacy KV row with a truncated CEK blob to verify migration continues.
    let malformed_cek_id = RecordId(uuid_v7());
    insert_log_row(&store, &RecordMeta {
        id: malformed_cek_id,
        idx: 6,
        host,
        tag: RecordTag::Kv,
        timestamp: 106,
        version: RecordVersion::V1,
    })
    .await;
    insert_legacy_payload(&store, malformed_cek_id, &[0xde, 0xad, 0xbe, 0xef], &[0x01, 0x02]).await;

    assert!(store.has_legacy_encrypted_small_tags().await.unwrap());

    let stats = store.migrate_legacy_small_tags(&key, None).await.unwrap();
    assert_eq!(stats, SmallTagsMigrationStats {
        migrated: 14,
        skipped: 4,
    });
    assert!(!store.has_legacy_encrypted_small_tags().await.unwrap());

    // Second run is a no-op.
    assert_eq!(
        store.migrate_legacy_small_tags(&key, None).await.unwrap(),
        SmallTagsMigrationStats::default()
    );

    let kv_store = KvStore::new(store.clone(), host);
    let script_store = ScriptStore::new(store.clone(), host);
    let alias_store = AliasStore::new(store.clone());
    let var_store = VarStore::new(store.clone());

    assert_eq!(kv_store.get("legacy", "v0_key").await.unwrap(), Some("v0_val".to_owned()));
    assert_eq!(kv_store.get("app", "k1").await.unwrap(), Some("v1".to_owned()));
    assert_eq!(kv_store.get("app", "gone").await.unwrap(), None);
    assert_eq!(script_store.list().await.unwrap(), vec![script_a_updated.clone()]);
    assert_eq!(script_store.get_by_id(script_b.id).await.unwrap(), None);
    assert_eq!(script_store.scripts().await.unwrap().len(), 4);
    assert_eq!(alias_store.aliases().await.unwrap(), vec![Alias {
        name: "k".to_owned(),
        value: "kubectl".to_owned(),
    }]);
    assert_eq!(var_store.vars().await.unwrap(), vec![Var {
        name: "EDITOR".to_owned(),
        value: "vim".to_owned(),
        export: true,
    }]);

    #[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
    struct StoreRowState {
        has_legacy_payload: bool,
        skipped: Option<String>,
        version: String,
    }

    let inspect = |id: RecordId| {
        let pool = store.sqlite().pool().clone();
        async move {
            db::query_as::<_, StoreRowState>(
                "select p.record_id is not null as has_legacy_payload, s.skipped, s.version
                 from store s
                 left join legacy_store_payloads p on p.record_id = s.id
                 where s.id = ?1",
            )
            .bind(id.0.as_bytes().as_slice())
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };

    for id in valid_ids {
        let row = inspect(id).await;
        assert!(!row.has_legacy_payload);
        assert_eq!(row.skipped, None);
    }
    assert_eq!(inspect(kv_v0.id).await.version, "v0");

    assert_eq!(inspect(kv_wrong_key.id).await, StoreRowState {
        has_legacy_payload: false,
        skipped: Some("wrong_key".to_owned()),
        version: "v1".to_owned(),
    });
    assert_eq!(inspect(script_corrupt.id).await, StoreRowState {
        has_legacy_payload: false,
        skipped: Some("corrupt".to_owned()),
        version: "v0".to_owned(),
    });
    assert_eq!(inspect(malformed_cek_id).await, StoreRowState {
        has_legacy_payload: false,
        skipped: Some("corrupt".to_owned()),
        version: "v1".to_owned(),
    });
    assert_eq!(inspect(kv_unknown_ver.id).await, StoreRowState {
        has_legacy_payload: false,
        skipped: Some("unknown_version".to_owned()),
        version: "v2".to_owned(),
    });
    // Unmigrated history row remains untouched in `legacy_store_payloads`.
    assert!(inspect(history.id).await.has_legacy_payload);

    let verify_err =
        store.verify().await.expect_err("verify reports remaining wrong_key and corrupt rows");
    let verify_msg = verify_err.to_string();
    assert!(
        verify_msg.contains("wrong_key=1") && verify_msg.contains("corrupt=2"),
        "unexpected verify error: {verify_msg}"
    );

    // `purge` deletes the `wrong_key` and `corrupt` rows, and `verify` then reports the unmigrated
    // history row.
    store.purge().await.unwrap();
    assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts {
        wrong_key: 0,
        corrupt: 0,
        unknown_version: 1,
    });
    assert_eq!(store.legacy_payload_count().await.unwrap(), 1);
    assert!(store.verify().await.is_err());
    assert_eq!(
        store.migrate_legacy_small_tags(&key, None).await.unwrap(),
        SmallTagsMigrationStats::default()
    );

    assert_eq!(kv_store.get("legacy", "v0_key").await.unwrap(), Some("v0_val".to_owned()));
    assert_eq!(script_store.list().await.unwrap(), vec![script_a_updated]);
    assert_eq!(alias_store.aliases().await.unwrap().len(), 1);
    assert_eq!(var_store.vars().await.unwrap().len(), 1);
}

#[rstest]
#[tokio::test]
async fn migrate_legacy_small_tags_avoids_writes_on_read_only_store_when_clean() {
    let key = paseto_v4::Key::generate();
    let ro = open_read_only_store(async |writer| {
        let host = HostId(uuid_v7());
        let kv = crate::kv::KvStore::new(writer.clone(), host);
        kv.set("ns", "k", "v").await.unwrap();
        let rec = history_record(host, 0, &key);
        writer.push_legacy_record(&rec).await.unwrap();
    })
    .await;

    assert!(!ro.store.has_legacy_encrypted_small_tags().await.unwrap());
    assert_eq!(
        ro.store.migrate_legacy_small_tags(&key, None).await.unwrap(),
        SmallTagsMigrationStats::default()
    );
    let probe_skip = skipped_entry(
        HostId(uuid_v7()),
        RecordTag::History,
        RecordVersion::V2,
        0,
        SkipReason::Corrupt,
    );
    assert!(
        ro.store.push_skipped([&probe_skip]).await.is_err(),
        "read-only store must refuse writes"
    );
}

#[rstest]
#[tokio::test]
async fn migrate_legacy_small_tags_pages_across_multiple_transactions(
    #[future(awt)] store: SqliteStore,
) {
    use crate::kv::{KvRecord, KvStore};

    let key = paseto_v4::Key::generate();
    let host = HostId(uuid_v7());
    for idx in 0..5u64 {
        let record = Record::builder()
            .host(Host::new(host))
            .version(RecordVersion::V1)
            .tag(RecordTag::Kv)
            .idx(idx)
            .timestamp(1000 + idx)
            .data(
                KvRecord {
                    namespace: "paged".to_owned(),
                    key: format!("k{idx}"),
                    value: Some(format!("v{idx}")),
                }
                .serialize()
                .unwrap(),
            )
            .build()
            .encrypt(&key);
        store.push_legacy_record(&record).await.unwrap();
    }

    let stats = store.migrate_legacy_small_tags_paged(&key, 2, None).await.unwrap();
    assert_eq!(stats, SmallTagsMigrationStats {
        migrated: 5,
        skipped: 0,
    });
    assert!(!store.has_legacy_encrypted_small_tags().await.unwrap());

    let kv = KvStore::new(store, host);
    assert_eq!(kv.list(Some("paged")).await.unwrap().len(), 5);
}

#[rstest]
#[tokio::test]
async fn pre_phase_1_records_db_is_imported_and_left_unchanged() {
    use crate::database::Sqlite as HistoryDb;
    use crate::history::store::{HistoryMigrationStats, HistoryRecord, HistoryStore};
    use crate::history::{History, HistoryId};
    use crate::kv::{KvRecord, KvStore};
    use crate::packfile::record::{PackManifestDataV1, load_manifest_for_upload};

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("records.db");
    let key = paseto_v4::Key::generate();
    let host = HostId(uuid_v7());

    let kv_record = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V1)
        .tag(RecordTag::Kv)
        .idx(0)
        .timestamp(1_700_000_000_000_000_001)
        .data(
            KvRecord {
                namespace: "pre-phase-1".to_owned(),
                key: "text_key".to_owned(),
                value: Some("text_val".to_owned()),
            }
            .serialize()
            .unwrap(),
        )
        .build()
        .encrypt(&key);

    let history_entry = History {
        id: HistoryId::from(uuid_v7()),
        timestamp: jiff::Timestamp::from_second(1_700_000_000).unwrap(),
        duration: 250,
        exit: 0,
        command: "echo upgraded".to_owned(),
        cwd: "/work".to_owned(),
        session: "018cd4fead897597852527a31c998059".to_owned(),
        cmd_origin: CmdOrigin::try_from("host:user").unwrap(),
        author: "user".to_owned(),
        intent: Some("upgrade check".to_owned()),
        deleted_at: None,
        shell: Some("zsh".to_owned()),
        author_kind: None,
    };
    let history_rec = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V2)
        .tag(RecordTag::History)
        .idx(0)
        .timestamp(1_700_000_000_000_000_002)
        .data(HistoryRecord::Create(history_entry.clone()).serialize().unwrap())
        .build()
        .encrypt(&key);
    let history_bytes = paseto_v4::EncryptedBytes::try_from(&history_rec.data).unwrap();

    let packfile_rec = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V1)
        .tag(RecordTag::Packfile)
        .idx(0)
        .timestamp(1_700_000_000_000_000_003)
        .data(
            PackManifestDataV1 {
                host,
                tag: RecordTag::History,
                start_idx: 0,
                end_idx: 0,
            }
            .encode()
            .unwrap(),
        )
        .build();

    let other_rec = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V0)
        .tag(RecordTag::Other("custom".to_owned()))
        .idx(0)
        .timestamp(1_700_000_000_000_000_004)
        .data(DecryptedData(b"custom payload".to_vec()))
        .build()
        .encrypt(&key);
    let other_bytes = paseto_v4::EncryptedBytes::try_from(&other_rec.data).unwrap();

    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE _sqlx_migrations (
                version BIGINT PRIMARY KEY,
                description TEXT NOT NULL,
                installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
                success BOOLEAN NOT NULL,
                checksum BLOB NOT NULL,
                execution_time BIGINT NOT NULL
            );",
        )
        .unwrap();

        #[expect(
            clippy::disallowed_macros,
            reason = "only reads embedded migration SQL and checksums to seed a pre-Phase-1 \
                      fixture"
        )]
        let migrator = sqlx::migrate!("./record-migrations");
        let mut applied = 0usize;
        for migration in migrator.iter().filter(|m| m.version <= 20_260_723_000_000) {
            conn.execute_batch(migration.sql.as_str()).unwrap();
            conn.execute(
                "INSERT INTO _sqlx_migrations (
                    version, description, success, checksum, execution_time
                ) VALUES (?1, ?2, 1, ?3, 0)",
                rusqlite::params![
                    migration.version,
                    migration.description.as_ref(),
                    migration.checksum.as_ref(),
                ],
            )
            .unwrap();
            applied += 1;
        }
        assert_eq!(applied, 3, "expected exactly the 3 pre-Phase-1 migrations");

        // 1. TEXT-encoded encrypted Kv row (earliest pre-blob storage format).
        conn.execute(
            "INSERT INTO store (id, idx, host, tag, timestamp, version, data, cek)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                kv_record.id.0.as_hyphenated().to_string(),
                i64::try_from(kv_record.idx).unwrap(),
                kv_record.host.id.0.as_hyphenated().to_string(),
                kv_record.tag.as_str(),
                i64::try_from(kv_record.timestamp).unwrap(),
                kv_record.version.as_str(),
                kv_record.data.raw.as_str(),
                kv_record.data.cek.as_str(),
            ],
        )
        .unwrap();

        // 2. BLOB-encoded encrypted History row.
        conn.execute(
            "INSERT INTO store (id, idx, host, tag, timestamp, version, data, cek)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                history_rec.id.0.as_hyphenated().to_string(),
                i64::try_from(history_rec.idx).unwrap(),
                history_rec.host.id.0.as_hyphenated().to_string(),
                history_rec.tag.as_str(),
                i64::try_from(history_rec.timestamp).unwrap(),
                history_rec.version.as_str(),
                history_bytes.data.as_slice(),
                history_bytes.cek.as_slice(),
            ],
        )
        .unwrap();

        // 3. Plaintext Packfile manifest row.
        conn.execute(
            "INSERT INTO store (id, idx, host, tag, timestamp, version, data, cek)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                packfile_rec.id.0.as_hyphenated().to_string(),
                i64::try_from(packfile_rec.idx).unwrap(),
                packfile_rec.host.id.0.as_hyphenated().to_string(),
                packfile_rec.tag.as_str(),
                i64::try_from(packfile_rec.timestamp).unwrap(),
                packfile_rec.version.as_str(),
                packfile_rec.data.raw.as_bytes(),
                packfile_rec.data.cek.as_bytes(),
            ],
        )
        .unwrap();

        // 4. Encrypted `RecordTag::Other("custom")` row.
        conn.execute(
            "INSERT INTO store (id, idx, host, tag, timestamp, version, data, cek)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                other_rec.id.0.as_hyphenated().to_string(),
                i64::try_from(other_rec.idx).unwrap(),
                other_rec.host.id.0.as_hyphenated().to_string(),
                other_rec.tag.as_str(),
                i64::try_from(other_rec.timestamp).unwrap(),
                other_rec.version.as_str(),
                other_bytes.data.as_slice(),
                other_bytes.cek.as_slice(),
            ],
        )
        .unwrap();
    }

    let records_before = std::fs::read(&db_path).unwrap();
    let legacy_records = AbsPathBuf::new(db_path.clone()).unwrap();
    let store = SqliteStore::open_or_import(
        &dir.path().join("store.db"),
        Some(&legacy_records),
        test_local_timeout(),
    )
    .await
    .unwrap();

    let store_columns: Vec<String> =
        db::query_scalar("select name from pragma_table_info('store') order by cid")
            .fetch_all(store.sqlite().pool())
            .await
            .unwrap();
    assert_eq!(store_columns, ["id", "idx", "host", "tag", "timestamp", "version", "skipped"]);

    let kv_storage: String = db::query_scalar(
        "select typeof(data) || typeof(cek) from legacy_store_payloads where record_id = ?1",
    )
    .bind(kv_record.id.0.as_bytes().as_slice())
    .fetch_one(store.sqlite().pool())
    .await
    .unwrap();
    assert_eq!(kv_storage, "texttext");

    let history_storage: String = db::query_scalar(
        "select typeof(data) || typeof(cek) from legacy_store_payloads where record_id = ?1",
    )
    .bind(history_rec.id.0.as_bytes().as_slice())
    .fetch_one(store.sqlite().pool())
    .await
    .unwrap();
    assert_eq!(history_storage, "blobblob");

    assert!(store.has_any_legacy_payloads().await.unwrap());
    assert_eq!(store.legacy_payload_count().await.unwrap(), 4);
    assert!(store.verify().await.is_err());

    let small_stats = store.migrate_legacy_small_tags(&key, None).await.unwrap();
    assert_eq!(small_stats, SmallTagsMigrationStats {
        migrated: 1,
        skipped: 0,
    });

    let history_store = HistoryStore::new(store.clone(), host);
    let history_stats = history_store.migrate_legacy_history(Some(&key), None, None).await.unwrap();
    assert_eq!(history_stats, HistoryMigrationStats {
        migrated_records: 2,
        skipped_records: 0,
        imported_legacy_rows: 0,
    });

    let unsupported_migrated =
        store.migrate_legacy_unsupported_tags(Some(&key), None).await.unwrap();
    assert_eq!(unsupported_migrated, 1);

    assert_eq!(store.legacy_payload_count().await.unwrap(), 0);
    assert!(!store.has_any_legacy_payloads().await.unwrap());

    let kv_store = KvStore::new(store.clone(), host);
    assert_eq!(kv_store.get("pre-phase-1", "text_key").await.unwrap(), Some("text_val".to_owned()));

    let history_db = HistoryDb::from_store(&store);
    assert_eq!(history_db.load(history_entry.id).await.unwrap(), Some(history_entry));

    let manifest = load_manifest_for_upload(&store, packfile_rec.id).await.unwrap().unwrap();
    assert_eq!(manifest, packfile_rec);

    let other_skipped: Option<String> = db::query_scalar("select skipped from store where id = ?1")
        .bind(other_rec.id.0.as_bytes().as_slice())
        .fetch_one(store.sqlite().pool())
        .await
        .unwrap();
    assert_eq!(other_skipped.as_deref(), Some("unknown_version"));
    assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts {
        wrong_key: 0,
        corrupt: 0,
        unknown_version: 1,
    });

    store.compact().await.unwrap();
    store.verify().await.unwrap();
    assert_eq!(std::fs::read(&db_path).unwrap(), records_before, "records.db changed");
}

#[rstest]
#[tokio::test]
async fn migrate_legacy_unsupported_tags_classifies_other_and_preserves_first_party_tags(
    #[future(awt)] store: SqliteStore,
) {
    let key = paseto_v4::Key::generate();
    let other_key = paseto_v4::Key::generate();
    let host = HostId(uuid_v7());

    let valid_other = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V0)
        .tag(RecordTag::Other("custom-a".to_owned()))
        .idx(0)
        .data(DecryptedData(b"valid".to_vec()))
        .build()
        .encrypt(&key);
    let wrong_key_other = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V0)
        .tag(RecordTag::Other("custom-a".to_owned()))
        .idx(1)
        .data(DecryptedData(b"wrong".to_vec()))
        .build()
        .encrypt(&other_key);
    let mut corrupt_other = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V0)
        .tag(RecordTag::Other("custom-a".to_owned()))
        .idx(2)
        .data(DecryptedData(b"tampered".to_vec()))
        .build()
        .encrypt(&key);
    let mut raw_bytes = corrupt_other.data.raw.into_bytes();
    let target = raw_bytes.len() - 4;
    raw_bytes[target] = if raw_bytes[target] == b'A' {
        b'B'
    } else {
        b'A'
    };
    corrupt_other.data.raw = String::from_utf8(raw_bytes).unwrap();

    let ai_rec = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V2)
        .tag(RecordTag::AiSession)
        .idx(0)
        .data(DecryptedData(vec![0, 1, 2]))
        .build()
        .encrypt(&key);
    let history_rec = history_record(host, 0, &key);

    for rec in [&valid_other, &wrong_key_other, &corrupt_other, &ai_rec, &history_rec] {
        store.push_legacy_record(rec).await.unwrap();
    }

    // First migrate with `key = Some(&key)`.
    let count = store.migrate_legacy_unsupported_tags_paged(Some(&key), 2, None).await.unwrap();
    assert_eq!(count, 3);
    assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts {
        wrong_key: 1,
        corrupt: 1,
        unknown_version: 1,
    });

    // First-party tags, including `ai-session`, remain unmigrated in `legacy_store_payloads`.
    let remaining_ids: Vec<Uuid> = db::query_scalar(
        "select p.record_id
         from legacy_store_payloads p
         join store s on s.id = p.record_id
         where s.skipped is null
         order by p.record_id",
    )
    .fetch_all(store.sqlite().pool())
    .await
    .unwrap();
    let mut expected_remaining = vec![ai_rec.id.0, history_rec.id.0];
    expected_remaining.sort();
    assert_eq!(remaining_ids, expected_remaining);

    // Migrating with `key = None` marks readable `Other` rows `unknown_version` and malformed
    // blobs `corrupt`.
    let keyless_other = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V0)
        .tag(RecordTag::Other("custom-b".to_owned()))
        .idx(0)
        .data(DecryptedData(b"keyless".to_vec()))
        .build()
        .encrypt(&other_key);
    store.push_legacy_record(&keyless_other).await.unwrap();

    let bad_blob_id = RecordId(uuid_v7());
    insert_log_row(&store, &RecordMeta {
        id: bad_blob_id,
        idx: 1,
        host,
        tag: RecordTag::Other("custom-b".to_owned()),
        timestamp: 100,
        version: RecordVersion::V0,
    })
    .await;
    insert_legacy_payload(&store, bad_blob_id, &[0xde, 0xad, 0xbe, 0xef], &[0x01, 0x02]).await;

    assert_eq!(store.migrate_legacy_unsupported_tags(None, None).await.unwrap(), 2);
    assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts {
        wrong_key: 1,
        corrupt: 2,
        unknown_version: 2,
    });

    // Clean read-only store avoids writes.
    let ro = open_read_only_store(async |_| {}).await;
    assert_eq!(ro.store.migrate_legacy_unsupported_tags(None, None).await.unwrap(), 0);
}

/// The payload state of the log row of `id`.
async fn stored_state(store: &SqliteStore, id: RecordId) -> StoredState<()> {
    store.get_raw_store_row(id).await.unwrap().unwrap().state
}

/// A legacy record that the migration can't decode becomes a skipped row, and the migration deletes
/// its ciphertext.
#[rstest]
#[tokio::test]
async fn undecodable_legacy_records_become_skipped_rows_without_ciphertext(
    #[future(awt)] store: SqliteStore,
) {
    let key = paseto_v4::Key::generate();
    let host = HostId(uuid_v7());
    let decoded = legacy_kv_record(host, 0, &key);
    let wrong_key = legacy_kv_record(host, 1, &paseto_v4::Key::generate());
    let corrupt = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V1)
        .tag(RecordTag::Kv)
        .idx(2)
        .data(DecryptedData(b"not a kv record".to_vec()))
        .build()
        .encrypt(&key);
    for record in [&decoded, &wrong_key, &corrupt] {
        store.push_legacy_record(record).await.unwrap();
    }

    assert_eq!(
        store.migrate_legacy_small_tags(&key, None).await.unwrap(),
        SmallTagsMigrationStats {
            migrated: 1,
            skipped: 2,
        }
    );

    assert_eq!(stored_state(&store, decoded.id).await, StoredState::Decoded(()));
    assert_eq!(
        stored_state(&store, wrong_key.id).await,
        StoredState::Skipped(SkipReason::WrongKey)
    );
    assert_eq!(stored_state(&store, corrupt.id).await, StoredState::Skipped(SkipReason::Corrupt));
    assert_eq!(legacy_payload_rows(&store).await, 0);
    assert!(!store.has_any_legacy_payloads().await.unwrap());
}

/// How a test retries the `wrong_key` rows that a legacy migration left.
#[derive(Debug, Clone, Copy)]
enum WrongKeyRetry {
    RecordKey,
    NoteKeyChange,
    ClearSkipped,
    Purge,
}

/// A retry deletes the legacy rows that the migration skipped under the wrong key, so that sync
/// downloads their records again.
#[rstest]
#[case::record_key(WrongKeyRetry::RecordKey)]
#[case::note_key_change(WrongKeyRetry::NoteKeyChange)]
#[case::clear_skipped(WrongKeyRetry::ClearSkipped)]
#[case::purge(WrongKeyRetry::Purge)]
#[tokio::test]
async fn legacy_small_tags_skipped_under_wrong_key_are_deleted_and_queued_on_retry(
    #[future(awt)] store: SqliteStore,
    #[case] retry: WrongKeyRetry,
) {
    let key_a = paseto_v4::Key::generate();
    let key_b = paseto_v4::Key::generate();
    let host = HostId(uuid_v7());
    let records = [0, 1, 2].map(|idx| legacy_kv_record(host, idx, &key_a));
    for record in &records {
        store.push_legacy_record(record).await.unwrap();
    }
    assert_eq!(store.note_key_and_clear_wrong_key(&key_b.key_id()).await.unwrap(), 0);

    // The key file held key B at upgrade time, so every legacy row is skipped.
    assert_eq!(
        store.migrate_legacy_small_tags(&key_b, None).await.unwrap(),
        SmallTagsMigrationStats {
            migrated: 0,
            skipped: 3,
        }
    );
    assert_eq!(store.skipped_counts().await.unwrap().wrong_key, 3);

    match retry {
        WrongKeyRetry::RecordKey => {
            assert_eq!(store.record_key_and_clear_wrong_key(&key_a.key_id()).await.unwrap(), 3);
        }
        WrongKeyRetry::NoteKeyChange => {
            assert_eq!(store.note_key_and_clear_wrong_key(&key_a.key_id()).await.unwrap(), 3);
        }
        WrongKeyRetry::ClearSkipped => {
            assert_eq!(store.clear_skipped(SkipReason::WrongKey).await.unwrap(), 3);
        }
        WrongKeyRetry::Purge => store.purge().await.unwrap(),
    }

    for record in &records {
        assert!(!store.contains(record.id).await.unwrap());
    }
    assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts::default());
    assert_eq!(legacy_payload_rows(&store).await, 0);
    assert_eq!(store.retry_series().await.unwrap(), [RecordSeriesKey::new(host, RecordTag::Kv)]);
    assert_eq!(
        store.migrate_legacy_small_tags(&key_a, None).await.unwrap(),
        SmallTagsMigrationStats::default()
    );
}

/// A retry deletes a legacy row that an older build skipped as `unknown_version`, so that sync
/// downloads its record again.
#[rstest]
#[tokio::test]
async fn retried_unknown_version_legacy_rows_are_deleted_and_queued(
    #[future(awt)] store: SqliteStore,
) {
    let key = paseto_v4::Key::generate();
    let host = HostId(uuid_v7());
    let record = legacy_kv_record(host, 0, &key);
    store.push_legacy_record(&record).await.unwrap();

    // An older build that couldn't decode `kv` v1 skipped the row.
    let mut tx = store.begin_log_tx().await.unwrap();
    tx.skip_legacy_payload(record.id, SkipReason::UnknownVersion).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(store.retry_unknown_versions_for_fingerprint("99.0.0").await.unwrap(), 1);

    assert!(!store.contains(record.id).await.unwrap());
    assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts::default());
    assert_eq!(store.retry_series().await.unwrap(), [RecordSeriesKey::new(host, RecordTag::Kv)]);
    assert_eq!(
        store.migrate_legacy_small_tags(&key, None).await.unwrap(),
        SmallTagsMigrationStats::default()
    );
}

#[rstest]
#[tokio::test]
async fn fetch_legacy_page_reads_every_unmigrated_row_once_in_order(
    #[future(awt)] store: SqliteStore,
) {
    let key = paseto_v4::Key::generate();
    let mut expected = Vec::new();
    for _ in 0..3 {
        let host = HostId(uuid_v7());
        for idx in 0..3 {
            let record = legacy_kv_record(host, idx, &key);
            store.push_legacy_record(&record).await.unwrap();
            expected.push((host, idx, record.id));
        }
    }
    expected.sort();

    // A skipped row stays out of migration pages.
    let skipped = expected.remove(4);
    let mut tx = store.begin_log_tx().await.unwrap();
    tx.skip_legacy_payload(skipped.2, SkipReason::WrongKey).await.unwrap();
    tx.commit().await.unwrap();

    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let page = fetch_legacy_page(
            store.sqlite().pool(),
            LegacyPageScope::SmallTags,
            cursor.as_ref(),
            2,
        )
        .await
        .unwrap();
        let Some(next) = LegacyPageCursor::after_page(&page) else {
            break;
        };
        cursor = Some(next);
        seen.extend(page.into_iter().map(|row| match row {
            LegacyStoreRecord::Encrypted(record) => (record.host.id, record.idx, record.id),
            LegacyStoreRecord::Malformed(meta) => (meta.host, meta.idx, meta.id),
        }));
    }

    assert_eq!(seen, expected);
}

#[rstest]
#[tokio::test]
async fn migrate_legacy_small_tags_pages_past_rows_that_it_skips(
    #[future(awt)] store: SqliteStore,
) {
    let key = paseto_v4::Key::generate();
    let other_key = paseto_v4::Key::generate();
    for _ in 0..2 {
        let host = HostId(uuid_v7());
        for idx in 0..6 {
            let record_key = if idx % 2 == 0 {
                &key
            } else {
                &other_key
            };
            store.push_legacy_record(&legacy_kv_record(host, idx, record_key)).await.unwrap();
        }
    }

    assert_eq!(
        store.migrate_legacy_small_tags_paged(&key, 2, None).await.unwrap(),
        SmallTagsMigrationStats {
            migrated: 6,
            skipped: 6,
        }
    );
    assert!(!store.has_legacy_encrypted_small_tags().await.unwrap());
}

#[rstest]
#[case::history_or_packfile(LegacyPageScope::HistoryOrPackfile)]
#[case::small_tags(LegacyPageScope::SmallTags)]
#[case::unsupported_tags(LegacyPageScope::UnsupportedTags)]
#[case::ai_session(LegacyPageScope::AiSession)]
#[tokio::test]
async fn legacy_pages_walk_the_series_index_without_sorting(
    #[future(awt)] store: SqliteStore,
    #[case] scope: LegacyPageScope,
) {
    #[derive(sqlx::FromRow)]
    struct PlanRow {
        detail: String,
    }

    let plan: Vec<PlanRow> =
        db::query_as(sqlx::AssertSqlSafe(format!("explain query plan {}", scope.page_sql())))
            .bind(None::<&[u8]>)
            .bind(None::<&str>)
            .bind(-1)
            .bind(10)
            .fetch_all(store.sqlite().pool())
            .await
            .unwrap();
    let plan: Vec<&str> = plan.iter().map(|row| row.detail.as_str()).collect();

    assert!(
        plan.iter().any(|detail| detail.contains("record_uniq")),
        "expected a walk over record_uniq: {plan:?}"
    );
    assert!(
        !plan.iter().any(|detail| detail.contains("TEMP B-TREE")),
        "expected no sort: {plan:?}"
    );
}

/// Legacy rows that an upgrade fixture seeds into the `store` table before the migration that
/// moves ciphertext into `legacy_store_payloads`.
struct LegacyRecordsFixture {
    _dir: tempfile::TempDir,
    path: std::path::PathBuf,
    key: paseto_v4::Key,
    host: HostId,
    kv_ids: Vec<RecordId>,
    empty_id: RecordId,
}

const LEGACY_KV_ROWS: u64 = 300;

#[fixture]
async fn legacy_records_fixture() -> LegacyRecordsFixture {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("records.db");
    let key = paseto_v4::Key::generate();
    let host = HostId(uuid_v7());

    // An earlier version's `records.db`, with its migrations.
    let sqlite =
        Sqlite::builder(path.as_os_str()).journal(Some(Journaling::Delete)).open().await.unwrap();
    #[expect(clippy::disallowed_macros, reason = "the fixture applies the legacy chain")]
    sqlx::migrate!("./record-migrations").run(sqlite.pool()).await.unwrap();

    let insert = "insert into store(id, idx, host, tag, timestamp, version, data, cek)
                  values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)";
    let mut kv_ids = Vec::new();
    for idx in 0..LEGACY_KV_ROWS {
        // A large value makes the ciphertext dominate the file size.
        let record = legacy_kv_record_with_value(host, idx, "x".repeat(4096), &key);
        let bytes = paseto_v4::EncryptedBytes::try_from(&record.data).unwrap();
        db::query(insert)
            .bind(record.id.0.as_hyphenated().to_string())
            .bind(i64::try_from(idx).unwrap())
            .bind(host.0.as_hyphenated().to_string())
            .bind("kv")
            .bind(i64::try_from(record.timestamp).unwrap())
            .bind("v1")
            .bind(bytes.data.as_slice())
            .bind(bytes.cek.as_slice())
            .execute(sqlite.pool())
            .await
            .unwrap();
        kv_ids.push(record.id);
    }

    let empty_id = RecordId(uuid_v7());
    db::query(insert)
        .bind(empty_id.0.as_hyphenated().to_string())
        .bind(0)
        .bind(host.0.as_hyphenated().to_string())
        .bind("script")
        .bind(1)
        .bind("v0")
        .bind(&[] as &[u8])
        .bind(&[0u8; 2] as &[u8])
        .execute(sqlite.pool())
        .await
        .unwrap();

    sqlite.pool().close().await;

    LegacyRecordsFixture {
        _dir: dir,
        path,
        key,
        host,
        kv_ids,
        empty_id,
    }
}

#[rstest]
#[tokio::test]
async fn import_copies_ciphertext_and_migration_drains_it(
    #[future(awt)] legacy_records_fixture: LegacyRecordsFixture,
) {
    let f = legacy_records_fixture;
    let records_before = std::fs::read(&f.path).unwrap();
    let legacy_records = AbsPathBuf::new(f.path.clone()).unwrap();
    let store_path = f.path.with_file_name("store.db");

    let store =
        SqliteStore::open_or_import(&store_path, Some(&legacy_records), test_local_timeout())
            .await
            .unwrap();

    // The imported `store` table has the same columns and indexes as a fresh store.
    let fresh = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
    let schema_of = async |store: &SqliteStore| -> Vec<String> {
        db::query_scalar(
            "select coalesce(sql, name) from sqlite_master where tbl_name = 'store' order by name",
        )
        .fetch_all(store.sqlite().pool())
        .await
        .unwrap()
    };
    assert_eq!(schema_of(&store).await, schema_of(&fresh).await);

    // A row with empty data is skipped as corrupt and keeps no payload.
    let empty: (Option<String>, bool) = db::query_as(
        "select s.skipped, p.record_id is not null
         from store s left join legacy_store_payloads p on p.record_id = s.id
         where s.id = ?1",
    )
    .bind(f.empty_id.0.as_bytes().as_slice())
    .fetch_one(store.sqlite().pool())
    .await
    .unwrap();
    assert_eq!(empty, (Some("corrupt".to_owned()), false));
    assert_eq!(store.legacy_payload_count().await.unwrap(), u64::try_from(f.kv_ids.len()).unwrap());

    // Writes through the upgraded schema still work.
    let pushed = legacy_kv_record(HostId(uuid_v7()), 0, &f.key);
    store.push_legacy_record(&pushed).await.unwrap();
    assert!(store.contains(pushed.id).await.unwrap());

    let stats = store.migrate_legacy_small_tags(&f.key, None).await.unwrap();
    assert_eq!(stats.migrated, LEGACY_KV_ROWS + 1);
    let kv = crate::kv::KvStore::new(store.clone(), f.host);
    assert_eq!(kv.get("legacy", "k7").await.unwrap(), Some("x".repeat(4096)));
    for id in &f.kv_ids {
        assert!(store.meta(*id).await.unwrap().is_some());
    }

    // Draining the legacy payloads compacts the store, which leaves zero free pages.
    let free_pages: i64 =
        db::query_scalar("pragma freelist_count").fetch_one(store.sqlite().pool()).await.unwrap();
    assert_eq!(free_pages, 0);
    assert_eq!(std::fs::read(&f.path).unwrap(), records_before, "records.db changed");
}
