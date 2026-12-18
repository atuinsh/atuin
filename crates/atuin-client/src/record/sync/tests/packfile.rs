use std::collections::HashMap;

use atuin_common::encryption::paseto_v4;
use atuin_common::utils::uuid_v7;
use atuin_domain::caps::PackfileCap;
use atuin_domain::record::{
    DecryptedData, EncryptedData, Host, HostId, Record, RecordId, RecordVersion,
};
use easy_cast::Conv;
use uuid::Uuid;
use wiremock::matchers::{method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::api_client::{AuthToken, Client, caps_client_anonymous};
use crate::history::store::{apply_synced_history_page, decode_synced_history_record};
use crate::packfile::record::{
    PackManifestDataV1, PackManifestRecordView, ParsingError, UnpackError,
    page_manifests_for_upload,
};
use crate::packfile::{PackedPackfile, try_pack};
use crate::record::classify::DecryptionKey;
use crate::record::sqlite_store::SkippedCounts;
use crate::record::sync::error::PackfileDownloadError;
use crate::record::{SkipReason, SkippedRecord};

/// REGRESSION: packfile manifests are stored plaintext (no `cek`), so `check_encryption_key`
/// must never sample one and mis-report `WrongKey`. Before the fix it sampled the first
/// `(host, tag)` from a HashMap; a `packfile` sample "failed" to decrypt the manifest and
/// logged the user out on login / aborted sync ~half the time. A remote index whose only tag
/// is the manifest makes the old sampler deterministically pick it.
#[rstest]
#[tokio::test]
async fn key_check_ignores_plaintext_packfile_manifests(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let host = HostId(uuid_v7());
    let (manifest, _blob) = packed_packfile(host, &key, 5).await;

    let mut tags = HashMap::new();
    tags.insert(RecordTag::Packfile, manifest.idx);
    let mut hosts = HashMap::new();
    hosts.insert(host, tags);
    let remote_index = RecordStatus { hosts };

    // Serve the manifest if the sampler (wrongly) tries to fetch it.
    let server = server.await;
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .respond_with(ResponseTemplate::new(200).set_body_json(vec![manifest.clone()]))
        .mount(&server)
        .await;
    let addr: url::Url = server.uri().parse().unwrap();
    let client = mock_client(&addr);
    let session = build_session(client, memory_store().await).await;

    assert!(
        session.keyed(&key).key_valid_against(&remote_index).await.is_none(),
        "a plaintext packfile manifest must not be treated as a wrong key"
    );
}

/// GUARD: excluding the packfile tag must not weaken real detection -- a genuinely wrong key
/// against an encrypted history record must still surface as `WrongKey`.
#[rstest]
#[tokio::test]
async fn key_check_still_detects_a_wrong_key_on_history(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let host = HostId(uuid_v7());
    let store = memory_store().await;
    let rec = make_history_records(host, &key, 1).pop().unwrap();

    let mut tags = HashMap::new();
    tags.insert(RecordTag::History, rec.idx);
    let mut hosts = HashMap::new();
    hosts.insert(host, tags);
    let remote_index = RecordStatus { hosts };

    let server = server.await;
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .respond_with(ResponseTemplate::new(200).set_body_json(vec![rec]))
        .mount(&server)
        .await;
    let addr: url::Url = server.uri().parse().unwrap();
    let client = mock_client(&addr);

    let session = build_session(client, store).await;
    let wrong = paseto_v4::Key::from([9u8; 32]);
    let err = session.keyed(&wrong).key_valid_against(&remote_index).await;
    assert!(matches!(err, Some(SyncError::WrongKey)), "expected WrongKey, got {err:?}");
}

#[rstest]
#[tokio::test]
async fn history_download_skips_the_range_a_packfile_covered(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let host = HostId(uuid_v7());

    let (manifest, blob) = packed_packfile(host, &key, 3).await;

    let server = server.await;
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
    // Loose history endpoint: record any hit so we can assert the covered range is skipped.
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .and(query_param("tag", RecordTag::History.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<Record<EncryptedData>>::new()))
        .mount(&server)
        .await;

    let down = memory_store().await;
    let addr: url::Url = server.uri().parse().unwrap();
    let client = mock_client(&addr);
    let session = build_session(client, down).await;

    // Packfile op first (populates history 0..=2), then the history op.
    session
        .keyed(&key)
        .sync_download(&RecordSeriesKey::new(host, RecordTag::Packfile), 1)
        .await
        .unwrap();
    session
        .keyed(&key)
        .sync_download(&RecordSeriesKey::new(host, RecordTag::History), 3)
        .await
        .unwrap();

    // The history download must have started AFTER the packed prefix (idx 2), i.e. never
    // requested start=0 for RecordTag::History.
    let requests = server.received_requests().await.unwrap();
    let requested_history_start_0 = requests.iter().any(|r| {
        r.url.path() == "/api/v0/record/next"
            && r.url.query_pairs().any(|(k, v)| k == "tag" && v == RecordTag::History.as_str())
            && r.url.query_pairs().any(|(k, v)| k == "start" && v == "0")
    });
    assert!(!requested_history_start_0, "packed history range must not be re-requested loose");
}

#[rstest]
#[tokio::test]
async fn sync_download_does_not_underflow_when_local_head_exceeds_remote(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let host = HostId(uuid_v7());

    // Local store already has HISTORY [0..=4] (head idx 4).
    let down = memory_store().await;
    seed_history(&down, host, 5).await;

    // Server that returns empty for any record page (nothing new to fetch).
    let server = server.await;
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<Record<EncryptedData>>::new()))
        .mount(&server)
        .await;
    let addr: url::Url = server.uri().parse().unwrap();
    let client = mock_client(&addr);

    // remote (2) is BEHIND the live local head (4) -- must not underflow/panic.
    let got = build_session(client, down)
        .await
        .keyed(&key)
        .sync_download(&RecordSeriesKey::new(host, RecordTag::History), 2)
        .await
        .unwrap();
    assert!(
        got.downloaded.is_empty(),
        "nothing to download when local head already exceeds remote"
    );
}

