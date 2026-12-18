//! Tests for local history writes: pushes, deletes, imports, and rebuilds.

use super::*;

#[rstest]
#[tokio::test]
async fn push_finalizes_pending_local_history_row(
    #[future(awt)] atomic_env: AtomicTestEnv,
    #[from(sample_history)] mut pending: History,
) {
    pending.duration = -1;
    pending.exit = -1;
    pending.shell = None;
    HistoryStore::start_pending(&atomic_env.store, &pending).await.unwrap();

    let mut finished = pending.clone();
    finished.duration = 42_000;
    finished.exit = 0;
    finished.shell = Some("zsh".to_owned());

    let pushed = atomic_env.history_store.push(&finished).await.unwrap();
    assert_eq!(pushed.idx, 0);

    let loaded = atomic_env.db.load(finished.id).await.unwrap().expect("live row exists");
    assert_eq!(loaded, finished);

    let series = RecordSeriesKey::new(atomic_env.host_id, RecordTag::History);
    let meta = atomic_env.store.last_meta(&series).await.unwrap().expect("log row exists");
    assert_eq!(meta.id, pushed.record_id);
    assert_eq!(meta.idx, 0);

    let paged =
        page_history_records_for_upload(&atomic_env.store, &series, 0..=0, 10).await.unwrap();
    assert_eq!(paged.len(), 1);
}

#[rstest]
#[tokio::test]
async fn push_batch_delete_batch_and_rebuild_work_atomically(
    #[future(awt)] atomic_env: AtomicTestEnv,
) {
    let histories: Vec<_> = (0..3).map(history_n).collect();
    let pushed = atomic_env.history_store.push_batch(&histories).await.unwrap();
    assert_eq!(pushed.len(), 3);
    assert_eq!(pushed.iter().map(|row| row.idx).collect::<Vec<_>>(), vec![0, 1, 2]);

    let deleted =
        atomic_env.history_store.delete_entries([&histories[0], &histories[2]]).await.unwrap();
    assert_eq!(deleted.len(), 2);
    assert!(deleted.contains(histories[0].id));
    assert!(deleted.contains(histories[2].id));
    assert!(atomic_env.db.load(histories[0].id).await.unwrap().is_none());
    assert_eq!(atomic_env.db.load(histories[1].id).await.unwrap(), Some(histories[1].clone()));
    assert!(atomic_env.db.load(histories[2].id).await.unwrap().is_none());
    assert!(atomic_env.history_store.delete_batch([]).await.unwrap().is_empty());

    let series = RecordSeriesKey::new(atomic_env.host_id, RecordTag::History);
    assert_eq!(atomic_env.store.last_idx(&series).await.unwrap(), Some(4));

    // Corrupt the live rows that records cover, and verify that `rebuild` restores them.
    atomic_env.db.save(&histories[0]).await.unwrap();
    atomic_env.db.delete_rows([histories[1].id]).await.unwrap();
    atomic_env.history_store.rebuild().await.unwrap();
    assert!(atomic_env.db.load(histories[0].id).await.unwrap().is_none());
    assert_eq!(atomic_env.db.load(histories[1].id).await.unwrap(), Some(histories[1].clone()));
}

#[rstest]
#[tokio::test]
async fn push_preserves_finalized_row_and_ignores_unique_collisions(
    #[future(awt)] atomic_env: AtomicTestEnv,
    #[from(sample_history)] mut original: History,
) {
    original.duration = 500;
    original.exit = 0;
    let _ = atomic_env.history_store.push(&original).await.unwrap();

    // A second push with the same id must not overwrite an already-finalized live row.
    let mut overwritten = original.clone();
    overwritten.duration = 999;
    overwritten.exit = 1;
    let _ = atomic_env.history_store.push(&overwritten).await.unwrap();
    assert_eq!(atomic_env.db.load(original.id).await.unwrap(), Some(original.clone()));

    // A distinct id with the same `(timestamp, cwd, command)` stays out of live history, and its
    // push still succeeds.
    let mut duplicate = original.clone();
    duplicate.id = "018cd4fe81757cd2aee65cd7861f9c82".parse().unwrap();
    let dup_pushed = atomic_env.history_store.push(&duplicate).await.unwrap();
    assert_eq!(dup_pushed.idx, 2);
    assert_eq!(atomic_env.db.load(original.id).await.unwrap(), Some(original));
    assert!(atomic_env.db.load(duplicate.id).await.unwrap().is_none());

    // Pushing locally after deleting the same id stores a blanked entry and stays out of live
    // history.
    let mut doomed = history_n(5);
    doomed.command = "export TOKEN=xyz".to_owned();
    let _ = atomic_env.history_store.delete(doomed.id).await.unwrap();
    let late_push = atomic_env.history_store.push(&doomed).await.unwrap();
    assert!(atomic_env.db.load(doomed.id).await.unwrap().is_none());
    let blanked = load_history_entry_by_record_id(&atomic_env.store, late_push.record_id)
        .await
        .unwrap()
        .expect("late push entry exists");
    assert!(blanked.command.is_empty());
    assert!(blanked.cwd.is_empty());
    assert!(blanked.session.is_empty());
}

