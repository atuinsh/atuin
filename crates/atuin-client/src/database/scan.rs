//! Scans of the whole history that lend each entry to a callback.
//!
//! `sqlx` copies every column of a row, and then sends the row to another thread. For a scan of the
//! whole history, that takes much longer than reading the rows does. A `rusqlite` statement that is
//! stepped on a blocking thread lends out the text of the current row instead.

use std::ops::ControlFlow;
use std::panic;
use std::time::Duration;

use atuin_common::sync::spawn_blocking;
use atuin_common::time::TimestampExt as _;
use atuin_domain::record::CmdOrigin;
use jiff::Timestamp;
use rusqlite::types::{FromSqlError, FromSqlResult, ValueRef};
use rusqlite::{Connection, OpenFlags, Row, params_from_iter};
use strum::VariantNames as _;
use thiserror::Error;
use tokio_util::sync::CancellationToken;
use tracing::instrument;

use super::Sqlite;
use crate::history::builder::HistoryFromDb;
use crate::history::{AuthorKind, HistoryId, HistoryRef};

/// How long a read waits for another connection's lock. It is sqlx's default.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Why [`Sqlite::scan_live`] failed.
#[derive(Debug, Error)]
pub enum ScanError {
    #[error("failed to read the history database: {0}")]
    Read(#[from] rusqlite::Error),
    #[error("failed to decode the column `{column}` of a history entry: {source}")]
    Decode {
        column: &'static str,
        source: FromSqlError,
    },
    #[error("the scan was cancelled by its runtime shutting down")]
    Cancelled,
}

/// The columns that a scan reads, in the order that it selects them.
#[derive(Debug, Clone, Copy, strum_macros::IntoStaticStr, strum_macros::VariantNames)]
#[strum(serialize_all = "snake_case")]
enum Column {
    Id,
    Timestamp,
    Duration,
    Exit,
    Command,
    Cwd,
    Session,
    Hostname,
    Author,
    Intent,
    Shell,
    AuthorKind,
}

impl Column {
    /// Decode this column of `row` with `decode`.
    fn get<'r, T>(
        self,
        row: &'r Row<'_>,
        decode: impl FnOnce(ValueRef<'r>) -> FromSqlResult<T>,
    ) -> Result<T, ScanError> {
        decode(row.get_ref(self as usize)?).map_err(|source| ScanError::Decode {
            column: self.into(),
            source,
        })
    }

    fn text<'r>(self, row: &'r Row<'_>) -> Result<&'r str, ScanError> {
        self.get(row, |value| value.as_str())
    }

    fn integer(self, row: &Row<'_>) -> Result<i64, ScanError> {
        self.get(row, |value| value.as_i64())
    }
}

struct Scan {
    /// See [`atuin_common::db::sqlite::Sqlite::reader_name`].
    database: String,
    page_size: usize,
    stop: CancellationToken,
}

impl Scan {
    /// See [`Sqlite::scan_live`].
    fn run(
        &self,
        mut visit: impl FnMut(&HistoryRef<'_>) -> ControlFlow<()>,
    ) -> Result<(), ScanError> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI;
        let conn = Connection::open_with_flags(&self.database, flags)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;

        let mut page_end = None;
        while let ControlFlow::Continue(last) = self.page(&conn, page_end, &mut visit)? {
            page_end = Some(last);
        }
        Ok(())
    }