/// Serve `records` split into pages of `serve_size`, keyed on the `start` query param
/// (`idx >= start ORDER BY idx ASC LIMIT count`, dense). `serve_size` may be smaller than
/// the client's page size to emulate a server that clamps `count`.
async fn mount_paged_history(
    server: &MockServer,
    records: &[Record<EncryptedData>],
    serve_size: usize,
) {
    for start in (0..records.len()).step_by(serve_size) {
        let end = (start + serve_size).min(records.len());
        Mock::given(method("GET"))
            .and(path("/api/v0/record/next"))
            .and(query_param("tag", RecordTag::History.as_str()))
            .and(query_param("start", start.to_string()))
            .respond_with(ResponseTemplate::new(200).set_body_json(records[start..end].to_vec()))
            .mount(server)
            .await;
    }
    // Any start past the end -> empty.
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .and(query_param("tag", RecordTag::History.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<Record<EncryptedData>>::new()))
        .mount(server)
        .await;
}

#[rstest]
#[case::paginated(5, 2, 4)]
#[case::short_page_recovery(6, 4, 5)]
#[tokio::test]
async fn sync_download_reassembles_loose_history(
    key: paseto_v4::Key,
    #[future] server: MockServer,
    #[case] count: u64,
    #[case] page_size: u64,
    #[case] remote: RecordIdx,
) {
    let host = HostId(uuid_v7());
    let all = make_history_records(host, &key, count);

    let server = server.await;
    mount_paged_history(&server, &all, 2).await;

    let down = memory_store().await;
    let addr: url::Url = server.uri().parse().unwrap();
    let client = mock_client(&addr);

    let returned = build_session(client, down.clone())
        .await
        .with_page_size(NonZeroU64::new(page_size).unwrap())
        .keyed(&key)
        .sync_download(&RecordSeriesKey::new(host, RecordTag::History), remote)
        .await
        .unwrap();

    let len = down
        .next_meta(&RecordSeriesKey::new(host, RecordTag::History), 0, count)
        .await
        .unwrap()
        .len();
    assert_eq!(u64::conv(len), count, "every page must be reassembled, none skipped");
    assert_eq!(u64::conv(returned.downloaded.len()), count);
}

/// Build `num_packs` contiguous packfiles of `per` history records each for a single host,
/// returning every manifest paired with the blob a server would serve, plus all covered history
/// ids in idx order.
#[fixture]
async fn packed_packfiles(
    key: paseto_v4::Key,
    #[default(3)] per: u64,
    #[default(2)] num_packs: u64,
) -> (HostId, Vec<(Record<EncryptedData>, Vec<u8>)>, Vec<RecordId>) {
    let host = HostId(uuid_v7());
    let up = memory_store().await;
    seed_history(&up, host, per * num_packs).await;
    try_pack(
        &up,
        &RecordSeriesKey::new(host, RecordTag::History),
        Some(PackfileCap {
            version: 1,
            record_count: per,
        }),
    )
    .await
    .unwrap();

    let pack_series = RecordSeriesKey::new(host, RecordTag::Packfile);
    let manifests: Vec<Record<EncryptedData>> =
        page_manifests_for_upload(&up, &pack_series, 0..=num_packs, num_packs)
            .await
            .unwrap()
            .into_iter()
            .filter_map(|stored| stored.into_wire_record().unwrap())
            .collect();
    assert_eq!(
        u64::conv(manifests.len()),
        num_packs,
        "fixture expects exactly one manifest per pack"
    );

    let mut packs = Vec::new();
    for manifest in &manifests {
        let view = PackManifestRecordView::new(manifest).unwrap();
        let (blob, _ids) = view.pack_records(&up, key.clone()).await.unwrap();
        packs.push((manifest.clone(), blob));
    }

    let history_ids: Vec<RecordId> = up
        .next_meta(&RecordSeriesKey::new(host, RecordTag::History), 0, per * num_packs)
        .await
        .unwrap()
        .into_iter()
        .map(|meta| meta.id)
        .collect();

    (host, packs, history_ids)
}

/// Mount `/api/v0/packfiles/{id}` -> a per-manifest download URL, and that URL -> the blob, for
/// each pack. Each gets a distinct download path so the batch fetches don't alias.
async fn mount_packfile_blobs(server: &MockServer, packs: &[(Record<EncryptedData>, Vec<u8>)]) {
    for (i, (manifest, blob)) in packs.iter().enumerate() {
        let download_path = format!("/download/{i}");
        Mock::given(method("GET"))
            .and(path(format!("/api/v0/packfiles/{}", manifest.id.0)))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "download_url": format!("{}{}", server.uri(), download_path) })))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path(download_path))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(blob.clone()))
            .mount(server)
            .await;
    }
}

