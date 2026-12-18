use std::collections::HashSet;
use std::num::NonZeroU64;

use atuin_common::encryption::paseto_v4;
use atuin_common::harnesstools::session::{Content, Role, UnknownBlock};
use atuin_common::utils::uuid_v7;
use atuin_domain::record::{
    DecryptedData, EncryptedData, Host, HostId, Record, RecordId, RecordIdx, RecordSeriesKey,
    RecordStatus, RecordTag, RecordVersion,
};
use futures::TryStreamExt;
use jiff::{SignedDuration, Timestamp};
use pretty_assertions::assert_eq;
use rstest::rstest;
use uuid::Uuid;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{
    PagedSeriesResponder, build_session, key, memory_store, mock_client, mount_remote_status,
    mount_series_records, posted_records, server, tamper_paseto_token,
};
use crate::ai_session::{
    AiSessionDatabase, AiSessionRecord, AiSessionStore, HarnessKind, HarnessSession, Message,
    NativeSessionId, SearchTerms, SessionFilter, SourceId, SyncedThreadEntry,
};
use crate::record::sqlite_store::{RecordMeta, SkippedCounts, SqliteStore};
use crate::record::sync::SyncError;
use crate::record::{SkipReason, SkippedRecord};

const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
struct StoreRowState {
    has_legacy_payload: bool,
    skipped: Option<String>,
}

struct EncryptedRecordSpec {
    id: RecordId,
    host: HostId,
    idx: RecordIdx,
    timestamp: u64,
    version: RecordVersion,
    payload: Vec<u8>,
}

async fn inspect_store_row(store: &SqliteStore, id: RecordId) -> StoreRowState {
    atuin_common::db::query_as(
        "SELECT p.record_id IS NOT NULL AS has_legacy_payload, s.skipped
         FROM store s
         LEFT JOIN legacy_store_payloads p ON p.record_id = s.id
         WHERE s.id = ?1",
    )
    .bind(id.0.as_bytes().as_slice())
    .fetch_one(store.sqlite().pool())
    .await
    .unwrap()
}

fn sample_session(name: &str) -> HarnessSession {
    HarnessSession {
        harness: HarnessKind::ClaudeCode,
        session: NativeSessionId::from(name.to_owned()),
    }
}

fn sample_message(session: &HarnessSession, index: i64, text: &str) -> Message {
    Message::builder()
        .id(RecordId(uuid_v7()))
        .session(session.clone())
        .source_id(SourceId::from(format!("source-{index}")))
        .timestamp(Timestamp::UNIX_EPOCH + SignedDuration::from_secs(index))
        .role(Role::User)
        .content(vec![Content::Text(text.to_owned())])
        .build()
}

fn build_encrypted_ai_record(
    spec: EncryptedRecordSpec,
    key: &paseto_v4::Key,
) -> Record<EncryptedData> {
    Record {
        id: spec.id,
        idx: spec.idx,
        host: Host::new(spec.host),
        timestamp: spec.timestamp,
        version: spec.version,
        tag: RecordTag::AiSession,
        data: DecryptedData(spec.payload),
    }
    .encrypt(key)
}

fn replace_msgpack_str(body: &[u8], from: &str, to: &str) -> Vec<u8> {
    let needle = rmp_serde::to_vec(from).unwrap();
    let replacement = rmp_serde::to_vec(to).unwrap();
    let at = body.windows(needle.len()).position(|window| window == needle.as_slice()).unwrap();
    let mut out = Vec::with_capacity(body.len() - needle.len() + replacement.len());
    out.extend_from_slice(&body[..at]);
    out.extend_from_slice(&replacement);
    out.extend_from_slice(&body[at + needle.len()..]);
    out
}

