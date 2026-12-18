//! Tests for the upload guard, retries and hole downloads, run against a fake server that keeps the
//! records that it receives.

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, Ordering};

use atuin_common::encryption::paseto_v4;
use atuin_domain::record::{EncryptedData, Record, RecordIdx};
use pretty_assertions::assert_eq;
use rstest::rstest;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::fake_remote::{
    Env, FakeRemote, NextResponder, StatusResponder, env_with_pending_legacy,
};
use super::{
    build_session, history_series, key_one, key_two, local_host, make_history_records, mock_client,
    other_host, seed_history,
};
use crate::history::store::{apply_synced_history_page, decode_synced_history_record};
use crate::legacy_migration::test_support::PendingLegacyRecord;
use crate::record::classify::DecryptionKey;
use crate::record::sqlite_store::{SkippedCounts, SqliteStore};
use crate::record::sync::{Operation, SyncError, SyncMode, SyncOutcome};
use crate::record::{SkipReason, SkippedRecord};
use crate::settings::test_local_timeout;

/// A machine that synced under one key and then had its key file swapped refuses to upload, even
/// though its store already holds decoded records from every remote series.
#[rstest]
#[tokio::test]
async fn swapped_key_blocks_upload_after_an_earlier_sync(
    #[values(SyncMode::Full, SyncMode::Upload)] mode: SyncMode,
) {
    let env = Env::new().await;
    env.remote.insert(make_history_records(other_host(), &key_one(), 2));
    seed_history(&env.store, local_host(), 1).await;

    assert_eq!(env.sync(SyncMode::Full, &key_one()).await.unwrap(), 1);
    let posted_before = env.posted_count().await;

    env.push_local_history(1).await;
    let err = env.sync(mode, &key_two()).await.expect_err("a swapped key must block uploads");

    assert!(matches!(err, SyncError::WrongKey), "expected WrongKey, got {err:?}");
    assert_eq!(env.posted_count().await, posted_before, "nothing may be posted");
    assert_eq!(env.remote.series(&history_series(local_host())).len(), 1);
}

/// After an account-wide rekey, the start of each remote series is still under the old key. A
/// machine on the new key syncs in every uploading mode.
#[rstest]
#[tokio::test]
async fn rekeyed_account_passes_the_guard(
    #[values(SyncMode::Full, SyncMode::Upload)] mode: SyncMode,
) {
    let env = Env::new().await;
    let old = make_history_records(other_host(), &key_one(), 2);
    let new = make_history_records(other_host(), &key_two(), 3);
    env.remote.insert(old.into_iter().take(2).chain(new.into_iter().skip(2)));
    seed_history(&env.store, local_host(), 1).await;

    assert_eq!(env.sync(mode, &key_two()).await.unwrap(), 1);
    assert_eq!(env.remote.series(&history_series(local_host())).len(), 1);
}

/// Download-only sync never uploads. On a remote whose records are all under another key, the
/// sync downloads them as `wrong_key` rows and reports `WrongKey`, every time.
#[rstest]
#[tokio::test]
async fn download_mode_reports_wrong_key_on_an_all_wrong_key_remote() {
    let env = Env::new().await;
    env.remote.insert(make_history_records(other_host(), &key_one(), 2));
    seed_history(&env.store, local_host(), 1).await;

    for _ in 0..2 {
        let err = env.sync(SyncMode::Download, &key_two()).await.unwrap_err();
        assert!(matches!(err, SyncError::WrongKey), "expected WrongKey, got {err:?}");
        assert_eq!(env.store.skipped_counts().await.unwrap(), SkippedCounts {
            wrong_key: 2,
            corrupt: 0,
            unknown_version: 0,
        });
    }
    assert_eq!(env.posted_count().await, 0);
}