#[rstest]
#[case::single(1, false)]
#[case::batch(2, false)]
#[case::batch_with_poison(2, true)]
#[tokio::test]
async fn sync_download_expands_packfiles(
    key: paseto_v4::Key,
    #[future] server: MockServer,
    #[case] num_packs: u64,
    #[case] poison: bool,
) {
    let (host, packs, history_ids) = packed_packfiles(key.clone(), 3, num_packs).await;
    let total = num_packs * 3;

    let mut page: Vec<Record<EncryptedData>> = packs.iter().map(|(m, _)| m.clone()).collect();
    if poison {
        page.push(
            Record::builder()
                .host(Host::new(host))
                .version(RecordVersion::V1)
                .tag(RecordTag::Packfile)
                .idx(total)
                .data(EncryptedData {
                    raw: "001{not json".into(),
                    cek: String::new(),
                })
                .build(),
        );
    }

    let server = server.await;
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .and(query_param("start", "0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<Record<EncryptedData>>::new()))
        .mount(&server)
        .await;
    mount_packfile_blobs(&server, &packs).await;

    let down = memory_store().await;
    let addr: url::Url = server.uri().parse().unwrap();
    let client = mock_client(&addr);

    let returned = build_session(client, down.clone())
        .await
        .keyed(&key)
        .sync_download(&RecordSeriesKey::new(host, RecordTag::Packfile), num_packs)
        .await
        .expect("a permanent per-manifest failure must not fail the tick");

    assert!(
        down.last_meta(&RecordSeriesKey::new(host, RecordTag::Packfile)).await.unwrap().is_some()
    );
    let history =
        down.next_meta(&RecordSeriesKey::new(host, RecordTag::History), 0, total).await.unwrap();
    assert_eq!(u64::conv(history.len()), total, "all covered history must be populated");
    let cmd_0: String =
        atuin_common::db::query_scalar("select command from history_entries where record_id = ?1")
            .bind(history[0].id.0.as_bytes().as_slice())
            .fetch_one(down.sqlite().pool())
            .await
            .unwrap();
    assert_eq!(cmd_0, "cmd 0");
    for id in &history_ids {
        assert!(
            returned.downloaded.contains(id),
            "expanded history id {id:?} must be returned for indexing"
        );
    }
}

/// A synthetic prepared-blob item; `upload_packfiles` never inspects the contents, only ships
/// them, so real packing isn't needed to exercise the batching.
fn packed_item() -> PackedPackfile {
    PackedPackfile {
        manifest_id: RecordId(uuid_v7()),
        records: vec![RecordId(uuid_v7())],
        blob: vec![1, 2, 3],
    }
}

/// A client pointed at a dead address with short timeouts, for the paths that must not reach the
/// network (already-local skips, parse failures) or that exercise a transport fault.
fn dead_client() -> Client {
    let addr: url::Url = "http://127.0.0.1:1/".parse().unwrap();
    let caps = caps_client_anonymous(&addr, &HashMap::new()).unwrap();
    Client::new(
        addr,
        &AuthToken::Token("t".into()),
        std::time::Duration::from_secs(1),
        std::time::Duration::from_secs(1),
        &HashMap::new(),
        caps,
    )
    .unwrap()
}

/// Building the view rejects an inverted plaintext range (`start_idx > end_idx`) -- the
/// precondition every pack/download caller relies on, so the covered-record count never
/// underflows and no upload or fetch runs.
#[rstest]
#[case::adjacent(6, 5)]
#[case::extreme(u64::MAX, 0)]
fn an_inverted_range_is_rejected_when_building_the_view(
    #[case] start_idx: u64,
    #[case] end_idx: u64,
) {
    let host = HostId(uuid_v7());
    // The packer never emits an inverted range, so craft the manifest directly.
    let data = PackManifestDataV1 {
        host,
        tag: RecordTag::History,
        start_idx,
        end_idx,
    }
    .encode()
    .unwrap();
    let manifest = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V1)
        .tag(RecordTag::Packfile)
        .idx(0)
        .data(data)
        .build();

    assert!(
        PackManifestRecordView::new(&manifest).is_err(),
        "inverted manifest range must be rejected, not underflow the count"
    );
}

#[rstest]
#[tokio::test]
async fn upload_packfiles_transfers_every_item() {
    // Two items each drive create -> put -> confirm exactly once (asserted via `.expect(2)`), so
    // the batching visits every item rather than stopping at the first.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/packfiles"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "upload_url": format!("{}/upload/abc", server.uri()),
        })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/upload/abc"))
        .respond_with(ResponseTemplate::new(200))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"^/api/v0/packfiles/[^/]+/confirm$"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({ "status": "confirmed" })),
        )
        .expect(2)
        .mount(&server)
        .await;

    let addr: url::Url = server.uri().parse().unwrap();
    let client = mock_client(&addr);
    client
        .upload_packfiles(futures::stream::iter([
            Ok::<_, eyre::Report>(packed_item()),
            Ok(packed_item()),
        ]))
        .await
        .unwrap();
}

/// When the covered range is already local, `download_packed` skips the fetch and still
/// returns the covered record ids.
///
/// The dead client address verifies that `download_packed` avoids making a network call.
#[rstest]
#[tokio::test]
async fn download_packed_returns_range_ids_when_already_local(key: paseto_v4::Key) {
    let host = HostId(uuid_v7());
    let (manifest, _blob) = packed_packfile(host, &key, 5).await;

    let down = memory_store().await;
    seed_history(&down, host, 5).await;
    let expected_ids: Vec<RecordId> = down
        .next_meta(&RecordSeriesKey::new(host, RecordTag::History), 0, 5)
        .await
        .unwrap()
        .into_iter()
        .map(|meta| meta.id)
        .collect();

    let got = build_session(dead_client(), down)
        .await
        .keyed(&key)
        .download_packed(&manifest)
        .await
        .unwrap();
    assert_eq!(
        got.history.stored_ids, expected_ids,
        "range already local -> covered ids returned anyway"
    );
    assert!(got.history.live_changes.is_empty());
}

/// REGRESSION: `expand_manifests` expands a page's manifests concurrently, so a manifest
/// covering a *higher* range can commit its history before a *lower* manifest runs its
/// already-local check. The lower manifest must NOT read the raised store head as proof its
/// own range is present -- its range can still be an unfilled hole below the head, and it must
/// download and fill it. The old head-index test (`last().idx >= end - 1`) got this wrong and
/// silently dropped the lower range ("packfiles not unpacking"); the `count_in` check does not.
#[rstest]
#[tokio::test]
async fn download_packed_fills_a_hole_a_higher_range_masks(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let host = HostId(uuid_v7());
    // A manifest covering history 0..=2, plus the blob a server would serve and its covered ids.
    let (manifest, blob, covered_ids) = packed_packfile_with_ids(host, &key, 3).await;

    // The store already holds a *higher* range (idx 3,4,5) but not 0..=2 -- exactly the state a
    // concurrently-expanded, higher manifest leaves behind. The head is now idx 5, past this
    // manifest's range end (3), yet [0, 3) is still a hole.
    let down = memory_store().await;
    let high_entries = (3..6).map(|idx| {
        let record = Record::builder()
            .host(Host::new(host))
            .version(RecordVersion::V2)
            .tag(RecordTag::History)
            .idx(idx)
            .data(sample_history_payload(idx))
            .build()
            .encrypt(&key);
        decode_synced_history_record(record, &DecryptionKey::new(key.clone()))
    });
    let _ = apply_synced_history_page(&down, high_entries).await.unwrap();

    let server = server.await;
    mount_packfile(&server, &manifest, blob).await;
    let addr: url::Url = server.uri().parse().unwrap();

    let returned = build_session(mock_client(&addr), down.clone())
        .await
        .keyed(&key)
        .download_packed(&manifest)
        .await
        .unwrap();

    assert_eq!(
        returned.history.stored_ids, covered_ids,
        "the covered range's ids must be returned"
    );
    let history =
        down.next_meta(&RecordSeriesKey::new(host, RecordTag::History), 0, 6).await.unwrap();
    assert_eq!(history.len(), 6, "the masked hole (idx 0..=2) must be filled, not skipped");
    let cmd_0: String =
        atuin_common::db::query_scalar("select command from history_entries where record_id = ?1")
            .bind(history[0].id.0.as_bytes().as_slice())
            .fetch_one(down.sqlite().pool())
            .await
            .unwrap();
    assert_eq!(cmd_0, "cmd 0");
}

