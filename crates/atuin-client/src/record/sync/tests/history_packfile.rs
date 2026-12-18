use std::collections::{HashMap, HashSet};
use std::num::NonZeroU64;

use atuin_common::encryption::paseto_v4;
use atuin_common::utils::uuid_v7;
use atuin_domain::api::{ATUIN_CARGO_VERSION, ATUIN_HEADER_VERSION};
use atuin_domain::caps::{CapServer, CapabilitiesCap, PackfileCap};
use atuin_domain::record::{
    CmdOrigin, DecryptedData, EncryptedData, Host, HostId, Record, RecordId, RecordSeriesKey,
    RecordStatus, RecordTag, RecordVersion,
};
use jiff::{SignedDuration, Timestamp};
use pretty_assertions::assert_eq;
use rstest::rstest;
use wiremock::matchers::{method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{
    PagedSeriesResponder, build_session, key, memory_store, mock_client, mount_remote_status,
    mount_series_records, posted_records, server,
};
use crate::database::Sqlite;
use crate::history::live_changes::LiveHistoryChanges;
use crate::history::store::{HistoryRecord, HistoryStore};
use crate::history::{History, HistoryId};
use crate::packfile::record::{PackManifestDataV1, PackManifestRecordView};
use crate::packfile::try_pack;
use crate::record::sqlite_store::{SkippedCounts, SqliteStore};
use crate::record::{SkipReason, SkippedRecord};

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
struct StoreRowState {
    has_legacy_payload: bool,
    skipped: Option<String>,
}

struct PackfileUploadUrlResponder {
    server_uri: String,
}

impl wiremock::Respond for PackfileUploadUrlResponder {
    fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        let manifest_id = body["manifest_id"].as_str().unwrap();
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "upload_url": format!("{}/upload/{manifest_id}", self.server_uri),
        }))
    }
}

async fn mount_packfile_upload_endpoints(server: &MockServer, packfile_record_count: u64) {
    let caps = CapServer::new()
        .add(CapabilitiesCap { version: 1 })
        .unwrap()
        .add(PackfileCap {
            version: 1,
            record_count: packfile_record_count,
        })
        .unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v0/capabilities"))
        .respond_with(ResponseTemplate::new(200).set_body_string(caps.body().to_owned()))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v0/packfiles"))
        .respond_with(PackfileUploadUrlResponder {
            server_uri: server.uri(),
        })
        .mount(server)
        .await;
    Mock::given(method("PUT"))
        .and(path_regex(r"^/upload/[^/]+$"))
        .respond_with(ResponseTemplate::new(200))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"^/api/v0/packfiles/[^/]+/confirm$"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({ "status": "confirmed" })),
        )
        .mount(server)
        .await;
}

async fn uploaded_packfile_blobs(server: &MockServer) -> HashMap<RecordId, Vec<u8>> {
    server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter_map(|req| {
            if req.method != wiremock::http::Method::PUT {
                return None;
            }
            let id_str = req.url.path().strip_prefix("/upload/")?;
            let id = RecordId(id_str.parse().unwrap());
            Some((id, req.body))
        })
        .collect()
}

fn make_history_entry(offset_secs: i64, command: &str) -> History {
    History {
        id: HistoryId::from(uuid_v7()),
        timestamp: Timestamp::from_second(1_700_000_000).unwrap()
            + SignedDuration::from_secs(offset_secs),
        duration: 100 + offset_secs,
        exit: 0,
        command: command.to_owned(),
        cwd: "/work".to_owned(),
        session: "018cd4fead897597852527a31c998059".to_owned(),
        cmd_origin: CmdOrigin::try_from("host:user").unwrap(),
        author: "user".to_owned(),
        intent: Some(format!("intent {offset_secs}")),
        deleted_at: None,
        shell: Some("zsh".to_owned()),
        author_kind: None,
    }
}