    /// Visit the page of entries that comes after the entry `after`, in one read transaction.
    ///
    /// Continues with the id of the page's last entry if there may be another page.
    fn page(
        &self,
        conn: &Connection,
        after: Option<HistoryId>,
        visit: &mut impl FnMut(&HistoryRef<'_>) -> ControlFlow<()>,
    ) -> Result<ControlFlow<(), HistoryId>, ScanError> {
        let mut page = conn.prepare_cached(&format!(
            "select {columns} from history where deleted_at is null {cursor} order by id desc \
             limit {limit}",
            columns = Column::VARIANTS.join(", "),
            cursor = if after.is_some() {
                "and id < ?1"
            } else {
                ""
            },
            limit = self.page_size,
        ))?;
        let mut rows = page.query(params_from_iter(after.map(|id| id.to_string())))?;

        // Neighbouring entries mostly share their origin, so it is parsed only when it changes.
        let mut origin = CmdOrigin::default();
        let mut visited = 0;
        while let Some(row) = rows.next()? {
            if self.stop.is_cancelled() {
                break;
            }
            let hostname = Column::Hostname.text(row)?;
            if origin.as_str() != hostname {
                #[allow(deprecated)]
                {
                    origin = CmdOrigin::parse_lenient(hostname);
                }
            }
            let entry = Self::entry(row, hostname, &origin)?;
            if visit(&entry).is_break() {
                break;
            }
            visited += 1;
            if visited == self.page_size {
                return Ok(ControlFlow::Continue(entry.id));
            }
        }
        Ok(ControlFlow::Break(()))
    }

    /// Decode `row` like the [`History`](crate::history::History) that sqlx reads from it.
    ///
    /// A column that only later versions added is taken as missing if it can't be decoded.
    fn entry<'r>(
        row: &'r Row<'_>,
        hostname: &'r str,
        cmd_origin: &'r CmdOrigin,
    ) -> Result<HistoryRef<'r>, ScanError> {
        Ok(HistoryRef {
            id: Column::Id.get(row, |id| id.as_str()?.parse().map_err(FromSqlError::other))?,
            timestamp: Timestamp::from_unix_nanos_i64(Column::Timestamp.integer(row)?),
            duration: Column::Duration.integer(row)?,
            exit: Column::Exit.integer(row)?,
            command: Column::Command.text(row)?,
            cwd: Column::Cwd.text(row)?,
            session: Column::Session.text(row)?,
            cmd_origin,
            author: HistoryFromDb::author_or_user(Column::Author.text(row).ok(), hostname),
            intent: Column::Intent.text(row).ok().filter(|intent| !intent.trim().is_empty()),
            deleted_at: None,
            shell: Column::Shell.text(row).ok(),
            author_kind: Column::AuthorKind.integer(row).ok().and_then(AuthorKind::from_db),
        })
    }
}

