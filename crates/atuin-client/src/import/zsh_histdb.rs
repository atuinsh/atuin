// import old shell history from zsh-histdb!
// automatically hoover up all that we can find

// As far as i can tell there are no version numbers in the histdb sqlite DB, so we're going based
// on the schema from 2022-05-01
//
// I have run into some histories that will not import b/c of non UTF-8 characters.
//

//
// An Example sqlite query for hsitdb data:
//
//id|session|command_id|place_id|exit_status|start_time|duration|id|argv|id|host|dir
//
//
//  select
//    history.id,
//    history.start_time,
//    places.host,
//    places.dir,
//    commands.argv
//  from history
//    left join commands on history.command_id = commands.id
//    left join places on history.place_id = places.id ;
//
// CREATE TABLE history  (id integer primary key autoincrement,
//                       session int,
//                       command_id int references commands (id),
//                       place_id int references places (id),
//                       exit_status int,
//                       start_time int,
//                       duration int);
//

use std::collections::HashMap;
use std::path::PathBuf;

use async_trait::async_trait;
use atuin_common::db;
use atuin_common::path::PathBufExt as _;
use atuin_common::utils::uuid_v7;
use atuin_domain::record::{CmdHost, CmdOrigin, CmdUser};
use eyre::{Result, eyre};
use jiff::Timestamp;
use sqlx::Pool;
use sqlx::sqlite::SqlitePool;

use super::Importer;
use crate::history::History;
use crate::import::Loader;

#[derive(sqlx::FromRow, Debug)]
pub struct HistDbEntry {
    pub id: i64,
    /// Seconds since the Unix epoch.
    pub start_time: i64,
    pub host: Vec<u8>,
    pub dir: Vec<u8>,
    pub argv: Vec<u8>,
    pub duration: i64,
    pub exit_status: i64,
    pub session: i64,
}

#[derive(Debug)]
pub struct ZshHistDb {
    histdb: Vec<HistDbEntry>,
    username: CmdUser,
}

/// Read db at given file, return vector of entries.
async fn hist_from_db(dbpath: PathBuf) -> Result<Vec<HistDbEntry>> {
    let connection_str = dbpath
        .to_str()
        .ok_or_else(|| eyre!("Invalid path for SQLite database: {}", dbpath.to_string_lossy()))?;
    let pool = SqlitePool::connect(connection_str).await?;
    hist_from_db_conn(pool).await
}

async fn hist_from_db_conn(pool: Pool<sqlx::Sqlite>) -> Result<Vec<HistDbEntry>> {
    let query = r"
        SELECT
            history.id, history.start_time, history.duration, places.host, places.dir,
            commands.argv, history.exit_status, history.session
        FROM history
        LEFT JOIN commands ON history.command_id = commands.id
        LEFT JOIN places ON history.place_id = places.id
        ORDER BY history.start_time
    ";
    let histdb_vec: Vec<HistDbEntry> =
        db::query_as::<_, HistDbEntry>(query).fetch_all(&pool).await?;
    Ok(histdb_vec)
}

impl ZshHistDb {
    pub fn histpath_candidate() -> Result<PathBuf> {
        // By default histdb database is `${HOME}/.histdb/zsh-history.db`
        // This can be modified by ${HISTDB_FILE}
        //
        //  if [[ -z ${HISTDB_FILE} ]]; then
        //      typeset -g HISTDB_FILE="${HOME}/.histdb/zsh-history.db"
        if let Ok(path) = atuin_common::env::var("HISTDB_FILE") {
            return Ok(PathBuf::from(path));
        }

        let home_dir = dirs::home_dir().ok_or_else(|| eyre!("could not find home directory"))?;
        Ok(home_dir.joined(".histdb/zsh-history.db"))
    }

    pub fn histpath() -> Result<PathBuf> {
        let histdb_path = Self::histpath_candidate()?;
        if histdb_path.exists() {
            Ok(histdb_path)
        } else {
            Err(eyre!("Could not find history file. Try setting $HISTDB_FILE"))
        }
    }
}

