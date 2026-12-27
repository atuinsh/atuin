//! `atuin config enable smolqlite`, with the command and the daemon killed, interrupted and given
//! damaged files.

#![cfg(all(unix, feature = "ai", feature = "daemon"))]

mod common;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

use atuin_client::ai_session::{
    AiSessionDatabase, AiSessionStore, ContentFormat, HarnessKind, HarnessSession, Message,
    NativeSessionId, SessionFilter, SmolqliteState, SourceId, ThreadsFiles, sidecar_path,
};
use atuin_client::record::sqlite_store::SqliteStore;
use atuin_client::settings::Settings;
use atuin_common::encryption::paseto_v4::Key;
use atuin_common::harnesstools::session::{Content, Role};
use atuin_common::path::{AbsPathBuf, PathBufExt as _};
use atuin_domain::record::{HostId, RecordId};
use common::{FreshEnv, LOCAL_TIMEOUT, Process, TIMEOUT, messages, wait_until};
use futures_util::TryStreamExt as _;
use jiff::{SignedDuration, Timestamp};
use nix_pty::sys::signal::{Signal, kill};
use nix_pty::unistd::Pid;
use rstest::{fixture, rstest};

/// A home whose record store holds threads, and whose daemon has stored them in `threads.db`.
struct Machine {
    env: FreshEnv,
    records: AiSessionStore,
    expected: BTreeSet<String>,
}

impl Machine {
    const SESSIONS: usize = 20;
    const MESSAGES: usize = 200;

    async fn new() -> Self {
        let env = FreshEnv::new();
        env.write_config("[daemon]\nenabled = true\nautostart = true\n[threads]\nenabled = true\n");
        std::fs::create_dir_all(env.data_dir()).unwrap();
        let key = Key::generate();
        key.try_write_path(&env.data_dir().joined("key")).unwrap();
        let store =
            SqliteStore::new(env.data_dir().joined("records.db"), LOCAL_TIMEOUT).await.unwrap();
        let records = AiSessionStore::builder()
            .store(store)
            .host_id(HostId(atuin_common::utils::uuid_v7()))
            .key(key)
            .build();
        let mut machine = Self {
            env,
            records,
            expected: BTreeSet::new(),
        };
        machine.record(0..Self::SESSIONS * Self::MESSAGES).await;
        machine.start_daemon();
        machine.assert_keeps_everything("at first").await;
        machine
    }

    /// Add messages to the record store, as capture or sync does.
    async fn record(&mut self, indexes: std::ops::Range<usize>) {
        let messages: Arc<[Message]> = indexes
            .map(|index| {
                let text = format!("message {index} says {}", "a word or two ".repeat(index % 90));
                assert!(self.expected.insert(text.clone()));
                Message::builder()
                    .id(RecordId(atuin_common::utils::uuid_v7()))
                    .session(HarnessSession {
                        harness: HarnessKind::ClaudeCode,
                        session: NativeSessionId::from(format!(
                            "session-{}",
                            index % Self::SESSIONS
                        )),
                    })
                    .source_id(SourceId::from(format!("source-{index}")))
                    .timestamp(
                        Timestamp::UNIX_EPOCH
                            + SignedDuration::from_secs(i64::try_from(index).unwrap()),
                    )
                    .role(Role::User)
                    .content(vec![Content::Text(text)])
                    .build()
            })
            .collect();
        self.records.push_all(&messages).await.unwrap();
    }

    fn start_daemon(&self) {
        // `daemon restart` starts one if none is running.
        messages(self.env.atuin(&["daemon", "restart"]));
    }

    fn stop_daemon(&self) {
        let _ = Process::spawn(self.env.atuin(&["daemon", "stop"])).try_wait();
    }

    fn daemon_pid(&self) -> Option<Pid> {
        let pidfile =
            std::fs::read_to_string(self.env.data_dir().joined("atuin-daemon.pid")).ok()?;
        Some(Pid::from_raw(pidfile.lines().next()?.parse().ok()?))
    }

