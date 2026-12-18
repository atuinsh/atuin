//! `atuin store rebuild history` asks the daemon to rebuild live history from the stored history
//! records in `store.db` and reload the search index, without disturbing commands still running.
#![cfg(unix)]

mod common;

use std::collections::HashSet;
use std::time::Duration;

use atuin_client::history::store::HistoryRecord;
use atuin_client::history::{HistoryId, Version};
use atuin_client::settings::Search;
use atuin_common::encryption::paseto_v4;
use atuin_domain::record::{Host, Record, RecordSeriesKey, RecordTag, RecordVersion};
use common::corpus::seed_record_store;
use common::{TestEnv, history};
use rstest::*;

#[fixture]
async fn env() -> TestEnv {
    TestEnv::builder().build().await
}

/// Rows lost from live `history` come back from `history_entries`, and tombstoned rows stay gone.
/// Rows without a record, such as a row that `history start` wrote while the daemon was off, are
/// kept.
#[rstest]
#[tokio::test]
async fn rebuild_rederives_rows_from_the_store(#[future(awt)] env: TestEnv) {
    let mut client = env.history_client().await;
    let lost = env.record(&mut client, "echo lost-from-db").await;
    let deleted = env.record(&mut client, "echo tombstoned").await;
    client.delete_history(vec![deleted]).await.unwrap();
    let stray = history("echo stray-unrecorded");
    env.history_db.save(&stray).await.unwrap();
    env.history_db.delete_rows([lost]).await.unwrap();
    env.clear_index().await;

    client.rebuild_history().await.unwrap();

    assert_eq!(env.active_ids().await, HashSet::from([lost, stray.id]));
    assert_eq!(env.index_hits("lost-from-db"), vec![lost]);
    assert_eq!(env.index_hits("stray-unrecorded"), vec![stray.id]);
    assert!(env.index_hits("tombstoned").is_empty());
}

#[rstest]
#[tokio::test]
async fn rebuild_is_idempotent(#[future(awt)] env: TestEnv) {
    let mut client = env.history_client().await;
    for i in 0..10 {
        env.record(&mut client, &format!("echo {i}")).await;
    }
    let before_ids = env.active_ids().await;
    let before_index = env.index_count();

    for _ in 0..3 {
        client.rebuild_history().await.unwrap();
        assert_eq!(env.active_ids().await, before_ids);
        assert_eq!(env.index_count(), before_index);
    }
    assert_eq!(
        env.record_idxs().await,
        (0..10).collect::<Vec<u64>>(),
        "rebuild must not append records"
    );
}

/// A rebuild must not touch commands that are still running: they stay in flight and finish
/// normally afterwards.
#[rstest]
#[tokio::test]
async fn rebuild_leaves_in_flight_commands_alone(#[future(awt)] env: TestEnv) {
    let mut client = env.history_client().await;
    let running: HistoryId =
        client.start_history(history("sleep 30")).await.unwrap().id.unwrap().try_into().unwrap();

    client.rebuild_history().await.unwrap();

    assert!(env.journal.get(running).is_ok());
    assert!(env.history_db.load(running).await.unwrap().is_none(), "not persisted yet");
    client.end_history(running, Some(Duration::from_secs(30)), 0).await.unwrap();
    assert_eq!(env.active_ids().await, HashSet::from([running]));
    assert_eq!(env.index_hits("sleep 30"), vec![running]);
}

#[derive(Debug, Clone, Copy)]
enum UndecodableKind {
    ForeignKey,
    GarbagePayload,
}

/// A legacy encrypted record that the daemon cannot decrypt or decode is skipped during migration,
/// and rebuilding live history still restores every valid record.
#[rstest]
#[case::foreign_key(UndecodableKind::ForeignKey)]
#[case::garbage_payload(UndecodableKind::GarbagePayload)]
#[tokio::test]
async fn rebuild_skips_undecodable_records(
    #[future(awt)] env: TestEnv,
    #[case] kind: UndecodableKind,
) {
    let good: Vec<_> = (0..3).map(|i| history(&format!("echo good {i}"))).collect();
    seed_record_store(&env.history_store, &good).await;
    env.clear_live_history().await;

    let series = RecordSeriesKey::new(env.host_id, RecordTag::History);
    let idx = env.store.last_idx(&series).await.unwrap().unwrap() + 1;
    let bad = match kind {
        UndecodableKind::ForeignKey => {
            let bytes = HistoryRecord::Create(history("echo evil")).serialize().unwrap();
            Record::builder()
                .host(Host::new(env.host_id))
                .version(RecordVersion::from(Version::LATEST.name()))
                .tag(RecordTag::History)
                .idx(idx)
                .data(bytes)
                .build()
                .encrypt(&paseto_v4::Key::generate())
        }
        UndecodableKind::GarbagePayload => Record::builder()
            .host(Host::new(env.host_id))
            .version(RecordVersion::from(Version::LATEST.name()))
            .tag(RecordTag::History)
            .idx(idx)
            .data(atuin_domain::record::DecryptedData::from(vec![0xFF; 40]))
            .build()
            .encrypt(env.handle.encryption_key()),
    };
    env.store.push_legacy_record(&bad).await.unwrap();

    let stats = env
        .history_store
        .migrate_legacy_history(Some(env.handle.encryption_key()), None, None)
        .await
        .unwrap();
    assert_eq!(stats.skipped_records, 1);

    env.journal.rebuild(&Search::default()).await.unwrap();

    let expected: HashSet<HistoryId> = good.iter().map(|h| h.id).collect();
    assert_eq!(env.active_ids().await, expected);
    assert_eq!(env.index_count(), 3);
}
