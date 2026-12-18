use std::env::temp_dir;
use std::time::Duration;

use atuin_client::api_client;
use atuin_client::history::store::{HistoryRecord, HistoryStore};
use atuin_client::history::{History, HistoryId, Version};
use atuin_client::record::sqlite_store::SqliteStore;
use atuin_client::record::sync::{ClientSource, PushScope, SyncOutcome, SyncSession};
use atuin_common::encryption::paseto_v4;
use atuin_common::path::PathBufExt as _;
use atuin_common::utils::uuid_v7;
use atuin_domain::record::{EncryptedData, Host, HostId, Record, RecordId, RecordIdx, RecordTag};
use atuin_server::db::DbSettings;
use atuin_server::{Settings as ServerSettings, launch_with_tcp_listener};
use easy_cast::Conv;
use futures_util::TryFutureExt;
use rstest::{fixture, rstest};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// A SQLite-backed server on a random port, shut down and cleaned up when it goes out of scope.
struct TestServer {
    address: url::Url,
    db: std::path::PathBuf,
    shutdown: Option<oneshot::Sender<()>>,
    handle: JoinHandle<()>,
}

impl TestServer {
    /// Register a fresh user, and return a client authenticated as them.
    async fn register(&self) -> api_client::Client {
        let username = uuid_v7().as_simple().to_string();
        let password = uuid_v7().as_simple().to_string();
        let email = format!("{}@example.com", uuid_v7().as_simple());

        let resp = api_client::register(
            &self.address,
            &username,
            &email,
            &password.into(),
            &Default::default(),
        )
        .await
        .unwrap();

        api_client::Client::new(
            self.address.clone(),
            &api_client::AuthToken::Token(resp.session),
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(30),
            &Default::default(),
            api_client::caps_client_anonymous(&self.address, &Default::default()).unwrap(),
        )
        .unwrap()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        self.handle.abort();

        // The pool may still hold these open, but unlinking an open file is fine.
        for suffix in ["", "-wal", "-shm"] {
            let mut path = self.db.clone().into_os_string();
            path.push(suffix);
            let _ = std::fs::remove_file(path);
        }
    }
}

#[fixture]
async fn server() -> TestServer {
    let db = temp_dir().joined(format!("atuin-record-sync-{}.db", uuid_v7().as_simple()));

    let server_settings = ServerSettings {
        host: "127.0.0.1".to_owned(),
        port: 0,
        path: String::new(),
        open_registration: true,
        max_record_size: atuin_common::units::ByteSize::b(1024 * 1024 * 1024),
        register_webhook_url: None,
        register_webhook_username: String::new(),
        db_settings: DbSettings {
            db_uri: format!("sqlite://{}", db.to_str().unwrap()).parse().unwrap(),
            db_password_file: None,
        },
        metrics: atuin_server::settings::Metrics::default(),
        trusted_proxies: Vec::new(),
        trusted_proxy_header: ServerSettings::DEFAULT_TRUSTED_PROXY_HEADER,
        fake_version: None,
    };

    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let handle = tokio::spawn(async move {
        if let Err(e) =
            launch_with_tcp_listener(server_settings, listener, shutdown_rx.unwrap_or_else(|_| ()))
                .await
        {
            panic!("error running server: {e:?}");
        }
    });

    tokio::time::sleep(Duration::from_millis(200)).await;

    TestServer {
        address: url::Url::parse(&format!("http://{addr}")).expect("valid test server url"),
        db,
        shutdown: Some(shutdown_tx),
        handle,
    }
}

fn key() -> paseto_v4::Key {
    // Arbitrary key; doesn't matter for these tests.
    paseto_v4::Key::from([7u8; 32])
}

fn history_entry(idx: RecordIdx) -> History {
    let timestamp = jiff::Timestamp::UNIX_EPOCH + jiff::SignedDuration::from_secs(i64::conv(idx));
    History::from_db()
        .id(HistoryId::from(uuid_v7()))
        .timestamp(timestamp)
        .duration(100)
        .exit(0)
        .command(format!("cmd {idx}"))
        .cwd("/work".to_owned())
        .session("018cd4fead897597852527a31c998059".to_owned())
        .hostname("host:user".to_owned())
        .author("user".to_owned())
        .intent(None)
        .deleted_at(None)
        .shell(None)
        .author_kind(None)
        .build()
        .into()
}

fn encrypted_history_record(
    id: RecordId,
    host: HostId,
    idx: RecordIdx,
    history: History,
) -> Record<EncryptedData> {
    let payload = HistoryRecord::Create(history).serialize().expect("serialize history record");

    Record::builder()
        .id(id)
        .host(Host::new(host))
        .version(Version::LATEST.record_version())
        .tag(RecordTag::History)
        .idx(idx)
        .data(payload)
        .build()
        .encrypt(&key())
}

