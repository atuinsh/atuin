//! Turning smolqlite on, with crashes, failures and damage at every point on the way.
//!
//! A crash is simulated by copying the data directory as it is at that point. The copy is what a
//! killed process leaves behind, because everything it wrote reached the kernel.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use atuin_common::harnesstools::session::{Content, Role, ToolCallId, ToolUse};
use atuin_domain::record::RecordId;
use futures::TryStreamExt as _;
use jiff::{SignedDuration, Timestamp};
use parking_lot::Mutex;
use proptest::prelude::*;
use rstest::{fixture, rstest};
use tokio::sync::{Notify, watch};

use super::{DbFile, IndexDir, SmolqliteState, Steps, ThreadsFiles};
use crate::ai_session::{
    AiSessionDatabase, ContentFormat, ConversionProgress, ConversionStage, ConvertError, Converted,
    DbError, HarnessKind, HarnessSession, Message, NativeSessionId, SearchTerms, Session,
    SessionFilter, SourceId, ThreadDeletion,
};

/// A data directory.
struct Machine {
    dir: tempfile::TempDir,
}

/// Everything that a user can see of their threads.
#[derive(Debug, PartialEq)]
struct Threads {
    sessions: Vec<(Session, Vec<Message>)>,
    found: Vec<HarnessSession>,
}

impl Threads {
    async fn read(db: &AiSessionDatabase) -> Result<Self, DbError> {
        let mut sessions = Vec::new();
        for session in db.list_sessions(&SessionFilter::default()).await? {
            let messages = db.messages(&session.handle).try_collect().await?;
            db.conversation(&session.handle).await?;
            db.preview_parts(&session.handle).await?;
            sessions.push((session, messages));
        }
        let found = db
            .search(SearchTerms::Typed("needle".to_owned()), &SessionFilter::default(), 0)
            .map_ok(|found| found.session.handle)
            .try_collect()
            .await?;
        Ok(Self { sessions, found })
    }
}

impl Threads {
    fn contents(&self) -> impl Iterator<Item = &Vec<Content>> {
        self.sessions.iter().flat_map(|(_, messages)| messages).map(|message| &message.content)
    }
}

impl Machine {
    const SESSIONS: i64 = 4;
    const MESSAGES: i64 = 12;

    fn files(&self) -> ThreadsFiles {
        ThreadsFiles::in_dir(self.dir.path())
    }

    /// The files of this machine, with `hook` called between any two steps.
    fn hooked(
        &self,
        hook: impl Fn(&'static str) -> Result<(), DbError> + Send + Sync + 'static,
    ) -> ThreadsFiles {
        let mut files = self.files();
        files.steps = Steps {
            hook: Some(Arc::new(hook)),
        };
        files
    }

    /// The names in the data directory, except for the files that stay: the lock file, and what
    /// SQLite leaves beside `threads.db` after a read-only connection.
    fn listing(&self) -> BTreeSet<String> {
        std::fs::read_dir(self.dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| {
                !["threads-smolqlite.lock", "threads.db-wal", "threads.db-shm"]
                    .contains(&name.as_str())
            })
            .collect()
    }

    /// What a daemon that starts now shows the user, after which it is stopped again.
    async fn start_daemon(&self) -> Threads {
        let db = self.files().open().await.expect("the daemon opens the threads database");
        let threads = Threads::read(&db).await.unwrap();
        db.close().await;
        threads
    }

    fn crashed_copy(from: &Path) -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self::copy_dir(from, dir.path());
        Self { dir }
    }

