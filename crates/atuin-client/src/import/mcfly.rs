//! Import history from the SQLite database of [McFly](https://github.com/cantino/mcfly).
//!
//! McFly records each command in its `commands` table. On its first run, McFly also copies the
//! shell's history file into that table. Those copied rows have the session `IMPORTED` and no
//! directory, and their exit code is a 0 that McFly never observed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use atuin_common::db;
use atuin_common::path::PathBufExt as _;
use atuin_common::utils::uuid_v7;
use atuin_domain::record::CmdOrigin;
use eyre::{Result, WrapErr as _, eyre};
use futures::TryStreamExt as _;
use jiff::Timestamp;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool};
use tracing::warn;

use super::{Importer, Loader};
use crate::history::History;
use crate::history::builder::HistoryImported;

/// The session McFly gives the rows that it copies from the shell's history file.
const SHELL_HISTORY_SESSION: &str = "IMPORTED";

/// A row of McFly's `commands` table.
#[derive(Debug, sqlx::FromRow)]
struct McflyCommand {
    id: i64,
    cmd: String,
    session_id: String,
    /// Seconds since the Unix epoch.
    when_run: i64,
    exit_code: i64,
    /// The directory that the command ran in, if McFly recorded one.
    dir: Option<String>,
}

impl McflyCommand {
    /// Convert the row into a history entry in `session`, or `None` if `when_run` is out of range.
    fn into_history(self, session: String, cmd_origin: CmdOrigin) -> Option<History> {
        let Ok(timestamp) = Timestamp::from_second(self.when_run) else {
            warn!(
                id = self.id,
                when_run = self.when_run,
                "skipping a McFly command whose timestamp is out of range"
            );
            return None;
        };
        let exit = if self.session_id == SHELL_HISTORY_SESSION {
            HistoryImported::DEFAULT_EXIT
        } else {
            self.exit_code
        };

        let imported = History::import()
            .timestamp(timestamp)
            .command(self.cmd)
            .cwd(self.dir.unwrap_or_else(|| HistoryImported::UNKNOWN_CWD.to_owned()))
            .exit(exit)
            .session(session)
            .cmd_origin(cmd_origin)
            .build();
        Some(imported.into())
    }
}

/// Imports the history in McFly's database.
#[derive(Debug)]
pub struct Mcfly {
    pool: SqlitePool,
    cmd_origin: CmdOrigin,
}

impl Mcfly {
    /// Open the McFly database at `path`, read-only.
    pub async fn open(path: &Path) -> Result<Self> {
        let options = SqliteConnectOptions::new().filename(path).read_only(true);
        let pool = SqlitePool::connect_with(options)
            .await
            .wrap_err_with(|| format!("could not open the McFly database at {}", path.display()))?;
        Ok(Self {
            pool,
            cmd_origin: CmdOrigin::probe_current(),
        })
    }

    /// Find McFly's database in the places where McFly itself keeps it.
    pub fn histpath() -> Result<PathBuf> {
        let candidates = Self::histpath_candidates();
        candidates.iter().find(|path| path.is_file()).cloned().ok_or_else(|| {
            eyre!(
                "could not find McFly's database at any of {candidates:?}; pass its path with \
                 `atuin import mcfly --file <path>`"
            )
        })
    }

    /// The places where McFly keeps `history.db`, in the order that McFly picks them.
    fn histpath_candidates() -> Vec<PathBuf> {
        let app_dir = if cfg!(target_os = "macos") {
            "McFly"
        } else if cfg!(windows) {
            r"McFly\data"
        } else {
            "mcfly"
        };
        let mut candidates: Vec<PathBuf> = [
            dirs::home_dir().map(|home| home.joined(".mcfly")),
            dirs::data_dir().map(|dir| dir.joined(app_dir)),
            dirs::data_local_dir().map(|dir| dir.joined(app_dir)),
        ]
        .into_iter()
        .flatten()
        .map(|dir| dir.joined("history.db"))
        .collect();
        // Outside Windows, `data_dir` and `data_local_dir` are the same directory.
        candidates.dedup();
        candidates
    }
}

#[async_trait]
impl Importer for Mcfly {
    const NAME: &'static str = "mcfly";