#[async_trait]
impl Importer for ZshHistDb {
    // Not sure how this is used
    const NAME: &'static str = "zsh_histdb";

    /// Creates a new ZshHistDb and populates the history based on the pre-populated data
    /// structure.
    async fn new() -> Result<Self> {
        let dbpath = Self::histpath()?;
        let histdb_entry_vec = hist_from_db(dbpath).await?;
        Ok(Self {
            histdb: histdb_entry_vec,
            username: CmdUser::probe_current(),
        })
    }

    async fn entries(&mut self) -> Result<usize> {
        Ok(self.histdb.len())
    }

    async fn load(self, h: &mut impl Loader) -> Result<()> {
        let mut session_map = HashMap::new();
        for entry in self.histdb {
            let command = match std::str::from_utf8(&entry.argv) {
                Ok(s) => s.trim_end(),
                Err(_) => continue, // we can skip past things like invalid utf8
            };
            let cwd = match std::str::from_utf8(&entry.dir) {
                Ok(s) => s.trim_end(),
                Err(_) => continue, // we can skip past things like invalid utf8
            };
            let hostname = String::from_utf8(entry.host)
                .map(CmdHost::from)
                .unwrap_or_else(|_e| CmdHost::probe_current());
            let cmd_origin = CmdOrigin::new(&hostname, &self.username);
            let session = session_map.entry(entry.session).or_insert_with(uuid_v7);

            let Ok(timestamp) = Timestamp::from_second(entry.start_time) else {
                continue; // a start time no clock produced
            };

            let imported = History::import()
                .shell("zsh")
                .timestamp(timestamp)
                .command(command)
                .cwd(cwd)
                .duration(entry.duration.saturating_mul(1_000_000_000))
                .exit(entry.exit_status)
                .session(session.as_simple().to_string())
                .cmd_origin(cmd_origin)
                .build();
            h.push(imported.into()).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod test {
    use atuin_common::env::MockEnv;
    use rstest::rstest;

    use super::*;
    use crate::import::tests::TestLoader;

    #[rstest]
    fn histdb_file_overrides_the_default_path() {
        let env = MockEnv::install();
        env.set("HISTDB_FILE", "custom.db");
        assert_eq!(ZshHistDb::histpath_candidate().unwrap(), PathBuf::from("custom.db"));
    }

    #[rstest]
    #[tokio::test]
    async fn imports_joined_commands_in_time_order_and_saturates_duration() {
        let pool = SqlitePool::connect(":memory:").await.unwrap();
        db::query(
            "CREATE TABLE commands (id INTEGER PRIMARY KEY, argv TEXT);
             CREATE TABLE places (id INTEGER PRIMARY KEY, host TEXT, dir TEXT);
             CREATE TABLE history (id INTEGER PRIMARY KEY, session INT, command_id INT,
                                   place_id INT, exit_status INT, start_time INT, duration INT);
             INSERT INTO commands VALUES (1, 'pwd'), (2, 'ls'), (3, 'bash');
             INSERT INTO places VALUES (4, 'box', '/tmp');
             INSERT INTO history VALUES (1, 0, 2, 4, 1, 20, 9223372036854775807),
                                        (2, 0, 1, 4, 0, 10, 2),
                                        (3, 0, 3, 4, NULL, 30, NULL);",
        )
        .execute(&pool)
        .await
        .unwrap();

        let histdb = ZshHistDb {
            histdb: hist_from_db_conn(pool).await.unwrap(),
            username: "user".to_string().into(),
        };
        let mut loader = TestLoader::default();
        histdb.load(&mut loader).await.unwrap();

        let entries: Vec<_> = loader
            .buf
            .iter()
            .map(|h| (h.command.as_str(), h.cwd.as_str(), h.exit, h.duration))
            .collect();
        assert_eq!(entries, [
            ("pwd", "/tmp", 0, 2_000_000_000),
            ("ls", "/tmp", 1, i64::MAX),
            ("bash", "/tmp", 0, 0),
        ]);
    }
}
