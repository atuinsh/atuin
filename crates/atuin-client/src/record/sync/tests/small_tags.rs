use std::collections::{HashMap, HashSet};
use std::num::NonZeroU64;

use atuin_common::encryption::paseto_v4;
use atuin_common::utils::uuid_v7;
use atuin_domain::record::{
    DecryptedData, EncryptedData, Host, HostId, Record, RecordId, RecordSeriesKey, RecordStatus,
    RecordTag, RecordVersion,
};
use pretty_assertions::assert_eq;
use rstest::rstest;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{
    PagedSeriesResponder, build_session, key, memory_store, mock_client, mount_remote_status,
    mount_series_records, posted_records, server, tamper_paseto_token,
};
use crate::dotfiles::{Alias, AliasRecord, AliasStore, Var, VarRecord, VarStore};
use crate::kv::{KvEntry, KvRecord, KvStore};
use crate::record::sqlite_store::{SkippedCounts, SqliteStore};
use crate::record::{SkipReason, SkippedRecord};
use crate::scripts::{Script, ScriptRecord, ScriptStore};

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
struct StoreRowState {
    has_legacy_payload: bool,
    skipped: Option<String>,
}

async fn assert_all_small_tag_rows_decoded(store: &SqliteStore, expected_count: usize) {
    let rows: Vec<StoreRowState> = atuin_common::db::query_as(
        "select p.record_id is not null as has_legacy_payload, s.skipped
         from store s
         left join legacy_store_payloads p on p.record_id = s.id
         where s.tag in (
             select id from record_tags
             where tag in ('kv', 'script', 'config-shell-alias', 'dotfiles-var')
         )",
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

struct EncryptedRecordSpec {
    host: HostId,
    tag: RecordTag,
    version: RecordVersion,
    idx: u64,
    timestamp: u64,
    payload: DecryptedData,
}

fn encrypted_record(spec: EncryptedRecordSpec, key: &paseto_v4::Key) -> Record<EncryptedData> {
    Record::builder()
        .host(Host::new(spec.host))
        .version(spec.version)
        .tag(spec.tag)
        .idx(spec.idx)
        .timestamp(spec.timestamp)
        .data(spec.payload)
        .build()
        .encrypt(key)
}

#[rstest]
#[tokio::test]
async fn sync_round_trips_kv_scripts_and_dotfiles(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let host_a = HostId(uuid_v7());
    let store_a = memory_store().await;

    // Seed decoded rows on Machine A by migrating legacy records: a V0 KV row at idx 0 and
    // the Alias and Var records, which Atuin no longer writes locally. Then append fresh V1
    // KV and Script records directly through the unencrypted stores.
    let v0_kv_record = KvRecord {
        namespace: "legacy".to_owned(),
        key: "old_key".to_owned(),
        value: Some("old_val".to_owned()),
    };
    let v0_kv_wire = v0_kv_record.serialize_for_version(&RecordVersion::V0).unwrap();
    let legacy_v0 = encrypted_record(
        EncryptedRecordSpec {
            host: host_a,
            tag: RecordTag::Kv,
            version: RecordVersion::V0,
            idx: 0,
            timestamp: 1_700_000_000_000_000_000,
            payload: v0_kv_wire.clone(),
        },
        &key,
    );
    let v0_kv_id = legacy_v0.id;
    store_a.push_legacy_record(&legacy_v0).await.unwrap();

    let dotfiles_payloads = [
        (
            RecordTag::ConfigShellAlias,
            AliasRecord::Create(Alias {
                name: "k".to_owned(),
                value: "kubectl".to_owned(),
            }),
        ),
        (
            RecordTag::ConfigShellAlias,
            AliasRecord::Create(Alias {
                name: "gp".to_owned(),
                value: "git push".to_owned(),
            }),
        ),
        (RecordTag::ConfigShellAlias, AliasRecord::Delete("gp".to_owned())),
    ]
    .into_iter()
    .map(|(tag, record)| (tag, record.serialize().unwrap()))
    .chain(
        [
            VarRecord::Create(Var {
                name: "EDITOR".to_owned(),
                value: "vim".to_owned(),
                export: true,
            }),
            VarRecord::Create(Var {
                name: "LOCAL".to_owned(),
                value: "yes".to_owned(),
                export: false,
            }),
            VarRecord::Delete("LOCAL".to_owned()),
        ]
        .into_iter()
        .map(|record| (RecordTag::DotfilesVar, record.serialize().unwrap())),
    );
    for (position, (tag, payload)) in (0..).zip(dotfiles_payloads) {
        let legacy = encrypted_record(
            EncryptedRecordSpec {
                host: host_a,
                tag,
                version: RecordVersion::V0,
                idx: position % 3,
                timestamp: 1_700_000_000_000_000_001 + position,
                payload,
            },
            &key,
        );
        store_a.push_legacy_record(&legacy).await.unwrap();
    }
    store_a.migrate_legacy_small_tags(&key, None).await.unwrap();

    let kv_a = KvStore::new(store_a.clone(), host_a);
    let scripts_a = ScriptStore::new(store_a.clone(), host_a);

    kv_a.set("app", "theme", "dark").await.unwrap();
    kv_a.set("app", "temp", "ephemeral").await.unwrap();
    kv_a.delete("app", &["temp".to_owned()]).await.unwrap();

    let script_1 = Script::builder()
        .name("deploy".to_owned())
        .description("v1".to_owned())
        .shebang("#!/bin/sh".to_owned())
        .tags(vec!["ops".to_owned()])
        .script("echo v1".to_owned())
        .build();
    let mut script_1_updated = script_1.clone();
    script_1_updated.name = "release".to_owned();
    script_1_updated.description = "v2".to_owned();
    script_1_updated.tags = vec!["ci".to_owned(), "ops".to_owned()];
    script_1_updated.script = "echo v2".to_owned();
    let script_2 =
        Script::builder().name("cleanup".to_owned()).script("rm -rf /tmp/x".to_owned()).build();

    scripts_a.create(script_1).await.unwrap();
    scripts_a.update(script_1_updated.clone()).await.unwrap();
    scripts_a.create(script_2.clone()).await.unwrap();
    scripts_a.delete(script_2.id).await.unwrap();

    // 4 KV + 4 Script + 3 Alias + 3 Var = 14 records total, all stored unencrypted.
    const TOTAL_RECORDS: usize = 14;
    assert_all_small_tag_rows_decoded(&store_a, TOTAL_RECORDS).await;

    let expected_kv = vec![
        KvEntry {
            namespace: "app".to_owned(),
            key: "theme".to_owned(),
            value: "dark".to_owned(),
        },
        KvEntry {
            namespace: "legacy".to_owned(),
            key: "old_key".to_owned(),
            value: "old_val".to_owned(),
        },
    ];
    let expected_scripts = vec![script_1_updated];
    let expected_script_ops = scripts_a.scripts().await.unwrap();
    let expected_aliases = vec![Alias {
        name: "k".to_owned(),
        value: "kubectl".to_owned(),
    }];
    let expected_vars = vec![Var {
        name: "EDITOR".to_owned(),
        value: "vim".to_owned(),
        export: true,
    }];

    // Machine A syncs up (encrypts on demand with fresh CEKs, page_size = 2).
    let server_a = server.await;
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
    let (uploaded_a, downloaded_a) = session_a.keyed(&key).sync().await.unwrap();
    assert_eq!(uploaded_a, TOTAL_RECORDS as u64);
    assert!(downloaded_a.is_empty());

    let posted_a = posted_records(&server_a).await;
    assert_eq!(posted_a.len(), TOTAL_RECORDS);

    let mut ceks_a = HashSet::new();
    let mut by_series: HashMap<RecordSeriesKey, Vec<Record<EncryptedData>>> = HashMap::new();
    for record in &posted_a {
        assert!(record.data.raw.starts_with("v4.local."));
        assert!(!record.data.cek.is_empty());
        ceks_a.insert(record.data.cek.clone());
        let decrypted = record.decrypt_data(&key).expect("uploaded record decrypts under key");
        if record.id == v0_kv_id {
            assert_eq!(record.version, RecordVersion::V0);
            assert_eq!(decrypted, v0_kv_wire);
        }
        by_series.entry(record.series_key()).or_default().push(record.clone());
    }
    assert_eq!(ceks_a.len(), TOTAL_RECORDS, "every uploaded record must get a fresh CEK");

    // Machine B syncs down from Server B serving Machine A's posted records.
    let server_b = MockServer::start().await;
    let mut remote_status_b = RecordStatus::new();
    for (series, mut records) in by_series {
        records.sort_by_key(|r| r.idx);
        let max_idx = records.last().unwrap().idx;
        remote_status_b.set_raw(series.clone(), max_idx);
        Mock::given(method("GET"))
            .and(path("/api/v0/record/next"))
            .and(query_param("host", series.host_id.to_string()))
            .and(query_param("tag", series.tag.as_str()))
            .respond_with(PagedSeriesResponder { records })
            .mount(&server_b)
            .await;
    }
    mount_remote_status(&server_b, &remote_status_b).await;

    let store_b = memory_store().await;
    let host_b = HostId(uuid_v7());
    let addr_b: url::Url = server_b.uri().parse().unwrap();
    let session_b = build_session(mock_client(&addr_b), store_b.clone())
        .await
        .with_page_size(NonZeroU64::new(2).unwrap());

    let (uploaded_b, downloaded_b) = session_b.keyed(&key).sync().await.unwrap();
    assert_eq!(uploaded_b, 0);
    assert_eq!(downloaded_b.len(), TOTAL_RECORDS);
    assert_all_small_tag_rows_decoded(&store_b, TOTAL_RECORDS).await;

    // Machine B immediately reads KV, Scripts, Aliases, and Vars with zero rebuild step.
    let kv_b = KvStore::new(store_b.clone(), host_b);
    let scripts_b = ScriptStore::new(store_b.clone(), host_b);
    let aliases_b = AliasStore::new(store_b.clone());
    let vars_b = VarStore::new(store_b.clone());

    assert_eq!(kv_b.list(None).await.unwrap(), expected_kv);
    assert_eq!(kv_b.get("app", "temp").await.unwrap(), None);
    assert_eq!(scripts_b.list().await.unwrap(), expected_scripts);
    assert_eq!(scripts_b.scripts().await.unwrap(), expected_script_ops);
    assert_eq!(aliases_b.aliases().await.unwrap(), expected_aliases);
    assert_eq!(vars_b.vars().await.unwrap(), expected_vars);

    let (second_up, second_down) = session_b.keyed(&key).sync().await.unwrap();
    assert_eq!(second_up, 0);
    assert!(second_down.is_empty());

    // Machine B re-uploads host_a's downloaded series (including Kv V0) to a fresh Server C.
    let server_c = MockServer::start().await;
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
    let (reuploaded, downloaded_c) = session_c.keyed(&key).sync().await.unwrap();
    assert_eq!(reuploaded, TOTAL_RECORDS as u64);
    assert!(downloaded_c.is_empty());

    let posted_c = posted_records(&server_c).await;
    assert_eq!(posted_c.len(), TOTAL_RECORDS);

    let orig_by_id: HashMap<RecordId, Record<EncryptedData>> =
        posted_a.into_iter().map(|record| (record.id, record)).collect();
    let mut ceks_c = HashSet::new();
    for record_c in posted_c {
        let orig = orig_by_id.get(&record_c.id).expect("re-uploaded id matches original");
        assert_eq!(record_c.idx, orig.idx);
        assert_eq!(record_c.host.id, orig.host.id);
        assert_eq!(record_c.timestamp, orig.timestamp);
        assert_eq!(record_c.version, orig.version);
        assert_eq!(record_c.tag, orig.tag);
        assert!(
            !ceks_a.contains(&record_c.data.cek),
            "re-upload must mint fresh CEKs rather than reusing old ciphertexts"
        );
        ceks_c.insert(record_c.data.cek.clone());

        let orig_plain = orig.decrypt_data(&key).unwrap();
        let reup_plain = record_c.decrypt_data(&key).unwrap();
        assert_eq!(reup_plain, orig_plain);

        match record_c.tag {
            RecordTag::Kv => {
                assert_eq!(
                    KvRecord::deserialize(&reup_plain, &record_c.version).unwrap(),
                    KvRecord::deserialize(&orig_plain, &orig.version).unwrap()
                );
            }
            RecordTag::Script => {
                assert_eq!(
                    ScriptRecord::deserialize(&reup_plain, &record_c.version).unwrap(),
                    ScriptRecord::deserialize(&orig_plain, &orig.version).unwrap()
                );
            }
            RecordTag::ConfigShellAlias => {
                assert_eq!(
                    AliasRecord::deserialize(&reup_plain, &record_c.version).unwrap(),
                    AliasRecord::deserialize(&orig_plain, &orig.version).unwrap()
                );
            }
            RecordTag::DotfilesVar => {
                assert_eq!(
                    VarRecord::deserialize(&reup_plain, &record_c.version).unwrap(),
                    VarRecord::deserialize(&orig_plain, &orig.version).unwrap()
                );
            }
            other => panic!("unexpected tag {other:?}"),
        }
    }
    assert_eq!(ceks_c.len(), TOTAL_RECORDS);
}

#[rstest]
#[tokio::test]
async fn sync_download_kv_and_scripts_classifies_mixed_pages(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let other_key = paseto_v4::Key::from([9u8; 32]);
    let host = HostId(uuid_v7());
    let kv_series = RecordSeriesKey::new(host, RecordTag::Kv);
    let script_series = RecordSeriesKey::new(host, RecordTag::Script);

    let kv_valid = encrypted_record(
        EncryptedRecordSpec {
            host,
            tag: RecordTag::Kv,
            version: RecordVersion::V1,
            idx: 0,
            timestamp: 100,
            payload: KvRecord {
                namespace: "app".to_owned(),
                key: "theme".to_owned(),
                value: Some("dark".to_owned()),
            }
            .serialize()
            .unwrap(),
        },
        &key,
    );
    let kv_wrong_key = encrypted_record(
        EncryptedRecordSpec {
            host,
            tag: RecordTag::Kv,
            version: RecordVersion::V1,
            idx: 1,
            timestamp: 101,
            payload: KvRecord {
                namespace: "app".to_owned(),
                key: "wrong".to_owned(),
                value: Some("secret".to_owned()),
            }
            .serialize()
            .unwrap(),
        },
        &other_key,
    );
    let kv_unknown_ver = encrypted_record(
        EncryptedRecordSpec {
            host,
            tag: RecordTag::Kv,
            version: RecordVersion::V2,
            idx: 2,
            timestamp: 102,
            payload: DecryptedData(b"future kv v2".to_vec()),
        },
        &key,
    );
    let mut kv_tampered = encrypted_record(
        EncryptedRecordSpec {
            host,
            tag: RecordTag::Kv,
            version: RecordVersion::V1,
            idx: 3,
            timestamp: 103,
            payload: KvRecord {
                namespace: "app".to_owned(),
                key: "tampered".to_owned(),
                value: Some("bad".to_owned()),
            }
            .serialize()
            .unwrap(),
        },
        &key,
    );
    let mut raw_bytes = kv_tampered.data.raw.into_bytes();
    tamper_paseto_token(&mut raw_bytes);
    kv_tampered.data.raw = String::from_utf8(raw_bytes).expect("token remains ASCII");

    let valid_script = Script::builder().name("ok".to_owned()).script("echo ok".to_owned()).build();
    let script_valid = encrypted_record(
        EncryptedRecordSpec {
            host,
            tag: RecordTag::Script,
            version: RecordVersion::V0,
            idx: 0,
            timestamp: 200,
            payload: ScriptRecord::Create(valid_script.clone()).serialize().unwrap(),
        },
        &key,
    );
    let corrupt_inner_script: Vec<u8> = vec![
        0x96, 0xd9, 36, b'0', b'1', b'9', b'5', b'c', b'8', b'2', b'5', b'-', b'a', b'3', b'5',
        b'f', b'-', b'7', b'9', b'8', b'2', b'-', b'b', b'd', b'b', b'0', b'-', b'1', b'6', b'1',
        b'6', b'8', b'8', b'8', b'1', b'c', b'b', b'c', b'6', 0xa0, 0xa0, 0xa0, 0xdd, 0xff, 0xff,
        0xff, 0xff,
    ];
    let mut corrupt_script_payload = Vec::new();
    rmp::encode::write_u8(&mut corrupt_script_payload, 0).unwrap();
    rmp::encode::write_bin(&mut corrupt_script_payload, &corrupt_inner_script).unwrap();
    let script_corrupt = encrypted_record(
        EncryptedRecordSpec {
            host,
            tag: RecordTag::Script,
            version: RecordVersion::V0,
            idx: 1,
            timestamp: 201,
            payload: DecryptedData(corrupt_script_payload),
        },
        &key,
    );
    let script_wrong_key = encrypted_record(
        EncryptedRecordSpec {
            host,
            tag: RecordTag::Script,
            version: RecordVersion::V0,
            idx: 2,
            timestamp: 202,
            payload: ScriptRecord::Delete(uuid_v7()).serialize().unwrap(),
        },
        &other_key,
    );
    let script_unknown_ver = encrypted_record(
        EncryptedRecordSpec {
            host,
            tag: RecordTag::Script,
            version: RecordVersion::V1,
            idx: 3,
            timestamp: 203,
            payload: DecryptedData(b"future script v1".to_vec()),
        },
        &key,
    );

    let kv_valid_id = kv_valid.id;
    let script_valid_id = script_valid.id;

    let server = server.await;
    mount_series_records(&server, &kv_series, &[
        kv_valid,
        kv_wrong_key,
        kv_unknown_ver,
        kv_tampered,
    ])
    .await;
    mount_series_records(&server, &script_series, &[
        script_valid,
        script_corrupt,
        script_wrong_key,
        script_unknown_ver,
    ])
    .await;

    let store = memory_store().await;
    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), store.clone()).await;

    let kv_returned = session.keyed(&key).sync_download(&kv_series, 3).await.unwrap().downloaded;
    let script_returned =
        session.keyed(&key).sync_download(&script_series, 3).await.unwrap().downloaded;

    assert_eq!(kv_returned, vec![kv_valid_id]);
    assert_eq!(script_returned, vec![script_valid_id]);
    assert_eq!(store.first_gap(&kv_series, 0).await.unwrap(), 4);
    assert_eq!(store.first_gap(&script_series, 0).await.unwrap(), 4);
    assert_eq!(store.skipped_counts().await.unwrap(), SkippedCounts {
        wrong_key: 2,
        corrupt: 2,
        unknown_version: 2,
    });

    let kv_store = KvStore::new(store.clone(), host);
    let script_store = ScriptStore::new(store.clone(), host);
    assert_eq!(kv_store.list(None).await.unwrap(), vec![KvEntry {
        namespace: "app".to_owned(),
        key: "theme".to_owned(),
        value: "dark".to_owned(),
    }]);
    assert_eq!(kv_store.skipped_count().await.unwrap(), 3);
    assert_eq!(script_store.list().await.unwrap(), vec![valid_script]);

    // Re-downloading returns empty once all slots are filled.
    assert!(session.keyed(&key).sync_download(&kv_series, 3).await.unwrap().downloaded.is_empty());
    assert!(
        session.keyed(&key).sync_download(&script_series, 3).await.unwrap().downloaded.is_empty()
    );
}

