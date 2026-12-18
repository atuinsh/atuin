//! Helpers that create legacy data for the tests of legacy migration.

#![expect(clippy::missing_panics_doc, reason = "test helpers panic on setup failures")]

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use atuin_common::encryption::paseto_v4;
use atuin_common::path::PathBufExt as _;
use atuin_common::utils::uuid_v7;
#[cfg(feature = "ai")]
use atuin_domain::record::RecordId;
use atuin_domain::record::{
    CmdOrigin, DecryptedData, Host, HostId, Record, RecordTag, RecordVersion,
};
use jiff::Timestamp;

#[cfg(feature = "ai")]
use crate::ai_session::{AiSessionRecord, Message};
use crate::history::store::HistoryRecord;
use crate::history::{AuthorKind, History, Version};
use crate::kv::KvRecord;
use crate::record::sqlite_store::SqliteStore;
use crate::scripts::{Script, ScriptRecord};

/// Returns the path that the legacy database at `path` gets when the migration moves it into the
/// `legacy/` folder beside it.
#[must_use]
pub fn in_legacy(path: &Path) -> PathBuf {
    path.with_file_name("legacy").joined(path.file_name().unwrap())
}

/// Creates placeholder files at `path` and at its `-wal` and `-shm` siblings, as a legacy SQLite
/// database leaves them.
pub async fn create_legacy_db_files(path: &Path) {
    let mut file = OsString::with_capacity(path.as_os_str().len() + 4);
    for suffix in ["", "-wal", "-shm"] {
        file.clear();
        file.push(path);
        file.push(suffix);
        tokio::fs::write(&file, b"legacy").await.unwrap();
    }
}

/// Stores a legacy encrypted key-value record that sets `app.theme` to `dark` and a legacy
/// encrypted script named `deploy` that runs `echo deploy`.
pub async fn push_legacy_small_tag_records(
    store: &SqliteStore,
    host_id: HostId,
    key: &paseto_v4::Key,
) {
    let kv_record = KvRecord::builder()
        .namespace("app".to_owned())
        .key("theme".to_owned())
        .value(Some("dark".to_owned()))
        .build();
    let encrypted_kv = Record::builder()
        .host(Host::new(host_id))
        .version(RecordVersion::V1)
        .tag(RecordTag::Kv)
        .idx(0)
        .data(kv_record.serialize().unwrap())
        .build()
        .encrypt(key);
    store.push_legacy_record(&encrypted_kv).await.unwrap();

    let script =
        Script::builder().name("deploy".to_owned()).script("echo deploy".to_owned()).build();
    let encrypted_script = Record::builder()
        .host(Host::new(host_id))
        .version(RecordVersion::V0)
        .tag(RecordTag::Script)
        .idx(0)
        .data(ScriptRecord::Create(script).serialize().unwrap())
        .build()
        .encrypt(key);
    store.push_legacy_record(&encrypted_script).await.unwrap();
}

/// Stores a legacy encrypted record with `tag`, which this build doesn't recognize.
pub async fn push_legacy_unsupported_record(
    store: &SqliteStore,
    host_id: HostId,
    key: &paseto_v4::Key,
    tag: &str,
) {
    let record = Record::builder()
        .host(Host::new(host_id))
        .version(RecordVersion::V0)
        .tag(RecordTag::Other(tag.to_owned()))
        .idx(0)
        .data(DecryptedData::from(b"future-payload".to_vec()))
        .build()
        .encrypt(key);
    store.push_legacy_record(&record).await.unwrap();
}

/// A legacy encrypted record that a test leaves pending.
#[derive(Clone, Copy, Debug)]
pub enum PendingLegacyRecord {
    /// A history record.
    History,
    /// A thread record, which a build without the `ai` feature never migrates. Its payload isn't a
    /// thread message, so the record suits only the checks for pending legacy data.
    Thread,
}

impl PendingLegacyRecord {
    /// Stores a record of this kind at index 0 of the series of `host_id`, encrypted under `key`.
    pub async fn push(self, store: &SqliteStore, host_id: HostId, key: &paseto_v4::Key) {
        match self {
            Self::History => {
                let entry = sample_history("echo pending-legacy-history");
                push_legacy_history_record(store, host_id, key, &entry).await;
            }
            Self::Thread => {
                let record = Record::builder()
                    .host(Host::new(host_id))
                    .version(RecordVersion::V2)
                    .tag(RecordTag::AiSession)
                    .idx(0)
                    .data(DecryptedData::from(b"thread-payload".to_vec()))
                    .build()
                    .encrypt(key);
                store.push_legacy_record(&record).await.unwrap();
            }
        }
    }
}