#[rstest]
#[tokio::test]
async fn sync_ai_session_encrypts_on_upload_and_decodes_on_download(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let store_a = memory_store().await;
    let db_a = AiSessionDatabase::from_store(&store_a).unwrap();
    let host_a = HostId(uuid_v7());
    let ai_store_a =
        AiSessionStore::builder().store(store_a.clone()).db(db_a).host_id(host_a).build();

    let session_handle = sample_session("sync-roundtrip");
    let msgs = [
        sample_message(&session_handle, 0, "first alpha prompt"),
        sample_message(&session_handle, 1, "second bravo prompt"),
        sample_message(&session_handle, 2, "third charlie prompt"),
    ];
    ai_store_a.push_all(msgs.to_vec()).await.unwrap();

    let empty_unskipped = StoreRowState {
        has_legacy_payload: false,
        skipped: None,
    };
    for msg in &msgs {
        assert_eq!(inspect_store_row(&store_a, msg.id).await, empty_unskipped);
    }

    let server_a = server.await;
    mount_remote_status(&server_a, &RecordStatus::new()).await;
    Mock::given(method("POST"))
        .and(path("/api/v0/record"))
        .respond_with(ResponseTemplate::new(200))
        .expect(2)
        .mount(&server_a)
        .await;

    let addr_a: url::Url = server_a.uri().parse().unwrap();
    let session_a = build_session(mock_client(&addr_a), store_a)
        .await
        .with_page_size(NonZeroU64::new(2).unwrap());
    let (uploaded, downloaded) = session_a.keyed(&key).sync().await.unwrap();
    assert_eq!(uploaded, 3);
    assert!(downloaded.is_empty());

    let posted = posted_records(&server_a).await;
    assert_eq!(posted.len(), 3);

    let mut ceks = HashSet::new();
    for (idx, (record, original)) in posted.iter().zip(&msgs).enumerate() {
        assert_eq!(record.id, original.id);
        assert_eq!(record.idx, idx as u64);
        assert_eq!(record.host.id, host_a);
        assert_eq!(record.tag, RecordTag::AiSession);
        assert!(record.data.raw.starts_with("v4.local."));
        assert!(!record.data.cek.is_empty());
        ceks.insert(record.data.cek.as_str());

        let decrypted = record.decrypt(&key).expect("posted record must decrypt under key");
        let AiSessionRecord::Message(decoded) =
            AiSessionRecord::deserialize(&decrypted.data.0, &record.version).unwrap();
        assert_eq!(decoded, *original);
    }
    assert_eq!(ceks.len(), 3, "each uploaded record must carry a fresh CEK");

    let server_b = MockServer::start().await;
    let series_a = RecordSeriesKey::new(host_a, RecordTag::AiSession);
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .and(query_param("host", series_a.host_id.to_string()))
        .and(query_param("tag", series_a.tag.as_str()))
        .respond_with(PagedSeriesResponder { records: posted })
        .mount(&server_b)
        .await;
    let remote_index = RecordStatus::from_points([(series_a, 2)]);
    mount_remote_status(&server_b, &remote_index).await;

    let store_b = memory_store().await;
    let addr_b: url::Url = server_b.uri().parse().unwrap();
    let session_b = build_session(mock_client(&addr_b), store_b.clone())
        .await
        .with_page_size(NonZeroU64::new(2).unwrap());

    let (uploaded_b, downloaded_b) = session_b.keyed(&key).sync().await.unwrap();
    assert_eq!(uploaded_b, 0);
    assert_eq!(downloaded_b, vec![msgs[0].id, msgs[1].id, msgs[2].id]);

    for msg in &msgs {
        assert_eq!(inspect_store_row(&store_b, msg.id).await, empty_unskipped);
    }

    let db_b = AiSessionDatabase::from_store_read_only(&store_b);
    let sessions = db_b.list_sessions(&SessionFilter::default()).await.unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].handle, session_handle);
    assert_eq!(sessions[0].message_count, 3);

    let hits: Vec<_> = db_b
        .search(SearchTerms::All(vec!["bravo".to_owned()]), &SessionFilter::default(), 0)
        .try_collect()
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session.handle, session_handle);

    let (second_uploaded, second_downloaded) = session_b.keyed(&key).sync().await.unwrap();
    assert_eq!(second_uploaded, 0);
    assert!(second_downloaded.is_empty());
}

