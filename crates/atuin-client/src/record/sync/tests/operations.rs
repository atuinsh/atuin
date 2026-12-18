use atuin_common::encryption::paseto_v4;
use atuin_common::utils::uuid_v7;
use atuin_domain::record::{
    DecryptedData, Diff, EncryptedData, HostId, Record, RecordIdx, RecordSeriesKey, RecordTag,
};
use pretty_assertions::assert_eq;
use rstest::rstest;

use crate::record::sqlite_store::SqliteStore;
use crate::record::sync::{Operation, SyncSession};
use crate::settings::test_local_timeout;

enum Expect {
    Upload {
        local: RecordIdx,
        remote: Option<RecordIdx>,
    },
    Download {
        remote: RecordIdx,
    },
    Noop,
    Err,
}

fn test_record() -> Record<EncryptedData> {
    Record::builder()
        .host(atuin_domain::record::Host::new(HostId(atuin_common::utils::uuid_v7())))
        .version("v1".into())
        .tag(RecordTag::Other(atuin_common::utils::uuid_v7().simple().to_string()))
        .data(DecryptedData(Vec::new()))
        .idx(0)
        .build()
        .encrypt(&paseto_v4::Key::generate())
}

// Take a list of local records, and a list of remote records.
// Return the local database, and a diff of local/remote, ready to build
// ops
async fn build_test_diff(
    local_records: Vec<Record<EncryptedData>>,
    remote_records: Vec<Record<EncryptedData>>,
) -> (SqliteStore, Vec<Diff>) {
    let local_store = SqliteStore::in_memory(test_local_timeout())
        .await
        .expect("failed to open in memory sqlite");
    let remote_store = SqliteStore::in_memory(test_local_timeout())
        .await
        .expect("failed to open in memory sqlite"); // "remote"

    for i in local_records {
        local_store.push_legacy_record(&i).await.unwrap();
    }

    for i in remote_records {
        remote_store.push_legacy_record(&i).await.unwrap();
    }

    let local_index = local_store.status().await.unwrap();
    let remote_index = remote_store.status().await.unwrap();

    let diff = local_index.diff(&remote_index);

    (local_store, diff)
}

#[rstest]
#[case::local_only(Some(0), None, Expect::Upload { local: 0, remote: None })]
#[case::local_ahead(Some(2), Some(0), Expect::Upload { local: 2, remote: Some(0) })]
#[case::remote_only(None, Some(3), Expect::Download { remote: 3 })]
#[case::remote_ahead(Some(0), Some(2), Expect::Download { remote: 2 })]
#[case::equal(Some(1), Some(1), Expect::Noop)]
#[case::neither(None, None, Expect::Err)]
fn operations_resolves_each_diff(
    #[case] local: Option<RecordIdx>,
    #[case] remote: Option<RecordIdx>,
    #[case] expect: Expect,
) {
    let series = RecordSeriesKey::new(HostId(uuid_v7()), RecordTag::History);
    let result = SyncSession::operations(vec![Diff {
        series: series.clone(),
        local,
        remote,
    }]);

    let expected = match expect {
        Expect::Err => {
            assert!(result.is_err());
            return;
        }
        Expect::Upload { local, remote } => Operation::Upload {
            local,
            remote,
            series,
        },
        Expect::Download { remote } => Operation::Download { remote, series },
        Expect::Noop => Operation::Noop { series },
    };
    assert_eq!(result.unwrap(), vec![expected]);
}

