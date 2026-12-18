//! A fake sync server that keeps the records that it receives, and a machine that syncs with it.

use std::collections::BTreeMap;
use std::sync::Arc;

use atuin_common::encryption::paseto_v4;
use atuin_domain::api::{ATUIN_CARGO_VERSION, ATUIN_HEADER_VERSION};
use atuin_domain::record::{
    EncryptedData, HostId, Record, RecordIdx, RecordSeriesKey, RecordStatus, RecordTag,
};
use parking_lot::Mutex;
use uuid::Uuid;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::{
    build_session, key_one, local_host, make_history_records, memory_store, mock_client,
    other_host, sample_history,
};
use crate::history::store::HistoryStore;
use crate::kv::KvStore;
use crate::legacy_migration::test_support::PendingLegacyRecord;
use crate::record::sqlite_store::SqliteStore;
use crate::record::sync::{SyncError, SyncMode, SyncSession};

/// Where a record sits on the fake server.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct RecordSlot {
    host: HostId,
    tag: String,
    idx: RecordIdx,
}

/// The records that a fake sync server holds, ordered by series and index.
#[derive(Clone, Default)]
pub struct FakeRemote {
    records: Arc<Mutex<BTreeMap<RecordSlot, Record<EncryptedData>>>>,
}

impl FakeRemote {
    pub fn insert(&self, records: impl IntoIterator<Item = Record<EncryptedData>>) {
        let mut stored = self.records.lock();
        for record in records {
            let slot = RecordSlot {
                host: record.host.id,
                tag: record.tag.as_str().to_owned(),
                idx: record.idx,
            };
            stored.entry(slot).or_insert(record);
        }
    }

    pub fn series(&self, series: &RecordSeriesKey) -> Vec<Record<EncryptedData>> {
        self.records
            .lock()
            .values()
            .filter(|r| r.host.id == series.host_id && r.tag == series.tag)
            .cloned()
            .collect()
    }

    pub fn status(&self) -> RecordStatus {
        let mut status = RecordStatus::new();
        for record in self.records.lock().values() {
            status.set_raw(RecordSeriesKey::new(record.host.id, record.tag.clone()), record.idx);
        }
        status
    }

    async fn mount(&self, server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/api/v0/record"))
            .respond_with(StatusResponder(self.clone()))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v0/record/next"))
            .respond_with(NextResponder(self.clone()))
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v0/record"))
            .respond_with(PostResponder(self.clone()))
            .mount(server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/api/v0/store"))
            .respond_with(DeleteStoreResponder(self.clone()))
            .mount(server)
            .await;
    }
}

pub struct StatusResponder(pub FakeRemote);

impl wiremock::Respond for StatusResponder {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        ResponseTemplate::new(200)
            .insert_header(ATUIN_HEADER_VERSION, ATUIN_CARGO_VERSION)
            .set_body_json(self.0.status())
    }
}

/// The parameters of a `GET /api/v0/record/next` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextQuery {
    pub series: RecordSeriesKey,
    pub start: RecordIdx,
    pub count: u64,
}

impl NextQuery {
    fn parse(request: &Request) -> Self {
        let param = |name: &str| {
            request.url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned()).unwrap()
        };
        Self {
            series: RecordSeriesKey::new(
                HostId(Uuid::parse_str(&param("host")).unwrap()),
                RecordTag::from(param("tag").as_str()),
            ),
            start: param("start").parse().unwrap(),
            count: param("count").parse().unwrap(),
        }
    }
}

pub struct NextResponder(pub FakeRemote);

impl wiremock::Respond for NextResponder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let query = NextQuery::parse(request);
        let page: Vec<_> = self
            .0
            .series(&query.series)
            .into_iter()
            .filter(|r| r.idx >= query.start)
            .take(usize::try_from(query.count).unwrap())
            .collect();
        ResponseTemplate::new(200).set_body_json(page)
    }
}

struct PostResponder(FakeRemote);

impl wiremock::Respond for PostResponder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let records: Vec<Record<EncryptedData>> = serde_json::from_slice(&request.body).unwrap();
        self.0.insert(records);
        ResponseTemplate::new(200)
    }
}

struct DeleteStoreResponder(FakeRemote);

impl wiremock::Respond for DeleteStoreResponder {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        self.0.records.lock().clear();
        ResponseTemplate::new(200)
    }
}

/// A fake sync server and a local record store for this machine.
pub struct Env {
    server: MockServer,
    pub remote: FakeRemote,
    pub store: SqliteStore,
}

impl Env {
    pub async fn new() -> Self {
        let server = MockServer::start().await;
        let remote = FakeRemote::default();
        remote.mount(&server).await;
        Self {
            server,
            remote,
            store: memory_store().await,
        }
    }

    pub async fn session(&self, mode: SyncMode) -> SyncSession {
        let addr: url::Url = self.server.uri().parse().unwrap();
        build_session(mock_client(&addr), self.store.clone()).await.with_mode(mode)
    }

    pub async fn sync(&self, mode: SyncMode, key: &paseto_v4::Key) -> Result<u64, SyncError> {
        let (uploaded, _) = self.session(mode).await.keyed(key).sync().await?;
        Ok(uploaded)
    }

    pub async fn posted_count(&self) -> usize {
        self.requests_to(&wiremock::http::Method::POST, "/api/v0/record").await
    }

    pub async fn store_deletes(&self) -> usize {
        self.requests_to(&wiremock::http::Method::DELETE, "/api/v0/store").await
    }

    async fn requests_to(&self, method: &wiremock::http::Method, path: &str) -> usize {
        self.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|req| req.method == *method && req.url.path() == path)
            .count()
    }

    pub async fn next_queries(&self, series: &RecordSeriesKey) -> Vec<NextQuery> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|req| req.url.path() == "/api/v0/record/next")
            .map(NextQuery::parse)
            .filter(|query| &query.series == series)
            .collect()
    }

    pub async fn push_local_history(&self, idx: u64) {
        let history_store = HistoryStore::new(self.store.clone(), local_host());
        let _ = history_store.push(&sample_history(idx)).await.unwrap();
    }
}

/// Returns a machine whose store holds one decoded key-value record and one legacy `record` of
/// this host that isn't migrated yet. The fake server holds one history record of another host.
pub async fn env_with_pending_legacy(record: PendingLegacyRecord) -> Env {
    let env = Env::new().await;
    env.remote.insert(make_history_records(other_host(), &key_one(), 1));
    record.push(&env.store, local_host(), &key_one()).await;
    KvStore::new(env.store.clone(), local_host()).set("ns", "key", "value").await.unwrap();
    env
}