    fn copy_dir(from: &Path, to: &Path) {
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                std::fs::create_dir(&target).unwrap();
                Self::copy_dir(&entry.path(), &target);
            } else {
                // SQLite may be deleting a WAL that it's done with.
                match std::fs::copy(entry.path(), target) {
                    Err(err) if err.kind() != std::io::ErrorKind::NotFound => panic!("{err}"),
                    _ => {}
                }
            }
        }
    }

    /// What is left of this machine by a crash at each step of `work`, with the step's name.
    async fn crashes<T>(
        &self,
        work: impl AsyncFnOnce(ThreadsFiles) -> T,
    ) -> Vec<(&'static str, Self)> {
        let crashes = Arc::new(Mutex::new(Vec::new()));
        let files = self.hooked({
            let (dir, crashes) = (self.dir.path().to_path_buf(), Arc::clone(&crashes));
            move |step| {
                crashes.lock().push((step, Self::crashed_copy(&dir)));
                Ok(())
            }
        });
        work(files).await;
        let crashes = std::mem::take(&mut *crashes.lock());
        assert!(!crashes.is_empty(), "the work has steps to crash at");
        crashes
    }

    /// The files of this machine, and a future for [`ThreadsFiles::convert`] that cancels the
    /// conversion once it reaches `at`. The conversion waits there until it is told to stop.
    fn cancelled_at(&self, at: &'static str) -> (ThreadsFiles, impl Future<Output = ()>) {
        let (cancel, cancelled) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let files = self.hooked({
            let (cancel, cancelled) = (Arc::clone(&cancel), Arc::clone(&cancelled));
            move |step| {
                if step == at {
                    cancel.notify_one();
                    tokio::runtime::Handle::current().block_on(cancelled.notified());
                }
                Ok(())
            }
        });
        let cancelling = async move {
            cancel.notified().await;
            // The test's runtime has one thread, so this task runs once `convert` has stopped the
            // conversion, which happens when this future ends.
            tokio::spawn(async move { cancelled.notify_one() });
        };
        (files, cancelling)
    }

    async fn convert(&self) -> Result<Converted, ConvertError> {
        self.files().convert(watch::Sender::default(), std::future::pending()).await
    }

    /// Assert that a daemon that starts now opens a new database and replays every record into it,
    /// as it does once the packed one turns out to be damaged.
    async fn assert_rebuilds(&self, when: &str) {
        let db = self.files().open().await.expect("the daemon opens the threads database");
        assert_eq!(db.format(), ContentFormat::PerRow, "{when}");
        assert!(Threads::read(&db).await.unwrap().sessions.is_empty(), "{when}");
        assert!(db.reproject_watermarks().await.unwrap().is_empty(), "{when}");
        db.close().await;
    }

    /// Turn smolqlite on as the command does, and restart the daemon.
    async fn turn_on(&self) -> Threads {
        self.convert().await.unwrap();
        let threads = self.start_daemon().await;
        assert_eq!(self.files().state().unwrap(), SmolqliteState::On);
        threads
    }

    fn packed(&self) -> PathBuf {
        self.files().packed().0
    }

    /// Sets columns of the first message of the first session in the packed database.
    fn damage_first_message(&self, columns: &str) {
        let conn = rusqlite::Connection::open(self.packed()).unwrap();
        let sql = format!("UPDATE messages SET {columns} WHERE seq = 1");
        assert_eq!(conn.execute(&sql, []).unwrap(), 1);
    }
}

struct Sample;

impl Sample {
    fn message(session: i64, index: i64, content: Vec<Content>) -> Message {
        Message::builder()
            .id(RecordId(atuin_common::utils::uuid_v7()))
            .session(HarnessSession {
                harness: HarnessKind::ClaudeCode,
                session: NativeSessionId::from(format!("session-{session}")),
            })
            .source_id(SourceId::from(format!("source-{index}")))
            .timestamp(Timestamp::UNIX_EPOCH + SignedDuration::from_secs(session * 1000 + index))
            .role(if index % 2 == 0 {
                Role::User
            } else {
                Role::Assistant
            })
            .content(content)
            .build()
    }

    /// Content that is short enough to be stored as it is, long enough to be compressed, and long
    /// enough to take several pages.
    fn content(session: i64, index: i64) -> Vec<Content> {
        let text = match index % 4 {
            0 => format!("short {session} {index}"),
            1 => format!("a needle in session {session} ").repeat(40),
            2 => (0..4000).map(|i| format!("{} ", i * (index + 7) * (session + 3))).collect(),
            _ => "Zażółć gęślą jaźń \u{1f680} \0 ".repeat(30),
        };
        vec![
            Content::Text(text),
            Content::ToolUse(ToolUse {
                id: ToolCallId::from(format!("call-{index}")),
                name: "bash".to_owned(),
                input: serde_json::json!({ "command": format!("ls {index}") }),
            }),
        ]
    }
}

/// A machine whose daemon stored some threads and stopped.
#[fixture]
async fn machine() -> Machine {
    let machine = Machine {
        dir: tempfile::tempdir().unwrap(),
    };
    let db = machine.files().open().await.unwrap();
    for session in 0..Machine::SESSIONS {
        for index in 0..Machine::MESSAGES {
            let content = Sample::content(session, index);
            db.append(&Sample::message(session, index, content)).await.unwrap();
        }
    }
    db.close().await;
    machine
}

#[rstest]
#[tokio::test]
async fn the_packed_copy_shows_the_same_threads(#[future(awt)] machine: Machine) {
    let before = machine.start_daemon().await;
    assert_eq!(before.sessions.len(), 4);
    assert_eq!(machine.files().state().unwrap(), SmolqliteState::Off);

    machine.convert().await.unwrap();
    assert_eq!(machine.files().state().unwrap(), SmolqliteState::Staged);
    assert_eq!(machine.files().current(), machine.dir.path().join("threads.db"));

    assert_eq!(machine.start_daemon().await, before);
    assert_eq!(machine.files().state().unwrap(), SmolqliteState::On);
    assert_eq!(ContentFormat::of(&machine.packed()).unwrap(), ContentFormat::Smolqlite);
    assert_eq!(machine.start_daemon().await, before, "and after another restart");
}