/// A malformed manifest (unknown version / bad JSON / inverted range) fails at parse before any
/// network I/O and classifies as PERMANENT, so `expand_manifests` skips it instead of failing
/// the tick. The skip-and-continue is exercised end-to-end by
/// `sync_download_skips_a_permanent_failure_within_a_batch`; this pins the classification.
#[rstest]
#[case::unknown_version(|_| EncryptedData { raw: "999{}".into(), cek: String::new() })]
#[case::malformed_body(|_| EncryptedData { raw: "001{not json".into(), cek: String::new() })]
#[case::inverted_range(|host| PackManifestDataV1 {
    tag: RecordTag::History,
    host,
    start_idx: 100,
    end_idx: 5,
}.encode().unwrap())]
#[tokio::test]
async fn a_malformed_manifest_is_classified_permanent(
    key: paseto_v4::Key,
    #[case] bad_data: impl FnOnce(HostId) -> EncryptedData,
) {
    let host = HostId(uuid_v7());
    let bad = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V1)
        .tag(RecordTag::Packfile)
        .idx(0)
        .data(bad_data(host))
        .build();

    let err = build_session(dead_client(), memory_store().await)
        .await
        .keyed(&key)
        .download_packed(&bad)
        .await
        .expect_err("a malformed manifest must not expand");
    assert!(err.is_permanent(), "the caller must skip this manifest, not fail the tick: {err:?}");
}

/// GUARD: a TRANSIENT fault (connection-refused packfile GET) surfaces as `Api` and is NOT
/// permanent, so it propagates and fails the tick rather than being masked as a per-manifest
/// skip.
#[rstest]
#[tokio::test]
async fn a_transport_failure_is_not_permanent(key: paseto_v4::Key) {
    let host = HostId(uuid_v7());
    // A valid manifest over a non-empty range, so a fresh store reaches the packfile fetch.
    let manifest = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V1)
        .tag(RecordTag::Packfile)
        .idx(0)
        .data(
            PackManifestDataV1 {
                host,
                tag: RecordTag::History,
                start_idx: 0,
                end_idx: 2,
            }
            .encode()
            .unwrap(),
        )
        .build();

    let err = build_session(dead_client(), memory_store().await)
        .await
        .keyed(&key)
        .download_packed(&manifest)
        .await
        .expect_err("a transient transport fault must return an error");
    assert!(
        matches!(err, PackfileDownloadError::Api(_)),
        "a transient transport fault must surface as Api: {err:?}"
    );
    assert_eq!(err.skip_reason(), None);
    assert!(!err.is_permanent(), "a transient transport fault must propagate, not be skipped");
}

fn tamper_packfile_blob(blob: &mut [u8]) {
    let prefix = b"v4.local.";
    let start = blob
        .windows(prefix.len())
        .position(|window| window == prefix)
        .expect("packfile blob contains a PASETO v4.local token");
    let target = start + prefix.len() + 8;
    blob[target] = if blob[target] == b'A' {
        b'B'
    } else {
        b'A'
    };
}

#[rstest]
#[tokio::test]
async fn sync_download_classifies_mixed_page_and_returns_only_readable_ids(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let other_key = paseto_v4::Key::from([9u8; 32]);
    let host = HostId(uuid_v7());
    let series = RecordSeriesKey::new(host, RecordTag::History);

    let valid = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V2)
        .tag(RecordTag::History)
        .idx(0)
        .data(sample_history_payload(0))
        .build()
        .encrypt(&key);
    let wrong_key = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V2)
        .tag(RecordTag::History)
        .idx(1)
        .data(sample_history_payload(1))
        .build()
        .encrypt(&other_key);
    let mut corrupt = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V2)
        .tag(RecordTag::History)
        .idx(2)
        .data(sample_history_payload(2))
        .build()
        .encrypt(&key);
    let mut raw_bytes = corrupt.data.raw.into_bytes();
    tamper_paseto_token(&mut raw_bytes);
    corrupt.data.raw = String::from_utf8(raw_bytes).expect("token remains ASCII");
    let unknown_version = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V3)
        .tag(RecordTag::History)
        .idx(3)
        .data(DecryptedData(b"future".to_vec()))
        .build()
        .encrypt(&key);

    let valid_id = valid.id;
    let page = vec![valid, wrong_key, corrupt, unknown_version];

    let server = server.await;
    mount_paged_history(&server, &page, page.len()).await;

    let store = memory_store().await;
    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), store.clone()).await;

    let returned = session.keyed(&key).sync_download(&series, 3).await.unwrap();
    assert_eq!(returned.downloaded, vec![valid_id]);
    assert_eq!(store.first_gap(&series, 0).await.unwrap(), 4);
    assert_eq!(store.last_idx(&series).await.unwrap(), Some(3));
    assert_eq!(store.last_meta(&series).await.unwrap().map(|meta| meta.id), Some(valid_id));
    assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts {
        wrong_key: 1,
        corrupt: 1,
        unknown_version: 1,
    });

    let second = session.keyed(&key).sync_download(&series, 3).await.unwrap();
    assert!(second.downloaded.is_empty());
}

#[rstest]
#[tokio::test]
async fn wrong_key_packfile_is_skipped_and_retried_after_key_change(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let right_key = key;
    let wrong_key = paseto_v4::Key::from([9u8; 32]);
    let host = HostId(uuid_v7());
    let packfile_series = RecordSeriesKey::new(host, RecordTag::Packfile);
    let history_series = RecordSeriesKey::new(host, RecordTag::History);

    let (manifest, blob, history_ids) = packed_packfile_with_ids(host, &right_key, 3).await;

    let server = server.await;
    mount_packfile(&server, &manifest, blob).await;

    let store = memory_store().await;
    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), store.clone()).await;

    let returned = session.keyed(&wrong_key).sync_download(&packfile_series, 0).await.unwrap();
    assert!(returned.downloaded.is_empty());
    assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts {
        wrong_key: 1,
        corrupt: 0,
        unknown_version: 0,
    });
    assert_eq!(store.first_gap(&packfile_series, 0).await.unwrap(), 1);
    assert!(store.last_meta(&packfile_series).await.unwrap().is_none());

    let cleared = store.clear_skipped(SkipReason::WrongKey).await.unwrap();
    assert_eq!(cleared, 1);

    let retried = session.keyed(&right_key).sync_download(&packfile_series, 0).await.unwrap();
    assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts::default());
    assert_eq!(
        store.last_meta(&packfile_series).await.unwrap().map(|meta| meta.id),
        Some(manifest.id)
    );

    let stored_history = store.next_meta(&history_series, 0, 3).await.unwrap();
    assert_eq!(stored_history.len(), 3);
    for id in &history_ids {
        assert!(
            retried.downloaded.contains(id),
            "expected expanded history id {id:?} to be returned"
        );
    }
    assert!(retried.downloaded.contains(&manifest.id));
}

