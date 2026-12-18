//! Tests for verify, purge, and compact.

use super::*;

#[rstest]
#[tokio::test]
async fn decoded_ai_session_log_rows_work_with_meta_and_maintenance_ops(
    #[future(awt)] store: SqliteStore,
) {
    let key = paseto_v4::Key::generate();
    let host = HostId(uuid_v7());
    let ai_series = RecordSeriesKey::new(host, RecordTag::AiSession);

    assert_eq!(store.first_meta(&ai_series).await.unwrap(), None);
    assert_eq!(store.last_meta(&ai_series).await.unwrap(), None);
    assert!(store.next_meta(&ai_series, 0, 10).await.unwrap().is_empty());

    let decoded_first = RecordMeta {
        id: RecordId(uuid_v7()),
        idx: 0,
        host,
        tag: RecordTag::AiSession,
        timestamp: 1_700_000_000_000_000_000,
        version: RecordVersion::V2,
    };
    insert_log_row(&store, &decoded_first).await;

    let legacy_ai = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V2)
        .tag(RecordTag::AiSession)
        .idx(1)
        .data(DecryptedData(vec![0, 1, 2, 3]))
        .build()
        .encrypt(&key);
    let legacy_ai_meta = RecordMeta {
        id: legacy_ai.id,
        idx: legacy_ai.idx,
        host,
        tag: RecordTag::AiSession,
        timestamp: legacy_ai.timestamp,
        version: legacy_ai.version.clone(),
    };
    store.push_legacy_record(&legacy_ai).await.unwrap();

    let wrong_key =
        skipped_entry(host, RecordTag::AiSession, RecordVersion::V2, 2, SkipReason::WrongKey);
    store.push_skipped([&wrong_key]).await.unwrap();

    let decoded_last = RecordMeta {
        id: RecordId(uuid_v7()),
        idx: 3,
        host,
        tag: RecordTag::AiSession,
        timestamp: 1_700_000_000_000_000_003,
        version: RecordVersion::V3,
    };
    insert_log_row(&store, &decoded_last).await;

    assert_eq!(store.meta(decoded_first.id).await.unwrap(), Some(decoded_first.clone()));
    assert_eq!(store.idx_meta(&ai_series, 0).await.unwrap(), Some(decoded_first.clone()));
    assert_eq!(store.idx_meta(&ai_series, 2).await.unwrap(), None);
    assert_eq!(store.first_meta(&ai_series).await.unwrap(), Some(decoded_first.clone()));
    assert_eq!(store.last_meta(&ai_series).await.unwrap(), Some(decoded_last.clone()));
    assert_eq!(store.next_meta(&ai_series, 0, 10).await.unwrap(), vec![
        decoded_first.clone(),
        legacy_ai_meta.clone(),
        decoded_last.clone()
    ]);
    assert_eq!(store.next_meta(&ai_series, 1, 1).await.unwrap(), vec![legacy_ai_meta]);
    assert_eq!(store.next_meta(&ai_series, 2, 10).await.unwrap(), vec![decoded_last.clone()]);

    let verify_err =
        store.verify().await.expect_err("verify fails when a wrong_key skipped row is present");
    let verify_msg = verify_err.to_string();
    assert!(
        verify_msg.contains("wrong_key=1") && verify_msg.contains("corrupt=0"),
        "unexpected verify error: {verify_msg}"
    );

    store.purge().await.unwrap();
    assert!(!store.contains(wrong_key.id).await.unwrap());
    assert!(store.contains(decoded_first.id).await.unwrap());
    assert!(store.contains(decoded_last.id).await.unwrap());
    assert!(store.contains(legacy_ai.id).await.unwrap());

    if cfg!(feature = "ai") {
        assert!(store.verify().await.is_err());
        store.delete(legacy_ai.id).await.unwrap();
    }
    store.verify().await.unwrap();

    // `first_meta` and `last_meta` ignore skipped rows at both ends of a series.
    let skipped_ends_series = RecordSeriesKey::new(HostId(uuid_v7()), RecordTag::AiSession);
    let skip_head = skipped_entry(
        skipped_ends_series.host_id,
        RecordTag::AiSession,
        RecordVersion::V2,
        0,
        SkipReason::Corrupt,
    );
    let skip_tail = skipped_entry(
        skipped_ends_series.host_id,
        RecordTag::AiSession,
        RecordVersion::V2,
        2,
        SkipReason::WrongKey,
    );
    store.push_skipped([&skip_head, &skip_tail]).await.unwrap();
    assert_eq!(store.first_meta(&skipped_ends_series).await.unwrap(), None);
    assert_eq!(store.last_meta(&skipped_ends_series).await.unwrap(), None);

    let middle = RecordMeta {
        id: RecordId(uuid_v7()),
        idx: 1,
        host: skipped_ends_series.host_id,
        tag: RecordTag::AiSession,
        timestamp: 1_700_000_000_000_000_010,
        version: RecordVersion::V2,
    };
    insert_log_row(&store, &middle).await;
    assert_eq!(store.first_meta(&skipped_ends_series).await.unwrap(), Some(middle.clone()));
    assert_eq!(store.last_meta(&skipped_ends_series).await.unwrap(), Some(middle));
}

