//! The search index and unified `store.db` store must survive hostile inputs and environmental
//! faults without panicking, corrupting the index, leaving torn writes, or letting non-indexable
//! entries leak into interactive search.
#![cfg(unix)]

mod common;

use std::borrow::Borrow;
use std::collections::HashSet;
use std::time::Duration;

use atuin_client::history::{AuthorKind, History, HistoryId};
use atuin_client::settings::Search;
use atuin_common::filter::OrFilter;
use atuin_daemon::search::{IndexFilterMode, SearchIndex, SearchIndexSettings};
use atuin_daemon::{CmdDeleteError, CmdFinishError, CmdRebuildError};
use common::{TestEnv, history, history_at};
use jiff::Timestamp;
use rstest::*;

/// Add `histories` to `index`. Frecency is computed as of now.
fn add<H>(index: &mut SearchIndex, histories: H)
where
    H: IntoIterator<Item: Borrow<History>>,
{
    index.add_history_at(histories, Timestamp::now());
}

/// Ids the index returns for `query` under no filter and a generous limit -- what the TUI shows.
fn hits(index: &SearchIndex, query: &str) -> Vec<HistoryId> {
    index.search(query, &IndexFilterMode::Global, 200).unwrap().collect()
}

#[derive(Debug, Clone, Copy)]
enum Poison {
    /// An AI agent ran it; agent history must never surface in interactive search.
    Agent,
    /// Its shell is not in the configured set.
    ForeignShell,
    /// Its session is not a valid UUID, so the index has no key to store it under.
    UnparsableSession,
    /// A tombstone from an older version, which has `deleted_at` set. A sync can still download
    /// one.
    Tombstone,
}

fn poison(kind: Poison) -> History {
    let mut h = history("echo poison");
    match kind {
        Poison::Agent => h.author_kind = Some(AuthorKind::Agent),
        Poison::ForeignShell => h.shell = Some("fish".to_owned()),
        Poison::UnparsableSession => "not-a-uuid".clone_into(&mut h.session),
        Poison::Tombstone => h.deleted_at = Some(h.timestamp),
    }
    h
}

/// A non-indexable entry in a batch is silently dropped, and a valid entry sharing that batch is
/// still indexed and searchable.
#[rstest]
#[case::agent(Poison::Agent)]
#[case::foreign_shell(Poison::ForeignShell)]
#[case::unparsable_session(Poison::UnparsableSession)]
#[case::tombstone(Poison::Tombstone)]
fn non_indexable_entries_are_skipped_while_a_valid_sibling_indexes(#[case] kind: Poison) {
    // Bash-only so the foreign-shell entry is filtered while the valid bash entry passes.
    let mut index = SearchIndex::new(SearchIndexSettings {
        shells: OrFilter::from_list(vec!["bash".to_owned()]).unwrap(),
        ..SearchIndexSettings::default()
    });
    let keep = history("echo keep");
    // The poison is added first: a "skip aborts the batch" bug would also drop `keep`.
    add(&mut index, &[poison(kind), keep.clone()]);

    assert_eq!(index.command_count(), 1, "only the valid command may be indexed");
    assert_eq!(hits(&index, "echo keep"), vec![keep.id], "valid command stays searchable");
    assert!(hits(&index, "echo poison").is_empty(), "{kind:?} entry must not surface in search");
}

/// Replaying the same command many times never inflates the unique-command count that search shows,
/// and the index keeps reporting the most recent invocation.
#[rstest]
fn repeated_adds_never_inflate_the_unique_command_count() {
    let mut index = SearchIndex::default();
    let base = Timestamp::now();
    // Five invocations of one command, spaced by whole seconds (the index's recency granularity),
    // so the last is unambiguously most recent.
    let dup: Vec<History> = (0..5i64)
        .map(|i| history_at("echo dup", base + jiff::SignedDuration::from_secs(i)))
        .collect();
    let other = history("echo other");
    let mut batch = dup.clone();
    batch.push(other.clone());

    add(&mut index, &batch);
    // Re-add the whole batch, as replaying already-downloaded records would.
    add(&mut index, &batch);

    assert_eq!(index.command_count(), 2, "duplicate invocations merge into one command each");
    let latest = dup.last().unwrap().id;
    assert_eq!(hits(&index, "echo dup"), vec![latest], "index reports the most-recent invocation");
    assert_eq!(hits(&index, "echo other"), vec![other.id]);
}

/// Write-locking `store.db` causes `finish`, `delete`, and `rebuild` to fail cleanly.
///
/// Neither `store`, live `history`, nor the search index is left torn, and retrying each operation
/// after the lock is released succeeds cleanly.
#[rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_locked_record_store_faults_writes_without_leaving_a_torn_state() {
    let env = TestEnv::builder().db_timeout(Duration::from_millis(200)).build().await;
    let mut client = env.history_client().await;
    let existing = env.record(&mut client, "echo existing").await;
    let pending = env.journal.start_cmd(history("echo blocked"));

    let lock = env.lock_record_store().await;

    let Err(finish_err) = env.journal.finish(pending, 0, Duration::from_millis(1)).await else {
        panic!("finish must fail while store.db is write-locked")
    };
    assert!(matches!(finish_err, CmdFinishError::HistoryStoreFailed(_)), "{finish_err:?}");

    let delete_err = env.journal.delete(&[existing], &Search::default()).await.unwrap_err();
    assert!(matches!(delete_err, CmdDeleteError::HistoryStoreFailed(_)), "{delete_err:?}");

    let rebuild_err = env.journal.rebuild(&Search::default()).await.unwrap_err();
    assert!(matches!(rebuild_err, CmdRebuildError::HistoryStoreFailed(_)), "{rebuild_err:?}");

    lock.release().await;

    assert_eq!(env.active_ids().await, HashSet::from([existing]));
    assert_eq!(env.history_records().await.len(), 1);
    assert_eq!(env.index_count(), 1);
    assert_eq!(env.index_hits("echo existing"), vec![existing]);
    assert!(env.index_hits("echo blocked").is_empty());
    assert!(env.journal.get(pending).is_ok());

    // After releasing the lock, finishing, rebuilding, and deleting all succeed cleanly.
    env.journal.finish(pending, 0, Duration::from_millis(1)).await.unwrap();
    env.journal.rebuild(&Search::default()).await.unwrap();
    assert_eq!(env.active_ids().await, HashSet::from([existing, pending]));
    assert_eq!(env.index_count(), 2);

    assert_eq!(env.journal.delete(&[existing], &Search::default()).await.unwrap(), 1);
    assert_eq!(env.active_ids().await, HashSet::from([pending]));
    assert_eq!(env.index_count(), 1);
}

/// A concurrent writer holding the write lock on `store.db` does not block WAL readers:
/// reloading the search index from `store.db` still sees every committed row.
#[rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_write_locked_record_store_does_not_block_index_reloads() {
    let env = TestEnv::builder().build().await;
    let mut client = env.history_client().await;
    let commands: Vec<String> = (0..5).map(|i| format!("echo store {i}")).collect();
    let mut history_ids = Vec::new();
    for cmd in &commands {
        history_ids.push(env.record(&mut client, cmd).await);
    }

    env.clear_index().await;
    assert_eq!(env.index_count(), 0);

    let lock = env.lock_record_store().await;
    env.journal.reload_search_index(&Search::default()).await;
    lock.release().await;

    assert_eq!(env.index_count(), commands.len());
    for (cmd, id) in commands.iter().zip(history_ids.iter()) {
        assert!(env.index_hits(cmd).contains(id), "indexed despite the store write lock: {cmd}");
    }
}