#[rstest]
#[tokio::test]
async fn build_complex_diff() {
    // One shared, ahead but known only by remote
    // One known only by local
    // One known only by remote

    let shared_record = test_record();
    let local_only = test_record();

    let local_only_20 = test_record();
    let local_only_21 = local_only_20.append(vec![1, 2, 3]).encrypt(&[0; 32].into());
    let local_only_22 = local_only_21.append(vec![1, 2, 3]).encrypt(&[0; 32].into());
    let local_only_23 = local_only_22.append(vec![1, 2, 3]).encrypt(&[0; 32].into());

    let remote_only = test_record();

    let remote_only_20 = test_record();
    let remote_only_21 = remote_only_20.append(vec![2, 3, 2]).encrypt(&[0; 32].into());
    let remote_only_22 = remote_only_21.append(vec![2, 3, 2]).encrypt(&[0; 32].into());
    let remote_only_23 = remote_only_22.append(vec![2, 3, 2]).encrypt(&[0; 32].into());
    let remote_only_24 = remote_only_23.append(vec![2, 3, 2]).encrypt(&[0; 32].into());

    let second_shared = test_record();
    let second_shared_remote_ahead = second_shared.append(vec![1, 2, 3]).encrypt(&[0; 32].into());
    let second_shared_remote_ahead2 =
        second_shared_remote_ahead.append(vec![1, 2, 3]).encrypt(&[0; 32].into());

    let third_shared = test_record();
    let third_shared_local_ahead = third_shared.append(vec![1, 2, 3]).encrypt(&[0; 32].into());
    let third_shared_local_ahead2 =
        third_shared_local_ahead.append(vec![1, 2, 3]).encrypt(&[0; 32].into());

    let fourth_shared = test_record();
    let fourth_shared_remote_ahead = fourth_shared.append(vec![1, 2, 3]).encrypt(&[0; 32].into());
    let fourth_shared_remote_ahead2 =
        fourth_shared_remote_ahead.append(vec![1, 2, 3]).encrypt(&[0; 32].into());

    let local = vec![
        shared_record.clone(),
        second_shared.clone(),
        third_shared.clone(),
        fourth_shared.clone(),
        fourth_shared_remote_ahead.clone(),
        // single store, only local has it
        local_only.clone(),
        // bigger store, also only known by local
        local_only_20.clone(),
        local_only_21.clone(),
        local_only_22.clone(),
        local_only_23.clone(),
        // another shared store, but local is ahead on this one
        third_shared_local_ahead.clone(),
        third_shared_local_ahead2.clone(),
    ];

    let remote = vec![
        remote_only.clone(),
        remote_only_20.clone(),
        remote_only_21.clone(),
        remote_only_22.clone(),
        remote_only_23.clone(),
        remote_only_24.clone(),
        shared_record.clone(),
        second_shared.clone(),
        third_shared.clone(),
        second_shared_remote_ahead.clone(),
        second_shared_remote_ahead2.clone(),
        fourth_shared.clone(),
        fourth_shared_remote_ahead.clone(),
        fourth_shared_remote_ahead2.clone(),
    ]; // remote knows about the already-synced, and one new record in a new store

    let (_store, diff) = build_test_diff(local, remote).await;
    let operations = SyncSession::operations(diff).unwrap();

    assert_eq!(operations.len(), 7);

    let mut result_ops = vec![
        // We started with a shared record, but the remote knows of two newer records in the
        // same store
        Operation::Download {
            remote: 2,
            series: RecordSeriesKey::new(
                second_shared_remote_ahead.host.id,
                second_shared_remote_ahead.tag.clone(),
            ),
        },
        // We have a shared record, local knows of the first two but not the last
        Operation::Download {
            remote: 2,
            series: RecordSeriesKey::new(
                fourth_shared_remote_ahead2.host.id,
                fourth_shared_remote_ahead2.tag.clone(),
            ),
        },
        // Remote knows of a store with a single record that local does not have
        Operation::Download {
            remote: 0,
            series: RecordSeriesKey::new(remote_only.host.id, remote_only.tag.clone()),
        },
        // Remote knows of a store with a bunch of records that local does not have
        Operation::Download {
            remote: 4,
            series: RecordSeriesKey::new(remote_only_20.host.id, remote_only_20.tag.clone()),
        },
        // Local knows of a record in a store that remote does not have
        Operation::Upload {
            local: 0,
            remote: None,
            series: RecordSeriesKey::new(local_only.host.id, local_only.tag.clone()),
        },
        // Local knows of 4 records in a store that remote does not have
        Operation::Upload {
            local: 3,
            remote: None,
            series: RecordSeriesKey::new(local_only_20.host.id, local_only_20.tag.clone()),
        },
        // Local knows of 2 more records in a shared store that remote only has one of
        Operation::Upload {
            local: 2,
            remote: Some(0),
            series: RecordSeriesKey::new(third_shared.host.id, third_shared.tag.clone()),
        },
    ];

    result_ops.sort_by_key(|op| match op {
        Operation::Noop { series } => (0, series.host_id, series.tag.clone()),

        Operation::Download { series, .. } => (1, series.host_id, series.tag.clone()),

        Operation::Upload { series, .. } => (2, series.host_id, series.tag.clone()),
    });

    assert_eq!(result_ops, operations);
}