#[rstest]
#[tokio::test]
async fn decoded_history_and_packfile_log_rows_work_with_meta_and_maintenance_ops(
    #[future(awt)] store: SqliteStore,
) {
    let key = paseto_v4::Key::generate();
    let host = HostId(uuid_v7());
    let history_series = RecordSeriesKey::new(host, RecordTag::History);
    let packfile_series = RecordSeriesKey::new(host, RecordTag::Packfile);

    let decoded_history = RecordMeta {
        id: RecordId(uuid_v7()),
        idx: 0,
        host,
        tag: RecordTag::History,
        timestamp: 1_700_000_000_000_000_000,
        version: RecordVersion::V2,
    };
    let decoded_packfile = RecordMeta {
        id: RecordId(uuid_v7()),
        idx: 0,
        host,
        tag: RecordTag::Packfile,
        timestamp: 1_700_000_000_000_000_001,
        version: RecordVersion::V1,
    };
    insert_log_row(&store, &decoded_history).await;
    insert_log_row(&store, &decoded_packfile).await;

    let legacy_history = history_record(host, 1, &key);
    let legacy_packfile = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V1)
        .tag(RecordTag::Packfile)
        .idx(1)
        .data(paseto_v4::EncryptedData {
            raw: "001{}".to_owned(),
            cek: String::new(),
        })
        .build();
    let wrong_key =
        skipped_entry(host, RecordTag::History, RecordVersion::V2, 2, SkipReason::WrongKey);
    store.push_legacy_record(&legacy_history).await.unwrap();
    store.push_legacy_record(&legacy_packfile).await.unwrap();
    store.push_skipped([&wrong_key]).await.unwrap();

    assert_eq!(store.meta(decoded_history.id).await.unwrap(), Some(decoded_history.clone()));
    assert_eq!(store.meta(decoded_packfile.id).await.unwrap(), Some(decoded_packfile.clone()));
    assert_eq!(store.first_meta(&history_series).await.unwrap(), Some(decoded_history.clone()));
    assert_eq!(store.first_meta(&packfile_series).await.unwrap(), Some(decoded_packfile.clone()));
    assert_eq!(store.legacy_payload_count().await.unwrap(), 2);

    let verify_err = store.verify().await.expect_err("wrong_key must fail verify");
    assert!(
        verify_err.to_string().contains("wrong_key=1")
            && verify_err.to_string().contains("corrupt=0"),
        "unexpected verify error: {verify_err}"
    );

    store.purge().await.unwrap();
    assert!(!store.contains(wrong_key.id).await.unwrap());
    assert!(store.contains(decoded_history.id).await.unwrap());
    assert!(store.contains(decoded_packfile.id).await.unwrap());
    assert!(store.contains(legacy_history.id).await.unwrap());
    assert!(store.contains(legacy_packfile.id).await.unwrap());

    // `verify` still fails when unmigrated legacy payloads remain.
    assert!(store.verify().await.is_err());

    store.delete(legacy_history.id).await.unwrap();
    store.delete(legacy_packfile.id).await.unwrap();
    assert_eq!(store.legacy_payload_count().await.unwrap(), 0);
    store.verify().await.unwrap();
}