/// The record store rebuilds the index if the packed copy is ever damaged, so the database from
/// before goes once the copy is in use.
#[rstest]
#[tokio::test]
async fn the_database_from_before_is_deleted_once_the_copy_is_in_use(
    #[future(awt)] machine: Machine,
) {
    let before = machine.start_daemon().await;
    machine.convert().await.unwrap();
    let replaced = machine.files().per_row();
    assert!(replaced.exists(), "kept until the copy is in use");

    assert_eq!(machine.start_daemon().await, before);
    assert_eq!(machine.files().state().unwrap(), SmolqliteState::On);
    assert!(!replaced.exists());
    for suffix in DbFile::BESIDE {
        assert!(!replaced.with_suffix(suffix).exists(), "{suffix}");
    }
    assert!(!IndexDir::of(&replaced.0).exists(), "the words of the threads are gone too");
}

/// The index of a database that was set aside holds the words of its threads, and nothing would
/// delete that index later.
#[rstest]
#[tokio::test]
async fn a_replaced_database_leaves_no_search_index(#[future(awt)] machine: Machine) {
    machine.turn_on().await;
    let index = IndexDir::of(&machine.packed());
    assert!(index.exists());
    std::fs::write(machine.packed(), "not a database").unwrap();

    machine.assert_rebuilds("after the damage").await;

    assert!(!index.exists());
    assert!(!IndexDir::of(&machine.files().set_aside_file().0).exists());
}

/// A caller moves or deletes the file after it closes the database, so nothing may still use it.
#[rstest]
#[tokio::test]
async fn closing_stops_the_search_index(#[future(awt)] machine: Machine) {
    let db = machine.files().open().await.unwrap();
    let message = Sample::message(0, 100, vec![Content::Text("the last one".to_owned())]);
    db.append(&message).await.unwrap();
    db.close().await;

    let lock = IndexDir::of(&machine.files().current()).join("writer.lock");
    let _unused = ThreadsFiles::CONVERSION_LOCK.try_open(&lock).expect("the index has stopped");
    assert!(!machine.files().per_row().with_suffix("-wal").exists(), "a connection is open");
}

#[cfg(unix)]
#[rstest]
#[tokio::test]
async fn only_the_user_can_read_the_packed_database(#[future(awt)] machine: Machine) {
    use std::os::unix::fs::PermissionsExt as _;

    let mode = |path: PathBuf| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let during = machine
        .crashes(async |files| {
            files.convert(watch::Sender::default(), std::future::pending()).await.unwrap()
        })
        .await;
    assert_eq!(mode(machine.files().staged().0), 0o600);
    machine.start_daemon().await;

    assert_eq!(mode(machine.packed()), 0o600);
    // The copies are made with the usual permissions, so look at one that the crash left itself.
    assert!(during.iter().any(|(_, crash)| crash.files().work_dir().exists()));
}

/// A crash at any step leaves every thread, whether the daemon or the command runs next, and a
/// crash at any step of the daemon's own recovery does too.
#[rstest]
#[tokio::test]
async fn a_crash_while_turning_on_loses_nothing(#[future(awt)] machine: Machine) {
    let before = machine.start_daemon().await;

    let converting = machine
        .crashes(async |files| {
            files.convert(watch::Sender::default(), std::future::pending()).await.unwrap()
        })
        .await;
    let adopting = machine.crashes(async |files| files.open().await.unwrap().close().await).await;

    for (step, crash) in converting.into_iter().chain(adopting) {
        let again = Machine::crashed_copy(crash.dir.path());
        assert_eq!(crash.start_daemon().await, before, "the daemon after `{step}`");
        assert!(!crash.files().work_dir().exists(), "what `{step}` left is cleaned up");
        assert_eq!(crash.start_daemon().await, before, "the daemon again after `{step}`");

        if again.files().state().unwrap() == SmolqliteState::Off {
            assert_eq!(again.turn_on().await, before, "the command again after `{step}`");
        }
    }
}

#[rstest]
#[tokio::test]
async fn a_crash_while_replacing_a_damaged_database_loses_nothing(#[future(awt)] machine: Machine) {
    machine.turn_on().await;
    std::fs::write(machine.packed(), "not a database").unwrap();

    for (step, crash) in
        machine.crashes(async |files| files.open().await.unwrap().close().await).await
    {
        crash.assert_rebuilds(&format!("the daemon after `{step}`")).await;
        crash.turn_on().await;
    }
}

/// Any step can fail: the disk is full, or a permission is missing.
#[rstest]
#[tokio::test]
async fn a_failed_step_loses_nothing(#[future(awt)] machine: Machine) {
    let before = machine.start_daemon().await;
    for failing in 0.. {
        let copy = Machine::crashed_copy(machine.dir.path());
        let reached = Arc::new(AtomicUsize::new(0));
        let files = copy.hooked({
            let reached = Arc::clone(&reached);
            move |step| {
                if reached.fetch_add(1, Ordering::SeqCst) == failing {
                    return Err(DbError::File {
                        path: step.into(),
                        source: std::io::ErrorKind::StorageFull.into(),
                    });
                }
                Ok(())
            }
        });

        let converted = files.convert(watch::Sender::default(), std::future::pending()).await;
        assert!(!files.work_dir().exists(), "step {failing}");
        if converted.is_err() {
            assert_eq!(copy.listing(), machine.listing(), "step {failing}");
        }
        let db = files.open().await.unwrap();
        assert_eq!(Threads::read(&db).await.unwrap(), before, "step {failing}");
        db.close().await;
        assert_eq!(copy.start_daemon().await, before, "step {failing}");

        if reached.load(Ordering::SeqCst) <= failing {
            assert!(failing > 8, "the conversion and the daemon have steps to fail");
            return;
        }
    }
}