#[rstest]
fn operations_orders_noop_then_downloads_packfile_first_then_uploads() {
    let host = HostId(uuid_v7());
    let noop_series = RecordSeriesKey::new(host, RecordTag::Kv);
    let history_download_series = RecordSeriesKey::new(host, RecordTag::History);
    let packfile_download_series = RecordSeriesKey::new(host, RecordTag::Packfile);
    let upload_series = RecordSeriesKey::new(host, RecordTag::Script);

    let diffs = vec![
        Diff {
            series: upload_series.clone(),
            local: Some(2),
            remote: None,
        },
        Diff {
            series: history_download_series.clone(),
            local: None,
            remote: Some(4),
        },
        Diff {
            series: noop_series.clone(),
            local: Some(1),
            remote: Some(1),
        },
        Diff {
            series: packfile_download_series.clone(),
            local: None,
            remote: Some(0),
        },
    ];

    let operations = SyncSession::operations(diffs).unwrap();
    assert_eq!(operations, vec![
        Operation::Noop {
            series: noop_series,
        },
        Operation::Download {
            remote: 0,
            series: packfile_download_series,
        },
        Operation::Download {
            remote: 4,
            series: history_download_series,
        },
        Operation::Upload {
            local: 2,
            remote: None,
            series: upload_series,
        },
    ]);
}

#[rstest]
fn operations_with_retries_schedules_missing_downloads_in_order() {
    let host = HostId(uuid_v7());
    let noop_series = RecordSeriesKey::new(host, RecordTag::Kv);
    let history_series = RecordSeriesKey::new(host, RecordTag::History);
    let packfile_series = RecordSeriesKey::new(host, RecordTag::Packfile);
    let upload_and_retry_series = RecordSeriesKey::new(host, RecordTag::Script);
    let already_downloading_series = RecordSeriesKey::new(host, RecordTag::DotfilesVar);
    let local_only_series = RecordSeriesKey::new(host, RecordTag::ConfigShellAlias);

    let diffs = vec![
        Diff {
            series: upload_and_retry_series.clone(),
            local: Some(5),
            remote: Some(2),
        },
        Diff {
            series: noop_series.clone(),
            local: Some(1),
            remote: Some(1),
        },
        Diff {
            series: already_downloading_series.clone(),
            local: Some(0),
            remote: Some(3),
        },
    ];
    let remote_index = atuin_domain::record::RecordStatus::from_points([
        (noop_series.clone(), 1),
        (history_series.clone(), 2),
        (packfile_series.clone(), 0),
        (upload_and_retry_series.clone(), 2),
        (already_downloading_series.clone(), 3),
    ]);

    let operations = SyncSession::operations_with_retries(diffs, &remote_index, [
        history_series.clone(),
        packfile_series.clone(),
        upload_and_retry_series.clone(),
        already_downloading_series.clone(),
        local_only_series,
        history_series.clone(),
    ])
    .unwrap();

    assert_eq!(operations, vec![
        Operation::Noop {
            series: noop_series,
        },
        Operation::Download {
            remote: 0,
            series: packfile_series,
        },
        Operation::Download {
            remote: 3,
            series: already_downloading_series,
        },
        Operation::Download {
            remote: 2,
            series: history_series,
        },
        Operation::Download {
            remote: 2,
            series: upload_and_retry_series.clone(),
        },
        Operation::Upload {
            local: 5,
            remote: Some(2),
            series: upload_and_retry_series,
        },
    ]);
}

/// reqwest's own message is only "error sending request for url (..)"; the reason it couldn't
/// connect is further down the chain.
#[rstest]
#[tokio::test]
async fn remote_error_keeps_the_connect_cause() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr: url::Url = format!("http://{}", listener.local_addr().unwrap()).parse().unwrap();
    drop(listener);

    let session =
        super::build_session(super::mock_client(&addr), super::memory_store().await).await;
    let err = session.record_status().await.unwrap_err().to_string();

    assert!(err.contains("tcp connect error"), "{err}");
}