#[rstest]
#[tokio::test]
async fn rebuild_prefers_finalized_entry_over_earlier_pending_entry(
    #[future(awt)] atomic_env: AtomicTestEnv,
    #[from(sample_history)] mut pending: History,
) {
    pending.duration = -1;
    pending.exit = -1;
    pending.shell = None;

    let mut finalized = pending.clone();
    finalized.duration = 500;
    finalized.exit = 0;
    finalized.shell = Some("zsh".to_owned());

    let _ = atomic_env.history_store.push(&pending).await.unwrap();
    let _ = atomic_env.history_store.push(&finalized).await.unwrap();
    assert_eq!(atomic_env.db.load(finalized.id).await.unwrap(), Some(finalized.clone()));

    atomic_env.history_store.rebuild().await.unwrap();
    assert_eq!(atomic_env.db.load(finalized.id).await.unwrap(), Some(finalized));

    // A soft-deleted pending row in `history` must stay untouched when a live push arrives.
    let mut soft_deleted = history_n(71);
    soft_deleted.duration = -1;
    soft_deleted.exit = -1;
    soft_deleted.deleted_at = Some(pending.timestamp);
    atomic_env.db.save(&soft_deleted).await.unwrap();

    let mut live_update = soft_deleted.clone();
    live_update.duration = 250;
    live_update.exit = 0;
    live_update.deleted_at = None;
    let _ = atomic_env.history_store.push(&live_update).await.unwrap();
    assert_eq!(atomic_env.db.load(soft_deleted.id).await.unwrap(), Some(soft_deleted));
}

/// A live row that an older version wrote without a record.
fn unrecorded_live_row() -> History {
    history_n(91)
}

/// `rebuild` re-derives only the live rows that stored records cover. A live row without a
/// record survives, and a pending row can still be finalized afterwards.
#[rstest]
#[case::pending(pending_live_row())]
#[case::unrecorded(unrecorded_live_row())]
#[tokio::test]
async fn rebuild_keeps_live_rows_without_records(
    #[future(awt)] atomic_env: AtomicTestEnv,
    #[case] unrecorded: History,
) {
    let recorded = history_n(1);
    let _ = atomic_env.history_store.push(&recorded).await.unwrap();
    atomic_env.db.save_bulk([&unrecorded]).await.unwrap();

    for _ in 0..2 {
        atomic_env.history_store.rebuild().await.unwrap();
        assert_eq!(atomic_env.db.load(unrecorded.id).await.unwrap(), Some(unrecorded.clone()));
        assert_eq!(atomic_env.db.load(recorded.id).await.unwrap(), Some(recorded.clone()));
    }

    let finalized = History {
        duration: 500,
        exit: 0,
        ..unrecorded
    };
    let _ = atomic_env.history_store.push(&finalized).await.unwrap();
    atomic_env.history_store.rebuild().await.unwrap();
    assert_eq!(atomic_env.db.load(finalized.id).await.unwrap(), Some(finalized));
}