#[rstest]
#[case::copying("copy")]
#[case::unpacking("unpack")]
#[case::migrating("migrate")]
#[case::packing("pack")]
#[case::writing("write")]
#[case::checking("check")]
#[case::staging("stage")]
#[tokio::test]
async fn cancelling_leaves_everything_as_it_was(
    #[future(awt)] machine: Machine,
    #[case] at: &'static str,
) {
    let before = machine.start_daemon().await;
    let listing = machine.listing();
    let (files, cancelled) = machine.cancelled_at(at);

    let result = files.convert(watch::Sender::default(), cancelled).await;

    assert!(matches!(result, Err(ConvertError::Cancelled)), "{result:?}");
    assert_eq!(machine.listing(), listing);
    assert_eq!(machine.start_daemon().await, before);
    assert_eq!(machine.turn_on().await, before);
}

/// The migration runs on a connection of its own, which a stop interrupts in the middle.
#[rstest]
#[tokio::test]
async fn cancelling_interrupts_the_migration(#[future(awt)] machine: Machine) {
    machine.start_daemon().await;
    let (files, cancelled) = machine.cancelled_at("migrate");
    let (progress, seen) = watch::channel(ConversionProgress::default());

    let result = files.convert(progress, cancelled).await;

    assert!(matches!(result, Err(ConvertError::Cancelled)), "{result:?}");
    let migrated = ConversionProgress::at(ConversionStage::Unpacking, 1, 1);
    assert_ne!(*seen.borrow(), migrated, "the migration ran to its end");
}

