//! Tests for `Keyed::pull` and `Keyed::push`, run against a fake server that keeps the records that
//! it receives.

use std::collections::BTreeSet;

use atuin_common::encryption::paseto_v4;
use atuin_domain::record::{
    EncryptedData, Host, HostId, Record, RecordId, RecordSeriesKey, RecordTag, RecordVersion,
};
use pretty_assertions::assert_eq;
use rstest::rstest;

use super::fake_remote::{Env, env_with_pending_legacy};
use super::{
    history_series, key_one, key_two, local_host, make_history_records, other_host, seed_history,
};
use crate::history::live_changes::LiveHistoryChanges;
use crate::kv::{KvRecord, KvStore};
use crate::legacy_migration::test_support::PendingLegacyRecord;
use crate::record::sqlite_store::{SkippedCounts, SqliteStore};
use crate::record::sync::{
    ForcePullRefusal, PullError, PullScope, PushError, PushScope, SyncError, SyncMode, SyncOutcome,
};
use crate::record::{SkipReason, SkippedRecord};

/// A key-value record of `host` at index 0, encrypted under `key`.
fn kv_record(host: HostId, key: &paseto_v4::Key) -> Record<EncryptedData> {
    let payload = KvRecord::builder()
        .namespace("app".to_owned())
        .key("theme".to_owned())
        .value(Some("dark".to_owned()))
        .build()
        .serialize()
        .unwrap();
    Record::builder()
        .host(Host::new(host))
        .version(RecordVersion::V1)
        .tag(RecordTag::Kv)
        .idx(0)
        .data(payload)
        .build()
        .encrypt(key)
}

/// The tags of the series of `host` in `store`.
async fn local_tags(store: &SqliteStore, host: HostId) -> BTreeSet<RecordTag> {
    let status = store.status().await.unwrap();
    status.hosts.get(&host).map(|tags| tags.keys().cloned().collect()).unwrap_or_default()
}

/// The ids of the records of `series` in `store`, in index order.
async fn local_ids(store: &SqliteStore, series: &RecordSeriesKey) -> Vec<RecordId> {
    store.next_meta(series, 0, 100).await.unwrap().into_iter().map(|meta| meta.id).collect()
}

/// The number of legacy payloads in `store`, including any whose log row is gone.
async fn legacy_payload_rows(store: &SqliteStore) -> i64 {
    atuin_common::db::query_scalar("select count(*) from legacy_store_payloads")
        .fetch_one(store.sqlite().pool())
        .await
        .unwrap()
}

#[rstest]
#[case::every_tag(None, &[RecordTag::History, RecordTag::Kv])]
#[case::history(Some(RecordTag::History), &[RecordTag::History])]
#[case::kv(Some(RecordTag::Kv), &[RecordTag::Kv])]
#[tokio::test]
async fn pull_missing_downloads_only_the_tag(
    #[case] tag: Option<RecordTag>,
    #[case] expected: &[RecordTag],
) {
    let env = Env::new().await;
    env.remote.insert(make_history_records(other_host(), &key_one(), 2));
    env.remote.insert([kv_record(other_host(), &key_one())]);

    let mut outcome = SyncOutcome::default();
    env.session(SyncMode::Full)
        .await
        .keyed(&key_one())
        .pull(PullScope::Missing { tag }, &mut outcome)
        .await
        .unwrap();

    assert_eq!(local_tags(&env.store, other_host()).await, expected.iter().cloned().collect());
    assert_eq!(env.posted_count().await, 0);
}

/// A forced pull refuses to delete a local record that the remote lacks, of any host.
#[rstest]
#[case::own_series(local_host())]
#[case::other_hosts_series(other_host())]
#[tokio::test]
async fn forced_pull_refuses_when_local_is_ahead(#[case] ahead: HostId) {
    let env = Env::new().await;
    env.remote.insert(make_history_records(other_host(), &key_one(), 1));
    seed_history(&env.store, ahead, 2).await;
    let before = local_ids(&env.store, &history_series(ahead)).await;

    let scope = PullScope::ReplaceLocal {
        host_id: local_host(),
    };
    let mut outcome = SyncOutcome::default();
    let err = env
        .session(SyncMode::Full)
        .await
        .keyed(&key_one())
        .pull(scope, &mut outcome)
        .await
        .expect_err("a forced pull must keep records that the remote lacks");

    assert!(
        matches!(err, PullError::Refused(ForcePullRefusal::LocalAhead { series: 1 })),
        "expected LocalAhead, got {err:?}"
    );
    assert_eq!(local_ids(&env.store, &history_series(ahead)).await, before);
    assert_eq!(outcome, SyncOutcome::default());
}

