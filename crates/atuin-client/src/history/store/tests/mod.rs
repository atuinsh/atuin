//! Tests for the history store, with the helpers that several test modules share.
use atuin_common::db;
use atuin_common::encryption::paseto_v4;
use atuin_common::path::PathBufExt as _;
use atuin_domain::record::{
    CmdOrigin, DecryptedData, Host, HostId, Record, RecordId, RecordSeriesKey, RecordTag,
    RecordVersion,
};
use easy_cast::Conv;
use jiff::SignedDuration;
use rstest::{fixture, rstest};

use super::codec::StoredHistoryRecord;
use super::rows::{HistoryEntryRow, MAKE_ENTRY_LIVE_SQL, NO_LIVE_CONFLICT_SQL};
use super::{
    APPEND_BATCH_SIZE, CommandHash, History, HistoryMigrationStats, HistoryRecord, HistoryStore,
    PendingCancel, SyncedHistoryEntry, apply_synced_history_page, decode_synced_history_record,
    decode_unpacked_history_record, page_history_records_for_upload,
};
use crate::database::Sqlite;
use crate::history::live_changes::LiveHistoryChanges;
use crate::history::{AuthorKind, HistoryId, Version};
use crate::record::SkipReason;
use crate::record::classify::DecryptionKey;
use crate::record::sqlite_store::SqliteStore;
use crate::settings::test_local_timeout;

mod codec;
mod legacy;
mod live_model;
mod sync;
mod writes;

/// The live rows of `db`, sorted by id.
async fn live_rows(db: &Sqlite) -> Vec<History> {
    db.query_history(
        "select id, timestamp, duration, exit, command, cwd, session, hostname, deleted_at,
                author, intent, shell, author_kind
         from history
         order by id",
    )
    .await
    .unwrap()
}

/// The entry that sync decodes when a new host uploads `record`.
fn synced_from_new_host(record: &HistoryRecord) -> SyncedHistoryEntry {
    let record = Record::builder()
        .host(Host::new(HostId(atuin_common::utils::uuid_v7())))
        .idx(0)
        .tag(RecordTag::History)
        .version(RecordVersion::V2)
        .data(record.serialize().unwrap())
        .build();
    decode_unpacked_history_record(record)
}

async fn load_history_entry_by_record_id(
    store: &SqliteStore,
    record_id: RecordId,
) -> eyre::Result<Option<History>> {
    let row: Option<HistoryEntryRow> = db::query_as(
        "select history_id, timestamp, duration, exit, command, cwd, session, hostname,
                deleted_at, author, intent, shell, author_kind
         from history_entries
         where record_id = ?1",
    )
    .bind(record_id.0.as_bytes().as_slice())
    .fetch_optional(store.sqlite().pool())
    .await?;

    Ok(row.map(|row| row.history))
}

#[fixture]
fn sample_history() -> History {
    History {
        id: "018cd4fe81757cd2aee65cd7861f9c81".parse().unwrap(),
        timestamp: "2024-01-04T00:00:00.000000+00:00".parse::<jiff::Timestamp>().unwrap(),
        duration: 100,
        exit: 0,
        command: "ls".to_owned(),
        cwd: "/".to_owned(),
        session: "018cd4fead897597852527a31c998059".to_owned(),
        cmd_origin: CmdOrigin::try_from("test:test").unwrap(),
        author: "test".to_owned(),
        intent: None,
        deleted_at: None,
        shell: None,
        author_kind: None,
    }
}

struct AtomicTestEnv {
    store: SqliteStore,
    host_id: HostId,
    history_store: HistoryStore,
    db: Sqlite,
}

#[fixture]
async fn atomic_env() -> AtomicTestEnv {
    let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
    let host_id = HostId(atuin_common::utils::uuid_v7());
    let history_store = HistoryStore::new(store.clone(), host_id);
    let db = Sqlite::from_store(&store);
    AtomicTestEnv {
        store,
        host_id,
        history_store,
        db,
    }
}

fn history_n(n: usize) -> History {
    History {
        id: format!("{n:032x}").parse().unwrap(),
        timestamp: "2024-01-04T00:00:00.000000+00:00".parse::<jiff::Timestamp>().unwrap()
            + SignedDuration::from_secs(i64::conv(n)),
        command: format!("command {n}"),
        ..sample_history()
    }
}

/// A live row that `history start` wrote without the daemon is pending and has no record.
fn pending_live_row() -> History {
    History {
        duration: -1,
        exit: -1,
        ..history_n(90)
    }
}