/// Dropping the future is what happens when the command fails for another reason.
#[rstest]
#[tokio::test]
async fn a_dropped_conversion_stops_and_cleans_up(#[future(awt)] machine: Machine) {
    let (progress, mut seen) = watch::channel(ConversionProgress::default());
    let files = machine.files();
    tokio::select! {
        done = files.convert(progress, std::future::pending()) => panic!("finished: {done:?}"),
        _ = seen.changed() => {}
    }

    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while files.work_dir().exists() || files.state().unwrap() != SmolqliteState::Off {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the thread notices and deletes its files");
    assert_eq!(files.state().unwrap(), SmolqliteState::Off);
}

#[rstest]
#[tokio::test]
async fn a_second_conversion_is_refused_and_disturbs_nothing(#[future(awt)] machine: Machine) {
    let before = machine.start_daemon().await;
    let refused = Arc::new(Mutex::new(Vec::new()));
    let files = machine.hooked({
        let (files, refused) = (machine.files(), Arc::clone(&refused));
        move |step| {
            if step == "pack" {
                let runtime = tokio::runtime::Handle::current();
                let second = files.convert(watch::Sender::default(), std::future::pending());
                refused.lock().push(runtime.block_on(second));
                // A daemon that starts now leaves the running conversion its files.
                files.clean_up_conversion().unwrap();
                assert!(files.work_dir().exists());
            }
            Ok(())
        }
    });

    files.convert(watch::Sender::default(), std::future::pending()).await.unwrap();

    assert!(matches!(refused.lock()[..], [Err(ConvertError::AlreadyRunning)]));
    assert_eq!(machine.start_daemon().await, before);
}

#[rstest]
#[tokio::test]
async fn progress_only_goes_forward_and_names_every_stage(#[future(awt)] machine: Machine) {
    let (progress, _) = watch::channel(ConversionProgress::default());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let files = machine.hooked({
        let (progress, seen) = (progress.subscribe(), Arc::clone(&seen));
        move |_| {
            seen.lock().push(*progress.borrow());
            Ok(())
        }
    });

    files.convert(progress, std::future::pending()).await.unwrap();

    let seen = std::mem::take(&mut *seen.lock());
    assert!(seen.iter().all(|at| at.done <= ConversionProgress::WHOLE), "{seen:?}");
    assert!(seen.is_sorted_by_key(|at| at.done), "{seen:?}");
    assert!(seen.iter().any(|at| at.stage == ConversionStage::Unpacking), "{seen:?}");
}

/// What the daemon stores during the conversion goes into the database from before, and the packed
/// copy is from before it. The daemon replays the records that the copy is missing.
#[rstest]
#[tokio::test]
async fn the_daemon_keeps_writing_during_a_conversion(#[future(awt)] machine: Machine) {
    let db = machine.files().open().await.unwrap();
    let before = Threads::read(&db).await.unwrap();
    let late = Sample::message(0, 100, vec![Content::Text("stored meanwhile".to_owned())]);
    let files = machine.hooked({
        let (db, late) = (db.clone(), late.clone());
        move |step| {
            if step == "unpack" {
                tokio::runtime::Handle::current().block_on(db.append(&late)).map(|_| ())?;
            }
            Ok(())
        }
    });

    files.convert(watch::Sender::default(), std::future::pending()).await.unwrap();

    let after = Threads::read(&db).await.unwrap();
    assert_eq!(after.sessions.iter().map(|(_, messages)| messages.len()).sum::<usize>(), 49);
    // The hook holds a clone of the database, which keeps the connections open.
    drop(files);
    db.close().await;
    assert_eq!(machine.start_daemon().await, before, "the copy is from before the message");
}

/// `atuin store purge` deletes threads, and a copy from before it would bring them back.
#[rstest]
#[tokio::test]
async fn a_copy_from_before_a_reset_is_discarded(#[future(awt)] machine: Machine) {
    machine.convert().await.unwrap();
    let db = machine.files().open_file(&machine.files().per_row()).await.unwrap();
    db.reset().await.unwrap();
    db.close().await;

    assert_eq!(machine.start_daemon().await.sessions.len(), 0);
    assert_eq!(machine.files().state().unwrap(), SmolqliteState::Off);
    assert!(!machine.files().staged().exists());
}

/// Going back to a database from before that the daemon couldn't delete would bring back what a
/// reset deleted, so a reset that can't delete that database deletes nothing.
#[rstest]
#[tokio::test]
async fn a_reset_that_cannot_delete_the_database_from_before_fails(
    #[future(awt)] machine: Machine,
) {
    let before = machine.turn_on().await;
    let fallback = machine.files().per_row().0;
    std::fs::create_dir(&fallback).unwrap();
    std::fs::write(fallback.join("undeletable"), b"").unwrap();

    let db = machine.files().open().await.unwrap();
    assert!(db.reset().await.is_err());
    db.close().await;

    assert_eq!(machine.start_daemon().await, before);
}

#[rstest]
#[case::empty(|_: &[u8]| Vec::new())]
#[case::garbage(|_: &[u8]| b"garbage".repeat(5000))]
#[case::zeros(|db: &[u8]| vec![0; db.len()])]
#[case::half(|db: &[u8]| db[..db.len() / 2].to_vec())]
#[case::header_only(|db: &[u8]| db[..100].to_vec())]
#[case::one_page_short(|db: &[u8]| db[..db.len() - 16384].to_vec())]
#[tokio::test]
async fn a_damaged_database_is_replaced(
    #[future(awt)] machine: Machine,
    #[case] damage: fn(&[u8]) -> Vec<u8>,
    #[values(true, false)] in_use: bool,
) {
    let before = if in_use {
        machine.turn_on().await
    } else {
        let before = machine.start_daemon().await;
        machine.convert().await.unwrap();
        before
    };
    let path = if in_use {
        machine.packed()
    } else {
        machine.files().staged().0
    };
    let bytes = std::fs::read(&path).unwrap();
    std::fs::write(&path, damage(&bytes)).unwrap();

    let shown = Damaged::use_until_sound(&machine).await;
    assert_eq!(machine.files().state().unwrap(), SmolqliteState::Off);
    if in_use {
        assert!(shown.sessions.is_empty(), "{shown:?}");
        machine.assert_rebuilds("after the damage").await;
    } else {
        assert_eq!(shown, before);
    }
}

#[rstest]
#[tokio::test]
async fn an_unreadable_list_of_migrations_is_damage(#[future(awt)] machine: Machine) {
    machine.turn_on().await;
    {
        let conn = rusqlite::Connection::open(machine.packed()).unwrap();
        conn.execute("UPDATE _sqlx_migrations SET checksum = 1", []).unwrap();
    }

    Damaged::use_until_sound(&machine).await;

    assert_eq!(machine.files().state().unwrap(), SmolqliteState::Off);
    machine.assert_rebuilds("after the damage").await;
}

/// Using a damaged database the way the daemon and the commands do.
struct Damaged;

impl Damaged {
    /// Read the threads until nothing fails, restarting the daemon each time that damage is found.
    /// Checks every error on the way.
    async fn use_until_sound(machine: &Machine) -> Threads {
        for _ in 0..3 {
            let db = machine.files().open().await.expect("the daemon opens a database");
            // A command that reads beside the daemon.
            if let Err(err) = Self::read_beside(machine).await {
                Self::assert_says_nothing_of_damage(&err);
            }
            let read = Threads::read(&db).await;
            // What the daemon does on its own, by and by.
            if db.format() == ContentFormat::Smolqlite {
                let _ = db.reader.run(super::super::maintainer::Job::check).await;
            }
            db.close().await;
            let damaged =
                machine.files().state().is_ok_and(|state| state == SmolqliteState::Damaged);
            match read {
                Ok(threads) if !damaged => return threads,
                Ok(_) => {}
                Err(err) => {
                    Self::assert_says_nothing_of_damage(&err);
                    assert!(damaged, "the daemon doesn't know to replace it after {err:?}");
                }
            }
        }
        panic!("the daemon never got to a sound database");
    }

    async fn read_beside(machine: &Machine) -> Result<Threads, DbError> {
        let db = AiSessionDatabase::open_read_only(machine.files().current()).await?;
        let threads = Threads::read(&db).await;
        db.close().await;
        threads
    }

    fn assert_says_nothing_of_damage(err: &DbError) {
        let message = err.to_string().to_lowercase();
        for word in ["malformed", "corrupt", "damage", "not a database"] {
            assert!(!message.contains(word), "{message}");
        }
    }
}

#[rstest]
#[tokio::test]
async fn damage_that_a_command_finds_reaches_the_daemon(#[future(awt)] machine: Machine) {
    machine.turn_on().await;
    let packed = DbFile(machine.packed());
    {
        let conn = rusqlite::Connection::open(&packed.0).unwrap();
        conn.execute("UPDATE _smolqlite_1_chunks SET data = x'00'", []).unwrap();
    }

    let err = Damaged::read_beside(&machine).await.unwrap_err();

    assert!(matches!(err, DbError::Replacing), "{err:?}");
    assert_eq!(machine.files().state().unwrap(), SmolqliteState::Damaged);
    machine.assert_rebuilds("after the damage").await;
    assert_eq!(machine.files().state().unwrap(), SmolqliteState::Off);
    assert!(machine.files().set_aside_file().exists(), "kept for a look at what happened");
    machine.turn_on().await;
}

/// Bytes that go bad in the schema can leave a table that SQLite accepts, without a column that a
/// statement names.
#[rstest]
#[tokio::test]
async fn a_column_renamed_by_damage_is_replaced(#[future(awt)] machine: Machine) {
    machine.turn_on().await;
    {
        let conn = rusqlite::Connection::open(machine.packed()).unwrap();
        conn.pragma_update(None, "writable_schema", true).unwrap();
        let renamed = conn
            .execute(
                "UPDATE sqlite_schema SET sql = replace(sql, 'meta TEXT', 'mXta TEXT') WHERE name \
                 = 'session_terms' AND sql LIKE '%meta TEXT%'",
                [],
            )
            .unwrap();
        assert_eq!(renamed, 1);
    }

    Damaged::use_until_sound(&machine).await;

    assert_eq!(machine.files().state().unwrap(), SmolqliteState::Off);
    assert!(machine.files().set_aside_file().exists(), "kept for a look at what happened");
}

/// smolqlite keeps a checksum of only the content of a message, so damage to the other columns shows
/// when they are decoded.
#[rstest]
#[case::role_that_is_not_interned("role = 99")]
#[case::stop_reason_that_is_not_json("stop_reason = '{'")]
#[tokio::test]
async fn damaged_message_metadata_is_replaced(
    #[future(awt)] machine: Machine,
    #[case] damage: &str,
) {
    machine.turn_on().await;
    machine.damage_first_message(damage);

    Damaged::use_until_sound(&machine).await;

    assert_eq!(machine.files().state().unwrap(), SmolqliteState::Off);
    assert!(machine.files().set_aside_file().exists(), "kept for a look at what happened");
}

/// Reading the threads skips a damaged title, but a deletion needs every title that is left to work
/// out the title of the session.
#[rstest]
#[tokio::test]
async fn a_deletion_that_finds_a_damaged_title_reaches_the_daemon(#[future(awt)] machine: Machine) {
    machine.turn_on().await;
    machine.damage_first_message("title_change = '{'");
    let deleted = Sample::message(0, 1, Vec::new());

    let db = machine.files().open().await.unwrap();
    let result = db
        .apply_deletion(ThreadDeletion::Message {
            session: deleted.session,
            source_id: deleted.source_id,
            parent_source_id: None,
            atuin_id: None,
            cwd_at: None,
            calls: Vec::new(),
        })
        .await;
    db.close().await;

    assert!(matches!(result, Err(DbError::Replacing)), "{result:?}");
    assert_eq!(machine.files().state().unwrap(), SmolqliteState::Damaged);
}

/// SQLite would replay a WAL that it finds beside a database into it, regardless of which database
/// the WAL is from.
#[rstest]
#[tokio::test]
async fn a_stale_wal_is_not_replayed_into_the_packed_database(#[future(awt)] machine: Machine) {
    let before = machine.start_daemon().await;
    let stale = {
        let other = machine.dir.path().join("other.db");
        let conn = rusqlite::Connection::open(&other).unwrap();
        conn.execute_batch(
            "PRAGMA page_size = 16384; PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0; \
             CREATE TABLE stale (x); INSERT INTO stale VALUES (zeroblob(100000));",
        )
        .unwrap();
        let wal = std::fs::read(machine.dir.path().join("other.db-wal")).unwrap();
        drop(conn);
        std::fs::remove_file(other).unwrap();
        wal
    };
    for suffix in ["-wal", "-shm", "-journal"] {
        std::fs::write(machine.files().packed().with_suffix(suffix), &stale).unwrap();
    }

    assert_eq!(machine.turn_on().await, before);
}

/// A daemon that starts can put the copy into use as soon as it is staged, before the command
/// reports what it did.
#[rstest]
#[tokio::test]
async fn a_copy_put_into_use_at_once_reports_success(#[future(awt)] machine: Machine) {
    let before = machine.start_daemon().await;
    let dir = machine.dir.path().to_path_buf();
    let files = machine.hooked(move |step| {
        if step == "move the WAL" {
            ThreadsFiles::in_dir(&dir).settle()?;
        }
        Ok(())
    });

    let converted = files.convert(watch::Sender::default(), std::future::pending()).await;

    assert!(converted.is_ok(), "{converted:?}");
    assert_eq!(machine.files().state().unwrap(), SmolqliteState::On);
    assert_eq!(machine.start_daemon().await, before);
}

/// A command that opens the packed copy as soon as it is in use reads what the daemon writes next.
#[rstest]
#[tokio::test]
async fn a_reader_from_the_moment_the_copy_moves_in_reads_what_comes_after(
    #[future(awt)] machine: Machine,
) {
    machine.start_daemon().await;
    machine.convert().await.unwrap();
    // What a read-only connection to the staged copy leaves beside it.
    std::fs::write(machine.files().staged().with_suffix("-wal"), b"").unwrap();
    let reader = Arc::new(Mutex::new(None));
    let files = machine.hooked({
        let (reader, packed) = (reader.clone(), machine.files().packed());
        move |step| {
            if step == "move the WAL" {
                let conn = packed.open_read_only()?;
                conn.query_row("PRAGMA quick_check", [], |_| Ok(()))?;
                *reader.lock() = Some(conn);
            }
            Ok(())
        }
    });

    let db = files.open().await.unwrap();
    let after = Sample::message(0, 100, vec![Content::Text("written after".to_owned())]);
    db.append(&after).await.unwrap();
    let conn = reader.lock().take().expect("the reader opened while the copy moved in");
    let checked = conn.query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0));
    drop(conn);
    drop(files);
    db.close().await;

    assert_eq!(checked.unwrap(), "ok");
}

