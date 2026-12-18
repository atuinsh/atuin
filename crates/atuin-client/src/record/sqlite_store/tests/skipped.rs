//! Tests for skipped-record bookkeeping and retries.

use super::*;

#[rstest]
#[tokio::test]
async fn skipped_rows_hold_log_slots_and_stay_out_of_meta_reads(#[future(awt)] store: SqliteStore) {
    let host = HostId(uuid_v7());
    let series = RecordSeriesKey::new(host, RecordTag::History);

    let meta0 = RecordMeta {
        id: RecordId(uuid_v7()),
        idx: 0,
        host,
        tag: RecordTag::History,
        timestamp: 1_700_000_000_000_000_000,
        version: RecordVersion::V2,
    };
    let skip1 = skipped_entry(host, RecordTag::History, RecordVersion::V2, 1, SkipReason::WrongKey);
    let meta2 = RecordMeta {
        id: RecordId(uuid_v7()),
        idx: 2,
        host,
        tag: RecordTag::History,
        timestamp: 1_700_000_000_000_000_002,
        version: RecordVersion::V2,
    };

    insert_log_row(&store, &meta0).await;
    insert_log_row(&store, &meta2).await;
    store.push_skipped([&skip1]).await.unwrap();

    let status = store.status().await.unwrap();
    assert_eq!(status.get(&series), Some(2));
    assert_eq!(store.first_gap(&series, 0).await.unwrap(), 3);
    assert_eq!(store.last_idx(&series).await.unwrap(), Some(2));

    let skip3 = skipped_entry(host, RecordTag::History, RecordVersion::V2, 3, SkipReason::Corrupt);
    store.push_skipped([&skip3]).await.unwrap();

    assert_eq!(store.last_idx(&series).await.unwrap(), Some(3));
    assert_eq!(store.last_meta(&series).await.unwrap(), Some(meta2.clone()));

    assert_eq!(store.count_in(&series, &(0..4)).await.unwrap(), 4);
    assert_eq!(store.len(&series).await.unwrap(), 4);
    assert_eq!(store.len_all().await.unwrap(), 4);
    assert!(store.contains(skip1.id).await.unwrap());
    assert!(store.contains(skip3.id).await.unwrap());

    assert_eq!(store.meta(skip1.id).await.unwrap(), None);
    assert_eq!(store.meta(meta0.id).await.unwrap(), Some(meta0.clone()));
    assert_eq!(store.idx_meta(&series, 1).await.unwrap(), None);
    assert_eq!(store.idx_meta(&series, 2).await.unwrap(), Some(meta2.clone()));

    let next_ids: Vec<_> =
        store.next_meta(&series, 0, 10).await.unwrap().into_iter().map(|meta| meta.id).collect();
    assert_eq!(next_ids, vec![meta0.id, meta2.id]);

    let tagged_ids: Vec<_> = store
        .all_meta_tagged(&RecordTag::History)
        .await
        .unwrap()
        .into_iter()
        .map(|meta| meta.id)
        .collect();
    assert_eq!(tagged_ids, vec![meta0.id, meta2.id]);

    assert_eq!(store.len_tag(&RecordTag::History).await.unwrap(), 2);

    // A skipped row at idx 0 is also excluded from `first_meta`.
    let skip_first_series = RecordSeriesKey::new(HostId(uuid_v7()), RecordTag::History);
    let skip0 = skipped_entry(
        skip_first_series.host_id,
        RecordTag::History,
        RecordVersion::V2,
        0,
        SkipReason::Corrupt,
    );
    store.push_skipped([&skip0]).await.unwrap();
    assert_eq!(store.first_meta(&skip_first_series).await.unwrap(), None);

    // `compact` preserves skipped rows.
    store.compact().await.unwrap();
    assert!(store.contains(skip1.id).await.unwrap());
}