/// A store that never uploads holds this machine's only copy of its records, so a forced pull
/// refuses to delete them.
#[rstest]
#[tokio::test]
async fn forced_pull_refuses_a_never_uploaded_store() {
    let env = Env::new().await;
    env.remote.insert(make_history_records(other_host(), &key_one(), 1));
    seed_history(&env.store, local_host(), 1).await;
    let before = env.store.status().await.unwrap().hosts;

    let scope = PullScope::ReplaceLocal {
        host_id: local_host(),
    };
    let mut outcome = SyncOutcome::default();
    let err = env
        .session(SyncMode::Download)
        .await
        .keyed(&key_one())
        .pull(scope, &mut outcome)
        .await
        .expect_err("a forced pull must keep records that were never uploaded");

    assert!(
        matches!(err, PullError::Refused(ForcePullRefusal::NeverUploaded)),
        "expected NeverUploaded, got {err:?}"
    );
    assert_eq!(env.store.status().await.unwrap().hosts, before);
    assert_eq!(outcome, SyncOutcome::default());
}

/// A forced pull deletes every local record, including a record that isn't migrated yet, and then
/// downloads every remote record.
#[rstest]
#[tokio::test]
async fn forced_pull_replaces_local_records() {
    let env = Env::new().await;
    let others = make_history_records(other_host(), &key_one(), 3);
    let own = make_history_records(local_host(), &key_one(), 1);
    env.remote.insert(others.iter().cloned().chain(own.iter().cloned()));
    seed_history(&env.store, other_host(), 2).await;
    env.store.push_legacy_record(&own[0]).await.unwrap();

    let scope = PullScope::ReplaceLocal {
        host_id: local_host(),
    };
    let mut outcome = SyncOutcome::default();
    env.session(SyncMode::Full).await.keyed(&key_one()).pull(scope, &mut outcome).await.unwrap();

    assert_eq!(
        local_ids(&env.store, &history_series(other_host())).await,
        others.iter().map(|record| record.id).collect::<Vec<_>>()
    );
    assert_eq!(local_ids(&env.store, &history_series(local_host())).await, vec![own[0].id]);
    assert_eq!(legacy_payload_rows(&env.store).await, 0);
    assert_eq!(outcome.downloaded.len(), 4);
    assert_eq!(outcome.history_changes, LiveHistoryChanges::TooMany);
}

/// A pull under a key that the remote's records don't confirm fails before it changes the local
/// store.
#[rstest]
#[tokio::test]
async fn pull_under_the_wrong_key_changes_nothing(
    #[values(PullScope::Missing { tag: None }, PullScope::ReplaceLocal { host_id: local_host() })]
    scope: PullScope,
) {
    let env = Env::new().await;
    let records = make_history_records(other_host(), &key_one(), 2);
    env.remote.insert(records.clone());
    let _ = env.store.note_key_and_clear_wrong_key(&key_one().key_id()).await.unwrap();
    env.store
        .push_skipped([&SkippedRecord::from_record(&records[0], SkipReason::WrongKey)])
        .await
        .unwrap();
    let before = env.store.status().await.unwrap().hosts;

    let mut outcome = SyncOutcome::default();
    let err = env
        .session(SyncMode::Full)
        .await
        .keyed(&key_two())
        .pull(scope, &mut outcome)
        .await
        .expect_err("the wrong key must fail the pull");

    assert!(matches!(err, PullError::Sync(SyncError::WrongKey)), "expected WrongKey, got {err:?}");
    assert_eq!(env.store.status().await.unwrap().hosts, before);
    assert_eq!(env.store.skipped_counts().await.unwrap(), SkippedCounts {
        wrong_key: 1,
        corrupt: 0,
        unknown_version: 0,
    });
    assert!(env.store.retry_series().await.unwrap().is_empty());
    assert_eq!(outcome, SyncOutcome::default());
}

/// A forced push refuses to replace the remote store if the local store holds a skipped row,
/// because the push can't upload the record of that row again.
#[rstest]
#[case::wrong_key(
    SkipReason::WrongKey,
    SkippedCounts { wrong_key: 1, corrupt: 0, unknown_version: 0 }
)]
#[case::corrupt(
    SkipReason::Corrupt,
    SkippedCounts { wrong_key: 0, corrupt: 1, unknown_version: 0 }
)]
#[case::unknown_version(
    SkipReason::UnknownVersion,
    SkippedCounts { wrong_key: 0, corrupt: 0, unknown_version: 1 }
)]
#[tokio::test]
async fn forced_push_refuses_if_skipped_rows_exist(
    #[case] reason: SkipReason,
    #[case] expected: SkippedCounts,
) {
    let env = Env::new().await;
    let records = make_history_records(other_host(), &key_one(), 2);
    env.remote.insert(records.clone());
    let remote_before = env.remote.status().hosts;
    env.store.push_skipped([&SkippedRecord::from_record(&records[0], reason)]).await.unwrap();
    seed_history(&env.store, local_host(), 1).await;

    let err = env
        .session(SyncMode::Full)
        .await
        .keyed(&key_one())
        .push(PushScope::ReplaceRemote)
        .await
        .expect_err("skipped rows must block a forced push");

    assert!(
        matches!(err, PushError::SkippedRecords(counts) if counts == expected),
        "expected SkippedRecords, got {err:?}"
    );
    assert_eq!(env.remote.status().hosts, remote_before);
    assert_eq!(env.store_deletes().await, 0);
    assert_eq!(env.posted_count().await, 0);
}