/// Putting the packed copy into use only renames it. Switching the copy to WAL mode once it is in
/// use would go through a rollback journal, which a crash could leave beside it.
#[rstest]
#[tokio::test]
async fn the_packed_copy_is_staged_in_wal_mode(#[future(awt)] machine: Machine) {
    machine.start_daemon().await;
    machine.convert().await.unwrap();

    let staged = machine.files().staged();
    for suffix in DbFile::BESIDE {
        assert!(!staged.with_suffix(suffix).exists(), "the staged copy has a {suffix} file");
    }
    let conn = staged.open_read_only().unwrap();
    let mode: String = conn.query_row("PRAGMA journal_mode", [], |row| row.get(0)).unwrap();
    assert_eq!(mode, "wal");
}

/// SQLite rolls back a transaction that a crash left in a rollback journal, but only through a
/// connection that can write.
#[rstest]
#[tokio::test]
async fn a_rollback_journal_beside_the_packed_database_is_rolled_back(
    #[future(awt)] machine: Machine,
) {
    let before = machine.turn_on().await;
    let stopped = Machine::crashed_copy(machine.dir.path());
    let conn = rusqlite::Connection::open(stopped.packed()).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode = DELETE; PRAGMA synchronous = OFF; BEGIN; UPDATE projection_state \
         SET generation = generation + 1;",
    )
    .unwrap();
    let crash = Machine::crashed_copy(stopped.dir.path());
    drop(conn);

    assert!(crash.files().packed().with_suffix("-journal").exists());
    assert_eq!(crash.start_daemon().await, before);
    assert_eq!(crash.files().state().unwrap(), SmolqliteState::On);
}