    fn kill_daemon(&self) {
        if let Some(pid) = self.daemon_pid() {
            let _ = kill(pid, Signal::SIGKILL);
            wait_until("the daemon is gone", || kill(pid, None).is_err());
        }
    }

    fn settings(&self) -> Settings {
        let mut settings = Settings::utc();
        settings.data_dir = AbsPathBuf::new(self.env.data_dir()).unwrap();
        settings
    }

    fn files(&self) -> ThreadsFiles {
        ThreadsFiles::new(&self.settings())
    }

    fn state(&self) -> SmolqliteState {
        self.files().state().unwrap()
    }

    fn packed(&self) -> PathBuf {
        self.env.data_dir().joined("threads-smolqlite.db")
    }

    fn enable(&self) -> Command {
        self.env.atuin(&["config", "enable", "smolqlite"])
    }

    fn disable(&self) -> Command {
        self.env.atuin(&["config", "disable", "smolqlite"])
    }

    /// The texts that a command reads beside the daemon.
    async fn read(&self) -> Result<BTreeSet<String>, atuin_client::ai_session::DbError> {
        let db = AiSessionDatabase::open_read_only(sidecar_path(&self.settings())).await?;
        let mut texts = BTreeSet::new();
        for session in db.list_sessions(&SessionFilter::default()).await? {
            let messages: Vec<Message> = db.messages(&session.handle).try_collect().await?;
            texts.extend(messages.iter().map(|message| message.text().into_owned()));
        }
        Ok(texts)
    }

    /// Wait until the daemon shows every message, which it does once it has replayed the records
    /// that its database is missing.
    async fn assert_keeps_everything(&self, when: &str) {
        let shown = tokio::time::timeout(TIMEOUT, async {
            loop {
                if let Ok(texts) = self.read().await
                    && texts == self.expected
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        if shown.is_err() {
            let read = self.read().await.map(|texts| texts.len());
            panic!("{when}: {read:?} of {} messages are shown", self.expected.len());
        }
    }

    /// The files in the data directory that the conversion made.
    fn made(&self) -> Vec<String> {
        std::fs::read_dir(self.env.data_dir())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| {
                name.starts_with("threads-smolqlite") && name != "threads-smolqlite.lock"
            })
            .collect()
    }

    /// What the damage markers say, and what the logs say about damage.
    fn damage_report(&self) -> Vec<String> {
        let mut found = Vec::new();
        Self::find_damage(self.env.home(), &mut found);
        found
    }

    fn find_damage(dir: &std::path::Path, found: &mut Vec<String>) {
        for path in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path())
        {
            let name = path.display().to_string();
            let text = || std::fs::read_to_string(&path).unwrap_or_default();
            if path.is_dir() {
                Self::find_damage(&path, found);
            } else if name.ends_with(".damaged") {
                found.push(format!("{name}: {}", text()));
            } else if name.contains(".log") {
                let lines = text()
                    .lines()
                    .filter(|line| line.contains("damage"))
                    .map(|line| format!("{name}: {line}"))
                    .collect::<Vec<_>>();
                found.extend(lines);
            }
        }
    }

    fn assert_calm(out: &Output) {
        let shown = [&out.stdout, &out.stderr].map(|text| String::from_utf8_lossy(text));
        for word in ["malformed", "corrupt", "panicked", "not a database", "disk image"] {
            assert!(!shown.iter().any(|text| text.contains(word)), "{shown:?}");
        }
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.stop_daemon();
    }
}

const PACKING: &str = "Packing the threads database...\n";

#[fixture]
async fn machine() -> Machine {
    Machine::new().await
}

#[rstest]
#[tokio::test]
async fn smolqlite_turns_on_and_stays_on(#[future(awt)] mut machine: Machine) {
    let enabling = Process::spawn(machine.enable());
    // What the agents say meanwhile.
    machine.record(30_000..30_100).await;
    let out = enabling.wait();
    Machine::assert_calm(&out);
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stderr), PACKING);
    assert_eq!(machine.state(), SmolqliteState::On);
    assert_eq!(ContentFormat::of(&machine.packed()).unwrap(), ContentFormat::Smolqlite);
    machine.assert_keeps_everything("after turning on").await;

    assert_eq!(messages(machine.enable()), "");

    // Messages that only the packed database and the records have.
    machine.stop_daemon();
    machine.record(10_000..10_050).await;
    machine.start_daemon();
    machine.assert_keeps_everything("with later messages").await;

    let out = machine.disable().output().unwrap();
    assert!(!out.status.success());
    assert_eq!(machine.state(), SmolqliteState::On);
    machine.assert_keeps_everything("after asking to turn it off").await;
}