#[rstest]
#[tokio::test]
async fn clear_skipped_deletes_only_the_requested_reason(#[future(awt)] store: SqliteStore) {
    let empty = store.skipped_counts().await.unwrap();
    assert!(empty.is_empty());
    assert_eq!(empty.total(), 0);

    let host = HostId(uuid_v7());
    let series = RecordSeriesKey::new(host, RecordTag::History);

    insert_log_row(&store, &RecordMeta {
        id: RecordId(uuid_v7()),
        idx: 0,
        host,
        tag: RecordTag::History,
        timestamp: 1_700_000_000_000_000_000,
        version: RecordVersion::V2,
    })
    .await;
    let entries = [
        skipped_entry(host, RecordTag::History, RecordVersion::V2, 1, SkipReason::WrongKey),
        skipped_entry(host, RecordTag::History, RecordVersion::V2, 2, SkipReason::Corrupt),
        skipped_entry(host, RecordTag::History, RecordVersion::V3, 3, SkipReason::UnknownVersion),
    ];
    store.push_skipped(&entries).await.unwrap();

    let before = store.skipped_counts().await.unwrap();
    assert_eq!(before, SkippedCounts {
        wrong_key: 1,
        corrupt: 1,
        unknown_version: 1,
    });
    assert_eq!(before.total(), 3);
    assert!(!before.is_empty());

    let cleared = store.clear_skipped(SkipReason::WrongKey).await.unwrap();
    assert_eq!(cleared, 1);
    assert_eq!(store.first_gap(&series, 0).await.unwrap(), 1);
    assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts {
        wrong_key: 0,
        corrupt: 1,
        unknown_version: 1,
    });
}

#[rstest]
#[tokio::test]
async fn retry_supported_unknown_versions_deletes_only_supported_pairs(
    #[future(awt)] store: SqliteStore,
) {
    let host = HostId(uuid_v7());
    let supported_unknown =
        skipped_entry(host, RecordTag::History, RecordVersion::V2, 0, SkipReason::UnknownVersion);
    let unsupported_version =
        skipped_entry(host, RecordTag::History, RecordVersion::V3, 1, SkipReason::UnknownVersion);
    let unsupported_tag = skipped_entry(
        host,
        RecordTag::Other("future".to_owned()),
        RecordVersion::V0,
        0,
        SkipReason::UnknownVersion,
    );
    let wrong_key =
        skipped_entry(host, RecordTag::History, RecordVersion::V2, 2, SkipReason::WrongKey);

    store
        .push_skipped([&supported_unknown, &unsupported_version, &unsupported_tag, &wrong_key])
        .await
        .unwrap();

    assert_eq!(store.retry_supported_unknown_versions().await.unwrap(), 1);

    assert!(!store.contains(supported_unknown.id).await.unwrap());
    assert!(store.contains(unsupported_version.id).await.unwrap());
    assert!(store.contains(unsupported_tag.id).await.unwrap());
    assert!(store.contains(wrong_key.id).await.unwrap());
    assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts {
        wrong_key: 1,
        corrupt: 0,
        unknown_version: 2,
    });
}

#[rstest]
#[tokio::test]
async fn retry_unknown_versions_avoids_writes_and_runs_once_per_fingerprint() {
    let ro = open_read_only_store(async |writer| {
        let rec = record();
        writer.push_legacy_record(&rec).await.unwrap();
    })
    .await;
    assert_eq!(ro.store.retry_unknown_versions_if_decoder_changed().await.unwrap(), 0);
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

    // A changed fingerprint retries supported `unknown_version` rows once, even when the
    // build version stays the same.
    let mem_store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
    let host = HostId(uuid_v7());

    let first =
        skipped_entry(host, RecordTag::History, RecordVersion::V2, 0, SkipReason::UnknownVersion);
    mem_store.push_skipped([&first]).await.unwrap();
    assert_eq!(
        mem_store.retry_unknown_versions_for_fingerprint("18.25.1+decode.1").await.unwrap(),
        1
    );

    let second =
        skipped_entry(host, RecordTag::History, RecordVersion::V2, 1, SkipReason::UnknownVersion);
    mem_store.push_skipped([&second]).await.unwrap();
    assert_eq!(
        mem_store.retry_unknown_versions_for_fingerprint("18.25.1+decode.1").await.unwrap(),
        0
    );
    assert!(mem_store.contains(second.id).await.unwrap());

    assert_eq!(
        mem_store.retry_unknown_versions_for_fingerprint("18.25.1+decode.2").await.unwrap(),
        1
    );
    assert!(!mem_store.contains(second.id).await.unwrap());
}

