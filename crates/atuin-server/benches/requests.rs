//! Benchmarks of the requests that every sync sends, from the router to the response body.
//!
//! The database is SQLite in memory. sqlx runs SQLite on a thread of its own, and CodSpeed counts the
//! work of both threads. Disk writes and the round trips to Postgres or MySQL aren't measured.
//!
//! Run with: `cargo bench -p atuin-server --bench requests`

#![allow(
    clippy::disallowed_methods,
    clippy::significant_drop_tightening,
    reason = "criterion_group! expands to both"
)]

use std::net::{Ipv4Addr, SocketAddr};
use std::num::NonZeroU64;
use std::sync::Arc;

use atuin_common::test_utils::corpus::Corpus;
use atuin_common::units::ByteSize;
use atuin_domain::api::{ATUIN_CARGO_VERSION, ATUIN_HEADER_VERSION, MeResponse};
use atuin_domain::record::{
    EncryptedData, Host, HostId, Record, RecordId, RecordIdx, RecordStatus, RecordTag,
    RecordVersion,
};
use atuin_server::Settings;
use atuin_server::db::models::{HashedPassword, NewUser, User};
use atuin_server::db::{DbSettings, DynDatabase};
use atuin_server::settings::Metrics;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::ConnectInfo;
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{Method, Request, StatusCode};
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use easy_cast::Conv;
use jiff::Timestamp;
use secrecy::SecretString;
use tokio::runtime::Runtime;
use tower::ServiceExt as _;
use uuid::Uuid;

/// The number of records in a page of a sync.
const RECORDS: usize = 100;

/// The number of pages that each machine stores of each type of data.
const PAGES: usize = 4;

/// The number of machines that the user syncs.
const HOSTS: usize = 5;

/// The types of data that each machine syncs.
const TAGS: [RecordTag; 5] = [
    RecordTag::History,
    RecordTag::Kv,
    RecordTag::Script,
    RecordTag::DotfilesVar,
    RecordTag::ConfigShellAlias,
];

/// A different seed gives results that can't be compared to earlier ones.
const SEED: NonZeroU64 = NonZeroU64::new(42).unwrap();

/// The creation time of every record.
const CREATED: Timestamp = Timestamp::constant(1_767_225_600, 0);

/// A session token has 24 random bytes, which are 32 characters in base64.
const TOKEN: &str = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3";

/// Generates the records that clients upload.
struct Client;

impl Client {
    fn host(i: usize) -> HostId {
        HostId(Uuid::from_u128(u128::conv(i)))
    }

    /// The page with index `page` of a series.
    fn page(host: HostId, tag: &RecordTag, page: usize) -> Vec<Record<EncryptedData>> {
        Corpus::new(SEED)
            .take(RECORDS)
            .zip(page * RECORDS..)
            .map(|(command, idx)| {
                Record::builder()
                    .id(RecordId(Uuid::from_u128(u128::conv(idx))))
                    .idx(u64::conv(idx))
                    .host(Host::new(host))
                    .timestamp(u64::conv(CREATED.as_nanosecond()))
                    .version(RecordVersion::from("v2".to_owned()))
                    .tag(tag.clone())
                    .data(Self::encrypted(&command))
                    .build()
            })
            .collect()
    }

    /// Data as long as the client makes it for `command`. Real encryption is random, and the server
    /// never looks inside.
    fn encrypted(command: &str) -> EncryptedData {
        /// The other fields of a history record in MessagePack.
        const FIELDS_BYTES: usize = 147;
        /// The JSON object that holds the record in base64.
        const JSON_BYTES: usize = r#"{"data":""}"#.len();
        /// The nonce and the authentication tag.
        const PASETO_BYTES: usize = 64;

        let base64_len = |bytes: usize| (bytes * 4).div_ceil(3);
        let payload = JSON_BYTES + base64_len(command.len() + FIELDS_BYTES);
        EncryptedData {
            raw: format!("v4.local.{}", "A".repeat(base64_len(payload + PASETO_BYTES))),
            // The server's JSON has to escape these quotes.
            cek: format!(
                r#"{{"wpk":"k4.local-wrap.pie.{}","kid":"k4.lid.{}"}}"#,
                "A".repeat(128),
                "A".repeat(44)
            ),
        }
    }
}

/// The server's router on a runtime with one thread, without a socket.
struct Server {
    runtime: Runtime,
    database: Arc<dyn DynDatabase>,
    user: User,
    router: Router,
}

impl Server {
    /// A server with one user, who hasn't uploaded anything.
    fn new() -> Self {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the runtime can start");
        let settings = Self::settings();
        let (database, user) = runtime.block_on(async {
            let database = atuin_server::connect(settings.db_settings.db_uri.clone())
                .await
                .expect("the database opens");
            let new_user = NewUser {
                username: "bench-user".parse().expect("the username is valid"),
                email: "bench@example.com".to_owned(),
                password: HashedPassword::new("hunter2".into())
                    .await
                    .expect("the queue has capacity"),
            };
            let token = SecretString::from(TOKEN);
            database.add_user_with_session(&new_user, &token).await.expect("the user is new");
            let user = database.get_session_user(&token).await.expect("the session exists");
            (database, user)
        });
        let router = atuin_server::router(Arc::clone(&database), settings);
        Self {
            runtime,
            database,
            user,
            router,
        }
    }