#[rstest]
#[tokio::test]
async fn sync_upload_small_tags_omits_skipped_and_refuses_pending(
    key: paseto_v4::Key,
    #[future] server: MockServer,
) {
    let host = HostId(uuid_v7());
    let series = RecordSeriesKey::new(host, RecordTag::Kv);
    let store = memory_store().await;
    let kv_store = KvStore::new(store.clone(), host);

    // idx 0: decoded KV row.
    kv_store.set("ns", "k0", "v0").await.unwrap();

    // idx 1, 2, 3: skipped rows so page_size=2 hits a page with zero uploadable rows.
    let skipped_rows = [
        SkippedRecord {
            id: RecordId(uuid_v7()),
            idx: 1,
            host,
            tag: RecordTag::Kv,
            timestamp: 101,
            version: RecordVersion::V1,
            reason: SkipReason::WrongKey,
        },
        SkippedRecord {
            id: RecordId(uuid_v7()),
            idx: 2,
            host,
            tag: RecordTag::Kv,
            timestamp: 102,
            version: RecordVersion::V1,
            reason: SkipReason::Corrupt,
        },
        SkippedRecord {
            id: RecordId(uuid_v7()),
            idx: 3,
            host,
            tag: RecordTag::Kv,
            timestamp: 103,
            version: RecordVersion::V2,
            reason: SkipReason::UnknownVersion,
        },
    ];
    store.push_skipped(&skipped_rows).await.unwrap();

    // idx 4: legacy encrypted KV row that isn't migrated yet.
    let legacy_kv = encrypted_record(
        EncryptedRecordSpec {
            host,
            tag: RecordTag::Kv,
            version: RecordVersion::V1,
            idx: 4,
            timestamp: 104,
            payload: KvRecord {
                namespace: "ns".to_owned(),
                key: "k4".to_owned(),
                value: Some("v4".to_owned()),
            }
            .serialize()
            .unwrap(),
        },
        &key,
    );
    store.push_legacy_record(&legacy_kv).await.unwrap();

    // idx 5: decoded KV row on the same page as the pending row.
    kv_store.set("ns", "k5", "v5").await.unwrap();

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

    let err = session.keyed(&key).sync_upload(&series, 5, None).await.unwrap_err();
    assert!(err.to_string().contains("isn't migrated yet"), "unexpected error: {err}");

    let posted = posted_records(&server).await;
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].idx, 0);
    assert_eq!(
        KvRecord::deserialize(&posted[0].decrypt_data(&key).unwrap(), &posted[0].version).unwrap(),
        KvRecord {
            namespace: "ns".to_owned(),
            key: "k0".to_owned(),
            value: Some("v0".to_owned()),
        }
    );
}