/// Markers that were left behind say nothing about a database that comes later.
#[rstest]
#[tokio::test]
async fn stale_markers_are_ignored(#[future(awt)] machine: Machine) {
    let before = machine.start_daemon().await;
    for file in [machine.files().packed(), machine.files().per_row()] {
        std::fs::write(file.damage_marker(), "").unwrap();
    }

    assert_eq!(machine.start_daemon().await, before);
    assert_eq!(machine.turn_on().await, before);
}

/// A `threads.db` that a build between two releases packed in place.
#[fixture]
async fn packed_in_place(#[future(awt)] machine: Machine) -> Machine {
    machine.turn_on().await;
    let files = machine.files();
    files.per_row().remove().unwrap();
    files.packed().move_to(&files.file("threads.db"), &Steps::default()).unwrap();
    let conn = rusqlite::Connection::open(files.current()).unwrap();
    conn.execute_batch(
        "ALTER TABLE messages DROP COLUMN content_z; DELETE FROM _sqlx_migrations WHERE version = \
         15;",
    )
    .unwrap();
    drop(conn);
    machine
}

#[rstest]
#[tokio::test]
async fn a_database_that_was_packed_in_place_keeps_working(
    #[future(awt)] packed_in_place: Machine,
) {
    let machine = packed_in_place;
    assert_eq!(machine.files().state().unwrap(), SmolqliteState::On);
    let before = machine.start_daemon().await;
    assert_eq!(before.sessions.len(), 4);
    assert!(matches!(machine.convert().await, Err(ConvertError::AlreadyPacked)));
}

