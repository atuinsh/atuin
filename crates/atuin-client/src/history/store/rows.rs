//! Reads and writes of the history entries, and of the `live` flag that marks the entries of live
//! history.
//!
//! An entry without a record is always live. Taking an entry out of live history deletes an entry
//! without a record, and clears the `live` flag of a recorded entry.

use std::collections::HashMap;
use std::pin::pin;

use atuin_common::db;
use atuin_common::time::TimestampExt;
use atuin_domain::record::RecordId;
use easy_cast::Conv;
use eyre::Result;
use futures::TryStreamExt as _;
use jiff::Timestamp;
use sqlx::Row as _;
use sqlx::sqlite::{SqlitePool, SqliteRow};

use super::{CommandHash, PushedHistoryRecord};
use crate::history::{AuthorKind, History, HistoryId};
use crate::record::log::LocalAppend;
use crate::record::sqlite_store::record_ids_json_sql;

/// Whether sensitive columns of a `history_entries` row are stored intact or blanked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryPayloadMode {
    Full,
    Blanked,
}

/// Whether a write made an entry live.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LiveRowInsert {
    /// The entry joined live history.
    Inserted,
    /// A live entry with the same id or the same `(timestamp, cwd, command)` already exists.
    Ignored,
}

impl LiveRowInsert {
    /// The outcome of a write that made `rows` entries live.
    const fn from_rows_affected(rows: u64) -> Self {
        if rows == 0 {
            Self::Ignored
        } else {
            Self::Inserted
        }
    }
}

/// What a create changed in live history.
#[derive(Debug, Default)]
pub(super) struct LiveRowWrite {
    /// Whether the entry of the create joined live history.
    pub(super) inserted: bool,
    /// The command of a pending entry with the same id that the create took out of live history.
    pub(super) removed_pending_command: Option<String>,
}

/// A live entry that a delete took out of live history.
#[derive(sqlx::FromRow)]
pub(super) struct RemovedLiveRow {
    pub(super) id: HistoryId,
    pub(super) command: String,
    /// Whether the entry's `deleted_at` is null.
    ///
    /// Older versions kept a deleted command in live history and set the command's `deleted_at`.
    pub(super) undeleted: bool,
}

#[derive(sqlx::FromRow)]
pub(super) struct ExistingHistoryIdRow {
    pub(super) history_id: HistoryId,
    pub(super) is_delete: bool,
}

pub(super) struct HistoryEntryRow {
    pub(super) history: History,
}

impl<'r> sqlx::FromRow<'r, SqliteRow> for HistoryEntryRow {
    fn from_row(row: &'r SqliteRow) -> sqlx::Result<Self> {
        let deleted_at: Option<i64> = row.try_get("deleted_at")?;
        let author_kind: Option<i64> = row.try_get("author_kind")?;
        let author_kind =
            author_kind.and_then(|kind| u8::try_from(kind).ok()).and_then(AuthorKind::from_repr);

        Ok(Self {
            history: History::from_db()
                .id(row.try_get("history_id")?)
                .timestamp(Timestamp::from_unix_nanos_i64(row.try_get("timestamp")?))
                .duration(row.try_get("duration")?)
                .exit(row.try_get("exit")?)
                .command(row.try_get("command")?)
                .cwd(row.try_get("cwd")?)
                .session(row.try_get("session")?)
                .hostname(row.try_get("hostname")?)
                .author(row.try_get("author")?)
                .intent(row.try_get("intent")?)
                .deleted_at(deleted_at.map(Timestamp::from_unix_nanos_i64))
                .shell(row.try_get("shell")?)
                .author_kind(author_kind)
                .build()
                .into(),
        })
    }
}

struct KeyedHistoryEntryRow {
    record_id: RecordId,
    history: History,
}

impl<'r> sqlx::FromRow<'r, SqliteRow> for KeyedHistoryEntryRow {
    fn from_row(row: &'r SqliteRow) -> sqlx::Result<Self> {
        Ok(Self {
            record_id: RecordId(row.try_get("record_id")?),
            history: HistoryEntryRow::from_row(row)?.history,
        })
    }
}

struct KeyedHistoryDeleteRow {
    record_id: RecordId,
    history_id: HistoryId,
}

impl<'r> sqlx::FromRow<'r, SqliteRow> for KeyedHistoryDeleteRow {
    fn from_row(row: &'r SqliteRow) -> sqlx::Result<Self> {
        Ok(Self {
            record_id: RecordId(row.try_get("record_id")?),
            history_id: row.try_get("history_id")?,
        })
    }
}