/// An upload can't skip a record that isn't migrated yet without leaving a hole in the record's
/// series, so a sync that uploads refuses to start.
#[rstest]
#[tokio::test]
async fn sync_refuses_to_upload_if_legacy_data_is_pending(
    #[values(SyncMode::Full, SyncMode::Upload)] mode: SyncMode,
) {
    let env = env_with_pending_legacy(PendingLegacyRecord::History).await;

    let mut outcome = SyncOutcome::default();
    let err = env
        .session(mode)
        .await
        .keyed(&key_one())
        .sync_into(&mut outcome)
        .await
        .expect_err("pending legacy data must block uploads");

    assert!(matches!(err, SyncError::LegacyDataPending), "expected LegacyDataPending, got {err:?}");
    assert_eq!(env.posted_count().await, 0, "nothing may be posted");
}

/// An upload that bypasses the checks of `sync_into` and `push` fails at the first record that
/// isn't migrated yet. The upload doesn't post any record of the page that holds the pending
/// record.
#[rstest]
#[tokio::test]
async fn an_upload_fails_at_a_pending_record() {
    let env = env_with_pending_legacy(PendingLegacyRecord::History).await;
    let upload = Operation::Upload {
        series: history_series(local_host()),
        local: 0,
        remote: None,
    };

    let err = env
        .session(SyncMode::Full)
        .await
        .keyed(&key_one())
        .sync_remote(vec![upload])
        .await
        .expect_err("a pending record must fail the upload");

    assert!(err.to_string().contains("isn't migrated yet"), "unexpected error: {err}");
    assert_eq!(env.posted_count().await, 0);
}

/// A sync that only downloads runs even if legacy data is pending.
#[rstest]
#[tokio::test]
async fn download_only_sync_runs_when_legacy_data_is_pending() {
    let env = env_with_pending_legacy(PendingLegacyRecord::History).await;

    let mut outcome = SyncOutcome::default();
    env.session(SyncMode::Download).await.keyed(&key_one()).sync_into(&mut outcome).await.unwrap();

    assert_eq!(outcome.downloaded.len(), 1);
    assert_eq!(env.store.next_meta(&history_series(other_host()), 0, 10).await.unwrap().len(), 1);
    assert_eq!(env.posted_count().await, 0);
}

/// Stores `records` as decoded rows, except the ones at `skipped`, which become `wrong_key` rows.
async fn store_with_wrong_key_rows(
    store: &SqliteStore,
    records: &[Record<EncryptedData>],
    key: &paseto_v4::Key,
    skipped: &[RecordIdx],
) {
    let (skipped_records, decoded): (Vec<_>, Vec<_>) =
        records.iter().cloned().partition(|r| skipped.contains(&r.idx));
    let _ = apply_synced_history_page(
        store,
        decoded
            .into_iter()
            .map(|r| decode_synced_history_record(r, &DecryptionKey::new(key.clone()))),
    )
    .await
    .unwrap();
    let skipped_entries: Vec<_> = skipped_records
        .into_iter()
        .map(|r| SkippedRecord::from_owned_record(r, SkipReason::WrongKey))
        .collect();
    store.push_skipped(&skipped_entries).await.unwrap();
}

/// A retry that deletes the tail of this machine's own series must not let a new local record
/// reuse an index that the server already holds.
#[rstest]
#[tokio::test]
async fn append_after_a_tail_retry_keeps_the_server_records() {
    let env = Env::new().await;
    let remote = make_history_records(local_host(), &key_one(), 3);
    env.remote.insert(remote.clone());
    store_with_wrong_key_rows(&env.store, &remote, &key_one(), &[1, 2]).await;

    let _ = env.store.record_key_and_clear_wrong_key(&key_one().key_id()).await.unwrap();
    env.push_local_history(3).await;

    assert_eq!(env.sync(SyncMode::Full, &key_one()).await.unwrap(), 1);

    let local = env.store.next_meta(&history_series(local_host()), 0, 10).await.unwrap();
    let remote_after = env.remote.series(&history_series(local_host()));
    assert_eq!(local.len(), 4);
    assert_eq!(remote_after.len(), 4);
    for (meta, record) in local.iter().zip(&remote_after) {
        assert_eq!((meta.idx, meta.id), (record.idx, record.id));
    }
}