impl Sqlite {
    /// Pass every live entry to `visit`, along with `state`. Returns `state` after the last entry,
    /// or after `visit` breaks.
    ///
    /// The entries come in descending order of their ids. `visit` runs on a blocking thread. If
    /// this future is dropped, the scan stops before its next entry and drops `state`.
    ///
    /// Each page of `page_size` entries is read in a transaction of its own, because SQLite can't
    /// reset the WAL during a read transaction. So the scan can miss an entry that is written while
    /// it runs.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn scan_live<S, F>(
        &self,
        page_size: usize,
        mut state: S,
        mut visit: F,
    ) -> Result<S, ScanError>
    where
        S: Send + 'static,
        F: FnMut(&mut S, &HistoryRef<'_>) -> ControlFlow<()> + Send + 'static,
    {
        let stop = CancellationToken::new();
        let scan = Scan {
            database: self.sqlite.reader_name().to_owned(),
            page_size,
            stop: stop.clone(),
        };
        let _stop_on_drop = stop.drop_guard();

        let scan = spawn_blocking(move || {
            scan.run(|entry| visit(&mut state, entry))?;
            Ok(state)
        });
        match scan.await {
            Ok(result) => result,
            Err(err) => match err.try_into_panic() {
                Ok(panic) => panic::resume_unwind(panic),
                Err(_) => Err(ScanError::Cancelled),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::mpsc;

    use atuin_common::db;
    use itertools::Itertools as _;
    use rstest::{fixture, rstest};

    use super::*;
    use crate::history::History;
    use crate::settings::test_local_timeout;

    /// Names of columns, and the SQL literals to store in them.
    type Columns = &'static [(&'static str, &'static str)];

    /// Rows that the history can hold, as the columns in which each differs from an ordinary row.
    const ROWS: &[Columns] = &[
        &[],
        &[("author", "NULL"), ("intent", "NULL"), ("shell", "NULL"), ("author_kind", "NULL")],
        &[("author", "'  '"), ("intent", "'  '"), ("shell", "''")],
        &[("intent", "'to see what changed'")],
        &[("deleted_at", "1700000000000000000")],
        // Agents, by their kind or by their name, and users who are named like one.
        &[("author_kind", "2")],
        &[("author", "'claude-code'"), ("author_kind", "NULL")],
        &[("author", "'claude-code'"), ("author_kind", "1")],
        &[("author", "'pi'"), ("author_kind", "NULL"), ("hostname", "'host:pi'")],
        &[("author", "NULL"), ("author_kind", "NULL"), ("hostname", "'host:pi'")],
        &[("author", "'pi'"), ("author_kind", "NULL"), ("hostname", "'pi'")],
        // Origins that aren't `host:user`.
        &[("author", "NULL"), ("hostname", "'legacy-host'")],
        &[("author", "NULL"), ("hostname", "'host:'")],
        &[("author", "NULL"), ("hostname", "'host:a:b'")],
        &[("author", "NULL"), ("hostname", "''")],
        // Kinds that this version doesn't know.
        &[("author_kind", "99")],
        &[("author_kind", "-1")],
        &[("author_kind", "258")],
        &[("author_kind", "'agent'")],
        // Text that isn't valid UTF-8, and blobs, in the columns where they count as missing.
        &[("author", "cast(x'ff' as text)"), ("author_kind", "NULL")],
        &[("intent", "cast(x'ff' as text)"), ("shell", "cast(x'ff' as text)")],
        &[("author", "x'7069'"), ("intent", "x'7069'"), ("shell", "x'7a7368'")],
        &[("session", "'not a uuid'")],
        &[("command", "''"), ("cwd", "''")],
        &[("command", "'a' || char(0) || 'b'")],
        &[("command", "'écho 你好'"), ("cwd", "'/home/ünï'")],
        &[("duration", "-1"), ("exit", "-1")],
        &[("timestamp", "-9223372036854775808")],
        &[("timestamp", "9223372036854775807")],
    ];

    #[fixture]
    async fn empty_db() -> Sqlite {
        Sqlite::in_memory(test_local_timeout()).await.unwrap()
    }

    /// Insert the `i`th row, which is an ordinary one except in `columns`.
    async fn insert(db: &Sqlite, i: usize, columns: Columns) {
        let mut row = BTreeMap::from([
            ("id", format!("'018f011c9a0a7000800000000000{i:04x}'")),
            ("timestamp", format!("{}", 1_700_000_000_123_456_789 + i)),
            ("duration", "5".to_owned()),
            ("exit", "0".to_owned()),
            ("command", "'git status'".to_owned()),
            ("cwd", "'/tmp'".to_owned()),
            ("session", "'018f011c9a0a70008000000000000001'".to_owned()),
            ("hostname", "'host:ellie'".to_owned()),
            ("deleted_at", "NULL".to_owned()),
            ("author", "'ellie'".to_owned()),
            ("intent", "NULL".to_owned()),
            ("shell", "'zsh'".to_owned()),
            ("author_kind", "1".to_owned()),
        ]);
        row.extend(columns.iter().map(|&(column, value)| (column, value.to_owned())));

        let (names, values) = (row.keys().join(", "), row.values().join(", "));
        db::query(sqlx::AssertSqlSafe(format!("insert into history ({names}) values ({values})")))
            .execute(db.sqlite.pool())
            .await
            .unwrap();
    }

    /// The live entries as [`Sqlite::all_paged`] reads them.
    async fn paged(db: &Sqlite, page_size: usize) -> sqlx::Result<Vec<History>> {
        let mut pager = db.all_paged(page_size, false);
        let mut entries = Vec::new();
        while let Some(page) = pager.next().await? {
            entries.extend(page);
        }
        Ok(entries)
    }

    /// The commands of the live entries as [`Sqlite::scan_live`] reads them.
    async fn scanned(db: &Sqlite) -> Result<Vec<String>, ScanError> {
        db.scan_live(10, Vec::new(), |commands, entry| {
            commands.push(entry.command.to_owned());
            ControlFlow::Continue(())
        })
        .await
    }

    /// A scan reads the same entries as [`Sqlite::all_paged`], in the same order.
    #[rstest]
    #[tokio::test]
    async fn reads_every_live_entry_as_sqlx_does(
        #[future(awt)]
        #[from(empty_db)]
        db: Sqlite,
        #[values(1, 2, ROWS.len() - 1, ROWS.len(), 5000)] page_size: usize,
    ) {
        for (i, row) in ROWS.iter().enumerate() {
            insert(&db, i, row).await;
        }
        let expected = paged(&db, page_size).await.unwrap();
        assert_eq!(expected.len(), ROWS.len() - 1, "one row is a tombstone");

        let unread = db
            .scan_live(page_size, expected.into_iter(), |expected, entry| {
                let expected = expected.next().expect("the scan read too many entries");
                assert_eq!(*entry, HistoryRef::from(&expected));
                ControlFlow::Continue(())
            })
            .await
            .unwrap();
        assert_eq!(unread.count(), 0);
    }

    /// A row that sqlx can't decode as a [`History`] fails the scan too.
    #[rstest]
    #[case::id(&[("id", "'not a uuid'")])]
    #[case::blob_id(&[("id", "x'018f'")])]
    #[case::null_id(&[("id", "NULL")])]
    #[case::text_timestamp(&[("timestamp", "'soon'")])]
    #[case::real_timestamp(&[("timestamp", "1.5")])]
    #[case::duration(&[("duration", "'long'")])]
    #[case::exit(&[("exit", "x'01'")])]
    #[case::blob_command(&[("command", "x'6c73'")])]
    #[case::invalid_command(&[("command", "cast(x'ff' as text)")])]
    #[case::cwd(&[("cwd", "cast(x'ff' as text)")])]
    #[case::session(&[("session", "x'ff'")])]
    #[case::hostname(&[("hostname", "cast(x'ff' as text)")])]
    #[tokio::test]
    async fn fails_on_a_row_that_sqlx_fails_on(
        #[future(awt)]
        #[from(empty_db)]
        db: Sqlite,
        #[case] row: Columns,
    ) {
        insert(&db, 0, &[]).await;
        insert(&db, 1, row).await;

        assert!(matches!(paged(&db, 10).await, Err(sqlx::Error::ColumnDecode { .. })));
        let err = scanned(&db).await.unwrap_err();
        assert!(matches!(err, ScanError::Decode { column, .. } if column == row[0].0), "{err}");
    }

    /// A scan opens the same database as the pool, however the setting `db_path` names it.
    #[rstest]
    #[case::path("{dir}/history.db")]
    #[case::characters_that_a_uri_escapes("{dir}/my history#1.db")]
    #[case::percent_encoded("{dir}/my%20history%23.db")]
    #[case::sqlite_uri("sqlite://{dir}/history.db")]
    #[case::sqlite_uri_with_mode("sqlite:{dir}/history.db?mode=rwc")]
    #[case::shared_cache("{dir}/history.db?cache=shared")]
    #[case::immutable("{dir}/history.db?immutable=true")]
    #[cfg_attr(unix, case::vfs("{dir}/my%20history%3f.db?vfs=unix-dotfile"))]
    #[case::memory(":memory:")]
    #[case::sqlite_memory("sqlite::memory:")]
    #[case::memory_uri("file:scan-uri?mode=memory&cache=shared")]
    #[tokio::test]
    async fn opens_the_database_of_the_pool(#[case] db_path: &str) {
        let dir = tempfile::tempdir().unwrap();
        let db_path = db_path.replace("{dir}", dir.path().to_str().unwrap());
        let db = Sqlite::new(&db_path, test_local_timeout()).await.unwrap();
        insert(&db, 0, &[]).await;

        assert_eq!(scanned(&db).await.unwrap(), ["git status"]);
    }

    /// A scan reads a history on storage that refuses writes. SQLite can't make the WAL index that
    /// a reader otherwise needs there.
    #[cfg(unix)]
    #[rstest]
    #[tokio::test]
    async fn opens_a_database_on_read_only_storage() {
        async fn write(path: &Path) {
            let db = Sqlite::new(path, test_local_timeout()).await.unwrap();
            insert(&db, 0, &[]).await;
            db.sqlite.close().await;
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        write(&path).await;
        let Some(_locked) = atuin_common::test_utils::ReadOnlyTree::lock(dir.path()) else {
            return;
        };

        let db = Sqlite::new(&path, test_local_timeout()).await.unwrap();
        assert_eq!(scanned(&db).await.unwrap(), ["git status"]);
    }

    #[rstest]
    #[tokio::test]
    async fn stops_when_the_visitor_breaks(
        #[future(awt)]
        #[from(empty_db)]
        db: Sqlite,
        #[values(1, 2, 10)] page_size: usize,
    ) {
        for i in 0..5 {
            insert(&db, i, &[]).await;
        }
        let visited = db
            .scan_live(page_size, 0, |visited, _| {
                *visited += 1;
                if *visited == 2 {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .await
            .unwrap();
        assert_eq!(visited, 2);
    }

    /// Dropping the future stops the scan, so that it can't hold up the runtime's shutdown.
    #[rstest]
    #[tokio::test]
    async fn stops_when_its_future_is_dropped(
        #[future(awt)]
        #[from(empty_db)]
        db: Sqlite,
    ) {
        for i in 0..5 {
            insert(&db, i, &[]).await;
        }
        let (visited_tx, visited_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel::<()>();
        let scan = db.scan_live(10, (), move |(), entry| {
            visited_tx.send(entry.id).unwrap();
            // Fails once the test drops the sender, which it does after it dropped the scan.
            let _ = resume_rx.recv();
            ControlFlow::Continue(())
        });
        assert!(tokio::time::timeout(Duration::from_millis(100), scan).await.is_err());
        drop(resume_tx);

        // This waits for the scan to drop its visitor.
        assert!(visited_rx.iter().count() <= 1);
    }
}
