use std::collections::HashMap;

use atuin_common::encryption::paseto_v4;
use atuin_common::utils::uuid_v7;
use atuin_domain::record::{
    Host, HostId, Record, RecordSeriesKey, RecordStatus, RecordTag, RecordVersion,
};
use rstest::rstest;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{
    build_session, key, make_history_records, memory_store, mock_client, mount_remote_status,
    mount_series_records, sample_history_payload, seed_history,
};
use crate::record::sync::{SyncError, SyncMode};
use crate::record::{SkipReason, SkippedRecord};

#[rstest]
#[case::full(SyncMode::Full, 2, 2)]
#[case::upload(SyncMode::Upload, 2, 0)]
#[case::download(SyncMode::Download, 0, 2)]
#[tokio::test]
async fn sync_respects_mode(
    key: paseto_v4::Key,
    #[case] mode: SyncMode,
    #[case] expected_uploaded: u64,
    #[case] expected_downloaded: usize,
) {
    let local_host = HostId(uuid_v7());
    let remote_host = HostId(uuid_v7());

    let local_store = memory_store().await;
    seed_history(&local_store, local_host, 2).await;

    let remote_0 = Record::builder()
        .host(Host::new(remote_host))
        .version(RecordVersion::V2)
        .tag(RecordTag::History)
        .idx(0)
        .data(sample_history_payload(0))
        .build()
        .encrypt(&key);
    let remote_1 = Record::builder()
        .host(Host::new(remote_host))
        .version(RecordVersion::V2)
        .tag(RecordTag::History)
        .idx(1)
        .data(sample_history_payload(1))
        .build()
        .encrypt(&key);

    let mut remote_tags = HashMap::new();
    remote_tags.insert(RecordTag::History, 1);
    let mut hosts = HashMap::new();
    hosts.insert(remote_host, remote_tags);
    let remote_status = RecordStatus { hosts };

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/record"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Atuin-Version", env!("CARGO_PKG_VERSION"))
                .set_body_json(&remote_status),
        )
        .mount(&server)
        .await;
    // Every mode probes the key once with count=1; downloading modes fetch both records.
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .and(query_param("count", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(vec![remote_0.clone()]))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .and(query_param("count", "2"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(vec![remote_0.clone(), remote_1.clone()]),
        )
        .expect(u64::from(expected_downloaded > 0))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v0/record"))
        .respond_with(ResponseTemplate::new(200))
        .expect(u64::from(expected_uploaded > 0))
        .mount(&server)
        .await;

    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), local_store.clone()).await.with_mode(mode);

    let (uploaded, downloaded) = session.keyed(&key).sync().await.unwrap();
    assert_eq!(uploaded, expected_uploaded);
    assert_eq!(downloaded.len(), expected_downloaded);

    let remote_series = RecordSeriesKey::new(remote_host, RecordTag::History);
    assert_eq!(
        local_store.last_meta(&remote_series).await.unwrap().is_some(),
        expected_downloaded > 0
    );
}

#[rstest]
#[tokio::test]
async fn sync_mode_upload_rejects_wrong_key_before_uploading(key: paseto_v4::Key) {
    let wrong_key = paseto_v4::Key::generate();
    let local_host = HostId(uuid_v7());
    let remote_host = HostId(uuid_v7());

    let local_store = memory_store().await;
    seed_history(&local_store, local_host, 1).await;

    let remote_0 = Record::builder()
        .host(Host::new(remote_host))
        .version(RecordVersion::V2)
        .tag(RecordTag::History)
        .idx(0)
        .data(sample_history_payload(0))
        .build()
        .encrypt(&key);

    let mut remote_tags = HashMap::new();
    remote_tags.insert(RecordTag::History, 0);
    let mut hosts = HashMap::new();
    hosts.insert(remote_host, remote_tags);
    let remote_status = RecordStatus { hosts };

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/record"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Atuin-Version", env!("CARGO_PKG_VERSION"))
                .set_body_json(&remote_status),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .and(query_param("count", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(vec![remote_0]))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v0/record"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), local_store).await.with_mode(SyncMode::Upload);

    let err = session.keyed(&wrong_key).sync().await.unwrap_err();
    assert!(matches!(err, SyncError::WrongKey), "expected WrongKey, got {err:?}");
}

#[rstest]
#[tokio::test]
async fn sync_mode_off_refuses_to_sync(key: paseto_v4::Key) {
    let server = MockServer::start().await;
    let addr: url::Url = server.uri().parse().unwrap();
    let session =
        build_session(mock_client(&addr), memory_store().await).await.with_mode(SyncMode::Off);

    let err = session.keyed(&key).sync().await.unwrap_err();
    assert!(matches!(err, SyncError::Disabled), "expected Disabled, got {err:?}");
}

/// Sync retries the `unknown_version` rows that this build decodes, but only when the sync mode
/// downloads the records again.
#[rstest]
#[tokio::test]
async fn sync_retries_supported_unknown_versions_only_when_it_downloads(
    key: paseto_v4::Key,
    #[values(SyncMode::Full, SyncMode::Download, SyncMode::Upload)] mode: SyncMode,
) {
    let host = HostId(uuid_v7());
    let series = RecordSeriesKey::new(host, RecordTag::History);
    let remote = make_history_records(host, &key, 1);
    let skipped = SkippedRecord::from_record(&remote[0], SkipReason::UnknownVersion);

    let store = memory_store().await;
    store.push_skipped([&skipped]).await.unwrap();

    let server = MockServer::start().await;
    mount_remote_status(&server, &RecordStatus {
        hosts: HashMap::from([(host, HashMap::from([(RecordTag::History, 0)]))]),
    })
    .await;
    mount_series_records(&server, &series, &remote).await;

    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), store.clone()).await.with_mode(mode);
    session.keyed(&key).sync().await.unwrap();

    let counts = store.skipped_counts().await.unwrap();
    if mode.downloads() {
        assert_eq!(counts.unknown_version, 0);
        assert!(store.contains(skipped.id).await.unwrap(), "the retry downloads the record again");
        assert!(store.meta(skipped.id).await.unwrap().is_some());
    } else {
        assert_eq!(counts.unknown_version, 1);
        assert_eq!(store.meta(skipped.id).await.unwrap(), None);
    }
}