async fn assert_all_history_and_packfile_rows_decoded(store: &SqliteStore, expected_count: usize) {
    let rows: Vec<StoreRowState> = atuin_common::db::query_as(
        "select p.record_id is not null as has_legacy_payload, s.skipped
         from store s
         left join legacy_store_payloads p on p.record_id = s.id
         where s.tag in (select id from record_tags where tag in ('history', 'packfile'))",
    )
    .fetch_all(store.sqlite().pool())
    .await
    .unwrap();
    assert_eq!(rows.len(), expected_count);
    for row in rows {
        assert_eq!(row, StoreRowState {
            has_legacy_payload: false,
            skipped: None,
        });
    }
}

#[rstest]
#[tokio::test]
async fn sync_history_and_packfiles_round_trip(key: paseto_v4::Key, #[future] server: MockServer) {
    let host_a = HostId(uuid_v7());
    let store_a = memory_store().await;
    let history_a = HistoryStore::new(store_a.clone(), host_a);

    let h0 = make_history_entry(0, "echo alpha");
    let h1 = make_history_entry(1, "export SECRET=1");
    let h2 = make_history_entry(2, "cargo test");
    let h3 = make_history_entry(3, "git status");

    let _ = history_a.push(&h0).await.unwrap();
    let h1_pushed = history_a.push(&h1).await.unwrap();
    let _ = history_a.push(&h2).await.unwrap();
    let _ = history_a.push(&h3).await.unwrap();
    let _ = history_a.delete(h1.id).await.unwrap();

    try_pack(
        &store_a,
        &RecordSeriesKey::new(host_a, RecordTag::History),
        Some(PackfileCap {
            version: 1,
            record_count: 5,
        }),
    )
    .await
    .unwrap();

    assert_all_history_and_packfile_rows_decoded(&store_a, 6).await;

    let server_a = server.await;
    mount_packfile_upload_endpoints(&server_a, 5).await;
    mount_remote_status(&server_a, &RecordStatus::new()).await;
    Mock::given(method("POST"))
        .and(path("/api/v0/record"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server_a)
        .await;

    let addr_a: url::Url = server_a.uri().parse().unwrap();
    let session_a = build_session(mock_client(&addr_a), store_a)
        .await
        .with_page_size(NonZeroU64::new(2).unwrap());
    let outcome_a = session_a.keyed(&key).sync_with_outcome().await.unwrap();
    assert_eq!(outcome_a.uploaded, 6);
    assert!(outcome_a.downloaded.is_empty());
    assert!(outcome_a.history_changes.is_empty());

    let posted_a = posted_records(&server_a).await;
    assert_eq!(posted_a.len(), 6);
    let blobs_a = uploaded_packfile_blobs(&server_a).await;
    assert_eq!(blobs_a.len(), 1);

    let mut posted_a_history = Vec::new();
    let mut posted_a_packfiles = Vec::new();
    let mut ceks_a = HashSet::new();
    for record in posted_a {
        match record.tag {
            RecordTag::History => {
                assert!(record.data.raw.starts_with("v4.local."));
                assert!(!record.data.cek.is_empty());
                ceks_a.insert(record.data.cek.clone());
                let decrypted = record.decrypt_data(&key).unwrap();
                let _ = HistoryRecord::deserialize(&decrypted, &record.version).unwrap();
                posted_a_history.push(record);
            }
            RecordTag::Packfile => {
                assert!(record.data.raw.starts_with("001"));
                assert!(record.data.cek.is_empty());
                posted_a_packfiles.push(record);
            }
            other => panic!("unexpected tag {other:?}"),
        }
    }
    assert_eq!(posted_a_history.len(), 5);
    assert_eq!(ceks_a.len(), 5);
    assert_eq!(posted_a_packfiles.len(), 1);
    let manifest_a = posted_a_packfiles[0].clone();
    let blob_a = blobs_a.get(&manifest_a.id).expect("uploaded packfile blob").clone();

    // Build an additional host's loose history series containing V0, V1, and an unblanked V2
    // create followed by a V2 delete so Machine B tests live deletion affected_commands and
    // multi-version re-upload.
    let host_c = HostId(uuid_v7());
    let series_c = RecordSeriesKey::new(host_c, RecordTag::History);
    let mut h_v0 = make_history_entry(10, "legacy v0 cmd");
    h_v0.author = "user".to_owned();
    h_v0.intent = None;
    h_v0.shell = None;
    let mut h_v1 = make_history_entry(11, "legacy v1 cmd");
    h_v1.shell = None;
    let h_doomed = make_history_entry(12, "doomed remote cmd");

    let rec_v0 = Record::builder()
        .host(Host::new(host_c))
        .version(RecordVersion::V0)
        .tag(RecordTag::History)
        .idx(0)
        .timestamp(1_700_000_010)
        .data(
            HistoryRecord::Create(h_v0.clone()).serialize_for_version(&RecordVersion::V0).unwrap(),
        )
        .build()
        .encrypt(&key);
    let rec_v1 = Record::builder()
        .host(Host::new(host_c))
        .version(RecordVersion::V1)
        .tag(RecordTag::History)
        .idx(1)
        .timestamp(1_700_000_011)
        .data(
            HistoryRecord::Create(h_v1.clone()).serialize_for_version(&RecordVersion::V1).unwrap(),
        )
        .build()
        .encrypt(&key);
    let rec_doomed_create = Record::builder()
        .host(Host::new(host_c))
        .version(RecordVersion::V2)
        .tag(RecordTag::History)
        .idx(2)
        .timestamp(1_700_000_012)
        .data(HistoryRecord::Create(h_doomed.clone()).serialize().unwrap())
        .build()
        .encrypt(&key);
    let rec_doomed_delete = Record::builder()
        .host(Host::new(host_c))
        .version(RecordVersion::V2)
        .tag(RecordTag::History)
        .idx(3)
        .timestamp(1_700_000_013)
        .data(HistoryRecord::Delete(h_doomed.id).serialize().unwrap())
        .build()
        .encrypt(&key);
    let doomed_create_record_id = rec_doomed_create.id;
    let doomed_delete_record_id = rec_doomed_delete.id;
    let initial_records_c = vec![rec_v0, rec_v1, rec_doomed_create];
    let mut records_c = initial_records_c.clone();
    records_c.push(rec_doomed_delete);
    for record in &records_c {
        ceks_a.insert(record.data.cek.clone());
    }

    // Mount Server B with Machine A's packfile + history and host_c's loose history.
    let server_b = MockServer::start().await;
    let caps_b = CapServer::new()
        .add(CapabilitiesCap { version: 1 })
        .unwrap()
        .add(PackfileCap {
            version: 1,
            record_count: 5,
        })
        .unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v0/capabilities"))
        .respond_with(ResponseTemplate::new(200).set_body_string(caps_b.body().to_owned()))
        .mount(&server_b)
        .await;

    let series_a_history = RecordSeriesKey::new(host_a, RecordTag::History);
    let series_a_packfile = RecordSeriesKey::new(host_a, RecordTag::Packfile);

    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .and(query_param("host", host_a.to_string()))
        .and(query_param("tag", RecordTag::Packfile.as_str()))
        .respond_with(PagedSeriesResponder {
            records: vec![manifest_a.clone()],
        })
        .mount(&server_b)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v0/packfiles/{}", manifest_a.id.0)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "download_url": format!("{}/download/pack0", server_b.uri()),
        })))
        .mount(&server_b)
        .await;
    Mock::given(method("GET"))
        .and(path("/download/pack0"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(blob_a))
        .mount(&server_b)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .and(query_param("host", host_a.to_string()))
        .and(query_param("tag", RecordTag::History.as_str()))
        .respond_with(PagedSeriesResponder {
            records: posted_a_history.clone(),
        })
        .mount(&server_b)
        .await;

    // First sync on Machine B downloads Machine A's packfile and host_c's V0, V1, and
    // live V2 create (before the remote delete arrives).
    let store_b = memory_store().await;
    let addr_b: url::Url = server_b.uri().parse().unwrap();
    let session_b = build_session(mock_client(&addr_b), store_b.clone())
        .await
        .with_page_size(NonZeroU64::new(2).unwrap());
    let db_b = Sqlite::from_store(&store_b);
    {
        let initial_status_b = RecordStatus::from_points([
            (series_a_history.clone(), 4),
            (series_a_packfile.clone(), 0),
            (series_c.clone(), 2),
        ]);
        let _status_guard = Mock::given(method("GET"))
            .and(path("/api/v0/record"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header(ATUIN_HEADER_VERSION, ATUIN_CARGO_VERSION)
                    .set_body_json(&initial_status_b),
            )
            .mount_as_scoped(&server_b)
            .await;
        let _series_c_guard = Mock::given(method("GET"))
            .and(path("/api/v0/record/next"))
            .and(query_param("host", host_c.to_string()))
            .and(query_param("tag", RecordTag::History.as_str()))
            .respond_with(PagedSeriesResponder {
                records: initial_records_c,
            })
            .mount_as_scoped(&server_b)
            .await;

        let outcome_b = session_b.keyed(&key).sync_with_outcome().await.unwrap();
        assert_eq!(outcome_b.uploaded, 0);
        assert_eq!(outcome_b.downloaded.len(), 9);
        let LiveHistoryChanges::Listed { created, .. } = &outcome_b.history_changes else {
            panic!("expected listed changes, got {:?}", outcome_b.history_changes);
        };
        for expected in [&h0, &h2, &h3, &h_v0, &h_v1, &h_doomed] {
            assert!(
                created.contains(&expected.id),
                "expected {:?} in {created:?}",
                expected.command
            );
        }
        assert_eq!(db_b.load(h_doomed.id).await.unwrap(), Some(h_doomed.clone()));
    }

    // Follow-up delete-only sync on Machine B verifies that the Delete branch reports the
    // removed live command in `history_changes`, removes the live row, and blanks
    // its `history_entries` row.
    let updated_status_b = RecordStatus::from_points([
        (series_a_history.clone(), 4),
        (series_a_packfile.clone(), 0),
        (series_c.clone(), 3),
    ]);
    mount_remote_status(&server_b, &updated_status_b).await;
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .and(query_param("host", host_c.to_string()))
        .and(query_param("tag", RecordTag::History.as_str()))
        .respond_with(PagedSeriesResponder {
            records: records_c.clone(),
        })
        .mount(&server_b)
        .await;

    let outcome_b_delete = session_b.keyed(&key).sync_with_outcome().await.unwrap();
    assert_eq!(outcome_b_delete.uploaded, 0);
    assert_eq!(outcome_b_delete.downloaded, vec![doomed_delete_record_id]);
    assert_eq!(
        outcome_b_delete.history_changes,
        LiveHistoryChanges::from_changed_commands(["doomed remote cmd".to_owned()])
    );

    assert_all_history_and_packfile_rows_decoded(&store_b, 10).await;

    // Live history is immediately readable without calling rebuild.
    assert_eq!(db_b.load(h0.id).await.unwrap(), Some(h0));
    assert!(db_b.load(h1.id).await.unwrap().is_none());
    assert_eq!(db_b.load(h2.id).await.unwrap(), Some(h2));
    assert_eq!(db_b.load(h3.id).await.unwrap(), Some(h3));
    assert_eq!(db_b.load(h_v0.id).await.unwrap(), Some(h_v0.clone()));
    assert_eq!(db_b.load(h_v1.id).await.unwrap(), Some(h_v1.clone()));
    assert!(db_b.load(h_doomed.id).await.unwrap().is_none());
    let live_count: i64 = atuin_common::db::query_scalar("select count(*) from history")
        .fetch_one(store_b.sqlite().pool())
        .await
        .unwrap();
    assert_eq!(live_count, 5);

    for blanked_id in [h1_pushed.record_id, doomed_create_record_id] {
        let entry_cmd: String = atuin_common::db::query_scalar(
            "select command from history_entries where record_id = ?1",
        )
        .bind(blanked_id.0.as_bytes().as_slice())
        .fetch_one(store_b.sqlite().pool())
        .await
        .unwrap();
        assert!(entry_cmd.is_empty(), "deleted history_entries row must be blanked");
    }

    // Follow-up sync after catching up is a no-op.
    let second_b = session_b.keyed(&key).sync_with_outcome().await.unwrap();
    assert_eq!(second_b, super::SyncOutcome::default());

    // Machine B re-uploads all downloaded series (including host_a packfile + host_c V0/V1)
    // to a fresh Server C.
    let server_c = MockServer::start().await;
    mount_packfile_upload_endpoints(&server_c, 5).await;
    mount_remote_status(&server_c, &RecordStatus::new()).await;
    Mock::given(method("POST"))
        .and(path("/api/v0/record"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server_c)
        .await;

    let addr_c: url::Url = server_c.uri().parse().unwrap();
    let session_c = build_session(mock_client(&addr_c), store_b)
        .await
        .with_page_size(NonZeroU64::new(2).unwrap());
    let outcome_c = session_c.keyed(&key).sync_with_outcome().await.unwrap();
    assert_eq!(outcome_c.uploaded, 10);
    assert!(outcome_c.downloaded.is_empty());

    let posted_c = posted_records(&server_c).await;
    assert_eq!(posted_c.len(), 10);
    let blobs_c = uploaded_packfile_blobs(&server_c).await;
    assert_eq!(blobs_c.len(), 1);

    let mut orig_by_id: HashMap<RecordId, Record<EncryptedData>> = posted_a_history
        .into_iter()
        .chain(records_c)
        .chain(std::iter::once(manifest_a))
        .map(|record| (record.id, record))
        .collect();

    let mut ceks_c = HashSet::new();
    for uploaded in posted_c {
        let orig = orig_by_id.remove(&uploaded.id).expect("uploaded id matches original");
        assert_eq!(uploaded.idx, orig.idx);
        assert_eq!(uploaded.host.id, orig.host.id);
        assert_eq!(uploaded.timestamp, orig.timestamp);
        assert_eq!(uploaded.version, orig.version);
        assert_eq!(uploaded.tag, orig.tag);

        match uploaded.tag {
            RecordTag::History => {
                assert!(!ceks_a.contains(&uploaded.data.cek), "re-upload must mint a fresh CEK");
                ceks_c.insert(uploaded.data.cek.clone());
                let plain = uploaded.decrypt_data(&key).unwrap();
                let decoded = HistoryRecord::deserialize(&plain, &uploaded.version).unwrap();
                if uploaded.id == doomed_create_record_id {
                    match decoded {
                        HistoryRecord::Create(entry) => assert!(entry.command.is_empty()),
                        HistoryRecord::Delete(_) => panic!("expected blanked create record"),
                    }
                } else {
                    let orig_plain = orig.decrypt_data(&key).unwrap();
                    let orig_decoded =
                        HistoryRecord::deserialize(&orig_plain, &orig.version).unwrap();
                    assert_eq!(decoded, orig_decoded);
                }
            }
            RecordTag::Packfile => {
                assert_eq!(uploaded.data.raw, orig.data.raw);
                assert!(uploaded.data.cek.is_empty());
                let view = PackManifestRecordView::new(&uploaded).unwrap();
                let blob = blobs_c.get(&uploaded.id).expect("re-uploaded packfile blob");
                let unpacked =
                    view.unpack_history_entries(blob.clone(), key.clone()).await.unwrap();
                assert_eq!(unpacked.len(), 5);
            }
            other => panic!("unexpected tag {other:?}"),
        }
    }
    assert_eq!(ceks_c.len(), 9);
    assert!(orig_by_id.is_empty());
}

#[rstest]
#[tokio::test]
async fn sync_download_history_classifies_mixed_page(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let other_key = paseto_v4::Key::from([9u8; 32]);
    let host = HostId(uuid_v7());
    let series = RecordSeriesKey::new(host, RecordTag::History);

    let valid_history = make_history_entry(0, "echo valid");
    let valid_rec = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V2)
        .tag(RecordTag::History)
        .idx(0)
        .data(HistoryRecord::Create(valid_history.clone()).serialize().unwrap())
        .build()
        .encrypt(&key);
    let wrong_key_rec = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V2)
        .tag(RecordTag::History)
        .idx(1)
        .data(HistoryRecord::Create(make_history_entry(1, "echo wrong")).serialize().unwrap())
        .build()
        .encrypt(&other_key);
    let corrupt_msgpack_rec = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V2)
        .tag(RecordTag::History)
        .idx(2)
        .data(DecryptedData(vec![0xff, 0x00]))
        .build()
        .encrypt(&key);
    let unknown_version_rec = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V3)
        .tag(RecordTag::History)
        .idx(3)
        .data(DecryptedData(b"future history v3".to_vec()))
        .build()
        .encrypt(&key);

    let valid_id = valid_rec.id;
    let page = vec![valid_rec, wrong_key_rec, corrupt_msgpack_rec, unknown_version_rec];

    let server = server.await;
    mount_remote_status(&server, &RecordStatus::from_points([(series.clone(), 3)])).await;
    mount_series_records(&server, &series, &page).await;

    let store = memory_store().await;
    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), store.clone()).await;

    let outcome = session.keyed(&key).sync_with_outcome().await.unwrap();
    assert_eq!(outcome.uploaded, 0);
    assert_eq!(outcome.downloaded, vec![valid_id]);
    assert_eq!(outcome.history_changes, LiveHistoryChanges::Listed {
        created: vec![valid_history.id],
        changed_commands: HashSet::new(),
    });
    assert_eq!(store.first_gap(&series, 0).await.unwrap(), 4);
    assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts {
        wrong_key: 1,
        corrupt: 1,
        unknown_version: 1,
    });

    let db = Sqlite::from_store(&store);
    assert_eq!(db.load(valid_history.id).await.unwrap(), Some(valid_history));
    let live_count: i64 = atuin_common::db::query_scalar("select count(*) from history")
        .fetch_one(store.sqlite().pool())
        .await
        .unwrap();
    assert_eq!(live_count, 1);

    let second = session.keyed(&key).sync_with_outcome().await.unwrap();
    assert_eq!(second, super::SyncOutcome::default());
}