#[rstest]
#[tokio::test]
async fn sync_reuploads_other_host_series_including_v1_and_duplicates(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let host_a = HostId(Uuid::from_u128(10));
    let host_c = HostId(Uuid::from_u128(20));
    let series_a = RecordSeriesKey::new(host_a, RecordTag::AiSession);
    let series_c = RecordSeriesKey::new(host_c, RecordTag::AiSession);

    let session_handle = sample_session("reupload-multi-host");
    let msg_v1 = sample_message(&session_handle, 1, "uncompressed v1 payload");
    let msg_v2 = sample_message(&session_handle, 2, "compressed v2 payload");
    let mut msg_dup = msg_v1.clone();
    msg_dup.id = RecordId(uuid_v7());

    const TS_A_V1: u64 = 1_700_000_000_000_000_001;
    const TS_A_V2: u64 = 1_700_000_000_000_000_002;
    const TS_C_DUP: u64 = 1_700_000_000_000_000_003;

    let rec_a_v1 = build_encrypted_ai_record(
        EncryptedRecordSpec {
            id: msg_v1.id,
            host: host_a,
            idx: 0,
            timestamp: TS_A_V1,
            version: RecordVersion::V1,
            payload: AiSessionRecord::Message(msg_v1.clone())
                .serialize_for_version(&RecordVersion::V1),
        },
        &key,
    );
    let rec_a_v2 = build_encrypted_ai_record(
        EncryptedRecordSpec {
            id: msg_v2.id,
            host: host_a,
            idx: 1,
            timestamp: TS_A_V2,
            version: RecordVersion::V2,
            payload: AiSessionRecord::Message(msg_v2.clone())
                .serialize_for_version(&RecordVersion::V2),
        },
        &key,
    );
    let rec_c_dup = build_encrypted_ai_record(
        EncryptedRecordSpec {
            id: msg_dup.id,
            host: host_c,
            idx: 0,
            timestamp: TS_C_DUP,
            version: RecordVersion::V2,
            payload: AiSessionRecord::Message(msg_dup.clone())
                .serialize_for_version(&RecordVersion::V2),
        },
        &key,
    );

    let download_server = server.await;
    mount_series_records(&download_server, &series_a, &[rec_a_v1, rec_a_v2]).await;
    mount_series_records(&download_server, &series_c, &[rec_c_dup]).await;

    let store_b = memory_store().await;
    let download_addr: url::Url = download_server.uri().parse().unwrap();
    let download_session = build_session(mock_client(&download_addr), store_b.clone()).await;

    let downloaded_a =
        download_session.keyed(&key).sync_download(&series_a, 1).await.unwrap().downloaded;
    let downloaded_c =
        download_session.keyed(&key).sync_download(&series_c, 0).await.unwrap().downloaded;
    assert_eq!(downloaded_a, vec![msg_v1.id, msg_v2.id]);
    assert_eq!(downloaded_c, vec![msg_dup.id]);

    let dup_content_ref: Option<i64> = atuin_common::db::query_scalar(
        "SELECT content_ref FROM thread_messages WHERE record_id = ?1",
    )
    .bind(msg_dup.id.0.as_bytes().as_slice())
    .fetch_one(store_b.sqlite().pool())
    .await
    .unwrap();
    assert!(dup_content_ref.is_some(), "duplicate message row must reference canonical row");

    let upload_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/record"))
        .respond_with(ResponseTemplate::new(200))
        .expect(2)
        .mount(&upload_server)
        .await;

    let upload_addr: url::Url = upload_server.uri().parse().unwrap();
    let upload_session = build_session(mock_client(&upload_addr), store_b).await;
    assert_eq!(upload_session.keyed(&key).sync_upload(&series_a, 1, None).await.unwrap(), 2);
    assert_eq!(upload_session.keyed(&key).sync_upload(&series_c, 0, None).await.unwrap(), 1);

    let posted = posted_records(&upload_server).await;
    assert_eq!(posted.len(), 3);

    assert_eq!(posted[0].id, msg_v1.id);
    assert_eq!(posted[0].idx, 0);
    assert_eq!(posted[0].host.id, host_a);
    assert_eq!(posted[0].timestamp, TS_A_V1);
    assert_eq!(posted[0].version, RecordVersion::V1);
    assert_eq!(posted[0].tag, RecordTag::AiSession);
    let raw_v1 = posted[0].decrypt_data(&key).unwrap().0;
    assert_eq!(raw_v1[0], 0);
    assert_ne!(&raw_v1[1..5], &ZSTD_MAGIC);
    let AiSessionRecord::Message(decoded_v1) =
        AiSessionRecord::deserialize(&raw_v1, &RecordVersion::V1).unwrap();
    assert_eq!(decoded_v1, msg_v1);

    assert_eq!(posted[1].id, msg_v2.id);
    assert_eq!(posted[1].idx, 1);
    assert_eq!(posted[1].host.id, host_a);
    assert_eq!(posted[1].timestamp, TS_A_V2);
    assert_eq!(posted[1].version, RecordVersion::V2);
    assert_eq!(posted[1].tag, RecordTag::AiSession);
    let raw_v2 = posted[1].decrypt_data(&key).unwrap().0;
    assert_eq!(raw_v2[0], 0);
    assert_eq!(&raw_v2[1..5], &ZSTD_MAGIC);
    let AiSessionRecord::Message(decoded_v2) =
        AiSessionRecord::deserialize(&raw_v2, &RecordVersion::V2).unwrap();
    assert_eq!(decoded_v2, msg_v2);

    assert_eq!(posted[2].id, msg_dup.id);
    assert_eq!(posted[2].idx, 0);
    assert_eq!(posted[2].host.id, host_c);
    assert_eq!(posted[2].timestamp, TS_C_DUP);
    assert_eq!(posted[2].version, RecordVersion::V2);
    assert_eq!(posted[2].tag, RecordTag::AiSession);
    let raw_dup = posted[2].decrypt_data(&key).unwrap().0;
    assert_eq!(raw_dup[0], 0);
    assert_eq!(&raw_dup[1..5], &ZSTD_MAGIC);
    let AiSessionRecord::Message(decoded_dup) =
        AiSessionRecord::deserialize(&raw_dup, &RecordVersion::V2).unwrap();
    assert_eq!(decoded_dup, msg_dup);
}