#[rstest]
#[tokio::test]
async fn damage_to_a_database_that_was_packed_in_place_starts_a_new_one(
    #[future(awt)] packed_in_place: Machine,
) {
    let machine = packed_in_place;
    machine.start_daemon().await;
    {
        let conn = rusqlite::Connection::open(machine.files().current()).unwrap();
        conn.execute("UPDATE _smolqlite_1_chunks SET data = x'00'", []).unwrap();
    }
    Damaged::read_beside(&machine).await.unwrap_err();

    let db = machine.files().open().await.unwrap();

    assert_eq!(db.format(), ContentFormat::PerRow);
    assert!(db.reproject_watermarks().await.unwrap().is_empty(), "every record is replayed");
}

/// A message whose content was damaged long ago reads the same after as before.
#[rstest]
#[tokio::test]
async fn content_that_does_not_inflate_stops_nothing(#[future(awt)] machine: Machine) {
    {
        let conn = rusqlite::Connection::open(machine.files().current()).unwrap();
        let broken =
            conn.execute("UPDATE messages SET content_z = x'00' WHERE seq = 2", []).unwrap();
        assert_eq!(broken, 1);
    }
    let conversation = async || {
        let db = machine.files().open().await.unwrap();
        let session = Sample::message(0, 0, Vec::new()).session;
        let conversation = db.conversation(&session).await.unwrap();
        db.close().await;
        conversation.messages
    };
    let before = conversation().await;

    machine.convert().await.unwrap();

    assert_eq!(conversation().await, before);
    assert_eq!(machine.files().state().unwrap(), SmolqliteState::On);
}

#[rstest]
#[tokio::test]
async fn an_empty_or_missing_database_converts(#[values(true, false)] created: bool) {
    let machine = Machine {
        dir: tempfile::tempdir().unwrap(),
    };
    if created {
        machine.start_daemon().await;
        assert_eq!(machine.turn_on().await.sessions.len(), 0);
    } else {
        let err = machine.convert().await.unwrap_err();
        assert!(matches!(err, ConvertError::NoDatabase), "{err:?}");
    }
}

#[cfg(unix)]
#[rstest]
#[tokio::test]
async fn a_read_only_data_directory_fails_without_harm(#[future(awt)] machine: Machine) {
    use std::os::unix::fs::PermissionsExt as _;

    let before = machine.start_daemon().await;
    let allow = |mode| {
        let permissions = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(machine.dir.path(), permissions).unwrap();
    };
    allow(0o500);
    let refused = std::fs::write(machine.dir.path().join("probe"), "").is_err();
    let result = machine.convert().await;
    allow(0o700);

    // Root may write anyway.
    if refused {
        assert!(matches!(result, Err(ConvertError::Io { .. })), "{result:?}");
        assert_eq!(machine.files().state().unwrap(), SmolqliteState::Off);
    }
    assert_eq!(machine.start_daemon().await, before);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// Any content survives the round trip.
    #[test]
    fn any_content_survives(texts in prop::collection::vec("\\PC{0,600}", 1..12)) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let machine = Machine { dir: tempfile::tempdir().unwrap() };
            let db = machine.files().open().await.unwrap();
            for (index, text) in (0..).zip(texts) {
                let message = Sample::message(index % 3, index, vec![Content::Text(text)]);
                db.append(&message).await.unwrap();
            }
            db.close().await;
            let before = machine.start_daemon().await;

            assert_eq!(machine.turn_on().await, before);
        });
    }

    /// Wherever bytes of the packed database go bad, the daemon gets back to threads that read
    /// without an error, and no error on the way speaks of damage.
    ///
    /// SQLite keeps no checksums, so nothing notices another value in a column such as
    /// `timestamp`, in either format. What people and agents wrote has smolqlite's checksum.
    #[test]
    fn any_damage_is_replaced(
        at in prop::collection::vec(any::<prop::sample::Index>(), 1..4),
        fill in any::<u8>(),
        length in prop_oneof![1_usize..16, 1_usize..20_000],
    ) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let machine = machine::default().await;
            let before = machine.turn_on().await;
            let mut bytes = std::fs::read(machine.packed()).unwrap();
            for at in at {
                let start = at.index(bytes.len());
                let end = (start + length).min(bytes.len());
                bytes[start..end].fill(fill);
            }
            std::fs::write(machine.packed(), bytes).unwrap();

            let after = Damaged::use_until_sound(&machine).await;

            if machine.files().state().unwrap() == SmolqliteState::Off {
                assert!(after.sessions.is_empty(), "the daemon replays every record into {after:?}");
            }
            let written: Vec<_> = before.contents().collect();
            for content in after.contents() {
                assert!(written.contains(&content), "altered content was shown: {content:?}");
            }
        });
    }
}