#[rstest]
#[tokio::test]
async fn sync_upload_packfile_omits_skipped_and_refuses_pending(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let host = HostId(uuid_v7());
    let history_series = RecordSeriesKey::new(host, RecordTag::History);
    let pack_series = RecordSeriesKey::new(host, RecordTag::Packfile);
    let store = memory_store().await;
    let history_store = HistoryStore::new(store.clone(), host);

    for i in 0..4 {
        let _ = history_store.push(&make_history_entry(i, &format!("cmd {i}"))).await.unwrap();
    }

    // idx 0: decoded manifest in packfile_manifests covering history 0..=1.
    try_pack(
        &store,
        &history_series,
        Some(PackfileCap {
            version: 1,
            record_count: 2,
        }),
    )
    .await
    .unwrap();
    let pack_metas = store.next_meta(&pack_series, 0, 10).await.unwrap();
    assert_eq!(pack_metas.len(), 2);
    // Remove the second manifest so that idx 1 can be a skipped manifest. Idx 2 becomes a legacy
    // plaintext manifest that covers history 2..=3 and isn't migrated yet.
    store.delete(pack_metas[1].id).await.unwrap();

    store
        .push_skipped(&[SkippedRecord {
            id: RecordId(uuid_v7()),
            idx: 1,
            host,
            tag: RecordTag::Packfile,
            timestamp: 1_700_000_001,
            version: RecordVersion::V1,
            reason: SkipReason::Corrupt,
        }])
        .await
        .unwrap();

    let legacy_manifest = Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V1)
        .tag(RecordTag::Packfile)
        .idx(2)
        .data(
            PackManifestDataV1 {
                host,
                tag: RecordTag::History,
                start_idx: 2,
                end_idx: 3,
            }
            .encode()
            .unwrap(),
        )
        .build();
    store.push_legacy_record(&legacy_manifest).await.unwrap();

    let server = server.await;
    mount_packfile_upload_endpoints(&server, 2).await;
    Mock::given(method("POST"))
        .and(path("/api/v0/record"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let addr: url::Url = server.uri().parse().unwrap();
    let session =
        build_session(mock_client(&addr), store).await.with_page_size(NonZeroU64::new(2).unwrap());

    let err = session.keyed(&key).sync_upload(&pack_series, 2, None).await.unwrap_err();
    assert!(err.to_string().contains("isn't migrated yet"), "unexpected error: {err}");

    let posted = posted_records(&server).await;
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].idx, 0);
    assert_eq!(posted[0].id, pack_metas[0].id);

    let blobs = uploaded_packfile_blobs(&server).await;
    assert_eq!(blobs.len(), 1);
    assert!(blobs.contains_key(&pack_metas[0].id));
}

