//! What the CLI's `conversation_summaries.db` says of a conversation: its title, and the directory
//! it works in. The transcript records neither.
//!
//! The CLI adds a conversation's row once its first turn ends, and rewrites the row as later turns
//! end. It titles an interactive conversation itself, and leaves the title of a print-mode
//! (`agy -p`) conversation empty. A conversation resumed from another directory keeps the
//! directory it was started in.
//!
//! The daemon never holds the database open: each read opens it read-only, reads one row and
//! closes it, so the CLI sees nobody holding its database between reads.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use sqlx::{Connection, Sqlite};

use crate::db::query_as;
use crate::path::PathBufExt as _;

/// The database's file name, in the CLI's data directory.
pub const DB_FILE: &str = "conversation_summaries.db";

/// The write-ahead log beside [`DB_FILE`], whose modification time moves on every commit.
const WAL_FILE: &str = "conversation_summaries.db-wal";

/// How long a read waits on a CLI writer's lock.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// What the database says of one conversation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    /// The title the CLI gave the conversation; `None` while it has none.
    pub title: Option<String>,
    /// The conversation's first workspace, which the CLI works in.
    pub cwd: Option<PathBuf>,
}

impl Summary {
    /// The summary of a row holding `title` and `workspace_uris`, the JSON list of `file://` URIs
    /// the CLI keeps.
    fn of(title: &str, workspace_uris: &str) -> Self {
        let title = title.trim();
        let uris: Vec<String> = serde_json::from_str(workspace_uris).unwrap_or_default();
        Self {
            title: (!title.is_empty()).then(|| title.to_owned()),
            cwd: uris
                .first()
                .and_then(|uri| url::Url::parse(uri).ok())
                .and_then(|url| url.to_file_path().ok()),
        }
    }
}

/// The row of conversation `id` in the database in the CLI's data directory `home`; `None` when
/// there is none yet. `Err` when the database can't be read.
async fn read(home: &Path, id: &str) -> Result<Option<Summary>, sqlx::Error> {
    let db = home.join(DB_FILE);
    if !db.is_file() {
        return Ok(None);
    }
    read_from(&db, id).await.inspect_err(|err| {
        tracing::debug!(db = %db.display(), %err, "reading an Antigravity summary failed");
    })
}

async fn read_from(db: &Path, id: &str) -> Result<Option<Summary>, sqlx::Error> {
    let read_only = SqliteConnectOptions::new()
        .filename(db)
        .create_if_missing(false)
        .read_only(true)
        .busy_timeout(BUSY_TIMEOUT);
    let mut conn = SqliteConnection::connect_with(&read_only).await?;
    let row: Result<Option<(String, String)>, _> = query_as::<Sqlite, (String, String)>(
        "SELECT title, workspace_uris FROM conversation_summaries WHERE conversation_id = ?",
    )
    .bind(id)
    .fetch_optional(&mut conn)
    .await;
    if let Err(err) = conn.close().await {
        tracing::debug!(%err, "closing an Antigravity summary database failed");
    }
    Ok(row?.map(|(title, uris)| Summary::of(&title, &uris)))
}

/// When the database in `home` last changed: the modification times of the file and its
/// write-ahead log. Blocking.
fn stamp(home: &Path) -> (Option<SystemTime>, Option<SystemTime>) {
    let modified = |name: &str| {
        std::fs::metadata(home.to_path_buf().joined(name)).and_then(|m| m.modified()).ok()
    };
    (modified(DB_FILE), modified(WAL_FILE))
}

/// Follows one conversation's row: what it said when last read, read again once the database
/// changes.
#[derive(Debug)]
pub struct SummaryWatch {
    home: PathBuf,
    id: String,
    stamp: Option<(Option<SystemTime>, Option<SystemTime>)>,
    summary: Summary,
}

impl SummaryWatch {
    pub fn new(home: PathBuf, id: String) -> Self {
        Self {
            home,
            id,
            stamp: None,
            summary: Summary::default(),
        }
    }

    /// What the row says now.
    pub const fn current(&self) -> &Summary {
        &self.summary
    }

    /// Read the row again when the database changed since the last read of it (or on the
    /// first), and say whether what it says changed. A database that can't be read keeps what
    /// was read before, and is read again on the next call.
    pub async fn refresh(&mut self) -> bool {
        let home = self.home.clone();
        let stamp = tokio::task::spawn_blocking(move || stamp(&home)).await.ok();
        if stamp.is_some() && stamp == self.stamp {
            return false;
        }
        let Ok(read) = read(&self.home, &self.id).await else {
            return false;
        };
        self.stamp = stamp;
        let Some(summary) = read else {
            return false;
        };
        if summary == self.summary {
            return false;
        }
        self.summary = summary;
        true
    }
}

#[cfg(test)]
pub mod tests {
    use rstest::rstest;

    use super::*;