/// Stores `entry` as a legacy encrypted history record at index 0 of the series of `host_id`.
pub async fn push_legacy_history_record(
    store: &SqliteStore,
    host_id: HostId,
    key: &paseto_v4::Key,
    entry: &History,
) {
    let encrypted = Record::builder()
        .host(Host::new(host_id))
        .version(Version::LATEST.record_version())
        .tag(RecordTag::History)
        .idx(0)
        .data(HistoryRecord::Create(entry.clone()).serialize().unwrap())
        .build()
        .encrypt(key);
    store.push_legacy_record(&encrypted).await.unwrap();
}

/// Stores `message` as a legacy encrypted thread record at index 0 of the series of `host_id`.
#[cfg(feature = "ai")]
pub async fn push_legacy_thread_record(
    store: &SqliteStore,
    host_id: HostId,
    key: &paseto_v4::Key,
    message: Message,
) {
    let id = message.id;
    let thread_record = AiSessionRecord::Message(message);
    let version = thread_record.version();
    let encrypted = Record::builder()
        .id(id)
        .host(Host::new(host_id))
        .version(version.clone())
        .tag(RecordTag::AiSession)
        .idx(0)
        .data(DecryptedData(thread_record.serialize_for_version(&version)))
        .build()
        .encrypt(key);
    store.push_legacy_record(&encrypted).await.unwrap();
}

/// Returns a thread message of a Claude Code session, which the user wrote at the Unix epoch.
#[cfg(feature = "ai")]
#[must_use]
pub fn sample_thread_message(session: impl Into<String>, source_id: impl Into<String>) -> Message {
    use atuin_common::harnesstools::session::{Content, Role};

    use crate::ai_session::{HarnessKind, HarnessSession, NativeSessionId, SourceId};

    Message::builder()
        .id(RecordId(uuid_v7()))
        .session(HarnessSession {
            harness: HarnessKind::ClaudeCode,
            session: NativeSessionId::from(session.into()),
        })
        .source_id(SourceId::from(source_id.into()))
        .timestamp(Timestamp::UNIX_EPOCH)
        .role(Role::User)
        .content(vec![Content::Text("legacy prompt".to_owned())])
        .build()
}

/// Returns a history entry that runs `command` now, in a new session.
#[must_use]
pub fn sample_history(command: &str) -> History {
    History::daemon()
        .timestamp(Timestamp::now())
        .command(command)
        .cwd("/tmp")
        .session(uuid_v7().as_simple().to_string())
        .cmd_origin(CmdOrigin::try_from("test-host:test-user").unwrap())
        .shell("bash")
        .author("test-user")
        .author_kind(Some(AuthorKind::User))
        .build()
        .into()
}

/// Makes legacy migration fail in the `store.db` at a path, as a read-only database would, until
/// this guard is dropped.
///
/// The guard installs triggers that abort deletes from `legacy_store_payloads` and updates of
/// `store.skipped`, which every migration step makes.
pub struct LegacyMigrationWriteBlock {
    conn: rusqlite::Connection,
}

impl LegacyMigrationWriteBlock {
    const DROP_TRIGGERS: &str = "drop trigger block_legacy_payload_delete;
         drop trigger block_store_skip;";

    #[must_use]
    pub fn install(store_db: &Path) -> Self {
        let conn = rusqlite::Connection::open(store_db).unwrap();
        conn.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
        conn.execute_batch(
            "create trigger block_legacy_payload_delete
             before delete on legacy_store_payloads
             begin
                 select raise(abort, 'read-only database');
             end;
             create trigger block_store_skip
             before update of skipped on store
             begin
                 select raise(abort, 'read-only database');
             end;",
        )
        .unwrap();
        Self { conn }
    }
}

impl Drop for LegacyMigrationWriteBlock {
    fn drop(&mut self) {
        self.conn.execute_batch(Self::DROP_TRIGGERS).unwrap();
    }
}

/// Holds the write lock of the `store.db` at a path until this guard is dropped.
///
/// A legacy migration that runs meanwhile waits at its first write, for as long as the store's
/// busy timeout allows.
pub struct StoreWriteLock {
    conn: rusqlite::Connection,
}

impl StoreWriteLock {
    #[must_use]
    pub fn hold(store_db: &Path) -> Self {
        let conn = rusqlite::Connection::open(store_db).unwrap();
        conn.execute_batch("begin immediate").unwrap();
        Self { conn }
    }
}

impl Drop for StoreWriteLock {
    fn drop(&mut self) {
        self.conn.execute_batch("rollback").unwrap();
    }
}

/// Holds an exclusive lock on a legacy threads database until this guard is dropped.
///
/// The thread step of a legacy migration that runs meanwhile waits to read the database, for as
/// long as the busy timeout of the thread writer allows. That timeout is 5 seconds.
pub struct LegacyThreadsDbLock {
    conn: rusqlite::Connection,
}