#[rstest]
#[tokio::test]
async fn sync_upload_skips_payloadless_rows_without_looping(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let host = HostId(uuid_v7());
    let series = RecordSeriesKey::new(host, RecordTag::History);
    let store = memory_store().await;

    let mut decoded_entries = Vec::new();
    let mut skipped_entries = Vec::new();
    for idx in 0..=4 {
        let record = Record::builder()
            .host(Host::new(host))
            .version(RecordVersion::V2)
            .tag(RecordTag::History)
            .idx(idx)
            .data(sample_history_payload(idx))
            .build()
            .encrypt(&key);
        if idx == 2 {
            skipped_entries.push(SkippedRecord::from_owned_record(record, SkipReason::WrongKey));
        } else {
            decoded_entries
                .push(decode_synced_history_record(record, &DecryptionKey::new(key.clone())));
        }
    }
    let _ = apply_synced_history_page(&store, decoded_entries).await.unwrap();
    store.push_skipped(&skipped_entries).await.unwrap();

    let server = server.await;
    Mock::given(method("POST"))
        .and(path("/api/v0/record"))
        .respond_with(ResponseTemplate::new(200))
        .expect(3)
        .mount(&server)
        .await;

    let addr: url::Url = server.uri().parse().unwrap();
    let session =
        build_session(mock_client(&addr), store).await.with_page_size(NonZeroU64::new(2).unwrap());

    let uploaded = session.keyed(&key).sync_upload(&series, 4, None).await.unwrap();
    assert_eq!(uploaded, 4);

    let requests = server.received_requests().await.unwrap();
    let posted_indices: Vec<Vec<RecordIdx>> = requests
        .iter()
        .filter(|req| {
            req.method == wiremock::http::Method::POST && req.url.path() == "/api/v0/record"
        })
        .map(|req| {
            let batch: Vec<Record<EncryptedData>> = serde_json::from_slice(&req.body).unwrap();
            batch.into_iter().map(|record| record.idx).collect()
        })
        .collect();
    assert_eq!(posted_indices, vec![vec![0, 1], vec![3], vec![4]]);
}

#[rstest]
#[case::one_record_after_a_hole(&[100_000])]
#[case::records_on_both_sides_of_a_hole(&[0, 1, 5_000, 5_001])]
#[tokio::test]
async fn sync_upload_sends_each_record_once_across_holes(
    key: paseto_v4::Key,
    #[future] server: MockServer,
    #[case] indices: &[RecordIdx],
    #[values(1, 2, 3, 100)] page_size: u64,
) {
    let host = HostId(uuid_v7());
    let store = memory_store().await;
    let decryption_key = DecryptionKey::new(key.clone());
    let entries = indices.iter().map(|&idx| {
        let record = Record::builder()
            .host(Host::new(host))
            .version(RecordVersion::V2)
            .tag(RecordTag::History)
            .idx(idx)
            .data(sample_history_payload(idx))
            .build()
            .encrypt(&key);
        decode_synced_history_record(record, &decryption_key)
    });
    let _ = apply_synced_history_page(&store, entries).await.unwrap();

    let server = server.await;
    Mock::given(method("POST"))
        .and(path("/api/v0/record"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let addr: url::Url = server.uri().parse().unwrap();

    let local = *indices.last().unwrap();
    let uploaded = build_session(mock_client(&addr), store)
        .await
        .with_page_size(NonZeroU64::new(page_size).unwrap())
        .keyed(&key)
        .sync_upload(&RecordSeriesKey::new(host, RecordTag::History), local, None)
        .await
        .unwrap();
    assert_eq!(uploaded, u64::conv(indices.len()));

    let posted: Vec<RecordIdx> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| {
            request.method == wiremock::http::Method::POST && request.url.path() == "/api/v0/record"
        })
        .flat_map(|request| {
            serde_json::from_slice::<Vec<Record<EncryptedData>>>(&request.body).unwrap()
        })
        .map(|record| record.idx)
        .collect();
    assert_eq!(posted, indices);
}

#[derive(Debug, Clone, Copy)]
enum PackfileSkipCase {
    WrongKeyBlob,
    UnknownManifestVersion,
    MalformedManifestJson,
    TamperedBlobSameKey,
}

struct PackfileSkipInput {
    manifest: Record<EncryptedData>,
    download_key: paseto_v4::Key,
}

#[rstest]
#[case::wrong_key_blob(PackfileSkipCase::WrongKeyBlob, SkipReason::WrongKey)]
#[case::unknown_manifest_version(
    PackfileSkipCase::UnknownManifestVersion,
    SkipReason::UnknownVersion
)]
#[case::malformed_manifest_json(PackfileSkipCase::MalformedManifestJson, SkipReason::Corrupt)]
#[case::tampered_blob_same_key(PackfileSkipCase::TamperedBlobSameKey, SkipReason::Corrupt)]
#[tokio::test]
async fn a_wrong_key_packfile_blob_maps_to_wrong_key_skip_reason(
    key: paseto_v4::Key,
    #[future] server: MockServer,
    #[case] case: PackfileSkipCase,
    #[case] expected: SkipReason,
) {
    let host = HostId(uuid_v7());
    let server = server.await;

    let input = match case {
        PackfileSkipCase::WrongKeyBlob => {
            let (manifest, blob) = packed_packfile(host, &key, 2).await;
            mount_packfile(&server, &manifest, blob).await;
            PackfileSkipInput {
                manifest,
                download_key: paseto_v4::Key::from([9u8; 32]),
            }
        }
        PackfileSkipCase::UnknownManifestVersion => PackfileSkipInput {
            manifest: Record::builder()
                .host(Host::new(host))
                .version(RecordVersion::V1)
                .tag(RecordTag::Packfile)
                .idx(0)
                .data(EncryptedData {
                    raw: "999{}".into(),
                    cek: String::new(),
                })
                .build(),
            download_key: key,
        },
        PackfileSkipCase::MalformedManifestJson => PackfileSkipInput {
            manifest: Record::builder()
                .host(Host::new(host))
                .version(RecordVersion::V1)
                .tag(RecordTag::Packfile)
                .idx(0)
                .data(EncryptedData {
                    raw: "001{not json".into(),
                    cek: String::new(),
                })
                .build(),
            download_key: key,
        },
        PackfileSkipCase::TamperedBlobSameKey => {
            let (manifest, mut blob) = packed_packfile(host, &key, 2).await;
            tamper_packfile_blob(&mut blob);
            mount_packfile(&server, &manifest, blob).await;
            PackfileSkipInput {
                manifest,
                download_key: key,
            }
        }
    };

    let addr: url::Url = server.uri().parse().unwrap();
    let err = build_session(mock_client(&addr), memory_store().await)
        .await
        .keyed(&input.download_key)
        .download_packed(&input.manifest)
        .await
        .expect_err("invalid or undecryptable packfile must return an error");

    match case {
        PackfileSkipCase::WrongKeyBlob => {
            assert!(
                matches!(
                    &err,
                    PackfileDownloadError::Unpack(UnpackError::Decrypt(inner))
                        if inner.is_mismatched_key()
                ),
                "expected mismatched-key decrypt error, got {err:?}"
            );
        }
        PackfileSkipCase::UnknownManifestVersion => {
            assert!(
                matches!(err, PackfileDownloadError::PackManifest(ParsingError::UnknownVersion)),
                "expected UnknownVersion manifest error, got {err:?}"
            );
        }
        PackfileSkipCase::MalformedManifestJson => {
            assert!(
                matches!(err, PackfileDownloadError::PackManifest(ParsingError::MalformedBody(_))),
                "expected MalformedBody manifest error, got {err:?}"
            );
        }
        PackfileSkipCase::TamperedBlobSameKey => {
            assert!(
                matches!(
                    &err,
                    PackfileDownloadError::Unpack(UnpackError::Decrypt(inner))
                        if !inner.is_mismatched_key()
                ),
                "expected same-key decrypt authentication error, got {err:?}"
            );
        }
    }

    assert_eq!(err.skip_reason(), Some(expected), "unexpected skip_reason for {err:?}");
    assert!(err.is_permanent());
}

