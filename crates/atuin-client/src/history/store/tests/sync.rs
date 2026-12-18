//! Tests for applying synced history pages and paging history records for upload.

use super::*;

#[rstest]
#[tokio::test]
async fn delete_blanks_history_entries_and_handles_out_of_order_create(
    #[future(awt)] atomic_env: AtomicTestEnv,
    #[from(sample_history)] mut h1: History,
) {
    h1.command = "export SECRET=123".to_owned();
    h1.cwd = "/secret".to_owned();
    h1.intent = Some("ops".to_owned());

    let pushed = atomic_env.history_store.push(&h1).await.unwrap();
    let deleted = atomic_env.history_store.delete(h1.id).await.unwrap();
    assert!(deleted.contains(h1.id));
    assert!(deleted.commands().contains("export SECRET=123"));
    assert!(atomic_env.db.load(h1.id).await.unwrap().is_none());

    let blanked = load_history_entry_by_record_id(&atomic_env.store, pushed.record_id)
        .await
        .unwrap()
        .expect("history_entries row remains");
    assert_eq!(blanked.id, h1.id);
    assert_eq!(blanked.timestamp, h1.timestamp);
    assert_eq!(blanked.cmd_origin, h1.cmd_origin);
    assert_eq!(blanked.author, h1.author);
    assert!(blanked.command.is_empty());
    assert!(blanked.cwd.is_empty());
    assert!(blanked.intent.is_none());
    assert!(blanked.session.is_empty());

    let mut h2 = history_n(2);
    h2.command = "export OTHER_SECRET=456".to_owned();
    h2.cwd = "/other-secret".to_owned();
    h2.intent = Some("deploy".to_owned());
    let remote_host = HostId(atuin_common::utils::uuid_v7());
    let key = paseto_v4::Key::from([9u8; 32]);

    let delete_record = Record::builder()
        .host(Host::new(remote_host))
        .idx(0)
        .tag(RecordTag::History)
        .version(RecordVersion::V2)
        .data(HistoryRecord::Delete(h2.id).serialize().unwrap())
        .build()
        .encrypt(&key);
    let create_record = Record::builder()
        .host(Host::new(remote_host))
        .idx(1)
        .tag(RecordTag::History)
        .version(RecordVersion::V2)
        .data(HistoryRecord::Create(h2.clone()).serialize().unwrap())
        .build()
        .encrypt(&key);
    let create_record_id = create_record.id;

    let delete_entry =
        decode_synced_history_record(delete_record, &DecryptionKey::new(key.clone()));
    let create_entry =
        decode_synced_history_record(create_record, &DecryptionKey::new(key.clone()));

    let _ = apply_synced_history_page(&atomic_env.store, [delete_entry]).await.unwrap();
    let _ = apply_synced_history_page(&atomic_env.store, [create_entry]).await.unwrap();

    assert!(atomic_env.db.load(h2.id).await.unwrap().is_none());
    let blanked_h2 = load_history_entry_by_record_id(&atomic_env.store, create_record_id)
        .await
        .unwrap()
        .expect("out-of-order create row exists");
    assert_eq!(blanked_h2.id, h2.id);
    assert!(blanked_h2.command.is_empty());
    assert!(blanked_h2.cwd.is_empty());
    assert!(blanked_h2.intent.is_none());
    assert!(blanked_h2.session.is_empty());

    atomic_env.history_store.rebuild().await.unwrap();
    assert!(atomic_env.db.load(h1.id).await.unwrap().is_none());
    assert!(atomic_env.db.load(h2.id).await.unwrap().is_none());
}

#[rstest]
#[tokio::test]
async fn page_history_records_for_upload_round_trips_decoded_rows_and_refuses_pending_rows(
    #[future(awt)] atomic_env: AtomicTestEnv,
) {
    let key = paseto_v4::Key::from([0x55u8; 32]);
    let series = RecordSeriesKey::new(atomic_env.host_id, RecordTag::History);

    let h0 = history_n(60);
    let h1 = history_n(61);
    let _ = atomic_env.history_store.push(&h0).await.unwrap(); // idx 0
    let _ = atomic_env.history_store.delete(h0.id).await.unwrap(); // idx 1

    // idx 2: legacy encrypted create that isn't migrated yet
    let legacy = Record::builder()
        .host(Host::new(atomic_env.host_id))
        .idx(2)
        .tag(RecordTag::History)
        .version(RecordVersion::V2)
        .data(HistoryRecord::Create(h1.clone()).serialize().unwrap())
        .build()
        .encrypt(&key);
    atomic_env.store.push_legacy_record(&legacy).await.unwrap();

    // idx 3: skipped row
    let skipped = crate::record::SkippedRecord {
        id: RecordId(atuin_common::utils::uuid_v7()),
        idx: 3,
        host: atomic_env.host_id,
        tag: RecordTag::History,
        timestamp: 1_700_000_000_000_000_003,
        version: RecordVersion::V3,
        reason: SkipReason::UnknownVersion,
    };
    atomic_env.store.push_skipped([&skipped]).await.unwrap();

    let page =
        page_history_records_for_upload(&atomic_env.store, &series, 0..=3, 10).await.unwrap();
    assert_eq!(page.iter().map(StoredHistoryRecord::idx).collect::<Vec<_>>(), vec![0, 1, 2, 3]);

    let [create, delete, pending, skipped] = <[_; 4]>::try_from(page).unwrap();
    assert!(pending.into_encrypted_record(&key).is_err());
    assert_eq!(skipped.into_encrypted_record(&key).unwrap(), None);

    // idx 0 was blanked when idx 1 deleted it, so re-upload sends a valid blanked create.
    let dec0 = create.into_encrypted_record(&key).unwrap().unwrap().decrypt(&key).unwrap();
    match HistoryRecord::deserialize(&dec0.data, &dec0.version).unwrap() {
        HistoryRecord::Create(blanked) => {
            assert_eq!(blanked.id, h0.id);
            assert!(blanked.command.is_empty());
            assert!(blanked.cwd.is_empty());
            assert!(blanked.session.is_empty());
        }
        other @ HistoryRecord::Delete(_) => panic!("expected blanked Create, got {other:?}"),
    }

    let dec1 = delete.into_encrypted_record(&key).unwrap().unwrap().decrypt(&key).unwrap();
    assert_eq!(
        HistoryRecord::deserialize(&dec1.data, &dec1.version).unwrap(),
        HistoryRecord::Delete(h0.id)
    );
}

