//! What a user gets from `atuin history prune/dedup`, `atuin search --delete` and the TUI delete
//! key now that the daemon owns deletion: exact row removal, a search index that forgets
//! immediately, tombstones that reach other machines, rows that survive a failed attempt, and
//! captured output that goes with its entry and is never accepted for an entry that is gone.
#![cfg(unix)]

mod common;

use std::collections::HashSet;
use std::time::Duration;

use atuin_client::history::HistoryId;
use atuin_client::history::store::HistoryRecord;
use atuin_client::settings::{CaptureLimits, OutputCapture, Search};
use atuin_common::secrets::files::SensitiveFiles;
use atuin_daemon::grpc::history::pb::RegisterCommandOutputRequest;
use atuin_daemon::grpc::history::pb::tail_history_reply::Event;
use atuin_daemon::{CmdDeleteError, CmdFinishError, RegisterOutputError};
use common::{TestEnv, capture, history};
use easy_cast::Conv;
use rstest::*;
use tonic::Code;

#[fixture]
async fn env() -> TestEnv {
    TestEnv::builder().build().await
}

/// Which ids a delete batch names, relative to what the daemon knows.
#[derive(Debug, Clone, Copy)]
enum Target {
    Persisted,
    InFlight,
    Unknown,
    /// The same persisted id twice in one batch.
    PersistedTwice,
}

/// `deleted` counts every id the daemon processed, in-flight ones are cancelled instead of
/// tombstoned, and unknown ids get a tombstone anyway (idempotent from the user's view).
#[rstest]
#[case::persisted(&[Target::Persisted], 1, 1, 0)]
#[case::in_flight(&[Target::InFlight], 1, 0, 1)]
#[case::unknown(&[Target::Unknown], 1, 1, 0)]
#[case::duplicate_in_batch(&[Target::PersistedTwice], 2, 2, 0)]
#[case::mixed(&[Target::Persisted, Target::InFlight, Target::Unknown], 3, 2, 1)]
#[tokio::test]
async fn delete_reports_every_id_it_processed(
    #[future(awt)] env: TestEnv,
    #[case] targets: &[Target],
    #[case] expected_deleted: u64,
    #[case] expected_tombstones: usize,
    #[case] expected_cancelled: usize,
) {
    let mut client = env.history_client().await;
    let mut tail = client.tail_history().await.unwrap();

    let mut ids = Vec::new();
    let mut persisted = Vec::new();
    for target in targets {
        match target {
            Target::Persisted => {
                let id = env.record(&mut client, "echo persisted").await;
                persisted.push(id);
                ids.push(id);
            }
            Target::PersistedTwice => {
                let id = env.record(&mut client, "echo twice").await;
                persisted.push(id);
                ids.extend([id, id]);
            }
            Target::InFlight => {
                let reply = client.start_history(history("sleep 999")).await.unwrap();
                ids.push(reply.id.unwrap().try_into().unwrap());
            }
            Target::Unknown => ids.push(HistoryId::from_bytes([0xAB; 16])),
        }
    }
    // Drain the Started/Ended events the setup produced.
    let setup_events = targets
        .iter()
        .map(|t| match t {
            Target::Persisted | Target::PersistedTwice => 2,
            Target::InFlight => 1,
            Target::Unknown => 0,
        })
        .sum::<usize>();
    for _ in 0..setup_events {
        tail.message().await.unwrap().unwrap();
    }

    let reply = client.delete_history(ids.clone()).await.unwrap();

    assert_eq!(reply.deleted, expected_deleted);
    assert_eq!(env.active_rows().await, 0, "no named row may survive");
    for id in &persisted {
        assert!(env.history_db.load(*id).await.unwrap().is_none());
    }
    let tombstones = env
        .history_records()
        .await
        .into_iter()
        .filter(|r| matches!(r, HistoryRecord::Delete(_)))
        .count();
    assert_eq!(tombstones, expected_tombstones);

    for _ in 0..expected_cancelled {
        let event = tokio::time::timeout(Duration::from_secs(2), tail.message())
            .await
            .expect("cancelled event for an in-flight delete")
            .unwrap()
            .unwrap();
        assert!(matches!(event.event, Some(Event::Cancelled(_))), "{event:?}");
    }
    // No extra `Cancelled` event beyond the expected count -- e.g. a delete double-cancelling an
    // in-flight id would show up here instead of just happening to match the round count above.
    let extra = tokio::time::timeout(Duration::from_millis(200), tail.message()).await;
    assert!(
        extra.is_err(),
        "unexpected extra tail event after {expected_cancelled} cancellations: {extra:?}"
    );
    for id in &ids {
        assert!(env.journal.get(*id).is_err(), "{id} must no longer be in flight");
    }
}