#[rstest]
#[tokio::test]
async fn sync_download_ai_session_classifies_mixed_page(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let other_key = paseto_v4::Key::from([9u8; 32]);
    let host = HostId(uuid_v7());
    let series = RecordSeriesKey::new(host, RecordTag::AiSession);
    let session_handle = sample_session("mixed-page");

    let valid_msg = sample_message(&session_handle, 0, "valid v2 message");
    let valid_id = valid_msg.id;
    let valid_rec = build_encrypted_ai_record(
        EncryptedRecordSpec {
            id: valid_id,
            host,
            idx: 0,
            timestamp: 100,
            version: RecordVersion::V2,
            payload: AiSessionRecord::Message(valid_msg).serialize_for_version(&RecordVersion::V2),
        },
        &key,
    );

    let wrong_key_msg = sample_message(&session_handle, 1, "wrong key");
    let wrong_key_rec = build_encrypted_ai_record(
        EncryptedRecordSpec {
            id: wrong_key_msg.id,
            host,
            idx: 1,
            timestamp: 101,
            version: RecordVersion::V2,
            payload: AiSessionRecord::Message(wrong_key_msg)
                .serialize_for_version(&RecordVersion::V2),
        },
        &other_key,
    );

    let corrupt_msg = sample_message(&session_handle, 2, "corrupt");
    let mut corrupt_rec = build_encrypted_ai_record(
        EncryptedRecordSpec {
            id: corrupt_msg.id,
            host,
            idx: 2,
            timestamp: 102,
            version: RecordVersion::V2,
            payload: AiSessionRecord::Message(corrupt_msg)
                .serialize_for_version(&RecordVersion::V2),
        },
        &key,
    );
    let mut raw_bytes = corrupt_rec.data.raw.into_bytes();
    tamper_paseto_token(&mut raw_bytes);
    corrupt_rec.data.raw = String::from_utf8(raw_bytes).expect("token remains ASCII");

    let v7_msg = sample_message(&session_handle, 3, "future v7");
    let v7_rec = build_encrypted_ai_record(
        EncryptedRecordSpec {
            id: v7_msg.id,
            host,
            idx: 3,
            timestamp: 103,
            version: RecordVersion::Other("v7".to_owned()),
            payload: AiSessionRecord::Message(v7_msg).serialize(),
        },
        &key,
    );

    let mut unknown_harness_msg = sample_message(&session_handle, 4, "future harness");
    unknown_harness_msg.session.harness = HarnessKind::Amp;
    let harness_body = replace_msgpack_str(
        &rmp_serde::to_vec(&unknown_harness_msg).unwrap(),
        "Amp",
        "FutureAgent",
    );
    let mut unknown_harness_payload = vec![0];
    unknown_harness_payload.extend(zstd::bulk::compress(&harness_body, 3).unwrap());
    let unknown_harness_rec = build_encrypted_ai_record(
        EncryptedRecordSpec {
            id: unknown_harness_msg.id,
            host,
            idx: 4,
            timestamp: 104,
            version: RecordVersion::V5,
            payload: unknown_harness_payload,
        },
        &key,
    );

    let mut unknown_block_msg = sample_message(&session_handle, 5, "future block");
    unknown_block_msg.content.push(Content::Unknown(UnknownBlock {
        kind: "FutureBlock".to_owned(),
        value: Some(serde_json::json!(["x"])),
    }));
    let unknown_block_rec = build_encrypted_ai_record(
        EncryptedRecordSpec {
            id: unknown_block_msg.id,
            host,
            idx: 5,
            timestamp: 105,
            version: RecordVersion::V6,
            payload: AiSessionRecord::Message(unknown_block_msg)
                .serialize_for_version(&RecordVersion::V6),
        },
        &key,
    );

    let retired_v0_rec = build_encrypted_ai_record(
        EncryptedRecordSpec {
            id: RecordId(uuid_v7()),
            host,
            idx: 6,
            timestamp: 106,
            version: RecordVersion::V0,
            payload: vec![0, 1, 2],
        },
        &key,
    );

    let mut blob_msg = sample_message(&session_handle, 7, "api request blob");
    blob_msg.source_id = SourceId::from("syn-00000000000000b1".to_owned());
    blob_msg.parent_source_id = None;
    blob_msg.role = Role::User;
    let blob_rec = build_encrypted_ai_record(
        EncryptedRecordSpec {
            id: blob_msg.id,
            host,
            idx: 7,
            timestamp: 107,
            version: RecordVersion::V2,
            payload: AiSessionRecord::Message(blob_msg).serialize_for_version(&RecordVersion::V2),
        },
        &key,
    );

    let page = vec![
        valid_rec,
        wrong_key_rec,
        corrupt_rec,
        v7_rec,
        unknown_harness_rec,
        unknown_block_rec,
        retired_v0_rec,
        blob_rec,
    ];

    let server = server.await;
    mount_series_records(&server, &series, &page).await;

    let store = memory_store().await;
    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), store.clone()).await;

    let returned = session.keyed(&key).sync_download(&series, 7).await.unwrap().downloaded;
    assert_eq!(returned, vec![valid_id]);
    assert_eq!(store.first_gap(&series, 0).await.unwrap(), 8);
    assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts {
        wrong_key: 1,
        corrupt: 1,
        unknown_version: 3,
    });

    let db = AiSessionDatabase::from_store_read_only(&store);
    let sessions = db.list_sessions(&SessionFilter::default()).await.unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].handle, session_handle);
    assert_eq!(sessions[0].message_count, 1);

    let stored_msgs: Vec<_> = db.messages(&session_handle).try_collect().await.unwrap();
    assert_eq!(stored_msgs.len(), 1);
    assert_eq!(stored_msgs[0].id, valid_id);

    let second = session.keyed(&key).sync_download(&series, 7).await.unwrap().downloaded;
    assert!(second.is_empty());
}