/// Committing a downloaded history page before an upload fails preserves the downloaded record
/// ids and affected commands in `outcome`.
#[rstest]
#[tokio::test]
async fn sync_into_preserves_committed_history_outcome_when_upload_fails(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let local_host = HostId(uuid_v7());
    let remote_host = HostId(uuid_v7());
    let remote_series = RecordSeriesKey::new(remote_host, RecordTag::History);

    let remote_history = make_history_entry(0, "echo downloaded-before-upload-503");
    let remote_record = Record::builder()
        .host(Host::new(remote_host))
        .version(RecordVersion::V2)
        .tag(RecordTag::History)
        .idx(0)
        .data(HistoryRecord::Create(remote_history.clone()).serialize().unwrap())
        .build()
        .encrypt(&key);
    let remote_record_id = remote_record.id;

    let store = memory_store().await;
    let local_history = HistoryStore::new(store.clone(), local_host);
    let _ = local_history.push(&make_history_entry(1, "echo local-pending-upload")).await.unwrap();

    let server = server.await;
    mount_remote_status(&server, &RecordStatus::from_points([(remote_series.clone(), 0)])).await;
    mount_series_records(&server, &remote_series, &[remote_record]).await;
    Mock::given(method("POST"))
        .and(path("/api/v0/record"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;

    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), store.clone()).await;

    let mut outcome = super::SyncOutcome::default();
    let err = session.keyed(&key).sync_into(&mut outcome).await.unwrap_err();
    assert!(matches!(err, super::SyncError::RemoteRequestError { .. }), "{err:?}");
    assert_eq!(outcome.uploaded, 0);
    assert_eq!(outcome.downloaded, vec![remote_record_id]);
    assert_eq!(outcome.history_changes, LiveHistoryChanges::Listed {
        created: vec![remote_history.id],
        changed_commands: HashSet::new(),
    });

    let db = Sqlite::from_store(&store);
    assert_eq!(db.load(remote_history.id).await.unwrap(), Some(remote_history));
}