/// Older clients soft-delete by syncing a create that carries `deleted_at`. Its sensitive
/// fields are blanked on arrival, and `rebuild` blanks such entries that are already stored.
#[rstest]
#[tokio::test]
async fn creates_that_carry_deleted_at_are_blanked(
    #[future(awt)] atomic_env: AtomicTestEnv,
    #[from(sample_history)] base: History,
) {
    let soft_deleted = History {
        command: "export SOFT_SECRET=1".to_owned(),
        cwd: "/secret".to_owned(),
        intent: Some("secret intent".to_owned()),
        deleted_at: Some(base.timestamp),
        ..history_n(85)
    };
    let pushed = atomic_env.history_store.push(&soft_deleted).await.unwrap();
    assert!(atomic_env.db.load(soft_deleted.id).await.unwrap().is_none());

    let assert_blanked = async || {
        let stored = load_history_entry_by_record_id(&atomic_env.store, pushed.record_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored, History {
            command: String::new(),
            cwd: String::new(),
            session: String::new(),
            intent: None,
            ..soft_deleted.clone()
        });
    };
    assert_blanked().await;

    // Restore the content, as an entry that was stored before blanking covered `deleted_at`.
    db::query(
        "update history_entries set command = ?1, cwd = ?2, session = ?3, intent = ?4,
             command_hash = ?6
         where history_id = ?5",
    )
    .bind(&soft_deleted.command)
    .bind(&soft_deleted.cwd)
    .bind(&soft_deleted.session)
    .bind(&soft_deleted.intent)
    .bind(soft_deleted.id)
    .bind(CommandHash::of(&soft_deleted.command))
    .execute(atomic_env.store.sqlite().pool())
    .await
    .unwrap();
    atomic_env.history_store.rebuild().await.unwrap();
    assert_blanked().await;
    assert!(atomic_env.db.load(soft_deleted.id).await.unwrap().is_none());
}

/// The number of records in the history series of `atomic_env`'s host.
async fn history_record_count(atomic_env: &AtomicTestEnv) -> u64 {
    let series = RecordSeriesKey::new(atomic_env.host_id, RecordTag::History);
    atomic_env.store.last_idx(&series).await.unwrap().map_or(0, |idx| idx + 1)
}

/// A pending row stays out of the record store. `cancel_pending` removes it once, and leaves
/// a finished row in place.
#[rstest]
#[tokio::test]
async fn pending_rows_start_and_cancel_without_records(#[future(awt)] atomic_env: AtomicTestEnv) {
    let pending = pending_live_row();
    HistoryStore::start_pending(&atomic_env.store, &pending).await.unwrap();
    assert_eq!(atomic_env.db.load(pending.id).await.unwrap(), Some(pending.clone()));
    assert_eq!(history_record_count(&atomic_env).await, 0);

    let cancel = HistoryStore::cancel_pending(&atomic_env.store, pending.id).await.unwrap();
    assert_eq!(cancel, PendingCancel::Cancelled);
    assert!(atomic_env.db.load(pending.id).await.unwrap().is_none());
    let again = HistoryStore::cancel_pending(&atomic_env.store, pending.id).await.unwrap();
    assert_eq!(again, PendingCancel::NothingPending);

    let finished = history_n(1);
    let _ = atomic_env.history_store.push(&finished).await.unwrap();
    let cancel = HistoryStore::cancel_pending(&atomic_env.store, finished.id).await.unwrap();
    assert_eq!(cancel, PendingCancel::NothingPending);
    assert_eq!(atomic_env.db.load(finished.id).await.unwrap(), Some(finished));
}

/// `import_batch` records every imported entry together with its live row.
///
/// An import of copies with new ids keeps the record count, because each copy repeats the
/// `(timestamp, cwd, command)` of a live entry.
#[rstest]
#[tokio::test]
async fn import_batch_records_each_new_entry_once(#[future(awt)] atomic_env: AtomicTestEnv) {
    let imported: Vec<History> = (0..=APPEND_BATCH_SIZE).map(history_n).collect();
    let expected = u64::conv(imported.len());

    atomic_env.history_store.import_batch(&imported).await.unwrap();
    assert_eq!(history_record_count(&atomic_env).await, expected);
    assert_eq!(atomic_env.db.history_count(false).await.unwrap(), i64::conv(imported.len()));

    let reimported: Vec<History> = imported
        .iter()
        .map(|history| History {
            id: HistoryId::new(atuin_common::utils::uuid_v7()),
            ..history.clone()
        })
        .collect();
    atomic_env.history_store.import_batch(&reimported).await.unwrap();
    assert_eq!(history_record_count(&atomic_env).await, expected);

    atomic_env.history_store.rebuild().await.unwrap();
    for history in &imported {
        assert_eq!(atomic_env.db.load(history.id).await.unwrap().as_ref(), Some(history));
    }
}