/// After a retry, sync downloads only the local holes. A run of present records that is shorter
/// than a page is downloaded again, so that close holes share one request.
#[rstest]
#[case::one_hole(&[1], 100, &[(1, 1)])]
#[case::close_holes_merge(&[1, 3], 100, &[(1, 3)])]
#[case::far_holes_split(&[1, 7], 2, &[(1, 1), (7, 1)])]
#[case::hole_at_the_head(&[8, 9], 100, &[(8, 2)])]
#[tokio::test]
async fn retry_downloads_only_the_holes(
    #[case] holes: &[RecordIdx],
    #[case] page_size: u64,
    #[case] expected: &[(RecordIdx, u64)],
) {
    let env = Env::new().await;
    let series = history_series(other_host());
    let remote = make_history_records(other_host(), &key_one(), 10);
    env.remote.insert(remote.clone());
    store_with_wrong_key_rows(&env.store, &remote, &key_one(), holes).await;
    let _ = env.store.record_key_and_clear_wrong_key(&key_one().key_id()).await.unwrap();

    let session =
        env.session(SyncMode::Full).await.with_page_size(NonZeroU64::new(page_size).unwrap());
    let _ = session.keyed(&key_one()).sync().await.unwrap();

    let downloads: Vec<(RecordIdx, u64)> = env
        .next_queries(&series)
        .await
        .into_iter()
        .map(|query| (query.start, query.count))
        // The upload guard probes the head of the series once.
        .filter(|&(start, count)| (start, count) != (9, 1))
        .collect();
    assert_eq!(downloads, expected);
    assert_eq!(env.store.next_meta(&series, 0, 20).await.unwrap().len(), 10);
    assert!(env.store.retry_series().await.unwrap().is_empty());
}

/// Runs `atuin store rekey` against the store from another process while the sync is downloading
/// the first page of a series.
struct RekeyDuringDownload {
    remote: NextResponder,
    store_path: std::path::PathBuf,
    key_id: paseto_v4::PaserkV4KeyId,
    fired: AtomicBool,
}

impl wiremock::Respond for RekeyDuringDownload {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        if !self.fired.swap(true, Ordering::SeqCst) {
            let store_path = self.store_path.clone();
            let key_id = self.key_id;
            std::thread::spawn(move || {
                let runtime =
                    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                runtime.block_on(async {
                    let store = SqliteStore::new(&store_path, test_local_timeout()).await.unwrap();
                    let _ = store.record_key_and_clear_wrong_key(&key_id).await.unwrap();
                });
            })
            .join()
            .unwrap();
        }
        self.remote.respond(request)
    }
}

/// A retry that another process queues while sync downloads the same series stays queued, so the
/// next sync downloads the deleted rows again.
#[rstest]
#[tokio::test]
async fn retry_queued_during_a_download_survives_the_download() {
    let server = MockServer::start().await;
    let remote = FakeRemote::default();
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("store.db");
    let store = SqliteStore::new(&store_path, test_local_timeout()).await.unwrap();
    let series = history_series(other_host());
    let records = make_history_records(other_host(), &key_one(), 2);
    remote.insert(records.clone());
    store_with_wrong_key_rows(&store, &records[..1], &key_one(), &[0]).await;
    let _ = store.note_key_and_clear_wrong_key(&key_one().key_id()).await.unwrap();

    Mock::given(method("GET"))
        .and(path("/api/v0/record"))
        .respond_with(StatusResponder(remote.clone()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v0/record/next"))
        .respond_with(RekeyDuringDownload {
            remote: NextResponder(remote.clone()),
            store_path: store_path.clone(),
            key_id: key_one().key_id(),
            fired: AtomicBool::new(false),
        })
        .mount(&server)
        .await;

    let addr: url::Url = server.uri().parse().unwrap();
    let session = build_session(mock_client(&addr), store.clone()).await;

    let _ = session.keyed(&key_one()).sync().await.unwrap();
    assert_eq!(store.retry_series().await.unwrap(), vec![series.clone()]);

    let _ = session.keyed(&key_one()).sync().await.unwrap();
    assert_eq!(store.next_meta(&series, 0, 10).await.unwrap().len(), 2);
    assert!(store.retry_series().await.unwrap().is_empty());
}