    /// A server with [`PAGES`] pages of each type of data from each machine.
    fn with_records() -> Self {
        let server = Self::new();
        for host in 0..HOSTS {
            for tag in &TAGS {
                for page in 0..PAGES {
                    server.store(&Client::page(Client::host(host), tag, page));
                }
            }
        }
        server
    }

    fn store(&self, records: &[Record<EncryptedData>]) {
        self.runtime
            .block_on(self.database.add_records(&self.user, records))
            .expect("the records can be stored");
    }

    fn clear(&self) {
        self.runtime
            .block_on(self.database.delete_store(&self.user))
            .expect("the records can be deleted");
    }

    fn status(&self) -> RecordStatus {
        self.runtime.block_on(self.database.status(&self.user)).expect("the user exists")
    }

    fn settings() -> Settings {
        Settings {
            host: "127.0.0.1".to_owned(),
            port: 8888,
            path: String::new(),
            open_registration: false,
            max_record_size: ByteSize::gib(1),
            register_webhook_url: None,
            register_webhook_username: String::new(),
            db_settings: DbSettings {
                db_uri: "sqlite::memory:".parse().expect("the URL is valid"),
                db_password_file: None,
            },
            metrics: Metrics::default(),
            trusted_proxies: Vec::new(),
            trusted_proxy_header: Settings::DEFAULT_TRUSTED_PROXY_HEADER,
            fake_version: None,
        }
    }

    /// A request with the headers that the client sends.
    fn request(method: Method, uri: &str, body: Bytes) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .header(AUTHORIZATION, format!("Token {TOKEN}"))
            .header(ATUIN_HEADER_VERSION, ATUIN_CARGO_VERSION)
            .header(CONTENT_TYPE, "application/json")
            .extension(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 50_000))))
            .body(Body::from(body))
            .expect("the request is valid")
    }

    /// Send `request` and read the whole response.
    fn send(&self, request: Request<Body>) -> Bytes {
        self.runtime.block_on(async {
            let response =
                self.router.clone().oneshot(request).await.expect("the router is infallible");
            assert_eq!(response.status(), StatusCode::OK);
            axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("the body is in memory")
        })
    }

    fn bench(&self, c: &mut Criterion, id: &str, request: impl Fn() -> Request<Body>) {
        c.bench_function(id, |b| {
            b.iter_batched(&request, |request| self.send(request), BatchSize::PerIteration);
        });
    }
}

/// The smallest request with a session. Its time is the overhead of every request: the middleware,
/// the routing and the check of the token.
fn auth(c: &mut Criterion) {
    let server = Server::new();
    let request = || Server::request(Method::GET, "/api/v0/me", Bytes::new());

    let me: MeResponse =
        serde_json::from_slice(&server.send(request())).expect("the response is a user");
    assert_eq!(me.username, "bench-user");

    server.bench(c, "server_auth/me", request);
}

/// The request for the index of the last record in each series, which a sync compares to its own.
fn status(c: &mut Criterion) {
    let server = Server::with_records();
    let request = || Server::request(Method::GET, "/api/v0/record", Bytes::new());

    let status: RecordStatus =
        serde_json::from_slice(&server.send(request())).expect("the response is a status");
    let tails: Vec<RecordIdx> =
        status.hosts.values().flat_map(|tags| tags.values().copied()).collect();
    assert_eq!(tails, [u64::conv(PAGES * RECORDS - 1); HOSTS * TAGS.len()]);

    let records = HOSTS * TAGS.len() * PAGES * RECORDS;
    server.bench(c, &format!("server_status/{records}_records"), request);
}

/// A page of new records from a client.
fn upload(c: &mut Criterion) {
    let server = Server::new();
    let page = Client::page(Client::host(0), &RecordTag::History, 0);
    let body = Bytes::from(serde_json::to_vec(&page).expect("the records are valid"));
    let request = || {
        // The server skips records that it already has.
        server.clear();
        Server::request(Method::POST, "/api/v0/record", body.clone())
    };

    server.send(request());
    assert_eq!(
        server.status().hosts[&Client::host(0)][&RecordTag::History],
        u64::conv(RECORDS - 1)
    );

    server.bench(c, &format!("server_upload/{RECORDS}_records"), request);
}

/// A page of records for a client that lacks them.
fn download(c: &mut Criterion) {
    /// The index of the page in its series.
    const PAGE: usize = PAGES / 2;

    let server = Server::with_records();
    let host = Client::host(HOSTS / 2);
    let uri = format!(
        "/api/v0/record/next?host={}&tag=history&start={}&count={RECORDS}",
        host.0,
        PAGE * RECORDS
    );
    let request = || Server::request(Method::GET, &uri, Bytes::new());

    let page: Vec<Record<EncryptedData>> =
        serde_json::from_slice(&server.send(request())).expect("the response is a page");
    assert_eq!(page, Client::page(host, &RecordTag::History, PAGE));

    server.bench(c, &format!("server_download/{RECORDS}_records"), request);
}

criterion_group!(benches, auth, status, upload, download);
criterion_main!(benches);