/// An empty batch is a no-op: nothing written, and the index is not rebuilt (a sentinel command
/// that exists only in the index survives).
#[rstest]
#[tokio::test]
async fn empty_delete_does_nothing(#[future(awt)] env: TestEnv) {
    let mut client = env.history_client().await;
    env.record(&mut client, "echo real").await;
    env.index_only(&[history("index-only sentinel")]).await;
    assert_eq!(env.index_count(), 2);

    let reply = client.delete_history(vec![]).await.unwrap();

    assert_eq!(reply.deleted, 0);
    assert_eq!(env.index_count(), 2, "no rebuild may run for an empty batch");
    assert!(env.history_records().await.iter().all(|r| matches!(r, HistoryRecord::Create(_))));
}

/// Deleting the newest invocation of a command makes search point at the next newest one, and
/// deleting the last invocation makes the command disappear.
#[rstest]
#[tokio::test]
async fn search_follows_the_surviving_invocations(#[future(awt)] env: TestEnv) {
    let mut client = env.history_client().await;
    let mut search = env.search_client().await;
    let now = jiff::Timestamp::now();
    let first =
        env.record_at(&mut client, "cargo build --release", now - Duration::from_secs(3)).await;
    let second =
        env.record_at(&mut client, "cargo build --release", now - Duration::from_secs(2)).await;
    let third =
        env.record_at(&mut client, "cargo build --release", now - Duration::from_secs(1)).await;
    assert_eq!(env.rpc_hits(&mut search, "cargo build").await, vec![third]);

    client.delete_history(vec![third]).await.unwrap();
    assert_eq!(env.rpc_hits(&mut search, "cargo build").await, vec![second]);

    client.delete_history(vec![second, first]).await.unwrap();
    assert!(env.rpc_hits(&mut search, "cargo build").await.is_empty());
    assert_eq!(env.index_count(), 0);
}

/// A delete rebuilds just the commands that it touched in the index, however many there are. A
/// sentinel that exists only in the index then survives, because the index wasn't reloaded from the
/// db. Search forgets the deleted commands and keeps the rest.
#[rstest]
#[case::one_command(1)]
#[case::many_commands(101)]
#[tokio::test]
async fn delete_rebuilds_only_the_commands_it_touched(
    #[future(awt)] env: TestEnv,
    #[case] commands: usize,
) {
    let mut client = env.history_client().await;
    let mut doomed = Vec::new();
    for i in 0..commands {
        doomed.push(env.record(&mut client, &format!("echo doomed {i}")).await);
    }
    let kept = env.record(&mut client, "echo kept").await;
    env.index_only(&[history("index-only sentinel")]).await;

    client.delete_history(doomed).await.unwrap();

    assert!(env.index_hits("doomed").is_empty());
    assert_eq!(env.index_hits("kept"), vec![kept]);
    assert!(!env.index_hits("sentinel").is_empty(), "the index wasn't reloaded");
}

/// A delete reloads the index when some of its rows are already gone from the history db. A retry
/// after a partial failure is one such delete. The earlier attempt removed some rows, but their
/// commands are still in the index.
#[rstest]
#[tokio::test]
async fn delete_reloads_the_index_when_rows_are_already_gone(#[future(awt)] env: TestEnv) {
    let mut client = env.history_client().await;
    let gone = env.record(&mut client, "echo vanished").await;
    let doomed = env.record(&mut client, "echo doomed").await;
    let kept = env.record(&mut client, "echo kept").await;
    // An earlier attempt removed this row, but it failed before it updated the index.
    env.history_db.delete_rows([gone]).await.unwrap();
    assert_eq!(env.index_hits("vanished"), vec![gone]);

    client.delete_history(vec![gone, doomed]).await.unwrap();

    assert!(env.index_hits("vanished").is_empty());
    assert!(env.index_hits("doomed").is_empty());
    assert_eq!(env.index_hits("kept"), vec![kept]);
}