#[rstest]
#[tokio::test]
async fn verify_purge_and_compact_on_log_only_store(#[future(awt)] store: SqliteStore) {
    let key = paseto_v4::Key::generate();
    let host = HostId(uuid_v7());
    let kv_store = crate::kv::KvStore::new(store.clone(), host);
    kv_store.set("app", "theme", "dark").await.unwrap();

    let unknown =
        skipped_entry(host, RecordTag::History, RecordVersion::V3, 0, SkipReason::UnknownVersion);
    let wrong_key =
        skipped_entry(host, RecordTag::History, RecordVersion::V2, 1, SkipReason::WrongKey);
    let corrupt = skipped_entry(host, RecordTag::Script, RecordVersion::V0, 0, SkipReason::Corrupt);
    store.push_skipped([&unknown, &wrong_key, &corrupt]).await.unwrap();

    let err = store.verify().await.expect_err("verify rejects wrong_key and corrupt rows");
    let msg = err.to_string();
    assert!(
        msg.contains("wrong_key=1") && msg.contains("corrupt=1"),
        "unexpected verify error: {msg}"
    );

    store.purge().await.unwrap();
    assert!(!store.contains(wrong_key.id).await.unwrap());
    assert!(!store.contains(corrupt.id).await.unwrap());
    assert!(store.contains(unknown.id).await.unwrap());
    assert_eq!(kv_store.get("app", "theme").await.unwrap(), Some("dark".to_owned()));

    let mut retry = store.retry_series().await.unwrap();
    retry.sort();
    let mut expected_retry = vec![
        RecordSeriesKey::new(host, RecordTag::History),
        RecordSeriesKey::new(host, RecordTag::Script),
    ];
    expected_retry.sort();
    assert_eq!(retry, expected_retry);

    store.verify().await.unwrap();

    // Unmigrated supported legacy payload fails `verify` until migrated.
    let legacy_kv = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V1)
        .tag(RecordTag::Kv)
        .idx(1)
        .data(
            crate::kv::KvRecord {
                namespace: "legacy".to_owned(),
                key: "k".to_owned(),
                value: Some("v".to_owned()),
            }
            .serialize()
            .unwrap(),
        )
        .build()
        .encrypt(&key);
    store.push_legacy_record(&legacy_kv).await.unwrap();
    assert!(store.has_any_legacy_payloads().await.unwrap());
    assert_eq!(store.legacy_payload_count().await.unwrap(), 1);
    assert!(store.verify().await.is_err());

    store.migrate_legacy_small_tags(&key, None).await.unwrap();
    assert!(!store.has_any_legacy_payloads().await.unwrap());
    assert_eq!(store.legacy_payload_count().await.unwrap(), 0);
    store.verify().await.unwrap();

    // Unmigrated `ai-session` legacy payload is counted only when `feature = "ai"` is enabled.
    let legacy_ai = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V2)
        .tag(RecordTag::AiSession)
        .idx(0)
        .data(DecryptedData(vec![0, 1, 2]))
        .build()
        .encrypt(&key);
    store.push_legacy_record(&legacy_ai).await.unwrap();

    if cfg!(feature = "ai") {
        assert!(store.has_any_legacy_payloads().await.unwrap());
        assert_eq!(store.legacy_payload_count().await.unwrap(), 1);
        assert!(store.verify().await.is_err());
    } else {
        assert!(!store.has_any_legacy_payloads().await.unwrap());
        assert_eq!(store.legacy_payload_count().await.unwrap(), 0);
        store.verify().await.unwrap();
    }
    assert_eq!(store.migrate_legacy_unsupported_tags(Some(&key), None).await.unwrap(), 0);

    // `verify` is strictly read-only.
    let ro = open_read_only_store(async |writer| {
        let kv = crate::kv::KvStore::new(writer.clone(), host);
        kv.set("ro", "k", "v").await.unwrap();
    })
    .await;
    ro.store.verify().await.unwrap();

    store.compact().await.unwrap();
    assert_eq!(kv_store.get("app", "theme").await.unwrap(), Some("dark".to_owned()));
    assert_eq!(kv_store.get("legacy", "k").await.unwrap(), Some("v".to_owned()));
}

/// `purge` deletes the `wrong_key` and `corrupt` rows that a legacy migration left, so that sync
/// downloads their records again.
///
/// Decoded rows and `unknown_version` rows stay.
#[rstest]
#[tokio::test]
async fn purge_deletes_unreadable_rows_and_queues_their_series(#[future(awt)] store: SqliteStore) {
    let key = paseto_v4::Key::generate();
    let decoded = legacy_kv_record(HostId(uuid_v7()), 0, &key);
    let wrong_key = legacy_kv_record(HostId(uuid_v7()), 0, &paseto_v4::Key::generate());
    let corrupt = Record::builder()
        .host(Host::new(HostId(uuid_v7())))
        .version(RecordVersion::V1)
        .tag(RecordTag::Kv)
        .idx(0)
        .data(DecryptedData(b"not a kv record".to_vec()))
        .build()
        .encrypt(&key);
    let unknown_version = Record::builder()
        .host(Host::new(HostId(uuid_v7())))
        .version(RecordVersion::V2)
        .tag(RecordTag::Kv)
        .idx(0)
        .data(DecryptedData(b"a kv record of a later version".to_vec()))
        .build()
        .encrypt(&key);
    for record in [&decoded, &wrong_key, &corrupt, &unknown_version] {
        store.push_legacy_record(record).await.unwrap();
    }
    assert_eq!(
        store.migrate_legacy_small_tags(&key, None).await.unwrap(),
        SmallTagsMigrationStats {
            migrated: 1,
            skipped: 3,
        }
    );

    store.purge().await.unwrap();

    assert!(store.contains(decoded.id).await.unwrap());
    assert!(!store.contains(wrong_key.id).await.unwrap());
    assert!(!store.contains(corrupt.id).await.unwrap());
    assert!(store.contains(unknown_version.id).await.unwrap());
    assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts {
        wrong_key: 0,
        corrupt: 0,
        unknown_version: 1,
    });
    let mut retry = store.retry_series().await.unwrap();
    retry.sort();
    let mut expected_retry =
        [wrong_key.host.id, corrupt.host.id].map(|host| RecordSeriesKey::new(host, RecordTag::Kv));
    expected_retry.sort();
    assert_eq!(retry, expected_retry);
    store.verify().await.unwrap();
    let kv = crate::kv::KvStore::new(store.clone(), decoded.host.id);
    assert_eq!(kv.get("legacy", "k0").await.unwrap(), Some("v0".to_owned()));
}