#[rstest]
#[tokio::test]
async fn sync_blocks_upload_when_all_remote_ai_session_records_are_wrong_key(
    #[future] server: MockServer,
) {
    let key_a = paseto_v4::Key::from([1u8; 32]);
    let key_b = paseto_v4::Key::from([2u8; 32]);
    let host_a = HostId(Uuid::from_u128(1));
    let host_b = HostId(Uuid::from_u128(2));
    let series_a = RecordSeriesKey::new(host_a, RecordTag::AiSession);

    let remote_session = sample_session("remote-only");
    let remote_msg_0 = sample_message(&remote_session, 0, "remote message 0");
    let remote_msg_1 = sample_message(&remote_session, 1, "remote message 1");
    let remote_id_0 = remote_msg_0.id;
    let remote_id_1 = remote_msg_1.id;
    let remote_records = vec![
        build_encrypted_ai_record(
            EncryptedRecordSpec {
                id: remote_id_0,
                host: host_a,
                idx: 0,
                timestamp: 200,
                version: RecordVersion::V2,
                payload: AiSessionRecord::Message(remote_msg_0)
                    .serialize_for_version(&RecordVersion::V2),
            },
            &key_a,
        ),
        build_encrypted_ai_record(
            EncryptedRecordSpec {
                id: remote_id_1,
                host: host_a,
                idx: 1,
                timestamp: 201,
                version: RecordVersion::V2,
                payload: AiSessionRecord::Message(remote_msg_1)
                    .serialize_for_version(&RecordVersion::V2),
            },
            &key_a,
        ),
    ];
    let server = server.await;
    mount_series_records(&server, &series_a, &remote_records).await;
    let remote_index = RecordStatus::from_points([(series_a, 1)]);
    mount_remote_status(&server, &remote_index).await;

    let store = memory_store().await;
    let db = AiSessionDatabase::from_store(&store).unwrap();
    let ai_store =
        AiSessionStore::builder().store(store.clone()).db(db.clone()).host_id(host_b).build();
    let local_session = sample_session("local-only");
    let local_msg = sample_message(&local_session, 0, "local message");
    ai_store.push(local_msg.clone()).await.unwrap();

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
        assert_eq!(db.list_sessions(&SessionFilter::default()).await.unwrap().len(), 1);

        let second = session.keyed(&key_b).sync().await;
        assert!(matches!(second, Err(SyncError::WrongKey)), "expected WrongKey, got {second:?}");
    }

    Mock::given(method("POST"))
        .and(path("/api/v0/record"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let (uploaded, downloaded) = session.keyed(&key_a).sync().await.unwrap();
    assert_eq!(uploaded, 1);
    assert_eq!(downloaded, vec![remote_id_0, remote_id_1]);
    assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts::default());
    assert_eq!(db.list_sessions(&SessionFilter::default()).await.unwrap().len(), 2);

    let posted = posted_records(&server).await;
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].id, local_msg.id);
    assert_eq!(posted[0].host.id, host_b);
}