/// A statement that looks for a live entry that conflicts with a write.
#[derive(Debug, Clone, Copy)]
enum ConflictLookup {
    /// The lookup against bound values, which an import runs before it records a history.
    BoundValues,
    /// The lookup against the columns of an entry, which push, sync and import run to make the
    /// entry live.
    EntryColumns,
}

/// Each lookup for a live entry that conflicts with a write probes an index, so that writes stay
/// fast in a large history.
#[rstest]
#[case::bound_values(ConflictLookup::BoundValues)]
#[case::entry_columns(ConflictLookup::EntryColumns)]
#[tokio::test]
async fn live_conflict_lookups_use_indexes(
    #[case] lookup: ConflictLookup,
    #[future(awt)] atomic_env: AtomicTestEnv,
    #[from(sample_history)] history: History,
) {
    #[derive(sqlx::FromRow)]
    struct PlanRow {
        detail: String,
    }

    let pool = atomic_env.store.sqlite().pool();
    let plan: Vec<PlanRow> = match lookup {
        ConflictLookup::BoundValues => {
            db::query_as(sqlx::AssertSqlSafe(format!("explain query plan {NO_LIVE_CONFLICT_SQL}")))
                .bind(history.id)
                .bind(i64::conv(history.timestamp.as_nanosecond()))
                .bind(history.cwd.as_str())
                .bind(history.command.as_str())
                .fetch_all(pool)
                .await
                .unwrap()
        }
        ConflictLookup::EntryColumns => {
            let pushed = atomic_env.history_store.push(&history).await.unwrap();
            db::query_as(sqlx::AssertSqlSafe(format!("explain query plan {MAKE_ENTRY_LIVE_SQL}")))
                .bind(pushed.record_id.0.as_bytes().as_slice())
                .fetch_all(pool)
                .await
                .unwrap()
        }
    };
    let plan: Vec<&str> = plan.iter().map(|row| row.detail.as_str()).collect();

    assert!(
        plan.iter().any(|detail| detail.contains("idx_history_entries_history_id")),
        "expected the id lookup to search idx_history_entries_history_id: {plan:?}"
    );
    assert!(
        plan.iter().any(|detail| detail.contains("idx_history_live_")),
        "expected the (timestamp, cwd, command) lookup to search a live index: {plan:?}"
    );
    // SQLite explains a `select` without a `from` clause as `SCAN CONSTANT ROW`. That scan reads a
    // single constant row, so the scan stays cheap.
    assert!(
        !plan.iter().any(|detail| detail.starts_with("SCAN") && *detail != "SCAN CONSTANT ROW"),
        "expected every lookup to search an index: {plan:?}"
    );
}

/// A `delete_batch` whose second transaction fails reports what the first transaction deleted
/// durably, and the failed transaction rolls back.
#[rstest]
#[tokio::test]
async fn delete_batch_reports_committed_batches_on_failure(
    #[future(awt)] atomic_env: AtomicTestEnv,
) {
    let first = history_n(1);
    let poison = history_n(2);
    let _ = atomic_env.history_store.push_batch([&first, &poison]).await.unwrap();
    db::query(
        "create trigger fail_poison before update on history_entries
         when old.live = 1 and new.live = 0 and old.command = 'command 2'
         begin select raise(abort, 'no'); end",
    )
    .execute(atomic_env.store.sqlite().pool())
    .await
    .unwrap();
    // The repeats fill the first transaction, so `poison` lands in the second one.
    let mut ids = vec![first.id; HistoryStore::BATCH_SIZE];
    ids.push(poison.id);

    let err = atomic_env.history_store.delete_batch(ids).await.unwrap_err();

    assert_eq!(err.committed_ids, HistoryStore::BATCH_SIZE);
    assert_eq!(err.committed.len(), 1);
    assert!(err.committed.contains(first.id));
    assert!(atomic_env.db.load(first.id).await.unwrap().is_none());
    assert_eq!(atomic_env.db.load(poison.id).await.unwrap(), Some(poison));
    assert_eq!(history_record_count(&atomic_env).await, 2 + u64::conv(HistoryStore::BATCH_SIZE));
}