async fn is_history_deleted_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    history_id: HistoryId,
) -> Result<bool> {
    let mut hid_buf = [0u8; uuid::fmt::Simple::LENGTH];
    let found = db::query("select 1 from history_deletes where history_id = ?1 limit 1")
        .bind(&*history_id.0.as_simple().encode_lower(&mut hid_buf))
        .fetch_optional(&mut **tx)
        .await?
        .is_some();
    Ok(found)
}

/// Stores `history` as the entry of the record `record_id`, outside of live history.
async fn insert_history_entry_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    record_id: RecordId,
    history: &History,
    mode: EntryPayloadMode,
) -> Result<()> {
    let mut hid_buf = [0u8; uuid::fmt::Simple::LENGTH];

    let (command, cwd, session, intent) = match mode {
        EntryPayloadMode::Full => (
            history.command.as_str(),
            history.cwd.as_str(),
            history.session.as_str(),
            history.intent.as_deref(),
        ),
        EntryPayloadMode::Blanked => ("", "", "", None),
    };

    db::query(
        "insert or ignore into history_entries (
             record_id, history_id, live, timestamp, duration, exit, command, cwd, session,
             hostname, deleted_at, author, intent, shell, author_kind, command_hash
         ) values (?1, ?2, 0, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
    )
    .bind(record_id.0.as_bytes().as_slice())
    .bind(&*history.id.0.as_simple().encode_lower(&mut hid_buf))
    .bind(i64::conv(history.timestamp.as_nanosecond()))
    .bind(history.duration)
    .bind(history.exit)
    .bind(command)
    .bind(cwd)
    .bind(session)
    .bind(history.cmd_origin.as_str())
    .bind(history.deleted_at.map(|ts| i64::conv(ts.as_nanosecond())))
    .bind(history.author.as_str())
    .bind(intent)
    .bind(history.shell.as_deref())
    .bind(history.author_kind.map(|kind| i64::from(kind.as_u8())))
    .bind(CommandHash::of(command))
    .execute(&mut **tx)
    .await?;

    Ok(())
}

async fn insert_history_delete_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    record_id: RecordId,
    history_id: HistoryId,
) -> Result<()> {
    let mut hid_buf = [0u8; uuid::fmt::Simple::LENGTH];

    db::query("insert or ignore into history_deletes (record_id, history_id) values (?1, ?2)")
        .bind(record_id.0.as_bytes().as_slice())
        .bind(&*history_id.0.as_simple().encode_lower(&mut hid_buf))
        .execute(&mut **tx)
        .await?;

    Ok(())
}

/// Makes the entry of the record `?1` live, unless a live entry has the entry's history id or the
/// entry's `(timestamp, cwd, command)`.
pub(super) const MAKE_ENTRY_LIVE_SQL: &str = concat!(
    "update history_entries set live = 1 where record_id = ?1 and live = 0 and ",
    no_live_conflict_sql!(
        id = "history_entries.history_id",
        timestamp = "history_entries.timestamp",
        cwd = "history_entries.cwd",
        command = "history_entries.command"
    )
);

/// Makes the entry of the record `record_id` live, unless a live entry has the same history id or
/// the same `(timestamp, cwd, command)`.
async fn make_entry_live_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    record_id: RecordId,
) -> Result<LiveRowInsert> {
    let res = db::query(MAKE_ENTRY_LIVE_SQL)
        .bind(record_id.0.as_bytes().as_slice())
        .execute(&mut **tx)
        .await?;

    Ok(LiveRowInsert::from_rows_affected(res.rows_affected()))
}

/// Takes the live entry of `history_id` out of live history if the entry is pending and undeleted.
///
/// Returns the command of the entry that left live history. An entry is undeleted if the entry's
/// `deleted_at` is null.
async fn remove_pending_live_entry_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    history_id: HistoryId,
) -> Result<Option<String>> {
    let mut hid_buf = [0u8; uuid::fmt::Simple::LENGTH];
    let hid = &*history_id.0.as_simple().encode_lower(&mut hid_buf);

    let deleted = db::query_scalar(
        "delete from history_entries
         where history_id = ?1 and live = 1 and record_id is null
           and duration < 0 and deleted_at is null
         returning command",
    )
    .bind(hid)
    .fetch_optional(&mut **tx)
    .await?;
    if deleted.is_some() {
        return Ok(deleted);
    }

    let cleared = db::query_scalar(
        "update history_entries set live = 0
         where history_id = ?1 and live = 1 and record_id is not null
           and duration < 0 and deleted_at is null
         returning command",
    )
    .bind(hid)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(cleared)
}