/// A synced create that finalizes a pending live row lists the row as created and the pending
/// row's command as changed, because an index may already hold the pending row.
#[rstest]
#[tokio::test]
async fn synced_create_that_replaces_a_pending_row_changes_its_command(
    #[future(awt)] atomic_env: AtomicTestEnv,
) {
    let pending = pending_live_row();
    atomic_env.db.save(&pending).await.unwrap();
    let finalized = History {
        duration: 500,
        exit: 0,
        ..pending.clone()
    };
    let entry = synced_from_new_host(&HistoryRecord::Create(finalized.clone()));

    let outcome = apply_synced_history_page(&atomic_env.store, [entry]).await.unwrap();

    assert_eq!(outcome.live_changes, LiveHistoryChanges::Listed {
        created: vec![finalized.id],
        changed_commands: [pending.command].into(),
    });
    assert_eq!(atomic_env.db.load(finalized.id).await.unwrap(), Some(finalized));
}

/// A synced create that finishes a recorded pending entry lists the entry as created and the
/// pending entry's command as changed.
///
/// For example, the `history.db` import records a duration of -1 for a command that was running
/// during the upgrade. A push that finishes the command follows the same rules.
#[rstest]
#[tokio::test]
async fn synced_create_replaces_a_recorded_pending_entry(#[future(awt)] atomic_env: AtomicTestEnv) {
    let pending = pending_live_row();
    let _ = atomic_env.history_store.push(&pending).await.unwrap();
    let finished = History {
        duration: 500,
        exit: 0,
        ..pending.clone()
    };
    let entry = synced_from_new_host(&HistoryRecord::Create(finished.clone()));

    let outcome = apply_synced_history_page(&atomic_env.store, [entry]).await.unwrap();

    assert_eq!(outcome.live_changes, LiveHistoryChanges::Listed {
        created: vec![finished.id],
        changed_commands: [pending.command].into(),
    });
    assert_eq!(atomic_env.db.load(finished.id).await.unwrap(), Some(finished));
}

/// A synced delete lists the command that the live entry had as changed.
#[rstest]
#[tokio::test]
async fn delete_reports_the_live_command(
    #[future(awt)] atomic_env: AtomicTestEnv,
    #[from(sample_history)] history: History,
) {
    let _ = atomic_env.history_store.push(&history).await.unwrap();
    let entry = synced_from_new_host(&HistoryRecord::Delete(history.id));

    let outcome = apply_synced_history_page(&atomic_env.store, [entry]).await.unwrap();

    assert_eq!(outcome.live_changes, LiveHistoryChanges::Listed {
        created: Vec::new(),
        changed_commands: [history.command].into(),
    });
    assert!(atomic_env.db.load(history.id).await.unwrap().is_none());
}

/// Upload skips a live entry without a record, because upload pages the records of a series.
#[rstest]
#[tokio::test]
async fn upload_skips_unrecorded_entries(#[future(awt)] atomic_env: AtomicTestEnv) {
    let pushed = atomic_env.history_store.push(&history_n(1)).await.unwrap();
    let pending = pending_live_row();
    HistoryStore::start_pending(&atomic_env.store, &pending).await.unwrap();
    let unrecorded: Vec<HistoryId> =
        db::query_scalar("select history_id from history_entries where record_id is null")
            .fetch_all(atomic_env.store.sqlite().pool())
            .await
            .unwrap();
    assert_eq!(unrecorded, [pending.id], "start_pending writes an entry without a record");
    let series = RecordSeriesKey::new(atomic_env.host_id, RecordTag::History);

    let page =
        page_history_records_for_upload(&atomic_env.store, &series, 0..=10, 10).await.unwrap();

    let ids: Vec<RecordId> = page.iter().map(|record| record.meta.id).collect();
    assert_eq!(ids, [pushed.record_id]);
}