/// Every delete appends exactly one tombstone per id, contiguously after the creates, and a
/// second machine replaying the store ends up with the same rows as this one.
#[rstest]
#[case::one_at_a_time(false)]
#[case::one_batch(true)]
#[tokio::test]
async fn tombstones_are_contiguous_and_replay_identically(
    #[future(awt)] env: TestEnv,
    #[case] batched: bool,
) {
    let mut client = env.history_client().await;
    let ids: Vec<HistoryId> = {
        let mut v = Vec::new();
        for i in 0..5 {
            v.push(env.record(&mut client, &format!("echo {i}")).await);
        }
        v
    };
    let doomed = [ids[0], ids[2], ids[4]];

    if batched {
        client.delete_history(doomed.to_vec()).await.unwrap();
    } else {
        for id in doomed {
            client.delete_history(vec![id]).await.unwrap();
        }
    }

    assert_eq!(env.record_idxs().await, (0..8).collect::<Vec<u64>>());
    let deletes: Vec<HistoryId> = env
        .history_records()
        .await
        .into_iter()
        .filter_map(|r| match r {
            HistoryRecord::Delete(id) => Some(id),
            HistoryRecord::Create(_) => None,
        })
        .collect();
    assert_eq!(deletes, doomed.to_vec());

    let survivors: HashSet<HistoryId> = [ids[1], ids[3]].into();
    assert_eq!(env.active_ids().await, survivors);
    let other_machine = env.fresh_db_from_store().await;
    let mut pager = other_machine.all_paged(100, false);
    let mut replayed = HashSet::new();
    while let Some(page) = pager.next().await.unwrap() {
        replayed.extend(page.into_iter().map(|h| h.id));
    }
    assert_eq!(replayed, survivors, "another machine must see the same survivors");
}

/// When `store.db` cannot be written, the delete fails atomically and leaves every layer intact.
///
/// Tombstones are not written, live rows remain untouched, the index is unchanged, and retrying
/// after recovery completes the deletion.
#[rstest]
#[tokio::test]
async fn delete_failure_keeps_rows_until_retry(#[future(awt)] env: TestEnv) {
    let mut client = env.history_client().await;
    let a = env.record(&mut client, "echo a").await;
    let b = env.record(&mut client, "echo b").await;

    let lock = env.lock_record_store().await;
    let err = env.journal.delete(&[a, b], &Search::default()).await.unwrap_err();
    assert!(matches!(err, CmdDeleteError::HistoryStoreFailed(_)), "{err}");
    assert_eq!(env.active_ids().await, HashSet::from([a, b]));
    assert_eq!(env.index_count(), 2);
    assert_eq!(deletes(&env).await, 0, "failed delete must not write tombstones");
    lock.release().await;

    assert_eq!(env.journal.delete(&[a, b], &Search::default()).await.unwrap(), 2);
    assert!(env.active_ids().await.is_empty());
    assert_eq!(deletes(&env).await, 2);
    assert_eq!(env.index_count(), 0);
}

/// When `store.db` is write-locked, `finish` fails atomically and leaves the command in flight.
///
/// Neither `store`, live `history`, nor the search index receives an entry, and retrying after the
/// lock is released persists everything once.
#[rstest]
#[tokio::test]
async fn failed_store_write_keeps_the_command_in_flight(#[future(awt)] env: TestEnv) {
    let id = env.journal.start_cmd(history("echo flaky"));

    let lock = env.lock_record_store().await;
    let Err(err) = env.journal.finish(id, 0, Duration::from_millis(1)).await else {
        panic!("finish must fail while the record store is locked")
    };
    assert!(matches!(err, CmdFinishError::HistoryStoreFailed(_)), "{err:?}");
    assert!(env.journal.get(id).is_ok(), "the command must still be in flight");
    assert!(env.active_ids().await.is_empty(), "live history must stay empty on failed push");
    assert_eq!(creates(&env).await, 0, "record store must stay empty on failed push");
    assert_eq!(env.index_count(), 0, "nothing may be indexed before persistence succeeds");
    lock.release().await;

    env.journal.finish(id, 0, Duration::from_millis(1)).await.unwrap();
    assert!(env.journal.get(id).is_err());
    assert_eq!(env.active_ids().await, HashSet::from([id]));
    assert_eq!(creates(&env).await, 1, "exactly one create record after the retry");
    assert_eq!(env.index_count(), 1);
}