#[rstest]
#[tokio::test]
async fn download_packed_stores_and_omits_skipped_inner_records(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let host = HostId(uuid_v7());
    let history_series = RecordSeriesKey::new(host, RecordTag::History);

    let valid = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V2)
        .tag(RecordTag::History)
        .idx(0)
        .data(sample_history_payload(0))
        .build();
    let future = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V3)
        .tag(RecordTag::History)
        .idx(1)
        .data(DecryptedData(b"future".to_vec()))
        .build();

    let manifest = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V1)
        .tag(RecordTag::Packfile)
        .idx(0)
        .data(
            PackManifestDataV1 {
                host,
                tag: RecordTag::History,
                start_idx: 0,
                end_idx: 1,
            }
            .encode()
            .unwrap(),
        )
        .build();
    let view = PackManifestRecordView::new(&manifest).unwrap();
    let blob = view.pack_records_from(&[valid.clone(), future], &key);

    let server = server.await;
    mount_packfile(&server, &manifest, blob).await;

    let down = memory_store().await;
    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), down.clone()).await;

    let returned = session.keyed(&key).download_packed(&manifest).await.unwrap();
    assert_eq!(returned.history.stored_ids, vec![valid.id]);
    assert_eq!(down.first_gap(&history_series, 0).await.unwrap(), 2);
    assert_eq!(down.last_idx(&history_series).await.unwrap(), Some(1));
    assert_eq!(down.last_meta(&history_series).await.unwrap().map(|meta| meta.id), Some(valid.id));
    assert_eq!(down.skipped_counts().await.unwrap(), SkippedCounts {
        wrong_key: 0,
        corrupt: 0,
        unknown_version: 1,
    });

    // Once the whole covered range is stored locally, a second call uses the local fast path
    // and returns the ids of the stored records that passed classification.
    let cached = build_session(dead_client(), down)
        .await
        .keyed(&key)
        .download_packed(&manifest)
        .await
        .unwrap();
    assert_eq!(cached.history.stored_ids, vec![valid.id]);
    assert!(cached.history.live_changes.is_empty());
}

#[rstest]
#[tokio::test]
async fn key_check_is_deterministic_on_mixed_key_remote(#[future] server: MockServer) {
    let key_a = paseto_v4::Key::from([1u8; 32]);
    let key_b = paseto_v4::Key::from([2u8; 32]);
    let key_c = paseto_v4::Key::from([3u8; 32]);
    let host_a = HostId(Uuid::from_u128(1));
    let host_b = HostId(Uuid::from_u128(2));
    let series_a = RecordSeriesKey::new(host_a, RecordTag::History);
    let series_b = RecordSeriesKey::new(host_b, RecordTag::History);

    let records_a = make_history_records(host_a, &key_a, 1);
    let records_b = make_history_records(host_b, &key_b, 1);
    let remote_index = RecordStatus::from_points([(series_a.clone(), 0), (series_b.clone(), 0)]);

    let server = server.await;
    mount_remote_status(&server, &remote_index).await;
    mount_series_records(&server, &series_a, &records_a).await;
    mount_series_records(&server, &series_b, &records_b).await;

    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), memory_store().await).await;

    assert!(session.keyed(&key_a).key_valid_against(&remote_index).await.is_none());
    assert!(session.keyed(&key_b).key_valid_against(&remote_index).await.is_none());
    assert!(matches!(
        session.keyed(&key_c).key_valid_against(&remote_index).await,
        Some(SyncError::WrongKey)
    ));

    assert!(session.keyed(&key_a).key_valid().await.is_none());
    assert!(session.keyed(&key_b).key_valid().await.is_none());
    assert!(matches!(session.keyed(&key_c).key_valid().await, Some(SyncError::WrongKey)));
}