/// With no daemon to restart, the next one that starts finishes what the commands began.
#[rstest]
#[tokio::test]
async fn smolqlite_turns_on_without_a_daemon(#[future(awt)] machine: Machine) {
    machine.stop_daemon();

    assert_eq!(messages(machine.enable()), PACKING);
    assert_eq!(machine.state(), SmolqliteState::Staged);
    machine.assert_keeps_everything("before the daemon starts").await;
    machine.start_daemon();
    // The daemon answers before it opens the threads database and puts the staged copy into use.
    wait_until("the daemon puts smolqlite into use", || machine.state() == SmolqliteState::On);
    machine.assert_keeps_everything("after the daemon starts").await;
}

#[rstest]
#[case::ctrl_c(Signal::SIGINT)]
#[case::terminated(Signal::SIGTERM)]
#[case::terminal_closed(Signal::SIGHUP)]
#[tokio::test]
async fn a_signal_stops_it_and_changes_nothing(
    #[future(awt)] machine: Machine,
    #[case] signal: Signal,
) {
    let process = Process::spawn(machine.enable());
    wait_until("the conversion is under way", || !machine.made().is_empty());
    kill(Pid::from_raw(process.child.id().cast_signed()), signal).unwrap();
    let out = process.wait();

    Machine::assert_calm(&out);
    assert!(!out.status.success());
    let shown = String::from_utf8_lossy(&out.stderr);
    assert!(shown.contains("Nothing changed"), "{shown}");
    assert!(machine.made().is_empty(), "{:?}", machine.made());
    assert_eq!(machine.state(), SmolqliteState::Off);
    machine.assert_keeps_everything("after the signal").await;

    messages(machine.enable());
    assert_eq!(machine.state(), SmolqliteState::On);
    machine.assert_keeps_everything("after turning on again").await;
}

/// Kill the command, the daemon or both at ever later points of turning smolqlite on, on a machine
/// of its own each time.
#[rstest]
#[tokio::test]
async fn killing_it_at_any_moment_loses_nothing(
    #[values((true, false), (false, true), (true, true))] killed: (bool, bool),
) {
    let (command, daemon) = killed;
    let takes = {
        let machine = Machine::new().await;
        let started = std::time::Instant::now();
        messages(machine.enable());
        started.elapsed()
    };

    const MOMENTS: u32 = 12;
    for moment in 0..MOMENTS {
        let mut machine = Machine::new().await;
        let when = format!("killed {moment}/{MOMENTS} of the way");
        let mut process = Process::spawn(machine.enable());
        tokio::time::sleep(takes * moment / MOMENTS).await;
        if command {
            process.child.kill().unwrap();
        }
        if daemon {
            machine.kill_daemon();
        }
        if !command {
            Machine::assert_calm(&process.wait());
        }
        // A command that only reads needs no daemon.
        machine.assert_keeps_everything(&when).await;

        // What the agents said meanwhile.
        let index = 20_000 + usize::try_from(moment).unwrap() * 10;
        machine.stop_daemon();
        machine.record(index..index + 10).await;
        machine.start_daemon();
        machine.assert_keeps_everything(&when).await;
        wait_until("leftovers are deleted", || {
            !machine.env.data_dir().joined("threads-smolqlite.tmp").exists()
        });

        let again = Process::spawn(machine.enable()).wait();
        Machine::assert_calm(&again);
        assert!(again.status.success(), "{when}: {again:?}, {:#?}", machine.damage_report());
        assert_eq!(machine.state(), SmolqliteState::On, "{when}");
        machine.assert_keeps_everything(&when).await;
    }
}