async fn next_local_idx(store: &SqliteStore, series: &RecordSeriesKey) -> RecordIdx {
    // Dropping the append rolls the appended record back.
    let version = RecordVersion::V0;
    let mut append = store.begin_local_append(series.host_id, &series.tag, &version).await.unwrap();
    append.append().await.unwrap().idx
}

#[rstest]
#[case::wrong_key(SkipReason::WrongKey)]
#[case::corrupt(SkipReason::Corrupt)]
#[case::unknown_version(SkipReason::UnknownVersion)]
#[tokio::test]
async fn next_idx_stays_above_rows_that_a_retry_deleted(
    #[future(awt)] store: SqliteStore,
    #[case] reason: SkipReason,
) {
    let host = HostId(uuid_v7());
    let series = RecordSeriesKey::new(host, RecordTag::History);
    insert_log_row(&store, &RecordMeta {
        id: RecordId(uuid_v7()),
        idx: 0,
        host,
        tag: RecordTag::History,
        timestamp: 1_700_000_000_000_000_000,
        version: RecordVersion::V2,
    })
    .await;
    let tail =
        [1, 2].map(|idx| skipped_entry(host, RecordTag::History, RecordVersion::V2, idx, reason));
    store.push_skipped(&tail).await.unwrap();
    assert_eq!(next_local_idx(&store, &series).await, 3);

    match reason {
        SkipReason::WrongKey => {
            let key_id = paseto_v4::Key::generate().key_id();
            assert_eq!(store.record_key_and_clear_wrong_key(&key_id).await.unwrap(), 2);
        }
        SkipReason::Corrupt => store.purge().await.unwrap(),
        SkipReason::UnknownVersion => {
            assert_eq!(store.retry_supported_unknown_versions().await.unwrap(), 2);
        }
    }
    assert_eq!(store.last_idx(&series).await.unwrap(), Some(0));
    assert_eq!(next_local_idx(&store, &series).await, 3);

    // Another series of the same host keeps its own index.
    let kv = RecordSeriesKey::new(host, RecordTag::Kv);
    assert_eq!(next_local_idx(&store, &kv).await, 0);

    store.delete_all().await.unwrap();
    assert_eq!(next_local_idx(&store, &series).await, 0);
}

#[rstest]
#[tokio::test]
async fn clear_retry_series_keeps_a_retry_that_was_queued_again(#[future(awt)] store: SqliteStore) {
    let host = HostId(uuid_v7());
    let series = RecordSeriesKey::new(host, RecordTag::History);
    let key_id = paseto_v4::Key::generate().key_id();
    let wrong_key =
        |idx| skipped_entry(host, RecordTag::History, RecordVersion::V2, idx, SkipReason::WrongKey);

    assert_eq!(store.queued_retry(&series).await.unwrap(), None);
    store.push_skipped([&wrong_key(0)]).await.unwrap();
    let _ = store.record_key_and_clear_wrong_key(&key_id).await.unwrap();
    let observed = store.queued_retry(&series).await.unwrap().unwrap();

    store.push_skipped([&wrong_key(1)]).await.unwrap();
    let _ = store.record_key_and_clear_wrong_key(&key_id).await.unwrap();
    let requeued = store.queued_retry(&series).await.unwrap().unwrap();
    assert_ne!(requeued, observed);

    store.clear_retry_series(&series, observed).await.unwrap();
    assert_eq!(store.retry_series().await.unwrap(), vec![series.clone()]);

    store.clear_retry_series(&series, requeued).await.unwrap();
    assert!(store.retry_series().await.unwrap().is_empty());
}

