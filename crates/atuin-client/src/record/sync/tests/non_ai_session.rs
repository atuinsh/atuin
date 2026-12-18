use atuin_common::encryption::paseto_v4;
use atuin_common::utils::uuid_v7;
use atuin_domain::record::{HostId, RecordId, RecordSeriesKey, RecordTag, RecordVersion};
use rstest::rstest;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{build_session, key, memory_store, mock_client, posted_records, server};
use crate::record::sqlite_store::RecordMeta;

#[rstest]
#[tokio::test]
async fn sync_upload_skips_ai_session_without_ai_feature(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let host = HostId(uuid_v7());
    let id = RecordId(uuid_v7());
    let series = RecordSeriesKey::new(host, RecordTag::AiSession);
    let store = memory_store().await;

    let mut tx = store.begin_log_tx().await.unwrap();
    tx.insert(&RecordMeta {
        id,
        idx: 0,
        host,
        tag: RecordTag::AiSession,
        timestamp: 1,
        version: RecordVersion::V2,
    })
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let server = server.await;
    Mock::given(method("POST"))
        .and(path("/api/v0/record"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), store).await;

    let uploaded = session.keyed(&key).sync_upload(&series, 0, None).await.unwrap();
    assert_eq!(uploaded, 0);
    assert!(posted_records(&server).await.is_empty());
}