#[rstest]
#[tokio::test]
async fn sync_blocks_upload_when_every_remote_record_is_wrong_key(#[future] server: MockServer) {
    let key_a = paseto_v4::Key::from([1u8; 32]);
    let key_b = paseto_v4::Key::from([2u8; 32]);
    let host_a = HostId(Uuid::from_u128(1));
    let host_b = HostId(Uuid::from_u128(2));
    let series_a = RecordSeriesKey::new(host_a, RecordTag::History);

    let remote_records = make_history_records(host_a, &key_a, 2);
    let remote_index = RecordStatus::from_points([(series_a.clone(), 1)]);

    let server = server.await;
    mount_remote_status(&server, &remote_index).await;
    mount_series_records(&server, &series_a, &remote_records).await;
    Mock::given(method("POST"))
        .and(path("/api/v0/record"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    let store = memory_store().await;
    seed_history(&store, host_b, 1).await;

    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), store.clone()).await;

    let err =
        session.keyed(&key_b).sync().await.expect_err("all-wrong-key remote must block upload");
    assert!(matches!(err, SyncError::WrongKey), "expected WrongKey, got {err:?}");
    assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts {
        wrong_key: 2,
        corrupt: 0,
        unknown_version: 0,
    });
    assert_eq!(store.first_gap(&series_a, 0).await.unwrap(), 2);
    assert!(store.last_meta(&series_a).await.unwrap().is_none());
}

#[rstest]
#[tokio::test]
async fn sync_still_blocks_upload_on_second_sync_with_wrong_key(#[future] server: MockServer) {
    let key_a = paseto_v4::Key::from([1u8; 32]);
    let key_b = paseto_v4::Key::from([2u8; 32]);
    let host_a = HostId(Uuid::from_u128(1));
    let host_b = HostId(Uuid::from_u128(2));
    let series_a = RecordSeriesKey::new(host_a, RecordTag::History);

    let remote_records = make_history_records(host_a, &key_a, 2);
    let remote_index = RecordStatus::from_points([(series_a.clone(), 1)]);

    let server = server.await;
    mount_remote_status(&server, &remote_index).await;
    mount_series_records(&server, &series_a, &remote_records).await;

    let store = memory_store().await;
    seed_history(&store, host_b, 1).await;

    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), store.clone()).await;

    {
        let _no_upload = Mock::given(method("POST"))
            .and(path("/api/v0/record"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount_as_scoped(&server)
            .await;

        let first = session.keyed(&key_b).sync().await;
        assert!(matches!(first, Err(SyncError::WrongKey)), "expected WrongKey, got {first:?}");
        assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts {
            wrong_key: 2,
            corrupt: 0,
            unknown_version: 0,
        });

        let second = session.keyed(&key_b).sync().await;
        assert!(matches!(second, Err(SyncError::WrongKey)), "expected WrongKey, got {second:?}");
        assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts {
            wrong_key: 2,
            corrupt: 0,
            unknown_version: 0,
        });
    }

    Mock::given(method("POST"))
        .and(path("/api/v0/record"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let (uploaded, downloaded) = session.keyed(&key_a).sync().await.unwrap();
    assert_eq!(uploaded, 1);
    assert_eq!(downloaded, vec![remote_records[0].id, remote_records[1].id]);
    assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts::default());

    let stored_a = store.next_meta(&series_a, 0, 2).await.unwrap();
    assert_eq!(stored_a.len(), 2);
    for (idx, meta) in stored_a.iter().enumerate() {
        let cmd: String = atuin_common::db::query_scalar(
            "select command from history_entries where record_id = ?1",
        )
        .bind(meta.id.0.as_bytes().as_slice())
        .fetch_one(store.sqlite().pool())
        .await
        .unwrap();
        assert_eq!(cmd, format!("cmd {idx}"));
    }

    let posted = posted_records(&server).await;
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].host.id, host_b);
}

#[rstest]
#[tokio::test]
async fn sync_proceeds_on_mixed_key_remote(#[future] server: MockServer) {
    let key_a = paseto_v4::Key::from([1u8; 32]);
    let key_c = paseto_v4::Key::from([3u8; 32]);
    // Order `host_c` before `host_a` so that the wrong-key series downloads first.
    let host_c = HostId(Uuid::from_u128(1));
    let host_a = HostId(Uuid::from_u128(2));
    let host_b = HostId(Uuid::from_u128(3));
    let series_a = RecordSeriesKey::new(host_a, RecordTag::History);
    let series_c = RecordSeriesKey::new(host_c, RecordTag::History);

    let records_a = make_history_records(host_a, &key_a, 2);
    let records_c = make_history_records(host_c, &key_c, 2);
    let remote_index = RecordStatus::from_points([(series_a.clone(), 1), (series_c.clone(), 1)]);

    let server = server.await;
    mount_remote_status(&server, &remote_index).await;
    mount_series_records(&server, &series_a, &records_a).await;
    mount_series_records(&server, &series_c, &records_c).await;
    Mock::given(method("POST"))
        .and(path("/api/v0/record"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let store = memory_store().await;
    seed_history(&store, host_b, 1).await;

    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), store.clone()).await;

    let (uploaded, downloaded) = session.keyed(&key_a).sync().await.unwrap();
    assert_eq!(uploaded, 1);
    assert_eq!(downloaded, vec![records_a[0].id, records_a[1].id]);
    assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts {
        wrong_key: 2,
        corrupt: 0,
        unknown_version: 0,
    });

    let posted = posted_records(&server).await;
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].host.id, host_b);
}

#[derive(Debug, Clone, Copy)]
enum RemoteAnomaly {
    Corrupt,
    UnknownVersion,
}

