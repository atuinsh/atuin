use atuin_common::encryption::paseto_v4;
use atuin_common::utils::uuid_v7;
use atuin_domain::caps::{CapServer, CapabilitiesCap, PackfileCap};
use atuin_domain::record::{EncryptedData, HostId, Record, RecordIdx, RecordSeriesKey, RecordTag};
use rstest::*;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{
    build_session, key, make_history_records, memory_store, mock_client, mount_packfile,
    packed_packfile, server,
};
use crate::record::sync::Operation;

/// Mount `/api/v0/capabilities` returning the given verbatim body string.
async fn mount_caps_body(server: &MockServer, body: String) {
    Mock::given(method("GET"))
        .and(path("/api/v0/capabilities"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(server)
        .await;
}

/// Build `count` loose encrypted HISTORY records (idx `0..count`) as a server would serve them.
fn loose_history(host: HostId, key: &paseto_v4::Key, count: u64) -> Vec<Record<EncryptedData>> {
    make_history_records(host, key, count)
}

/// A single PACKFILE download op covering `remote` manifests from `host`.
fn packfile_download_op(host: HostId, remote: RecordIdx) -> Operation {
    Operation::Download {
        remote,
        series: RecordSeriesKey::new(host, RecordTag::Packfile),
    }
}

#[rstest]
#[tokio::test]
async fn packfile_op_runs_when_server_advertises_cap(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let host = HostId(uuid_v7());
    let (manifest, blob) = packed_packfile(host, &key, 3).await;

    let server = server.await;
    let caps = CapServer::new()
        .add(CapabilitiesCap { version: 1 })
        .unwrap()
        .add(PackfileCap {
            version: 1,
            record_count: 500,
        })
        .unwrap();
    mount_caps_body(&server, caps.body().to_owned()).await;
    mount_packfile(&server, &manifest, blob).await;

    let down = memory_store().await;
    let addr: url::Url = server.uri().parse().unwrap();
    let client = mock_client(&addr);

    build_session(client, down.clone())
        .await
        .keyed(&key)
        .sync_remote(vec![packfile_download_op(host, 3)])
        .await
        .unwrap();

    // Cap advertised -> the whole packfile op ran: the manifest was persisted and its history
    // was expanded into the store.
    assert!(
        down.last_meta(&RecordSeriesKey::new(host, RecordTag::Packfile)).await.unwrap().is_some()
    );
    assert_eq!(
        down.next_meta(&RecordSeriesKey::new(host, RecordTag::History), 0, 3).await.unwrap().len(),
        3
    );
}

#[rstest]
#[tokio::test]
async fn absent_cap_skips_packfile_but_loose_history_still_syncs(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let host = HostId(uuid_v7());
    let (manifest, blob) = packed_packfile(host, &key, 3).await;

    let server = server.await;
    // Caps advertised, but NO PackfileCap -> get_server::<PackfileCap>() == Ok(None).
    let caps = CapServer::new().add(CapabilitiesCap { version: 1 }).unwrap();
    mount_caps_body(&server, caps.body().to_owned()).await;
    // Tag-scoped packfile mocks (not `mount_packfile`, whose start=0 matcher is tag-agnostic and
    // would collide with the history op). They exist so that, were the gate broken, the
    // packfile op would succeed and persist the manifest -- making the negative assertion
    // meaningful.
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .and(query_param("tag", RecordTag::Packfile.as_str()))
        .and(query_param("start", "0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(vec![manifest.clone()]))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .and(query_param("tag", RecordTag::Packfile.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<Record<EncryptedData>>::new()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v0/packfiles/{}", manifest.id.0)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "download_url": format!("{}/download/abc", server.uri()) })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/download/abc"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(blob))
        .mount(&server)
        .await;
    // A parallel loose-history op that the server does serve.
    let loose = loose_history(host, &key, 3);
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .and(query_param("tag", RecordTag::History.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(loose))
        .mount(&server)
        .await;

    let down = memory_store().await;
    let addr: url::Url = server.uri().parse().unwrap();
    let client = mock_client(&addr);

    build_session(client, down.clone())
        .await
        .keyed(&key)
        .sync_remote(vec![packfile_download_op(host, 3), Operation::Download {
            remote: 3,
            series: RecordSeriesKey::new(host, RecordTag::History),
        }])
        .await
        .unwrap();

    // Packfile op skipped: manifest not persisted. Loose history still synced (no data loss).
    assert!(
        down.last_meta(&RecordSeriesKey::new(host, RecordTag::Packfile)).await.unwrap().is_none()
    );
    assert_eq!(
        down.next_meta(&RecordSeriesKey::new(host, RecordTag::History), 0, 3).await.unwrap().len(),
        3
    );
}

fn caps_without_packfile() -> String {
    CapServer::new().add(CapabilitiesCap { version: 1 }).unwrap().body().to_owned()
}

fn malformed_caps_body() -> String {
    serde_json::json!({
        "version": "x",
        "capabilities": { "sh.atuin.server/records.packfile": { "unexpected": true } }
    })
    .to_string()
}

#[rstest]
#[case::not_fetched(None)]
#[case::no_packfile_cap(Some(caps_without_packfile()))]
#[case::malformed(Some(malformed_caps_body()))]
#[tokio::test]
async fn bad_cap_skips_packfile_op(
    key: paseto_v4::Key,
    #[future] server: MockServer,
    #[case] caps_body: Option<String>,
) {
    let host = HostId(uuid_v7());
    let (manifest, blob) = packed_packfile(host, &key, 3).await;

    let server = server.await;
    if let Some(body) = caps_body {
        mount_caps_body(&server, body).await;
    }
    mount_packfile(&server, &manifest, blob).await;

    let down = memory_store().await;
    let addr: url::Url = server.uri().parse().unwrap();
    let client = mock_client(&addr);

    build_session(client, down.clone())
        .await
        .keyed(&key)
        .sync_remote(vec![packfile_download_op(host, 3)])
        .await
        .unwrap();

    assert!(
        down.last_meta(&RecordSeriesKey::new(host, RecordTag::Packfile)).await.unwrap().is_none()
    );
    let requests = server.received_requests().await.unwrap();
    assert!(
        !requests.iter().any(|r| r.url.path().starts_with("/api/v0/packfiles")),
        "no /api/v0/packfiles request must be made when packfiles are gated off"
    );
}
