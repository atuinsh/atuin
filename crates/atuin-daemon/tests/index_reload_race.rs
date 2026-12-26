//! These tests cover the lost-update race (#4052). One side of the race is rows that arrive from
//! sync. Each row is registered with the live search index, saved, and then added, exactly as the
//! sync worker does. The other side is an index reload, which a delete or a rebuild triggers. The
//! reload scans the db into a fresh index and swaps it in.
//!
//! The reload scans the db newest-first with a keyset cursor. The cursor uses `order by id desc`,
//! then `id < last_id`. After the scan, the reload swaps the new index in. A synced row is lost
//! unless the reload keeps it some other way, because both of these happen:
//!   * it is added to the *old* index, which the swap then replaces; and
//!   * its id is the largest in the db (uuid_v7 is time-ordered), so once the scan has read its
//!     first page the keyset cursor has already moved below it and it is never visited.
//!
//! The row is still committed to the history db, so the durable layer is fine -- only the live
//! index could lose it.
//!
//! The adds here are continuous across the whole reload. `concurrency.rs` covers commands that
//! finish during a reload.
#![cfg(unix)]

mod common;

use atuin_client::history::History;
use atuin_client::settings::Search;
use common::TestEnv;
use common::corpus::{HistoryGen, index_eligible};
use rstest::*;

/// Rows large enough that a full index reload takes hundreds of milliseconds in a debug build, so
/// the continuously-added synced rows genuinely overlap the scan. Mirrors `concurrency.rs`.
const RELOAD_ROWS: usize = 40_000;

#[derive(Debug, Clone, Copy)]
enum Reload {
    Delete,
    Rebuild,
}

/// Drive a reload of the given kind to completion on a spawned task.
fn spawn_reload(env: &TestEnv, reload: Reload) -> tokio::task::JoinHandle<()> {
    let journal = env.journal.clone();
    let victim = env.seeded.ids[0];
    tokio::spawn(async move {
        match reload {
            Reload::Delete => {
                journal.delete(&[victim], &Search::default()).await.unwrap();
            }
            Reload::Rebuild => journal.rebuild(&Search::default()).await.unwrap(),
        }
    })
}

/// History that streamed in from sync *throughout* an index reload -- not one batch at one instant,
/// but a batch every scheduler tick for the whole reload -- is all searchable once the reload
/// settles. This is the invariant a user relies on the morning after enabling sync on a second
/// machine: nothing that downloaded while a delete or a rebuild happened to be running silently
/// vanishes from search.
///
/// Every batch is added to the live index, which the swap replaces. The fresh index's keyset scan
/// never revisits rows that are saved after its first page, because their ids are the largest in
/// the db. The delete and the rebuild both trigger the same reload path.
#[rstest]
#[case::delete(Reload::Delete)]
#[case::rebuild(Reload::Rebuild)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn synced_batches_across_an_index_reload_stay_searchable(#[case] reload: Reload) {
    let env = TestEnv::builder().seed_rows(RELOAD_ROWS).with_search_component().build().await;
    let reload_task = spawn_reload(&env, reload);

    // Feed the index the way the sync worker does. Register the batch with the live index, save
    // it to the db, and then add it. Keep going for the whole reload.
    let mut history_gen = HistoryGen::new(0xF00D);
    let mut synced_unique: Vec<History> = Vec::new();
    let mut batches = 0usize;
    while !reload_task.is_finished() && synced_unique.len() < 300 {
        let batch: Vec<History> =
            std::iter::repeat_with(|| history_gen.next()).filter(index_eligible).take(8).collect();
        env.save_and_index(&batch).await;
        synced_unique.extend(batch.into_iter().filter(HistoryGen::is_unique));
        batches += 1;
        tokio::task::yield_now().await;
    }
    reload_task.await.unwrap();
    assert!(batches >= 2, "reload finished before any batch overlapped it; raise RELOAD_ROWS");
    assert!(!synced_unique.is_empty(), "corpus produced no unique synced commands");

    // Assert on unique ("job-*") commands only: a synced *common* command could look searchable via
    // an older invocation even if this one was dropped, which would let the test pass vacuously.
    let mut missing = Vec::new();
    for h in &synced_unique {
        if !env.index_hits(&h.command).contains(&h.id) {
            missing.push(h.command.clone());
        }
    }
    assert!(
        missing.is_empty(),
        "index lost {} of {} commands synced during the reload: {missing:?}",
        missing.len(),
        synced_unique.len()
    );
    assert_eq!(
        env.index_count(),
        env.expected_command_count().await,
        "index size after synced adds + reload"
    );
}