/// A failure when making the new entry live inside `store.db` rolls back the transaction.
///
/// Neither `store` nor live history is written, the command stays in flight, and retrying after
/// the fault clears persists atomically.
#[rstest]
#[tokio::test]
async fn failed_make_live_rolls_back_atomically(#[future(awt)] env: TestEnv) {
    let id = env.journal.start_cmd(history("echo atomic-rollback"));
    env.exec_on_store_db(
        "create trigger fail_make_live before update on history_entries when old.live = 0 and \
         new.live = 1 begin select raise(abort, 'no'); end",
    )
    .await;

    let Err(err) = env.journal.finish(id, 0, Duration::from_millis(1)).await else {
        panic!("finish must fail when making the entry live aborts")
    };
    assert!(matches!(err, CmdFinishError::HistoryStoreFailed(_)), "{err:?}");
    assert!(env.journal.get(id).is_ok(), "command remains in flight after rollback");
    assert_eq!(creates(&env).await, 0, "the create record rolled back with the entry");
    assert!(env.active_ids().await.is_empty(), "live history stayed empty");
    assert_eq!(env.index_count(), 0, "index stayed empty");

    env.exec_on_store_db("drop trigger fail_make_live").await;
    env.journal.finish(id, 0, Duration::from_millis(1)).await.unwrap();
    assert!(env.journal.get(id).is_err());
    assert_eq!(creates(&env).await, 1);
    assert_eq!(env.active_ids().await, HashSet::from([id]));
    assert_eq!(env.index_count(), 1);
}

/// Output arriving after a failed `finish` is kept because the command stays in flight.
///
/// Deleting the command discards that output and causes subsequent captures to be refused.
#[rstest]
#[tokio::test]
async fn output_after_a_failed_finish_is_kept_while_in_flight(#[future(awt)] env: TestEnv) {
    let output = OutputCapture::Enabled(CaptureLimits::default());
    let files = SensitiveFiles::default();
    let id = env.journal.start_cmd(history("echo flaky"));

    let lock = env.lock_record_store().await;
    let Err(err) = env.journal.finish(id, 0, Duration::from_millis(1)).await else {
        panic!("finish must fail while store.db is locked")
    };
    assert!(matches!(err, CmdFinishError::HistoryStoreFailed(_)), "{err:?}");
    lock.release().await;

    env.journal
        .register_command_output(id, capture("flaky output"), &output, &files)
        .await
        .unwrap();
    assert!(env.journal.get_command_output(id).await.unwrap().is_some());

    assert_eq!(env.journal.delete(&[id], &Search::default()).await.unwrap(), 1);
    assert_eq!(
        deletes(&env).await,
        0,
        "cancelling an in-flight command does not write a tombstone"
    );
    let err = env
        .journal
        .register_command_output(id, capture("late"), &output, &files)
        .await
        .unwrap_err();
    assert!(matches!(err, RegisterOutputError::NotLive(_)), "{err:?}");
    assert!(env.journal.get_command_output(id).await.unwrap().is_none());
}

/// Dropping a direct `HistoryJournal::finish` future during a write-lock wait rolls back cleanly.
///
/// Neither `store` nor live `history` is written, the command remains in flight, output is still
/// accepted, and deleting the command cancels it without writing a tombstone.
#[rstest]
#[tokio::test]
async fn dropped_finish_waiting_on_locked_store_rolls_back_atomically(#[future(awt)] env: TestEnv) {
    let output = OutputCapture::Enabled(CaptureLimits::default());
    let files = SensitiveFiles::default();
    let id = env.journal.start_cmd(history("echo dropped"));

    let lock = env.lock_record_store().await;
    let finish = env.journal.finish(id, 0, Duration::from_millis(1));
    assert!(tokio::time::timeout(Duration::from_millis(200), finish).await.is_err());
    lock.release().await;

    assert_eq!(creates(&env).await, 0, "uncommitted finish leaves store empty");
    assert!(env.active_ids().await.is_empty(), "uncommitted finish leaves live history empty");
    assert_eq!(env.index_count(), 0, "uncommitted finish indexes nothing");
    assert!(env.journal.get(id).is_ok(), "command remains in flight");

    env.journal.register_command_output(id, capture("output"), &output, &files).await.unwrap();
    assert_eq!(env.journal.delete(&[id], &Search::default()).await.unwrap(), 1);
    assert_eq!(
        deletes(&env).await,
        0,
        "cancelling an in-flight command does not write a tombstone"
    );
    assert!(env.journal.get_command_output(id).await.unwrap().is_none());
}

