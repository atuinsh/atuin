//! Tests for encryption-key bookkeeping.

use super::*;

#[rstest]
#[tokio::test]
async fn note_key_and_clear_wrong_key_avoids_writes_when_key_matches() {
    let key = paseto_v4::Key::generate();
    let key_id = key.key_id();
    let ro = open_read_only_store(async |writer| {
        assert_eq!(writer.note_key_and_clear_wrong_key(&key_id).await.unwrap(), 0);
    })
    .await;

    assert_eq!(ro.store.note_key_and_clear_wrong_key(&key_id).await.unwrap(), 0);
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
async fn note_key_and_clear_wrong_key_clears_only_on_key_change(#[future(awt)] store: SqliteStore) {
    let host = HostId(uuid_v7());
    let key_a = paseto_v4::Key::generate();
    let key_b = paseto_v4::Key::generate();

    let wrong_key =
        skipped_entry(host, RecordTag::History, RecordVersion::V2, 0, SkipReason::WrongKey);
    let corrupt =
        skipped_entry(host, RecordTag::History, RecordVersion::V2, 1, SkipReason::Corrupt);
    let unknown =
        skipped_entry(host, RecordTag::History, RecordVersion::V3, 2, SkipReason::UnknownVersion);
    store.push_skipped([&wrong_key, &corrupt, &unknown]).await.unwrap();

    assert_eq!(store.note_key_and_clear_wrong_key(&key_a.key_id()).await.unwrap(), 0);
    assert!(store.contains(wrong_key.id).await.unwrap());

    assert_eq!(store.note_key_and_clear_wrong_key(&key_a.key_id()).await.unwrap(), 0);
    assert!(store.contains(wrong_key.id).await.unwrap());

    assert_eq!(store.note_key_and_clear_wrong_key(&key_b.key_id()).await.unwrap(), 1);
    assert!(!store.contains(wrong_key.id).await.unwrap());
    assert!(store.contains(corrupt.id).await.unwrap());
    assert!(store.contains(unknown.id).await.unwrap());
}

#[rstest]
#[tokio::test]
async fn record_key_and_clear_wrong_key_clears_when_last_key_id_is_none(
    #[future(awt)] store: SqliteStore,
) {
    let host_a = HostId(uuid_v7());
    let host_b = HostId(uuid_v7());
    let key_a = paseto_v4::Key::generate();
    let key_b = paseto_v4::Key::generate();

    let wrong_key =
        skipped_entry(host_a, RecordTag::History, RecordVersion::V2, 0, SkipReason::WrongKey);
    let corrupt =
        skipped_entry(host_a, RecordTag::History, RecordVersion::V2, 1, SkipReason::Corrupt);
    let unknown =
        skipped_entry(host_b, RecordTag::Kv, RecordVersion::V3, 0, SkipReason::UnknownVersion);
    store.push_skipped([&wrong_key, &corrupt, &unknown]).await.unwrap();

    let stored_before: Option<String> =
        db::query_scalar("select last_key_id from store_meta where id = 0")
            .fetch_optional(store.sqlite().pool())
            .await
            .unwrap()
            .flatten();
    assert_eq!(stored_before, None);

    assert_eq!(store.record_key_and_clear_wrong_key(&key_a.key_id()).await.unwrap(), 1);
    assert!(!store.contains(wrong_key.id).await.unwrap());
    assert!(store.contains(corrupt.id).await.unwrap());
    assert!(store.contains(unknown.id).await.unwrap());
    assert_eq!(store.retry_series().await.unwrap(), [RecordSeriesKey::new(
        host_a,
        RecordTag::History
    )]);

    let stored_after: Option<String> =
        db::query_scalar("select last_key_id from store_meta where id = 0")
            .fetch_optional(store.sqlite().pool())
            .await
            .unwrap()
            .flatten();
    assert_eq!(stored_after.as_deref(), Some(key_a.key_id().to_string().as_str()));

    // A subsequent steady-state call with the same key leaves new `wrong_key` rows alone, and
    // a different key clears them.
    let wrong_key_again =
        skipped_entry(host_b, RecordTag::Kv, RecordVersion::V1, 1, SkipReason::WrongKey);
    store.push_skipped([&wrong_key_again]).await.unwrap();
    assert_eq!(store.note_key_and_clear_wrong_key(&key_a.key_id()).await.unwrap(), 0);
    assert!(store.contains(wrong_key_again.id).await.unwrap());
    assert_eq!(store.note_key_and_clear_wrong_key(&key_b.key_id()).await.unwrap(), 1);
    assert!(!store.contains(wrong_key_again.id).await.unwrap());
}

#[rstest]
#[tokio::test]
async fn remote_key_summary_reflects_remote_series_only(#[future(awt)] store: SqliteStore) {
    let local_host = HostId(uuid_v7());
    let host_a = HostId(uuid_v7());
    let host_b = HostId(uuid_v7());

    insert_log_row(&store, &RecordMeta {
        id: RecordId(uuid_v7()),
        idx: 0,
        host: local_host,
        tag: RecordTag::History,
        timestamp: 1_700_000_000_000_000_000,
        version: RecordVersion::V2,
    })
    .await;
    insert_log_row(&store, &RecordMeta {
        id: RecordId(uuid_v7()),
        idx: 0,
        host: host_a,
        tag: RecordTag::Packfile,
        timestamp: 1_700_000_000_000_000_001,
        version: RecordVersion::V1,
    })
    .await;
    insert_log_row(&store, &RecordMeta {
        id: RecordId(uuid_v7()),
        idx: 0,
        host: host_b,
        tag: RecordTag::History,
        timestamp: 1_700_000_000_000_000_002,
        version: RecordVersion::V2,
    })
    .await;

    let local_skip =
        skipped_entry(local_host, RecordTag::History, RecordVersion::V2, 1, SkipReason::WrongKey);
    let host_a_skip0 =
        skipped_entry(host_a, RecordTag::History, RecordVersion::V2, 0, SkipReason::WrongKey);
    let host_a_skip1 =
        skipped_entry(host_a, RecordTag::History, RecordVersion::V2, 1, SkipReason::WrongKey);
    store.push_skipped([&local_skip, &host_a_skip0, &host_a_skip1]).await.unwrap();

    assert_eq!(store.wrong_key_count_in(&RecordStatus::new()).await.unwrap(), 0);

    let mut remote_a = RecordStatus::new();
    remote_a.set_raw(RecordSeriesKey::new(host_a, RecordTag::History), 1);
    assert_eq!(store.wrong_key_count_in(&remote_a).await.unwrap(), 2);

    let mut remote_ab = RecordStatus::new();
    remote_ab.set_raw(RecordSeriesKey::new(host_a, RecordTag::History), 1);
    remote_ab.set_raw(RecordSeriesKey::new(host_b, RecordTag::History), 0);
    assert_eq!(store.wrong_key_count_in(&remote_ab).await.unwrap(), 2);

    let mut remote_all = RecordStatus::new();
    remote_all.set_raw(RecordSeriesKey::new(host_a, RecordTag::History), 1);
    remote_all.set_raw(RecordSeriesKey::new(local_host, RecordTag::History), 1);
    assert_eq!(store.wrong_key_count_in(&remote_all).await.unwrap(), 3);
}

#[rstest]
#[tokio::test]
async fn key_verification_is_per_key(#[future(awt)] store: SqliteStore) {
    let key_a = paseto_v4::Key::from([1u8; 32]).key_id();
    let key_b = paseto_v4::Key::from([2u8; 32]).key_id();

    assert!(!store.is_key_verified(&key_a).await.unwrap());

    store.mark_key_verified(&key_a).await.unwrap();
    assert!(store.is_key_verified(&key_a).await.unwrap());
    assert!(!store.is_key_verified(&key_b).await.unwrap());

    // A key change through either path leaves the new key unverified.
    let _ = store.record_key_and_clear_wrong_key(&key_b).await.unwrap();
    assert!(!store.is_key_verified(&key_b).await.unwrap());
    let _ = store.note_key_and_clear_wrong_key(&key_a).await.unwrap();
    assert!(store.is_key_verified(&key_a).await.unwrap());
}
