//! Fixtures that the benchmarks share.
//!
//! CodSpeed runs each benchmark in a process of its own, and each process runs the whole file. So
//! put a large fixture in a [`LazyCell`](std::cell::LazyCell), and read the cell before the timing
//! starts.

#![allow(dead_code, reason = "each benchmark uses only some of the fixtures")]

use std::hint::black_box;
use std::num::NonZeroU64;
use std::time::Duration;

use atuin_client::database::{Context, Sqlite};
use atuin_client::history::store::HistoryRecord;
use atuin_client::history::{History, HistoryId, Version};
use atuin_client::record::sqlite_store::SqliteStore;
use atuin_common::encryption::paseto_v4;
use atuin_common::test_utils::corpus::Corpus;
use atuin_domain::record::{
    CmdOrigin, DecryptedData, Host, HostId, Record, RecordId, RecordTag, RecordVersion,
};
use easy_cast::Conv;
use jiff::{SignedDuration, Timestamp};
use tokio::runtime::Runtime;
use uuid::Uuid;

/// The number of commands in the history database.
pub const HISTORY_LINES: usize = 10_000;

/// The number of records in a page of a sync.
pub const RECORDS: usize = 100;

/// How long to wait for a locked database.
pub const DB_TIMEOUT: Duration = Duration::from_secs(5);

/// A different seed gives results that can't be compared to earlier ones.
pub const SEED: NonZeroU64 = NonZeroU64::new(42).unwrap();

/// The time of the newest command.
pub const NEWEST: Timestamp = Timestamp::constant(1_767_225_600, 0);

pub fn uuid(i: usize) -> Uuid {
    Uuid::from_u128(u128::conv(i))
}

pub fn runtime() -> Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the runtime can start")
}

/// Run a query until each connection of the database's pool has prepared it.
///
/// The pool opens up to 10 connections, and when it opens them depends on timing. CodSpeed warms a
/// benchmark up only five times, so the run that it measures could use a new connection.
pub fn warm_up<T>(run: impl FnMut() -> T) {
    repeat(50, run);
}

/// Run a small query several times in one iteration of a benchmark.
///
/// SQLite runs on a thread of its own, and how often the two threads wait for each other changes
/// between runs. One small query does too little work to hide that.
pub fn repeat<T>(times: usize, mut run: impl FnMut() -> T) {
    for _ in 0..times {
        black_box(run());
    }
}

pub fn key() -> paseto_v4::Key {
    paseto_v4::Key::from([0x42; 32])
}

pub fn host() -> Host {
    Host::new(HostId(uuid(0)))
}

pub fn history(i: usize, command: String) -> History {
    let mut history: History = History::import()
        .timestamp(NEWEST - SignedDuration::from_mins(i64::conv(i)))
        .command(command)
        .cwd("/home/user/src/atuin")
        .exit(0)
        .duration(1_234_567_890)
        .session("0198c1d2e3f47a5b8c6d7e8f9a0b1c2d")
        .cmd_origin("bench-host:bench-user".parse::<CmdOrigin>().expect("the origin is valid"))
        .author("bench-user")
        .shell("zsh")
        .build()
        .into();
    history.id = HistoryId::new(uuid(i));
    history
}

/// History in which every other command ran in the first command's directory.
pub fn entries(lines: usize) -> Vec<History> {
    Corpus::new(SEED)
        .take(lines)
        .enumerate()
        .map(|(i, command)| {
            let mut entry = history(i, command);
            if i % 2 == 1 {
                entry.cwd = format!("/home/user/src/project-{}", i % 100);
            }
            entry
        })
        .collect()
}

/// The context of a shell that is in the directory of `entry`.
pub fn context(entry: &History) -> Context {
    Context {
        session: entry.session.clone(),
        cwd: entry.cwd.clone(),
        cmd_origin: entry.cmd_origin.clone(),
        host_id: String::new(),
        vcs_root: None,
    }
}

pub async fn database(entries: &[History]) -> Sqlite {
    let db = Sqlite::in_memory(DB_TIMEOUT).await.expect("the database opens");
    db.save_bulk(entries).await.expect("the history is valid");
    db
}

pub fn serialize(record: &HistoryRecord) -> DecryptedData {
    record.serialize().expect("the record is valid")
}

/// The record that saves `history` as the `i`th command of the host.
pub fn record(i: usize, history: History) -> Record<DecryptedData> {
    Record::builder()
        .id(RecordId(uuid(i)))
        .timestamp(u64::conv(NEWEST.as_nanosecond()))
        .host(host())
        .version(RecordVersion::from(Version::LATEST.name().to_string()))
        .tag(RecordTag::History)
        .idx(u64::conv(i))
        .data(serialize(&HistoryRecord::Create(history)))
        .build()
}

/// The records of [`entries`], as the server and the record store hold them.
pub fn encrypted(lines: usize) -> Vec<Record<paseto_v4::EncryptedData>> {
    let key = key();
    entries(lines)
        .into_iter()
        .enumerate()
        .map(|(i, entry)| record(i, entry).encrypt(&key))
        .collect()
}

pub async fn store(records: &[Record<paseto_v4::EncryptedData>]) -> SqliteStore {
    let store = SqliteStore::in_memory(DB_TIMEOUT).await.expect("the store opens");
    store.push_batch(records.iter()).await.expect("the store is writable");
    store
}