/// Takes the live entry of `history_id` out of live history, and returns the entry.
async fn take_live_entry_out_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    history_id: HistoryId,
) -> Result<Option<RemovedLiveRow>> {
    let mut hid_buf = [0u8; uuid::fmt::Simple::LENGTH];
    let hid = &*history_id.0.as_simple().encode_lower(&mut hid_buf);

    let deleted = db::query_as(
        "delete from history_entries
         where history_id = ?1 and live = 1 and record_id is null
         returning history_id as id, command, deleted_at is null as undeleted",
    )
    .bind(hid)
    .fetch_optional(&mut **tx)
    .await?;
    if deleted.is_some() {
        return Ok(deleted);
    }

    let cleared = db::query_as(
        "update history_entries set live = 0
         where history_id = ?1 and live = 1 and record_id is not null
         returning history_id as id, command, deleted_at is null as undeleted",
    )
    .bind(hid)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(cleared)
}

/// Writes `history` as a live entry without a record, unless a live entry has the same id or the
/// same `(timestamp, cwd, command)`.
pub(super) async fn insert_unrecorded_live_entry_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    history: &History,
) -> Result<LiveRowInsert> {
    let mut hid_buf = [0u8; uuid::fmt::Simple::LENGTH];
    let res = db::query(concat!(
        "insert into history_entries (
             record_id, history_id, live, timestamp, duration, exit, command, cwd, session,
             hostname, deleted_at, author, intent, shell, author_kind, command_hash
         )
         select null, ?1, 1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14
         where ",
        no_live_conflict_sql!(id = "?1", timestamp = "?2", cwd = "?6", command = "?5")
    ))
    .bind(&*history.id.0.as_simple().encode_lower(&mut hid_buf))
    .bind(i64::conv(history.timestamp.as_nanosecond()))
    .bind(history.duration)
    .bind(history.exit)
    .bind(history.command.as_str())
    .bind(history.cwd.as_str())
    .bind(history.session.as_str())
    .bind(history.cmd_origin.as_str())
    .bind(history.deleted_at.map(|ts| i64::conv(ts.as_nanosecond())))
    .bind(history.author.as_str())
    .bind(history.intent.as_deref())
    .bind(history.shell.as_deref())
    .bind(history.author_kind.map(|kind| i64::from(kind.as_u8())))
    .bind(CommandHash::of(&history.command))
    .execute(&mut **tx)
    .await?;

    Ok(LiveRowInsert::from_rows_affected(res.rows_affected()))
}

/// Selects whether no live entry has the history id `?1`, and no live entry has the
/// `(timestamp, cwd, command)` of `(?2, ?3, ?4)`.
pub(super) const NO_LIVE_CONFLICT_SQL: &str = concat!(
    "select ",
    no_live_conflict_sql!(id = "?1", timestamp = "?2", cwd = "?3", command = "?4")
);

/// Whether a live entry has the id or the `(timestamp, cwd, command)` of `history`.
async fn has_conflicting_live_entry_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    history: &History,
) -> Result<bool> {
    let mut hid_buf = [0u8; uuid::fmt::Simple::LENGTH];
    let no_conflict: bool = db::query_scalar(NO_LIVE_CONFLICT_SQL)
        .bind(&*history.id.0.as_simple().encode_lower(&mut hid_buf))
        .bind(i64::conv(history.timestamp.as_nanosecond()))
        .bind(history.cwd.as_str())
        .bind(history.command.as_str())
        .fetch_one(&mut **tx)
        .await?;

    Ok(!no_conflict)
}

pub(super) async fn apply_create_payload_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    record_id: RecordId,
    history: &History,
) -> Result<LiveRowWrite> {
    // Older clients soft-delete by syncing a create that carries `deleted_at`.
    let deleted = history.deleted_at.is_some() || is_history_deleted_in_tx(tx, history.id).await?;
    if deleted {
        insert_history_entry_in_tx(tx, record_id, history, EntryPayloadMode::Blanked).await?;
        return Ok(LiveRowWrite::default());
    }

    insert_history_entry_in_tx(tx, record_id, history, EntryPayloadMode::Full).await?;
    // A pending entry of the same id leaves live history first, so that the new entry can take
    // its place.
    let removed_pending_command = remove_pending_live_entry_in_tx(tx, history.id).await?;
    let inserted = make_entry_live_in_tx(tx, record_id).await?;

    Ok(LiveRowWrite {
        inserted: inserted == LiveRowInsert::Inserted,
        removed_pending_command,
    })
}