    async fn new() -> Result<Self> {
        Self::open(&Self::histpath()?).await
    }

    async fn entries(&mut self) -> Result<usize> {
        let count: i64 = db::query_scalar("SELECT COUNT(*) FROM commands WHERE cmd != ''")
            .fetch_one(&self.pool)
            .await
            .wrap_err("could not count McFly's commands")?;
        Ok(usize::try_from(count)?)
    }

    async fn load(self, loader: &mut impl Loader) -> Result<()> {
        let query = "
            SELECT id, cmd, session_id, when_run, exit_code, dir
            FROM commands
            WHERE cmd != ''
            ORDER BY when_run, id
        ";
        let mut rows = db::query_as::<_, McflyCommand>(query).fetch(&self.pool);

        let mut sessions = HashMap::new();
        while let Some(row) = rows.try_next().await.wrap_err("could not read McFly's commands")? {
            let session = sessions
                .entry(row.session_id.clone())
                .or_insert_with(|| uuid_v7().as_simple().to_string())
                .clone();
            let Some(history) = row.into_history(session, self.cmd_origin.clone()) else {
                continue;
            };
            loader.push(history).await?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::{fixture, rstest};

    use super::*;
    use crate::import::tests::TestLoader;

    /// McFly's `commands` table, as McFly creates it.
    const MCFLY_SCHEMA: &str = "
        CREATE TABLE commands(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            cmd TEXT NOT NULL,
            cmd_tpl TEXT,
            session_id TEXT NOT NULL,
            when_run INTEGER NOT NULL,
            exit_code INTEGER NOT NULL,
            selected INTEGER NOT NULL,
            dir TEXT,
            old_dir TEXT
        )
    ";

    /// `2023-01-01 12:00:00` UTC, in seconds since the Unix epoch.
    const NOON: i64 = 1_672_574_400;

    /// A database with McFly's schema, filled the way McFly fills it.
    struct McflyDb {
        pool: SqlitePool,
    }

    impl McflyDb {
        async fn create(options: SqliteConnectOptions) -> Self {
            let pool = SqlitePool::connect_with(options.create_if_missing(true)).await.unwrap();
            db::query(MCFLY_SCHEMA).execute(&pool).await.unwrap();
            Self { pool }
        }

        /// Insert a command the way `mcfly add` records it.
        async fn record(&self, cmd: &str, session_id: &str, when_run: i64, exit_code: i64) {
            db::query(
                "INSERT INTO commands
                     (cmd, cmd_tpl, session_id, when_run, exit_code, selected, dir)
                 VALUES (?, ?, ?, ?, ?, 0, '/home/user')",
            )
            .bind(cmd)
            .bind(cmd)
            .bind(session_id)
            .bind(when_run)
            .bind(exit_code)
            .execute(&self.pool)
            .await
            .unwrap();
        }

        /// Insert a command the way McFly's first run copies it from the shell's history file.
        async fn copy_from_shell_history(&self, cmd: &str, when_run: i64) {
            db::query(
                "INSERT INTO commands (cmd, cmd_tpl, session_id, when_run, exit_code, selected)
                 VALUES (?, ?, 'IMPORTED', ?, 0, 0)",
            )
            .bind(cmd)
            .bind(cmd)
            .bind(when_run)
            .execute(&self.pool)
            .await
            .unwrap();
        }

        fn into_importer(self) -> Mcfly {
            Mcfly {
                pool: self.pool,
                cmd_origin: CmdOrigin::try_from("box:user").unwrap(),
            }
        }

        async fn import(self) -> Vec<History> {
            let mut loader = TestLoader::default();
            self.into_importer().load(&mut loader).await.unwrap();
            loader.buf
        }
    }

    #[fixture]
    async fn mcfly_db() -> McflyDb {
        McflyDb::create(":memory:".parse().unwrap()).await
    }

    #[rstest]
    #[tokio::test]
    async fn imports_a_recorded_command(#[future(awt)] mcfly_db: McflyDb) {
        mcfly_db.record("cargo build", "a", NOON, 101).await;

        let imported = mcfly_db.import().await;

        let [history] = imported.as_slice() else {
            panic!("expected one command, got {imported:?}");
        };
        assert_eq!(history.timestamp, "2023-01-01T12:00:00Z".parse::<Timestamp>().unwrap());
        assert_eq!(history.command, "cargo build");
        assert_eq!(history.cwd, "/home/user");
        assert_eq!(history.exit, 101);
        assert_eq!(history.cmd_origin, CmdOrigin::try_from("box:user").unwrap());
    }

    #[rstest]
    #[tokio::test]
    async fn a_command_copied_from_shell_history_has_no_cwd_or_exit(
        #[future(awt)] mcfly_db: McflyDb,
    ) {
        mcfly_db.copy_from_shell_history("git status", NOON).await;

        let imported = mcfly_db.import().await;

        let [history] = imported.as_slice() else {
            panic!("expected one command, got {imported:?}");
        };
        assert_eq!(history.command, "git status");
        assert_eq!(history.cwd, HistoryImported::UNKNOWN_CWD);
        assert_eq!(history.exit, HistoryImported::DEFAULT_EXIT);
    }

    #[rstest]
    #[tokio::test]
    async fn commands_of_one_mcfly_session_share_a_session(#[future(awt)] mcfly_db: McflyDb) {
        mcfly_db.record("ls", "a", NOON, 0).await;
        mcfly_db.record("pwd", "b", NOON + 1, 0).await;
        mcfly_db.record("cd", "a", NOON + 2, 0).await;

        let imported = mcfly_db.import().await;

        let sessions: Vec<&str> = imported.iter().map(|h| h.session.as_str()).collect();
        assert_eq!(sessions[0], sessions[2]);
        assert_ne!(sessions[0], sessions[1]);
    }

    #[rstest]
    #[tokio::test]
    async fn commands_come_out_in_the_order_they_ran(#[future(awt)] mcfly_db: McflyDb) {
        mcfly_db.record("second", "a", NOON + 1, 0).await;
        mcfly_db.record("first", "a", NOON, 0).await;
        mcfly_db.record("third", "a", NOON + 1, 0).await;

        let imported = mcfly_db.import().await;

        let commands: Vec<&str> = imported.iter().map(|h| h.command.as_str()).collect();
        assert_eq!(commands, ["first", "second", "third"]);
    }

    #[rstest]
    #[case::empty_command("", NOON)]
    #[case::out_of_range_timestamp("ls", i64::MAX)]
    #[tokio::test]
    async fn skips_a_command_it_cannot_import(
        #[future(awt)] mcfly_db: McflyDb,
        #[case] cmd: &str,
        #[case] when_run: i64,
    ) {
        mcfly_db.record(cmd, "a", when_run, 0).await;
        mcfly_db.record("kept", "a", NOON + 1, 0).await;

        let imported = mcfly_db.import().await;

        let commands: Vec<&str> = imported.iter().map(|h| h.command.as_str()).collect();
        assert_eq!(commands, ["kept"]);
    }

    #[rstest]
    #[tokio::test]
    async fn counts_only_the_commands_it_imports(#[future(awt)] mcfly_db: McflyDb) {
        mcfly_db.record("ls", "a", NOON, 0).await;
        mcfly_db.record("", "a", NOON + 1, 0).await;

        let mut mcfly = mcfly_db.into_importer();

        assert_eq!(mcfly.entries().await.unwrap(), 1);
    }

    /// The path is a file name, so a `%` in it is not a URL escape.
    #[rstest]
    #[tokio::test]
    async fn opens_a_path_that_looks_like_a_url_escape() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("100%25.db");
        let db = McflyDb::create(SqliteConnectOptions::new().filename(&path)).await;
        db.record("ls", "a", NOON, 0).await;
        db.pool.close().await;

        let mut mcfly = Mcfly::open(&path).await.unwrap();

        assert_eq!(mcfly.entries().await.unwrap(), 1);
    }

    #[rstest]
    #[tokio::test]
    async fn opening_a_missing_database_names_it_and_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");

        let err = Mcfly::open(&path).await.unwrap_err();

        assert!(err.to_string().contains(&path.display().to_string()), "{err:#}");
        assert!(!path.exists());
    }
}