#[rstest]
#[tokio::test]
async fn sync_upload_ai_session_omits_log_only_and_skipped_and_refuses_pending(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let host = HostId(uuid_v7());
    let series = RecordSeriesKey::new(host, RecordTag::AiSession);
    let store = memory_store().await;
    let db = AiSessionDatabase::from_store(&store).unwrap();
    let ai_store =
        AiSessionStore::builder().store(store.clone()).db(db.clone()).host_id(host).build();

    let session_handle = sample_session("mixed-upload");
    let msg_0 = sample_message(&session_handle, 0, "decoded message at idx 0");
    ai_store.push(msg_0.clone()).await.unwrap();

    db.apply_synced_page(vec![
        SyncedThreadEntry::Skipped(SkippedRecord {
            id: RecordId(uuid_v7()),
            idx: 1,
            host,
            tag: RecordTag::AiSession,
            timestamp: 301,
            version: RecordVersion::V2,
            reason: SkipReason::WrongKey,
        }),
        SyncedThreadEntry::LogOnly(RecordMeta {
            id: RecordId(uuid_v7()),
            idx: 2,
            host,
            tag: RecordTag::AiSession,
            timestamp: 302,
            version: RecordVersion::V0,
        }),
        SyncedThreadEntry::Skipped(SkippedRecord {
            id: RecordId(uuid_v7()),
            idx: 3,
            host,
            tag: RecordTag::AiSession,
            timestamp: 303,
            version: RecordVersion::V2,
            reason: SkipReason::Corrupt,
        }),
    ])
    .await
    .unwrap();

    let legacy_msg = sample_message(&session_handle, 4, "pending legacy message at idx 4");
    let legacy_rec = build_encrypted_ai_record(
        EncryptedRecordSpec {
            id: legacy_msg.id,
            host,
            idx: 4,
            timestamp: 304,
            version: RecordVersion::V2,
            payload: AiSessionRecord::Message(legacy_msg).serialize_for_version(&RecordVersion::V2),
        },
        &key,
    );
    store.push_legacy_record(&legacy_rec).await.unwrap();

    let server = server.await;
    Mock::given(method("POST"))
        .and(path("/api/v0/record"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let addr: url::Url = server.uri().parse().unwrap();
    let session =
        build_session(mock_client(&addr), store).await.with_page_size(NonZeroU64::new(2).unwrap());

    let err = session.keyed(&key).sync_upload(&series, 4, None).await.unwrap_err();
    assert!(err.to_string().contains("isn't migrated yet"), "unexpected error: {err}");

    let posted = posted_records(&server).await;
    assert_eq!(posted.len(), 1);

    assert_eq!(posted[0].id, msg_0.id);
    assert_eq!(posted[0].idx, 0);
    let decrypted_0 = posted[0].decrypt_data(&key).unwrap().0;
    let AiSessionRecord::Message(decoded_0) =
        AiSessionRecord::deserialize(&decrypted_0, &posted[0].version).unwrap();
    assert_eq!(decoded_0, msg_0);
}