async fn clear_queued_retry(store: &SqliteStore, series: &RecordSeriesKey) {
    let generation = store.queued_retry(series).await.unwrap().unwrap();
    store.clear_retry_series(series, generation).await.unwrap();
}

#[rstest]
#[tokio::test]
async fn retry_series_records_deleted_series_and_clears(#[future(awt)] store: SqliteStore) {
    let old_key = paseto_v4::Key::generate();
    let new_key = paseto_v4::Key::generate();
    let host_a = HostId(uuid_v7());
    let host_b = HostId(uuid_v7());
    let history_a = RecordSeriesKey::new(host_a, RecordTag::History);
    let kv_a = RecordSeriesKey::new(host_a, RecordTag::Kv);
    let history_b = RecordSeriesKey::new(host_b, RecordTag::History);
    let kv_b = RecordSeriesKey::new(host_b, RecordTag::Kv);

    // `clear_skipped` records only series that had matching rows deleted.
    let skip_a =
        skipped_entry(host_a, RecordTag::History, RecordVersion::V2, 1, SkipReason::Corrupt);
    let skip_b =
        skipped_entry(host_b, RecordTag::History, RecordVersion::V2, 0, SkipReason::WrongKey);
    store.push_skipped([&skip_a, &skip_b]).await.unwrap();
    assert_eq!(store.clear_skipped(SkipReason::Corrupt).await.unwrap(), 1);
    assert_eq!(store.retry_series().await.unwrap(), vec![history_a.clone()]);
    clear_queued_retry(&store, &history_a).await;
    assert!(store.retry_series().await.unwrap().is_empty());

    // `retry_supported_unknown_versions` records only supported series.
    let supported_unknown =
        skipped_entry(host_a, RecordTag::History, RecordVersion::V2, 1, SkipReason::UnknownVersion);
    let unsupported_unknown =
        skipped_entry(host_b, RecordTag::History, RecordVersion::V3, 1, SkipReason::UnknownVersion);
    store.push_skipped([&supported_unknown, &unsupported_unknown]).await.unwrap();
    assert_eq!(store.retry_supported_unknown_versions().await.unwrap(), 1);
    assert_eq!(store.retry_series().await.unwrap(), vec![history_a.clone()]);
    clear_queued_retry(&store, &history_a).await;

    // `retry_unknown_versions_for_fingerprint` records deleted series for a new fingerprint.
    let upgraded_unknown =
        skipped_entry(host_a, RecordTag::Kv, RecordVersion::V1, 0, SkipReason::UnknownVersion);
    store.push_skipped([&upgraded_unknown]).await.unwrap();
    assert_eq!(store.retry_unknown_versions_for_fingerprint("18.26.0+decode.1").await.unwrap(), 1);
    assert_eq!(store.retry_series().await.unwrap(), vec![kv_a.clone()]);
    clear_queued_retry(&store, &kv_a).await;

    // `note_key_and_clear_wrong_key` records deleted series only after a key change.
    assert_eq!(store.note_key_and_clear_wrong_key(&old_key.key_id()).await.unwrap(), 0);
    assert!(store.retry_series().await.unwrap().is_empty());
    assert_eq!(store.note_key_and_clear_wrong_key(&new_key.key_id()).await.unwrap(), 1);
    assert_eq!(store.retry_series().await.unwrap(), vec![history_b.clone()]);
    clear_queued_retry(&store, &history_b).await;

    // `purge` records series from deleted `wrong_key`/`corrupt` skipped rows.
    let corrupt_kv =
        skipped_entry(host_a, RecordTag::Kv, RecordVersion::V1, 2, SkipReason::Corrupt);
    let wrong_key_kv_b =
        skipped_entry(host_b, RecordTag::Kv, RecordVersion::V1, 0, SkipReason::WrongKey);
    store.push_skipped([&corrupt_kv, &wrong_key_kv_b]).await.unwrap();
    store.purge().await.unwrap();
    let mut expected_purged = vec![kv_a, kv_b];
    expected_purged.sort();
    let mut actual_purged = store.retry_series().await.unwrap();
    actual_purged.sort();
    assert_eq!(actual_purged, expected_purged);

    // `delete_all` clears `retry_series` alongside `store`.
    store.delete_all().await.unwrap();
    assert!(store.retry_series().await.unwrap().is_empty());
}