#[rstest]
#[tokio::test]
async fn restarting_the_daemon_rebuilds_a_damaged_index(#[future(awt)] machine: Machine) {
    messages(machine.enable());
    {
        let conn = rusqlite::Connection::open(machine.packed()).unwrap();
        conn.busy_timeout(LOCAL_TIMEOUT).unwrap();
        conn.execute("UPDATE _smolqlite_1_chunks SET data = x'00'", []).unwrap();
    }

    let err = machine.read().await.unwrap_err().to_string();

    assert!(err.contains("atuin daemon restart"), "{err}");
    assert_eq!(machine.state(), SmolqliteState::Damaged);
    let out = Process::spawn(machine.enable()).wait();
    let shown = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(shown.contains("atuin daemon restart"), "{shown}");

    machine.start_daemon();
    machine.assert_keeps_everything("after the damage").await;
    assert_eq!(machine.state(), SmolqliteState::Off);
}

/// The daemon deletes the database from before, so it starts over from the records once the packed
/// one is damaged.
#[rstest]
#[tokio::test]
async fn the_records_restore_everything_without_a_fallback(#[future(awt)] machine: Machine) {
    messages(machine.enable());
    assert!(!machine.env.data_dir().joined("threads.db").exists());
    machine.stop_daemon();
    std::fs::write(machine.packed(), "").unwrap();

    machine.start_daemon();

    machine.assert_keeps_everything("rebuilt from the records").await;
    assert_eq!(machine.state(), SmolqliteState::Off);
}

/// The database in use was damaged before smolqlite was turned on.
#[rstest]
#[tokio::test]
async fn a_damaged_database_is_left_alone(#[future(awt)] machine: Machine) {
    use std::io::{Seek as _, SeekFrom, Write as _};

    machine.stop_daemon();
    let per_row = machine.env.data_dir().joined("threads.db");
    rusqlite::Connection::open(&per_row)
        .unwrap()
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    {
        let len = std::fs::metadata(&per_row).unwrap().len();
        let mut file = std::fs::OpenOptions::new().write(true).open(&per_row).unwrap();
        // The second half, where most messages are.
        file.seek(SeekFrom::Start(len / 4096 / 2 * 4096)).unwrap();
        file.write_all(&vec![0xa5; usize::try_from(len / 2).unwrap()]).unwrap();
    }
    let damaged = std::fs::read(&per_row).unwrap();

    let out = Process::spawn(machine.enable()).wait();

    Machine::assert_calm(&out);
    assert!(!out.status.success());
    let shown = String::from_utf8_lossy(&out.stderr);
    assert!(shown.contains("could not read the threads database"), "{shown}");
    assert!(shown.contains("ai.log"), "{shown}");
    assert_eq!(std::fs::read(&per_row).unwrap(), damaged);
    assert!(machine.made().is_empty(), "{:?}", machine.made());
}

/// Limit the size of every file that the command writes, as a full disk would.
#[rstest]
#[tokio::test]
async fn a_write_that_fails_changes_nothing(
    #[future(awt)] machine: Machine,
    #[values(1, 512, 1024, 2048)] kib: u32,
) {
    let mut limited = Command::new("/bin/bash");
    limited
        .arg("-c")
        .arg(format!(
            "trap '' XFSZ; ulimit -f {kib}; exec '{}' config enable smolqlite",
            env!("CARGO_BIN_EXE_atuin")
        ))
        .env_clear()
        .envs(machine.env.env_vars())
        .current_dir(machine.env.home());

    let out = Process::spawn(limited).wait();

    Machine::assert_calm(&out);
    let shown = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        assert!(shown.contains("Nothing changed"), "{shown}");
        assert!(machine.made().is_empty(), "{:?}", machine.made());
        assert_eq!(machine.state(), SmolqliteState::Off);
    }
    machine.assert_keeps_everything("after the failed write").await;
}