#[rstest]
#[case::corrupt(RemoteAnomaly::Corrupt, SkippedCounts {
    wrong_key: 0,
    corrupt: 1,
    unknown_version: 0,
})]
#[case::unknown_version(RemoteAnomaly::UnknownVersion, SkippedCounts {
    wrong_key: 0,
    corrupt: 0,
    unknown_version: 1,
})]
#[tokio::test]
async fn sync_does_not_misreport_wrong_key_for_corrupt_or_unknown_version(
    #[future] server: MockServer,
    #[case] anomaly: RemoteAnomaly,
    #[case] expected_counts: SkippedCounts,
) {
    let key_a = paseto_v4::Key::from([1u8; 32]);
    let host_a = HostId(Uuid::from_u128(1));
    let host_b = HostId(Uuid::from_u128(2));
    let series_a = RecordSeriesKey::new(host_a, RecordTag::History);

    let remote_record = match anomaly {
        RemoteAnomaly::Corrupt => {
            let mut record = Record::builder()
                .host(Host::new(host_a))
                .version(RecordVersion::V2)
                .tag(RecordTag::History)
                .idx(0)
                .data(DecryptedData(b"corrupt".to_vec()))
                .build()
                .encrypt(&key_a);
            let mut raw_bytes = record.data.raw.into_bytes();
            tamper_paseto_token(&mut raw_bytes);
            record.data.raw = String::from_utf8(raw_bytes).expect("token remains ASCII");
            record
        }
        RemoteAnomaly::UnknownVersion => Record::builder()
            .host(Host::new(host_a))
            .version(RecordVersion::V3)
            .tag(RecordTag::History)
            .idx(0)
            .data(DecryptedData(b"future".to_vec()))
            .build()
            .encrypt(&key_a),
    };
    let remote_index = RecordStatus::from_points([(series_a.clone(), 0)]);

    let server = server.await;
    mount_remote_status(&server, &remote_index).await;
    mount_series_records(&server, &series_a, &[remote_record]).await;
    Mock::given(method("POST"))
        .and(path("/api/v0/record"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let store = memory_store().await;
    seed_history(&store, host_b, 1).await;

    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), store.clone()).await;

    let (uploaded, downloaded) = session.keyed(&key_a).sync().await.unwrap();
    assert_eq!(uploaded, 1);
    assert!(downloaded.is_empty());
    assert_eq!(store.skipped_counts().await.unwrap(), expected_counts);

    let posted = posted_records(&server).await;
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].host.id, host_b);
}

#[rstest]
#[tokio::test]
async fn sync_uploads_cleanly_to_empty_remote(#[future] server: MockServer) {
    let key_a = paseto_v4::Key::from([1u8; 32]);
    let host_b = HostId(Uuid::from_u128(2));

    let server = server.await;
    mount_remote_status(&server, &RecordStatus::new()).await;
    Mock::given(method("POST"))
        .and(path("/api/v0/record"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let store = memory_store().await;
    seed_history(&store, host_b, 1).await;

    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), store).await;

    let (uploaded, downloaded) = session.keyed(&key_a).sync().await.unwrap();
    assert_eq!(uploaded, 1);
    assert!(downloaded.is_empty());

    let posted = posted_records(&server).await;
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].host.id, host_b);
}

#[rstest]
#[case::unknown_version(SkipReason::UnknownVersion)]
#[case::wrong_key(SkipReason::WrongKey)]
#[tokio::test]
async fn sync_redownloads_interior_hole_after_retry_and_clears_retry_series(
    #[future] server: MockServer,
    #[case] reason: SkipReason,
) {
    let key_a = paseto_v4::Key::from([1u8; 32]);
    let wrong_key = paseto_v4::Key::from([2u8; 32]);
    let host = HostId(Uuid::from_u128(1));
    let series = RecordSeriesKey::new(host, RecordTag::History);

    let remote_records = make_history_records(host, &key_a, 3);
    let remote_index = RecordStatus::from_points([(series.clone(), 2)]);

    let server = server.await;
    mount_remote_status(&server, &remote_index).await;
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .and(query_param("host", series.host_id.to_string()))
        .and(query_param("tag", series.tag.as_str()))
        .respond_with(PagedSeriesResponder {
            records: remote_records.clone(),
        })
        .mount(&server)
        .await;

    let store = memory_store().await;
    let hole = SkippedRecord {
        id: RecordId(uuid_v7()),
        idx: 1,
        host,
        tag: RecordTag::History,
        timestamp: 1_700_000_000_000_000_001,
        version: RecordVersion::V2,
        reason,
    };
    let _ = apply_synced_history_page(&store, [
        decode_synced_history_record(remote_records[0].clone(), &DecryptionKey::new(key_a.clone())),
        decode_synced_history_record(remote_records[2].clone(), &DecryptionKey::new(key_a.clone())),
    ])
    .await
    .unwrap();
    store.push_skipped([&hole]).await.unwrap();

    match reason {
        SkipReason::UnknownVersion => {
            assert_eq!(store.retry_supported_unknown_versions().await.unwrap(), 1);
            assert_eq!(store.retry_series().await.unwrap(), vec![series.clone()]);
        }
        SkipReason::WrongKey => {
            assert_eq!(store.note_key_and_clear_wrong_key(&wrong_key.key_id()).await.unwrap(), 0);
        }
        SkipReason::Corrupt => unreachable!(),
    }

    assert_eq!(store.status().await.unwrap().get(&series), Some(2));

    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), store.clone()).await;

    let (uploaded, downloaded) = session.keyed(&key_a).sync().await.unwrap();
    assert_eq!(uploaded, 0);
    assert!(downloaded.contains(&remote_records[1].id));

    let refilled_meta = store.next_meta(&series, 1, 1).await.unwrap();
    assert_eq!(refilled_meta.len(), 1);
    assert_eq!(refilled_meta[0].idx, 1);
    assert_eq!(refilled_meta[0].id, remote_records[1].id);
    let refilled_cmd: String =
        atuin_common::db::query_scalar("select command from history_entries where record_id = ?1")
            .bind(refilled_meta[0].id.0.as_bytes().as_slice())
            .fetch_one(store.sqlite().pool())
            .await
            .unwrap();
    assert_eq!(refilled_cmd, "cmd 1");
    assert!(store.skipped_counts().await.unwrap().is_empty());
    assert!(store.retry_series().await.unwrap().is_empty());

    let record_fetches_after_first = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|req| req.url.path() == "/api/v0/record/next")
        .count();

    let (uploaded_again, downloaded_again) = session.keyed(&key_a).sync().await.unwrap();
    assert_eq!(uploaded_again, 0);
    assert!(downloaded_again.is_empty());

    let record_fetches_after_second = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|req| req.url.path() == "/api/v0/record/next")
        .count();
    assert_eq!(
        record_fetches_after_second, record_fetches_after_first,
        "second sync must not re-download after retry_series was cleared"
    );
}