async fn creates(env: &TestEnv) -> usize {
    env.history_records().await.iter().filter(|r| matches!(r, HistoryRecord::Create(_))).count()
}

async fn deletes(env: &TestEnv) -> usize {
    env.history_records().await.iter().filter(|r| matches!(r, HistoryRecord::Delete(_))).count()
}

/// Deleting an entry also forgets its captured output, whether the command had finished or was
/// still in flight when the output was registered.
#[rstest]
#[tokio::test]
async fn delete_forgets_captured_output(
    #[future(awt)] env: TestEnv,
    #[values(true, false)] finished: bool,
) {
    let id = env.journal.start_cmd(history("echo secret"));
    if finished {
        env.journal.finish(id, 0, Duration::from_millis(1)).await.unwrap();
    }
    env.journal
        .register_command_output(
            id,
            capture("secret output"),
            &OutputCapture::Enabled(CaptureLimits::default()),
            &atuin_common::secrets::files::SensitiveFiles::default(),
        )
        .await
        .unwrap();
    assert!(env.journal.get_command_output(id).await.unwrap().is_some());

    assert_eq!(env.journal.delete(&[id], &Search::default()).await.unwrap(), 1);

    assert!(
        env.journal.get_command_output(id).await.unwrap().is_none(),
        "captured output must be forgotten with the entry (finished = {finished})"
    );
}

/// The same guarantee through the RPCs a shell and the AI tools use: after `delete_history`,
/// `get_command_output` reports the output as not found.
#[rstest]
#[tokio::test]
async fn delete_history_rpc_forgets_captured_output(#[future(awt)] env: TestEnv) {
    let mut client = env.history_client().await;
    let id = env.record(&mut client, "echo secret").await;
    let output = "secret output";
    client
        .register_command_output(id, output, None, u64::conv(output.len()), 80, 24)
        .await
        .unwrap();
    assert!(client.get_command_output(id, vec![]).await.unwrap().is_some());

    assert_eq!(client.delete_history(vec![id]).await.unwrap().deleted, 1);

    assert!(
        client.get_command_output(id, vec![]).await.unwrap().is_none(),
        "deleting the entry must also delete its captured output"
    );
}

/// Output may only be registered for a command the daemon knows about. A deleted id -- persisted
/// or still in flight when it was deleted -- and an id that never existed are refused, and nothing
/// is stored for them.
#[rstest]
#[tokio::test]
async fn output_for_a_deleted_or_unknown_id_is_refused(
    #[future(awt)] env: TestEnv,
    #[values(true, false)] finished: bool,
) {
    let deleted = env.journal.start_cmd(history("echo secret"));
    if finished {
        env.journal.finish(deleted, 0, Duration::from_millis(1)).await.unwrap();
    }
    assert_eq!(env.journal.delete(&[deleted], &Search::default()).await.unwrap(), 1);
    let unknown = HistoryId::from_bytes([0xCD; 16]);

    for id in [deleted, unknown] {
        let err = env
            .journal
            .register_command_output(
                id,
                capture("late"),
                &OutputCapture::Enabled(CaptureLimits::default()),
                &atuin_common::secrets::files::SensitiveFiles::default(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, RegisterOutputError::NotLive(_)), "{id}: {err}");
        assert!(env.journal.get_command_output(id).await.unwrap().is_none(), "{id}");
    }
}

