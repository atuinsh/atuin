//! Tests for reads of the record log.

use super::*;

#[rstest]
#[tokio::test]
async fn meta_queries_and_delete_cover_log_and_legacy_payloads(
    #[future(awt)] store: SqliteStore,
    record: Record<paseto_v4::EncryptedData>,
) {
    let series = record.series_key();
    let expected_meta = RecordMeta {
        id: record.id,
        idx: record.idx,
        host: record.host.id,
        tag: record.tag.clone(),
        timestamp: record.timestamp,
        version: record.version.clone(),
    };

    store.push_legacy_record(&record).await.unwrap();

    assert_eq!(store.meta(record.id).await.unwrap(), Some(expected_meta.clone()));
    assert_eq!(store.idx_meta(&series, 0).await.unwrap(), Some(expected_meta.clone()));
    assert_eq!(store.first_meta(&series).await.unwrap(), Some(expected_meta.clone()));
    assert_eq!(store.last_meta(&series).await.unwrap(), Some(expected_meta.clone()));
    assert_eq!(store.all_meta_tagged(&record.tag).await.unwrap(), vec![expected_meta]);
    assert_eq!(store.len(&series).await.unwrap(), 1);
    assert_eq!(store.len_tag(&record.tag).await.unwrap(), 1);
    assert!(store.has_any_legacy_payloads().await.unwrap());

    store.delete(record.id).await.unwrap();
    assert!(!store.contains(record.id).await.unwrap());
    assert_eq!(store.meta(record.id).await.unwrap(), None);
    assert!(!store.has_any_legacy_payloads().await.unwrap());
}

#[rstest]
#[tokio::test]
async fn first_gap_finds_the_contiguous_frontier(#[future(awt)] store: SqliteStore) {
    let host = HostId(uuid_v7());
    let tag = RecordTag::History;
    let series = RecordSeriesKey::new(host, tag.clone());

    let at = |idx: u64| RecordMeta {
        id: RecordId(uuid_v7()),
        idx,
        host,
        tag: tag.clone(),
        timestamp: 1_700_000_000_000_000_000 + idx,
        version: RecordVersion::V2,
    };

    // Empty stream -> frontier is 0.
    assert_eq!(store.first_gap(&series, 0).await.unwrap(), 0);

    // Contiguous 0,1,2 -> frontier is the next idx, 3.
    for idx in [0, 1, 2] {
        insert_log_row(&store, &at(idx)).await;
    }
    assert_eq!(store.first_gap(&series, 0).await.unwrap(), 3);

    // Add 4,5 without 3: the frontier drops back to the hole, not the head + 1.
    for idx in [4, 5] {
        insert_log_row(&store, &at(idx)).await;
    }
    assert_eq!(store.first_gap(&series, 0).await.unwrap(), 3);
}

#[rstest]
#[tokio::test]
async fn len_different_tags(#[future(awt)] store: SqliteStore) {
    let first = record();
    let second = record();
    store.push_legacy_record(&first).await.unwrap();
    store.push_legacy_record(&second).await.unwrap();

    assert_eq!(store.len(&first.series_key()).await.unwrap(), 1);
    assert_eq!(store.len(&second.series_key()).await.unwrap(), 1);
}

#[rstest]
#[tokio::test]
async fn next_present_idx_skips_holes(#[future(awt)] store: SqliteStore) {
    let host = HostId(uuid_v7());
    let series = RecordSeriesKey::new(host, RecordTag::History);
    for idx in [0, 3] {
        insert_log_row(&store, &RecordMeta {
            id: RecordId(uuid_v7()),
            idx,
            host,
            tag: RecordTag::History,
            timestamp: 1_700_000_000_000_000_000,
            version: RecordVersion::V2,
        })
        .await;
    }
    store
        .push_skipped([&skipped_entry(
            host,
            RecordTag::History,
            RecordVersion::V2,
            5,
            SkipReason::WrongKey,
        )])
        .await
        .unwrap();

    assert_eq!(store.next_present_idx(&series, 0).await.unwrap(), Some(3));
    assert_eq!(store.next_present_idx(&series, 1).await.unwrap(), Some(3));
    assert_eq!(store.next_present_idx(&series, 3).await.unwrap(), Some(5));
    assert_eq!(store.next_present_idx(&series, 5).await.unwrap(), None);
}

#[rstest]
#[tokio::test]
async fn len_tag_uses_covering_and_skipped_indexes(#[future(awt)] store: SqliteStore) {
    let host = HostId(uuid_v7());

    insert_log_row(&store, &RecordMeta {
        id: RecordId(uuid_v7()),
        idx: 0,
        host,
        tag: RecordTag::History,
        timestamp: 1_700_000_000_000_000_000,
        version: RecordVersion::V2,
    })
    .await;
    insert_log_row(&store, &RecordMeta {
        id: RecordId(uuid_v7()),
        idx: 2,
        host,
        tag: RecordTag::History,
        timestamp: 1_700_000_000_000_000_002,
        version: RecordVersion::V2,
    })
    .await;
    let skip_history =
        skipped_entry(host, RecordTag::History, RecordVersion::V2, 1, SkipReason::WrongKey);
    let skip_kv = skipped_entry(host, RecordTag::Kv, RecordVersion::V1, 0, SkipReason::Corrupt);
    store.push_skipped([&skip_history, &skip_kv]).await.unwrap();
    assert_eq!(store.len_tag(&RecordTag::History).await.unwrap(), 2);
    assert_eq!(store.len_tag(&RecordTag::Kv).await.unwrap(), 0);

    #[derive(sqlx::FromRow)]
    struct QueryPlanRow {
        detail: String,
    }

    let plan_rows: Vec<QueryPlanRow> = db::query_as(sqlx::AssertSqlSafe(format!(
        "explain query plan {}",
        crate::record::sqlite_store::queries::LEN_TAG_SQL
    )))
    .bind(RecordTag::History.as_str())
    .fetch_all(store.sqlite.pool())
    .await
    .unwrap();
    let details: Vec<&str> = plan_rows.iter().map(|row| row.detail.as_str()).collect();
    assert!(
        details.iter().any(|d| d.contains("COVERING INDEX idx_store_tag_timestamp")),
        "expected covering index scan on idx_store_tag_timestamp, got: {details:?}"
    );
    assert!(
        details.iter().any(|d| d.contains("idx_store_skipped")),
        "expected partial index scan on idx_store_skipped, got: {details:?}"
    );
    assert!(
        !details.iter().any(|d| d.starts_with("SCAN store")),
        "unexpected full table scan in query plan: {details:?}"
    );
}