/// A forced push refuses to replace the remote store if records of an earlier Atuin version aren't
/// migrated yet, because the push can't upload those records. That includes the thread records
/// that a build without the `ai` feature leaves pending.
#[rstest]
#[tokio::test]
async fn forced_push_refuses_if_legacy_data_is_pending(
    #[values(PendingLegacyRecord::History, PendingLegacyRecord::Thread)]
    pending: PendingLegacyRecord,
) {
    let env = env_with_pending_legacy(pending).await;
    let remote_before = env.remote.status().hosts;

    let err = env
        .session(SyncMode::Full)
        .await
        .keyed(&key_one())
        .push(PushScope::ReplaceRemote)
        .await
        .expect_err("pending legacy data must block a forced push");

    assert!(
        matches!(err, PushError::Sync(SyncError::LegacyDataPending)),
        "expected LegacyDataPending, got {err:?}"
    );
    assert_eq!(env.remote.status().hosts, remote_before);
    assert_eq!(env.store_deletes().await, 0);
    assert_eq!(env.posted_count().await, 0);
}

/// A push refuses to upload any series if records of an earlier Atuin version aren't migrated yet.
#[rstest]
#[tokio::test]
async fn push_refuses_if_legacy_data_is_pending() {
    let env = env_with_pending_legacy(PendingLegacyRecord::History).await;
    let scope = PushScope::Series {
        host: local_host(),
        tag: None,
    };

    let err = env
        .session(SyncMode::Full)
        .await
        .keyed(&key_one())
        .push(scope)
        .await
        .expect_err("pending legacy data must block a push");

    assert!(
        matches!(err, PushError::Sync(SyncError::LegacyDataPending)),
        "expected LegacyDataPending, got {err:?}"
    );
    assert_eq!(env.posted_count().await, 0);
}

#[rstest]
#[case::every_tag(None, &[RecordTag::History, RecordTag::Kv], 3)]
#[case::kv(Some(RecordTag::Kv), &[RecordTag::Kv], 1)]
#[tokio::test]
async fn push_uploads_only_this_hosts_series(
    #[case] tag: Option<RecordTag>,
    #[case] expected: &[RecordTag],
    #[case] expected_uploaded: u64,
) {
    let env = Env::new().await;
    seed_history(&env.store, local_host(), 2).await;
    KvStore::new(env.store.clone(), local_host()).set("ns", "key", "value").await.unwrap();
    seed_history(&env.store, other_host(), 1).await;

    let uploaded = env
        .session(SyncMode::Full)
        .await
        .keyed(&key_one())
        .push(PushScope::Series {
            host: local_host(),
            tag,
        })
        .await
        .unwrap();

    assert_eq!(uploaded, expected_uploaded);
    let remote = env.remote.status();
    let pushed_hosts: Vec<HostId> = remote.hosts.keys().copied().collect();
    assert_eq!(pushed_hosts, vec![local_host()]);
    assert_eq!(
        remote.hosts[&local_host()].keys().cloned().collect::<BTreeSet<_>>(),
        expected.iter().cloned().collect()
    );
}

/// A forced push deletes the remote store and uploads every local record, even if the remote's
/// records are under another key. The push uploads the series of other hosts too.
#[rstest]
#[tokio::test]
async fn forced_push_replaces_the_remote_store() {
    let env = Env::new().await;
    env.remote.insert(make_history_records(other_host(), &key_two(), 2));
    env.remote.insert(make_history_records(local_host(), &key_two(), 3));
    seed_history(&env.store, local_host(), 2).await;
    seed_history(&env.store, other_host(), 4).await;

    let uploaded = env
        .session(SyncMode::Full)
        .await
        .keyed(&key_one())
        .push(PushScope::ReplaceRemote)
        .await
        .unwrap();

    assert_eq!(uploaded, 6);
    assert_eq!(env.store_deletes().await, 1);
    assert_eq!(env.remote.status().hosts, env.store.status().await.unwrap().hosts);
    for host in [local_host(), other_host()] {
        let series = history_series(host);
        let remote_ids: Vec<RecordId> =
            env.remote.series(&series).iter().map(|record| record.id).collect();
        assert_eq!(remote_ids, local_ids(&env.store, &series).await);
    }
}
