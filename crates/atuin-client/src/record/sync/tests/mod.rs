//! Tests for sync, with the fixtures that several test modules share.

use std::collections::HashMap;

use atuin_common::encryption::paseto_v4;
use atuin_common::utils::uuid_v7;
use atuin_domain::api::{ATUIN_CARGO_VERSION, ATUIN_HEADER_VERSION};
use atuin_domain::caps::PackfileCap;
use atuin_domain::record::{
    CmdOrigin, DecryptedData, EncryptedData, Host, HostId, Record, RecordId, RecordVersion,
};
use easy_cast::Conv;
use jiff::{SignedDuration, Timestamp};
use rstest::*;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::api_client::{AuthToken, Client, caps_client_anonymous};
use crate::history::store::{HistoryRecord, HistoryStore};
use crate::history::{History, HistoryId};
use crate::packfile::record::{PackManifestRecordView, load_manifest_for_upload};
use crate::packfile::try_pack;
use crate::record::sqlite_store::SqliteStore;
use crate::settings::test_local_timeout;

#[cfg(feature = "ai")]
mod ai_session;
mod fake_remote;
mod guard;
mod history_packfile;
#[cfg(not(feature = "ai"))]
mod non_ai_session;
mod operations;
mod packfile;
mod packfile_capability;
mod page_size;
mod pull_push;
mod small_tags;
mod sync_mode;

/// A single fixed encryption key. The specific bytes are arbitrary in these tests -- each one
/// packs and unpacks with the same key -- so one shared value keeps setup uniform.
#[fixture]
fn key() -> paseto_v4::Key {
    paseto_v4::Key::from([7u8; 32])
}

fn key_one() -> paseto_v4::Key {
    paseto_v4::Key::from([1u8; 32])
}

fn key_two() -> paseto_v4::Key {
    paseto_v4::Key::from([2u8; 32])
}

fn local_host() -> HostId {
    HostId(uuid::Uuid::from_u128(1))
}

fn other_host() -> HostId {
    HostId(uuid::Uuid::from_u128(2))
}

fn history_series(host: HostId) -> RecordSeriesKey {
    RecordSeriesKey::new(host, RecordTag::History)
}

#[fixture]
async fn server() -> MockServer {
    MockServer::start().await
}

/// A [`Client`] pointed at a wiremock server, authenticated with a dummy token.
fn mock_client(addr: &url::Url) -> Client {
    let caps = caps_client_anonymous(addr, &HashMap::new()).unwrap();
    Client::new(
        addr.clone(),
        &AuthToken::Token("t".into()),
        std::time::Duration::from_secs(30),
        std::time::Duration::from_secs(30),
        &HashMap::new(),
        caps,
    )
    .unwrap()
}

/// A fresh in-memory record store.
async fn memory_store() -> SqliteStore {
    SqliteStore::in_memory(test_local_timeout()).await.unwrap()
}

/// Wrap a prebuilt client in a [`SyncSession`] for tests.
async fn build_session(client: Client, store: SqliteStore) -> SyncSession {
    SyncSession::builder()
        .store(store)
        .client_source(ClientSource::FromClient(client))
        .build()
        .connect()
        .await
        .unwrap()
}

fn sample_history(idx: u64) -> History {
    History {
        id: HistoryId::from(uuid_v7()),
        timestamp: Timestamp::from_second(1_700_000_000).unwrap()
            + SignedDuration::from_secs(i64::conv(idx)),
        duration: 100,
        exit: 0,
        command: format!("cmd {idx}"),
        cwd: "/work".to_owned(),
        session: "018cd4fead897597852527a31c998059".to_owned(),
        cmd_origin: CmdOrigin::try_from("host:user").unwrap(),
        author: "user".to_owned(),
        intent: None,
        deleted_at: None,
        shell: None,
        author_kind: None,
    }
}

fn sample_history_payload(idx: u64) -> DecryptedData {
    HistoryRecord::Create(sample_history(idx)).serialize().unwrap()
}

/// Push a contiguous run of `count` decoded HISTORY records (idx `0..count`).
async fn seed_history(store: &SqliteStore, host: HostId, count: u64) {
    let history_store = HistoryStore::new(store.clone(), host);
    for idx in 0..count {
        let _ = history_store.push(&sample_history(idx)).await.unwrap();
    }
}