/// Blanks the sensitive columns of every entry of `history_id`, and clears their `live` flag.
async fn blank_history_entry_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    history_id: HistoryId,
) -> Result<()> {
    let mut hid_buf = [0u8; uuid::fmt::Simple::LENGTH];
    db::query(blank_history_entries_sql!("history_id = ?1"))
        .bind(&*history_id.0.as_simple().encode_lower(&mut hid_buf))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(super) async fn apply_delete_payload_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    record_id: RecordId,
    history_id: HistoryId,
) -> Result<Option<RemovedLiveRow>> {
    insert_history_delete_in_tx(tx, record_id, history_id).await?;
    // The live entry leaves live history before the blanking, because the blanking clears the
    // command that the delete reports.
    let removed = take_live_entry_out_in_tx(tx, history_id).await?;
    blank_history_entry_in_tx(tx, history_id).await?;
    Ok(removed)
}

pub(super) async fn append_create(
    append: &mut LocalAppend<'_>,
    history: &History,
) -> Result<PushedHistoryRecord> {
    let appended = append.append().await?;
    let _ = apply_create_payload_in_tx(appended.tx, appended.id, history).await?;
    Ok(PushedHistoryRecord {
        record_id: appended.id,
        idx: appended.idx,
    })
}

/// Records `history` and makes its entry live, unless a live entry has the same id or the same
/// `(timestamp, cwd, command)`.
pub(super) async fn append_import(append: &mut LocalAppend<'_>, history: &History) -> Result<()> {
    // The append holds the write lock, so no other write can claim the id or the
    // `(timestamp, cwd, command)` between this lookup and `make_entry_live_in_tx`.
    if has_conflicting_live_entry_in_tx(append.tx(), history).await? {
        return Ok(());
    }
    let appended = append.append().await?;
    insert_history_entry_in_tx(appended.tx, appended.id, history, EntryPayloadMode::Full).await?;
    let _ = make_entry_live_in_tx(appended.tx, appended.id).await?;
    Ok(())
}

pub(super) async fn append_delete(
    append: &mut LocalAppend<'_>,
    history_id: HistoryId,
) -> Result<Option<RemovedLiveRow>> {
    let appended = append.append().await?;
    apply_delete_payload_in_tx(appended.tx, appended.id, history_id).await
}

pub(super) async fn load_entries_by_ids(
    pool: &SqlitePool,
    encoded_json: &str,
    capacity: usize,
) -> Result<HashMap<RecordId, History>> {
    let mut rows = pin!(
        db::query_as::<_, KeyedHistoryEntryRow>(concat!(
            "select record_id, history_id, timestamp, duration, exit, command, cwd, session,
                    hostname, deleted_at, author, intent, shell, author_kind
             from history_entries
             where record_id in ",
            record_ids_json_sql!("?1")
        ))
        .bind(encoded_json)
        .fetch(pool)
    );
    let mut map = HashMap::with_capacity(capacity);
    while let Some(row) = rows.try_next().await? {
        map.insert(row.record_id, row.history);
    }
    Ok(map)
}

pub(super) async fn load_deletes_by_ids(
    pool: &SqlitePool,
    encoded_json: &str,
) -> Result<HashMap<RecordId, HistoryId>> {
    let mut rows = pin!(
        db::query_as::<_, KeyedHistoryDeleteRow>(concat!(
            "select record_id, history_id
             from history_deletes
             where record_id in ",
            record_ids_json_sql!("?1")
        ))
        .bind(encoded_json)
        .fetch(pool)
    );
    let mut map = HashMap::new();
    while let Some(row) = rows.try_next().await? {
        map.insert(row.record_id, row.history_id);
    }
    Ok(map)
}

/// Every history record in `pool`, in log order.
#[cfg(any(test, feature = "test-support"))]
pub(super) async fn load_history_records(pool: &SqlitePool) -> Result<Vec<super::HistoryRecord>> {
    use crate::record::sqlite_store::tag_id_sql;

    let mut rows = pin!(
        db::query(concat!(
            "select
                 e.history_id, e.timestamp, e.duration, e.exit, e.command, e.cwd, e.session,
                 e.hostname, e.deleted_at, e.author, e.intent, e.shell, e.author_kind,
                 d.history_id as delete_history_id
             from store s
             left join history_entries e on e.record_id = s.id
             left join history_deletes d on d.record_id = s.id
             where s.tag = ",
            tag_id_sql!("'history'"),
            " and s.skipped is null
             order by s.idx asc"
        ))
        .fetch(pool)
    );
    let mut records = Vec::new();
    while let Some(row) = rows.try_next().await? {
        if row.try_get::<Option<HistoryId>, _>("history_id")?.is_some() {
            let entry = <HistoryEntryRow as sqlx::FromRow<SqliteRow>>::from_row(&row)?;
            records.push(super::HistoryRecord::Create(entry.history));
        } else if let Some(id) = row.try_get::<Option<HistoryId>, _>("delete_history_id")? {
            records.push(super::HistoryRecord::Delete(id));
        }
    }
    Ok(records)
}