/// The refusal reaches the wire as `NOT_FOUND`.
#[rstest]
#[tokio::test]
async fn refused_output_is_not_found_over_the_wire(#[future(awt)] env: TestEnv) {
    let mut raw = env.raw_history_client().await;
    let status = raw
        .register_command_output(RegisterCommandOutputRequest {
            history_id: Some(HistoryId::from_bytes([0xCD; 16]).into()),
            capture: Some(capture("late").into()),
        })
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::NotFound, "{status}");
}

/// Cancelling a command discards the output already captured for it, and output arriving after
/// the cancel is refused.
#[rstest]
#[tokio::test]
async fn cancel_discards_captured_output(#[future(awt)] env: TestEnv) {
    let id = env.journal.start_cmd(history("echo failed"));
    env.journal
        .register_command_output(
            id,
            capture("boom"),
            &OutputCapture::Enabled(CaptureLimits::default()),
            &atuin_common::secrets::files::SensitiveFiles::default(),
        )
        .await
        .unwrap();
    assert!(env.journal.get_command_output(id).await.unwrap().is_some());

    env.journal.cancel(id).await.unwrap();

    assert!(env.journal.get_command_output(id).await.unwrap().is_none());
    let err = env
        .journal
        .register_command_output(
            id,
            capture("late"),
            &OutputCapture::Enabled(CaptureLimits::default()),
            &atuin_common::secrets::files::SensitiveFiles::default(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, RegisterOutputError::NotLive(_)), "{err}");
}

/// Output that arrives while a delete is part-way through -- after the delete removed the stored
/// output but before it removed the history record -- is refused rather than stored, so it cannot
/// outlive the entry. Locking the record store holds the delete at exactly that point.
#[rstest]
#[tokio::test]
async fn output_arriving_mid_delete_is_refused(#[future(awt)] env: TestEnv) {
    let mut client = env.history_client().await;
    let id = env.record(&mut client, "echo secret").await;

    let lock = env.lock_record_store().await;
    let journal = env.journal.clone();
    let delete = tokio::spawn(async move { journal.delete(&[id], &Search::default()).await });
    // Let the delete claim the id, remove its (absent) output, and block on the locked record
    // store. The harness's default db timeout is 5s, far beyond this wait.
    tokio::time::sleep(Duration::from_millis(200)).await;

    let err = env
        .journal
        .register_command_output(
            id,
            capture("late"),
            &OutputCapture::Enabled(CaptureLimits::default()),
            &atuin_common::secrets::files::SensitiveFiles::default(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, RegisterOutputError::NotLive(_)), "{err}");

    lock.release().await;
    assert_eq!(delete.await.unwrap().unwrap(), 1);
    assert!(env.journal.get_command_output(id).await.unwrap().is_none());
    assert!(env.history_db.load(id).await.unwrap().is_none());
}

/// A delete the client abandons mid-call (its RPC future dropped, as tonic does when the client
/// disconnects) still runs to completion: the row, the stored output, and the claim on the id are
/// released together, never left half-done.
#[rstest]
#[tokio::test]
async fn abandoned_delete_still_completes(#[future(awt)] env: TestEnv) {
    let mut client = env.history_client().await;
    let id = env.record(&mut client, "echo secret").await;
    let output = "secret";
    client
        .register_command_output(id, output, None, u64::conv(output.len()), 80, 24)
        .await
        .unwrap();

    let lock = env.lock_record_store().await;
    // Let the RPC reach the daemon and block on the locked record store, then drop the client
    // call. Dropping it resets the stream, which is how tonic learns a client went away and drops
    // the handler future.
    let abandoned =
        tokio::time::timeout(Duration::from_millis(200), client.delete_history(vec![id])).await;
    assert!(abandoned.is_err(), "the delete must still be waiting on the record store");
    lock.release().await;

    // The detached delete finishes on its own.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while env.history_db.load(id).await.unwrap().is_some() {
        assert!(tokio::time::Instant::now() < deadline, "abandoned delete never completed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(env.journal.get_command_output(id).await.unwrap().is_none());
    let err = env
        .journal
        .register_command_output(
            id,
            capture("late"),
            &OutputCapture::Enabled(CaptureLimits::default()),
            &atuin_common::secrets::files::SensitiveFiles::default(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, RegisterOutputError::NotLive(_)), "{err}");
}