/// Uploader-side artifacts for a packed run of `count` history records: the manifest record and
/// the packed blob a server would serve.
async fn packed_packfile(
    host: HostId,
    key: &paseto_v4::Key,
    count: u64,
) -> (Record<EncryptedData>, Vec<u8>) {
    let (manifest, blob, _ids) = packed_packfile_with_ids(host, key, count).await;
    (manifest, blob)
}

/// As [`packed_packfile`], but also returns the ids of the history records the packfile covers (in
/// idx order) for the re-indexing assertion.
async fn packed_packfile_with_ids(
    host: HostId,
    key: &paseto_v4::Key,
    count: u64,
) -> (Record<EncryptedData>, Vec<u8>, Vec<RecordId>) {
    let up = memory_store().await;
    seed_history(&up, host, count).await;
    try_pack(
        &up,
        &RecordSeriesKey::new(host, RecordTag::History),
        Some(PackfileCap {
            version: 1,
            record_count: count,
        }),
    )
    .await
    .unwrap();
    let pack_series = RecordSeriesKey::new(host, RecordTag::Packfile);
    let manifest_meta = up.last_meta(&pack_series).await.unwrap().unwrap();
    let manifest = load_manifest_for_upload(&up, manifest_meta.id).await.unwrap().unwrap();
    let view = PackManifestRecordView::new(&manifest).unwrap();
    let (blob, ids) = view.pack_records(&up, key.clone()).await.unwrap();
    (manifest, blob, ids)
}

/// Mount the common packfile-download mock set: the manifest page (start=0), an empty follow-up
/// page that ends the loop, the packfile's download URL, and the blob bytes.
async fn mount_packfile(server: &MockServer, manifest: &Record<EncryptedData>, blob: Vec<u8>) {
    // First page: the manifest. Second page (start advanced): empty -> loop ends.
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .and(query_param("start", "0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(vec![manifest.clone()]))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<Record<EncryptedData>>::new()))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v0/packfiles/{}", manifest.id.0)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "download_url": format!("{}/download/abc", server.uri()) })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/download/abc"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(blob))
        .mount(server)
        .await;
}

fn tamper_paseto_token(token: &mut [u8]) {
    let target = token.len() - 4;
    token[target] = if token[target] == b'A' {
        b'B'
    } else {
        b'A'
    };
}

fn make_history_records(
    host: HostId,
    key: &paseto_v4::Key,
    count: u64,
) -> Vec<Record<EncryptedData>> {
    (0..count)
        .map(|idx| {
            Record::builder()
                .host(Host::new(host))
                .version(RecordVersion::V2)
                .tag(RecordTag::History)
                .idx(idx)
                .data(sample_history_payload(idx))
                .build()
                .encrypt(key)
        })
        .collect()
}

async fn mount_remote_status(server: &MockServer, status: &RecordStatus) {
    Mock::given(method("GET"))
        .and(path("/api/v0/record"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header(ATUIN_HEADER_VERSION, ATUIN_CARGO_VERSION)
                .set_body_json(status),
        )
        .mount(server)
        .await;
}

async fn mount_series_records(
    server: &MockServer,
    series: &RecordSeriesKey,
    records: &[Record<EncryptedData>],
) {
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .and(query_param("host", series.host_id.to_string()))
        .and(query_param("tag", series.tag.as_str()))
        .respond_with(PagedSeriesResponder {
            records: records.to_vec(),
        })
        .mount(server)
        .await;
}

async fn posted_records(server: &MockServer) -> Vec<Record<EncryptedData>> {
    server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|req| {
            req.method == wiremock::http::Method::POST && req.url.path() == "/api/v0/record"
        })
        .flat_map(|req| serde_json::from_slice::<Vec<Record<EncryptedData>>>(&req.body).unwrap())
        .collect()
}

struct PagedSeriesResponder {
    records: Vec<Record<EncryptedData>>,
}

impl wiremock::Respond for PagedSeriesResponder {
    fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
        let start = request
            .url
            .query_pairs()
            .find(|(k, _)| k == "start")
            .and_then(|(_, v)| v.parse::<u64>().ok())
            .unwrap_or(0);
        let count = request
            .url
            .query_pairs()
            .find(|(k, _)| k == "count")
            .and_then(|(_, v)| v.parse::<usize>().ok())
            .unwrap_or(self.records.len());
        let page: Vec<_> =
            self.records.iter().filter(|r| r.idx >= start).take(count).cloned().collect();
        ResponseTemplate::new(200).set_body_json(page)
    }
}