#[rstest]
#[tokio::test]
async fn push_skipped_chunks_large_batches_lazily(#[future(awt)] store: SqliteStore) {
    let host = HostId(uuid_v7());
    let series = RecordSeriesKey::new(host, RecordTag::History);
    let rows_per_insert = (store.sqlite.info().await.variable_number_limit() / 7).max(1);
    let total = rows_per_insert + 5;

    let entries: Vec<SkippedRecord> = (0..total)
        .map(|idx| {
            let idx = u64::try_from(idx).unwrap();
            let reason = if idx % 2 == 0 {
                SkipReason::WrongKey
            } else {
                SkipReason::Corrupt
            };
            skipped_entry(host, RecordTag::History, RecordVersion::V2, idx, reason)
        })
        .collect();

    store.push_skipped(std::iter::empty::<&SkippedRecord>()).await.unwrap();
    assert_eq!(store.len_all().await.unwrap(), 0);

    store.push_skipped(&entries).await.unwrap();

    let expected_total = u64::try_from(total).unwrap();
    assert_eq!(store.len_all().await.unwrap(), expected_total);
    assert_eq!(store.last_idx(&series).await.unwrap(), Some(expected_total - 1));
    let counts = store.skipped_counts().await.unwrap();
    assert_eq!(counts.wrong_key + counts.corrupt, expected_total);
}

#[rstest]
#[tokio::test]
async fn retrying_payloadless_skipped_rows_still_deletes_them(#[future(awt)] store: SqliteStore) {
    let host = HostId(uuid_v7());
    let skipped = skipped_entry(host, RecordTag::Kv, RecordVersion::V1, 0, SkipReason::WrongKey);
    store.push_skipped([&skipped]).await.unwrap();

    assert_eq!(store.clear_skipped(SkipReason::WrongKey).await.unwrap(), 1);
    assert!(!store.contains(skipped.id).await.unwrap());
    assert_eq!(store.retry_series().await.unwrap(), vec![RecordSeriesKey::new(
        host,
        RecordTag::Kv
    )]);
}

/// A retry deletes a legacy row that the migration skipped, so that sync downloads its record
/// again.
#[rstest]
#[tokio::test]
async fn retrying_a_skipped_legacy_row_deletes_it_and_queues_its_series(
    #[future(awt)] store: SqliteStore,
) {
    let key = paseto_v4::Key::generate();
    let host = HostId(uuid_v7());
    let record = legacy_kv_record(host, 0, &paseto_v4::Key::generate());
    store.push_legacy_record(&record).await.unwrap();
    assert_eq!(store.note_key_and_clear_wrong_key(&key.key_id()).await.unwrap(), 0);
    assert_eq!(
        store.migrate_legacy_small_tags(&key, None).await.unwrap(),
        SmallTagsMigrationStats {
            migrated: 0,
            skipped: 1,
        }
    );

    let new_key = paseto_v4::Key::generate();
    assert_eq!(store.note_key_and_clear_wrong_key(&new_key.key_id()).await.unwrap(), 1);

    assert!(!store.contains(record.id).await.unwrap());
    assert_eq!(store.retry_series().await.unwrap(), [RecordSeriesKey::new(host, RecordTag::Kv)]);
}