    /// A data directory holding the summaries in `tests/fixtures/agy/summaries.sql`.
    pub async fn home_with_summaries() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        write_summaries(home.path()).await;
        home
    }

    /// Write the summaries in `tests/fixtures/agy/summaries.sql` to the data directory `home`, as
    /// the CLI writes them once a turn ends.
    pub async fn write_summaries(home: &Path) {
        let mut conn = SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(home.join(DB_FILE))
                .create_if_missing(true)
                .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal),
        )
        .await
        .unwrap();
        // Not through `crate::db::query`, which takes only static SQL: this stands for the CLI's
        // own writes.
        #[allow(clippy::disallowed_methods)]
        sqlx::raw_sql(sqlx::AssertSqlSafe(include_str!(
            "../../../tests/fixtures/agy/summaries.sql"
        )))
        .execute(&mut conn)
        .await
        .unwrap();
        conn.close().await.unwrap();
    }

    #[rstest]
    #[case::titled(
        "8141ce0a-5f2f-4a67-8f3b-3247c78f09fb",
        Some("Project Mascot And Secret Word"),
        "/tmp/agy-play/work"
    )]
    #[case::untitled("92b5bf1a-b490-485c-a98e-ae2965d1a41b", None, "/tmp/agy-play/work")]
    #[case::encoded("4d1a4e7c-7306-4edc-a958-76539bb0996b", None, "/tmp/agy-play/work dir")]
    #[tokio::test]
    async fn a_row_names_the_title_and_directory(
        #[case] id: &str,
        #[case] title: Option<&str>,
        #[case] cwd: &str,
    ) {
        let home = home_with_summaries().await;
        let summary = read(home.path(), id).await.unwrap().unwrap();
        assert_eq!(summary.title.as_deref(), title);
        // A `file://` URI names a path with a drive on Windows.
        if cfg!(unix) {
            assert_eq!(summary.cwd.as_deref(), Some(Path::new(cwd)));
        }
    }

    #[rstest]
    #[tokio::test]
    async fn a_conversation_without_a_row_has_no_summary() {
        let home = home_with_summaries().await;
        assert_eq!(read(home.path(), "00000000-0000-0000-0000-000000000000").await.unwrap(), None);
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(read(empty.path(), "8141ce0a-5f2f-4a67-8f3b-3247c78f09fb").await.unwrap(), None);
    }

    #[rstest]
    #[case::no_uris("[]", None)]
    #[case::not_json("file:///w", None)]
    #[case::not_a_file("[\"https://example.com/w\"]", None)]
    #[case::first_of_two("[\"file:///a\", \"file:///b\"]", Some("/a"))]
    fn the_first_workspace_is_the_directory(#[case] uris: &str, #[case] cwd: Option<&str>) {
        if cfg!(unix) {
            assert_eq!(Summary::of("", uris).cwd.as_deref(), cwd.map(Path::new));
        }
    }

    #[rstest]
    #[tokio::test]
    async fn a_watch_reads_again_only_once_the_row_changed() {
        let home = home_with_summaries().await;
        let id = "92b5bf1a-b490-485c-a98e-ae2965d1a41b";
        let mut watch = SummaryWatch::new(home.path().to_path_buf(), id.to_owned());
        assert!(watch.refresh().await);
        assert_eq!(watch.current().title, None);
        assert!(!watch.refresh().await);

        let mut conn = SqliteConnection::connect_with(
            &SqliteConnectOptions::new().filename(home.path().join(DB_FILE)),
        )
        .await
        .unwrap();
        crate::db::query::<Sqlite>(
            "UPDATE conversation_summaries SET title = 'Named Later' WHERE conversation_id = ?",
        )
        .bind(id)
        .execute(&mut conn)
        .await
        .unwrap();
        conn.close().await.unwrap();
        // File times can be whole seconds: make sure the change shows.
        let later = SystemTime::now() + Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(home.path().join(DB_FILE))
            .unwrap()
            .set_modified(later)
            .unwrap();

        assert!(watch.refresh().await);
        assert_eq!(watch.current().title.as_deref(), Some("Named Later"));
    }

    /// A database that can't be read is read again on the next call, though it hasn't changed
    /// since: the failure may have been passing.
    #[rstest]
    #[tokio::test]
    async fn a_failed_read_is_tried_again() {
        let good = home_with_summaries().await;
        let home = tempfile::tempdir().unwrap();
        let db = home.path().join(DB_FILE);
        std::fs::write(&db, "not a database").unwrap();
        let at = SystemTime::now() - Duration::from_secs(60);
        let pin = |path: &Path| {
            std::fs::File::options().write(true).open(path).unwrap().set_modified(at).unwrap();
        };
        pin(&db);
        let id = "8141ce0a-5f2f-4a67-8f3b-3247c78f09fb";
        let mut watch = SummaryWatch::new(home.path().to_path_buf(), id.to_owned());
        assert!(!watch.refresh().await);

        // The database as it should have read, under the same modification time.
        std::fs::copy(good.path().join(DB_FILE), &db).unwrap();
        pin(&db);
        assert!(watch.refresh().await);
        assert_eq!(watch.current().title.as_deref(), Some("Project Mascot And Secret Word"));
    }
}