/// Committing a first loose history download page before a subsequent page fetch fails
/// preserves the committed page's record ids and affected commands in `outcome`.
#[rstest]
#[tokio::test]
async fn sync_into_preserves_first_page_history_outcome_when_second_page_fails(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let remote_host = HostId(uuid_v7());
    let remote_series = RecordSeriesKey::new(remote_host, RecordTag::History);

    let page0_history = make_history_entry(0, "echo committed-page-zero");
    let page0_record = Record::builder()
        .host(Host::new(remote_host))
        .version(RecordVersion::V2)
        .tag(RecordTag::History)
        .idx(0)
        .data(HistoryRecord::Create(page0_history.clone()).serialize().unwrap())
        .build()
        .encrypt(&key);
    let page0_id = page0_record.id;

    let server = server.await;
    mount_remote_status(&server, &RecordStatus::from_points([(remote_series.clone(), 1)])).await;
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .and(query_param("host", remote_host.to_string()))
        .and(query_param("tag", RecordTag::History.as_str()))
        .and(query_param("start", "0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(vec![page0_record]))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .and(query_param("host", remote_host.to_string()))
        .and(query_param("tag", RecordTag::History.as_str()))
        .and(query_param("start", "1"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;

    let store = memory_store().await;
    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), store.clone())
        .await
        .with_page_size(NonZeroU64::new(1).unwrap());

    let mut outcome = super::SyncOutcome::default();
    let err = session.keyed(&key).sync_into(&mut outcome).await.unwrap_err();
    assert!(matches!(err, super::SyncError::RemoteRequestError { .. }), "{err:?}");
    assert_eq!(outcome.downloaded, vec![page0_id]);
    assert_eq!(outcome.history_changes, LiveHistoryChanges::Listed {
        created: vec![page0_history.id],
        changed_commands: HashSet::new(),
    });

    let db = Sqlite::from_store(&store);
    assert_eq!(db.load(page0_history.id).await.unwrap(), Some(page0_history));
}

#[rstest]
#[tokio::test]
async fn sync_skips_unsupported_tag_uploads_and_classifies_downloads_as_skipped(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let other_key = paseto_v4::Key::from([9u8; 32]);
    let local_host = HostId(uuid_v7());
    let remote_host = HostId(uuid_v7());
    let tag = RecordTag::Other("future-feature".to_owned());
    let local_series = RecordSeriesKey::new(local_host, tag.clone());
    let remote_series = RecordSeriesKey::new(remote_host, tag.clone());

    let valid_other = Record::builder()
        .host(Host::new(remote_host))
        .version(RecordVersion::V0)
        .tag(tag.clone())
        .idx(0)
        .data(DecryptedData(b"future payload".to_vec()))
        .build()
        .encrypt(&key);
    let wrong_key_other = Record::builder()
        .host(Host::new(remote_host))
        .version(RecordVersion::V0)
        .tag(tag.clone())
        .idx(1)
        .data(DecryptedData(b"other key payload".to_vec()))
        .build()
        .encrypt(&other_key);
    let mut corrupt_other = Record::builder()
        .host(Host::new(remote_host))
        .version(RecordVersion::V0)
        .tag(tag.clone())
        .idx(2)
        .data(DecryptedData(b"corrupt payload".to_vec()))
        .build()
        .encrypt(&key);
    corrupt_other.data.cek = "not json".to_owned();

    let server = server.await;
    mount_series_records(&server, &remote_series, &[valid_other, wrong_key_other, corrupt_other])
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v0/record"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    let store = memory_store().await;
    store
        .push_skipped(&[SkippedRecord {
            id: RecordId(uuid_v7()),
            idx: 0,
            host: local_host,
            tag,
            timestamp: 100,
            version: RecordVersion::V0,
            reason: SkipReason::UnknownVersion,
        }])
        .await
        .unwrap();

    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), store.clone()).await;

    let uploaded = session.keyed(&key).sync_upload(&local_series, 0, None).await.unwrap();
    assert_eq!(uploaded, 0);
    assert!(posted_records(&server).await.is_empty());

    let outcome = session.keyed(&key).sync_download(&remote_series, 2).await.unwrap();
    assert!(outcome.downloaded.is_empty());
    assert_eq!(store.first_gap(&remote_series, 0).await.unwrap(), 3);
    assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts {
        wrong_key: 1,
        corrupt: 1,
        unknown_version: 2,
    });
    assert!(!store.has_any_legacy_payloads().await.unwrap());
}