/// Populate the remote with records `0..=remote_max` and the local store with records
/// `0..=local_max` (or nothing if `local_max` is [`None`]), then run a real sync.
///
/// Returns the records the remote sent us, and the highest record index the local store ends up
/// with.
async fn download(
    server: &TestServer,
    remote_max: RecordIdx,
    local_max: Option<RecordIdx>,
    page_size: u64,
) -> (Vec<RecordId>, RecordIdx) {
    let client = server.register().await;

    let host = HostId(uuid_v7());
    let tag = RecordTag::History;

    let histories: Vec<History> = (0..=remote_max).map(history_entry).collect();

    let store = SqliteStore::in_memory(Duration::from_secs(2)).await.unwrap();
    let pushed = if let Some(local_max) = local_max {
        HistoryStore::new(store.clone(), host)
            .push_batch(&histories[..=usize::conv(local_max)])
            .await
            .unwrap()
    } else {
        Vec::new()
    };

    let records: Vec<Record<EncryptedData>> = histories
        .into_iter()
        .enumerate()
        .map(|(idx, history)| {
            let id = pushed.get(idx).map_or_else(|| RecordId(uuid_v7()), |p| p.record_id);
            encrypted_history_record(id, host, u64::conv(idx), history)
        })
        .collect();
    client.post_records(&records).await.unwrap();

    let key = key();
    let session = SyncSession::builder()
        .store(store.clone())
        .client_source(ClientSource::FromClient(client))
        .build()
        .connect()
        .await
        .unwrap()
        .with_page_size(std::num::NonZeroU64::new(page_size).unwrap());
    let mut outcome = SyncOutcome::default();
    session.keyed(&key).sync_into(&mut outcome).await.unwrap();

    let status = store.status().await.unwrap();
    let local_idx = *status.hosts.get(&host).unwrap().get(&tag).unwrap();

    (outcome.downloaded, local_idx)
}

#[rstest]
#[case::partial_local(5, Some(2), 100, 3)]
#[case::empty_local(5, None, 100, 6)]
#[case::exact_page(4, Some(0), 4, 4)]
#[case::empty_local_page_plus_one(4, None, 4, 5)]
#[case::empty_local_single_record(0, None, 100, 1)]
#[case::exact_pages(9, Some(1), 4, 8)]
#[case::partial_page(6, Some(0), 4, 6)]
#[tokio::test]
async fn download_fetches_exactly_the_missing_records(
    #[future(awt)] server: TestServer,
    #[case] remote_max: RecordIdx,
    #[case] local_max: Option<RecordIdx>,
    #[case] page_size: u64,
    // The expected number of records to be downloaded.
    #[case] expected: usize,
) {
    let (downloaded, local_idx) = download(&server, remote_max, local_max, page_size).await;

    assert_eq!(local_idx, remote_max, "local store is missing records");
    assert_eq!(downloaded.len(), expected, "downloaded {downloaded:?}");
}

/// Populate the local store with records `0..=local_max` and the remote with records
/// `0..=remote_max` (or nothing if `remote_max` is [`None`]), then run a real sync.
///
/// Returns the number of records we sent and highest record index the remote ends up with.
async fn upload(
    server: &TestServer,
    local_max: RecordIdx,
    remote_max: Option<RecordIdx>,
    page_size: u64,
) -> (u64, RecordIdx) {
    let client = server.register().await;

    let host = HostId(uuid_v7());
    let tag = RecordTag::History;

    let histories: Vec<History> = (0..=local_max).map(history_entry).collect();

    let store = SqliteStore::in_memory(Duration::from_secs(2)).await.unwrap();
    let pushed = HistoryStore::new(store.clone(), host).push_batch(&histories).await.unwrap();

    if let Some(remote_max) = remote_max {
        let remote_records: Vec<Record<EncryptedData>> = histories
            .into_iter()
            .zip(pushed)
            .take(usize::conv(remote_max) + 1)
            .map(|(history, pushed)| {
                encrypted_history_record(pushed.record_id, host, pushed.idx, history)
            })
            .collect();
        client.post_records(&remote_records).await.unwrap();
    }

    let key = key();
    let session = SyncSession::builder()
        .store(store)
        .client_source(ClientSource::FromClient(client))
        .build()
        .connect()
        .await
        .unwrap()
        .with_page_size(std::num::NonZeroU64::new(page_size).unwrap());
    let uploaded = session.keyed(&key).push(PushScope::Series { host, tag: None }).await.unwrap();

    let status = session.record_status().await.unwrap();
    let remote_idx = *status.hosts.get(&host).unwrap().get(&tag).unwrap();

    // The PR that added these tests also changed the type of `uploaded` from `i64` to `u64`; the
    // redundant `as u64` here is just to make it convenient to run these tests before the PR's
    // fixes, by temporarily reverting all the non-test files.
    #[allow(clippy::unnecessary_cast)]
    (uploaded as u64, remote_idx)
}

#[rstest]
#[case::partial_remote(5, Some(2), 100, 3)]
#[case::empty_remote(5, None, 100, 6)]
#[case::exact_page(4, Some(0), 4, 4)]
#[case::empty_remote_page_plus_one(4, None, 4, 5)]
#[case::empty_remote_single_record(0, None, 100, 1)]
#[case::exact_pages(9, Some(1), 4, 8)]
#[case::partial_page(6, Some(0), 4, 6)]
#[tokio::test]
async fn upload_sends_exactly_the_missing_records(
    #[future(awt)] server: TestServer,
    #[case] local_max: RecordIdx,
    #[case] remote_max: Option<RecordIdx>,
    #[case] page_size: u64,
    // The expected number of records to be uploaded.
    #[case] expected: u64,
) {
    let (uploaded, remote_idx) = upload(&server, local_max, remote_max, page_size).await;

    assert_eq!(remote_idx, local_max, "remote is missing records");
    assert_eq!(uploaded, expected);
}