impl LegacyThreadsDbLock {
    /// Creates a legacy threads database without checkpoints at `path`, and locks it.
    #[must_use]
    pub fn create(path: &Path) -> Self {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "create table checkpoints (
                 harness integer not null,
                 session_id text not null,
                 \"offset\" integer not null,
                 digest integer not null,
                 primary key (harness, session_id)
             );
             begin exclusive;",
        )
        .unwrap();
        Self { conn }
    }
}

impl Drop for LegacyThreadsDbLock {
    fn drop(&mut self) {
        self.conn.execute_batch("rollback").unwrap();
    }
}

/// Writes a legacy `history.db` at `path` that holds `entry`, with the newest legacy schema.
pub fn write_legacy_history_db(path: &Path, entry: &History) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE history (
            id TEXT PRIMARY KEY,
            timestamp INTEGER NOT NULL,
            duration INTEGER NOT NULL,
            exit INTEGER NOT NULL,
            command TEXT NOT NULL,
            cwd TEXT NOT NULL,
            session TEXT NOT NULL,
            hostname TEXT NOT NULL,
            deleted_at INTEGER,
            author TEXT,
            intent TEXT,
            shell TEXT,
            author_kind INTEGER
        );",
    )
    .unwrap();
    drop(conn);
    append_legacy_history_row(path, entry);
}

/// Adds `entry` to the legacy `history.db` at `path`, which [`write_legacy_history_db`] wrote.
pub fn append_legacy_history_row(path: &Path, entry: &History) {
    let conn = rusqlite::Connection::open(path).unwrap();
    let id = entry.id.to_string();
    let timestamp = i64::try_from(entry.timestamp.as_nanosecond()).unwrap();
    let deleted_at = entry.deleted_at.map(|ts| i64::try_from(ts.as_nanosecond()).unwrap());
    let author_kind = entry.author_kind.map(|kind| i64::from(kind.as_u8()));
    conn.execute(
        "INSERT INTO history (
            id, timestamp, duration, exit, command, cwd, session, hostname,
            deleted_at, author, intent, shell, author_kind
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        rusqlite::params![
            id.as_str(),
            timestamp,
            entry.duration,
            entry.exit,
            entry.command.as_str(),
            entry.cwd.as_str(),
            entry.session.as_str(),
            entry.cmd_origin.as_str(),
            deleted_at,
            entry.author.as_str(),
            entry.intent.as_deref(),
            entry.shell.as_deref(),
            author_kind,
        ],
    )
    .unwrap();
}

/// Asserts that SQLite runs `sql` by reading `legacy_store_payloads` first, on a store that holds
/// many log rows and zero legacy payloads.
///
/// `sql` must name `legacy_store_payloads` as `p` and `store` as `s`. The helper analyzes the store
/// first, because `PRAGMA optimize` leaves statistics on a real store.
pub async fn assert_reads_legacy_payloads_first(store: &SqliteStore, sql: &str) {
    #[derive(sqlx::FromRow)]
    struct PlanStep {
        detail: String,
    }

    let pool = store.sqlite().pool();
    atuin_common::db::query("insert into record_hosts (host) values (zeroblob(16))")
        .execute(pool)
        .await
        .unwrap();
    atuin_common::db::query("insert or ignore into record_tags (tag) values ('history')")
        .execute(pool)
        .await
        .unwrap();
    atuin_common::db::query(
        "with recursive n(i) as (select 0 union all select i + 1 from n where i < 999)
         insert into store (id, idx, host, tag, timestamp, version)
         select randomblob(16), i, (select id from record_hosts where host = zeroblob(16)),
                (select id from record_tags where tag = 'history'), i, 'v1'
         from n",
    )
    .execute(pool)
    .await
    .unwrap();
    atuin_common::db::query("analyze").execute(pool).await.unwrap();

    let plan: Vec<PlanStep> =
        atuin_common::db::query_as(sqlx::AssertSqlSafe(format!("explain query plan {sql}")))
            .fetch_all(pool)
            .await
            .unwrap();
    let steps: Vec<&str> = plan.iter().map(|step| step.detail.as_str()).collect();

    let mut reads = steps.iter().filter(|step| {
        let mut words = step.split(' ');
        matches!(words.next(), Some("SCAN" | "SEARCH")) && matches!(words.next(), Some("p" | "s"))
    });
    assert!(
        reads.next().is_some_and(|step| step.starts_with("SCAN p")),
        "expected the plan to read legacy_store_payloads first: {steps:?}"
    );
    assert!(
        steps.contains(&"SEARCH s USING INDEX sqlite_autoindex_store_1 (id=?)"),
        "expected the plan to search store by its primary key: {steps:?}"
    );
}
