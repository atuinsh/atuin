//! Daemon startup, persistence, and restart tests.

#![cfg(all(unix, feature = "daemon"))]

mod common;

#[cfg(feature = "ai")]
use std::path::PathBuf;
use std::time::Duration;

use atuin_common::path::PathBufExt as _;
use atuin_daemon::client::HistoryClient;
use common::{FreshEnv, Process, SESSION, TIMEOUT, marker, messages, output, wait_until};
use rstest::{fixture, rstest};

struct Daemon {
    foreground: Option<Process>,
    env: FreshEnv,
}

#[fixture]
fn daemon() -> Daemon {
    Daemon {
        foreground: None,
        env: FreshEnv::new(),
    }
}

impl Daemon {
    /// Start the daemon in the foreground, and wait until it is healthy.
    async fn start_foreground(&mut self) {
        self.foreground = Some(Process::spawn(self.env.atuin(&["daemon", "start", "--show-logs"])));
        tokio::time::timeout(TIMEOUT, async {
            loop {
                let process = self.foreground.as_mut().unwrap();
                assert!(
                    process.child.try_wait().unwrap().is_none(),
                    "daemon exited during startup: {}",
                    process.logs()
                );
                if let Ok(mut client) = HistoryClient::new(self.env.socket()).await
                    && let Ok(status) = client.status().await
                    && status.healthy
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("daemon never became healthy");
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = Process::spawn(self.env.atuin(&["daemon", "stop"])).try_wait();
    }
}

#[rstest]
#[case::foreground(false)]
#[case::autostart(true)]
#[tokio::test]
async fn fresh_daemon_serves_history(mut daemon: Daemon, #[case] autostart: bool) {
    daemon.env.write_config(&format!("[daemon]\nenabled = true\nautostart = {autostart}\n"));
    assert!(!daemon.env.data_dir().joined("key").exists());
    assert!(!daemon.env.data_dir().joined("history.db").exists());
    assert!(!daemon.env.socket().exists());

    // Check socket and startup-lock reuse after shutdown.
    for _ in 0..2 {
        if !autostart {
            daemon.start_foreground().await;
        }

        // Spawn all writers first to exercise concurrent autostart.
        let commands: Vec<_> = (0..4).map(|_| format!("echo {}", marker())).collect();
        let processes: Vec<_> = commands
            .iter()
            .map(|command| {
                let mut start = daemon.env.atuin(&["history", "start", "--", command]);
                start.env("ATUIN_SESSION", SESSION);
                Process::spawn(start)
            })
            .collect();
        let mut ids = Vec::new();
        for process in processes {
            let out = process.wait();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            let id = String::from_utf8(out.stdout).unwrap().trim().to_owned();
            assert!(
                id.parse::<atuin_client::history::HistoryId>().is_ok(),
                "invalid history ID: {id:?}"
            );
            daemon.env.run(&["history", "end", "--exit", "7", &id]);
            ids.push(id);
        }

        let mut client = tokio::time::timeout(TIMEOUT, HistoryClient::new(daemon.env.socket()))
            .await
            .unwrap()
            .unwrap();
        let status = tokio::time::timeout(TIMEOUT, client.status()).await.unwrap().unwrap();
        assert!(status.healthy);
        assert_eq!(status.version, env!("CARGO_PKG_VERSION"));
        let pidfile =
            std::fs::read_to_string(daemon.env.data_dir().joined("atuin-daemon.pid")).unwrap();
        assert_eq!(pidfile.lines().next().unwrap(), status.pid.to_string());
        if let Some(process) = &daemon.foreground {
            assert_eq!(process.child.id(), status.pid);
        }
        assert!(daemon.env.data_dir().joined("key").is_file());
        assert!(daemon.env.data_dir().joined("store.db").is_file());
        assert!(!daemon.env.data_dir().joined("history.db").exists());

        let expected: Vec<_> =
            ids.iter().zip(&commands).map(|(id, command)| format!("{id}\t7\t{command}")).collect();
        wait_until("daemon history persisted", || {
            let mut list =
                daemon.env.atuin(&["history", "list", "--format", "{uuid}\t{exit}\t{command}"]);
            list.env("ATUIN_SESSION", SESSION);
            let history = output(list);
            expected.iter().all(|row| history.lines().any(|line| line == row))
        });
        assert_eq!(
            tokio::time::timeout(TIMEOUT, client.status()).await.unwrap().unwrap().pid,
            status.pid
        );
        assert!(messages(daemon.env.atuin(&["daemon", "stop"])).contains("Daemon stopped"));
        wait_until("daemon socket removed", || !daemon.env.socket().exists());
    }
}

/// The daemon serves history while the startup migration waits for a legacy threads database, and
/// its status reports the migration until the migration ends.
#[cfg(feature = "ai")]
#[rstest]
#[tokio::test]
async fn history_is_served_while_the_thread_step_waits(mut daemon: Daemon) {
    use atuin_client::legacy_migration::test_support::LegacyThreadsDbLock;

    daemon.env.write_config("[daemon]\nenabled = true\nautostart = false\n");
    std::fs::create_dir_all(daemon.env.data_dir()).unwrap();
    // The thread step gives up once it has waited 5 seconds for this lock, so the test releases
    // the lock right after the checks that need the step to wait.
    let threads = LegacyThreadsDbLock::create(&daemon.env.data_dir().joined("threads.db"));
    daemon.start_foreground().await;

    let mut history = HistoryClient::new(daemon.env.socket()).await.unwrap();
    let (before, migrating) = history.status_with_threads().await.unwrap();
    assert!(migrating);
    let status = output(daemon.env.atuin(&["daemon", "status"]));
    assert!(status.contains("Threads:  migrating data from an earlier version"), "{status}");
    let mut start = daemon.env.atuin(&["history", "start", "--", "echo during migration"]);
    start.env("ATUIN_SESSION", SESSION);
    let id = output(start).trim().to_owned();
    // The CLI warns if it writes the command itself because the daemon didn't record the command.
    let warnings = messages(daemon.env.atuin(&["history", "end", "--exit", "0", &id]));
    assert!(warnings.is_empty(), "{warnings}");
    assert!(
        history.status_with_threads().await.unwrap().1,
        "the thread step stopped waiting for the lock before the test released the lock"
    );

    drop(threads);
    tokio::time::timeout(TIMEOUT, async {
        while history.status_with_threads().await.unwrap().1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the daemon kept reporting the migration");
    // The migration moves the legacy database aside once the thread step succeeds.
    assert!(daemon.env.data_dir().joined("legacy/threads.db").is_file());
    assert_eq!(history.status().await.unwrap().pid, before.pid);
    let status = output(daemon.env.atuin(&["daemon", "status"]));
    assert!(!status.contains("Threads:"), "{status}");
    let mut list = daemon.env.atuin(&["history", "list", "--format", "{uuid}"]);
    list.env("ATUIN_SESSION", SESSION);
    assert!(
        output(list).lines().any(|row| row == id),
        "the command recorded during the migration is missing"
    );
}

/// Ending a command must not autostart the daemon: a fresh daemon has no record of a command it
/// didn't see start, and a daemon spawned while systemd tears down the terminal's scope would miss
/// the SIGTERM sweep and stall shutdown until SIGKILL (#4225).
#[rstest]
#[case::end(0)]
#[case::cancel(1)]
#[tokio::test]
async fn history_end_does_not_autostart_daemon(daemon: Daemon, #[case] exit: i64) {
    daemon.env.write_config("store_failed = false\n[daemon]\nenabled = true\nautostart = true\n");

    let mut start = daemon.env.atuin(&["history", "start", "--", &format!("echo {}", marker())]);
    start.env("ATUIN_SESSION", SESSION);
    let id = output(start).trim().to_owned();
    assert!(daemon.env.socket().exists(), "history start should autostart the daemon");

    assert!(messages(daemon.env.atuin(&["daemon", "stop"])).contains("Daemon stopped"));
    wait_until("daemon socket removed", || !daemon.env.socket().exists());

    let end = daemon.env.atuin(&["history", "end", "--exit", &exit.to_string(), "--", &id]);
    let _ = Process::spawn(end).wait();

    assert!(!daemon.env.socket().exists(), "history end autostarted the daemon");
    assert!(daemon.env.run(&["daemon", "status"]).contains("Daemon is not running"));
}

/// A daemon started in the foreground listens on the socket a crashed one left behind, which
/// nothing answers on.
#[rstest]
#[tokio::test]
async fn foreground_daemon_replaces_a_stale_socket(mut daemon: Daemon) {
    daemon.env.write_config("local_timeout = 15\n[daemon]\nenabled = true\nautostart = false\n");
    // Bound and closed without being removed, as a crash leaves it.
    drop(std::os::unix::net::UnixListener::bind(daemon.env.socket()).unwrap());
    assert!(daemon.env.socket().exists());

    daemon.start_foreground().await;
}

/// `desktop-capture login --in-desktop-session`, as the autostart entry calls it, tells a running
/// daemon that a desktop session started. A login file's call of `login` doesn't.
///
/// Only Linux has the autostart entry. The daemon on macOS ignores reported sessions, because its
/// watch knows whether the user is at the screen.
#[cfg(all(feature = "desktop-capture", not(target_os = "macos")))]
#[rstest]
#[case::autostart_entry(&["desktop-capture", "login", "--in-desktop-session"], true)]
#[case::login_file(&["desktop-capture", "login", "--shell", "sh"], false)]
#[tokio::test]
async fn login_reports_the_session_to_a_running_daemon(
    mut daemon: Daemon,
    #[case] login: &[&str],
    #[case] reports: bool,
) {
    use std::os::unix::fs::PermissionsExt as _;

    let starts = daemon.env.home().join("helper-starts");
    // A helper that finds no desktop session, which `CaptureExit::NoDesktop` reports as 4.
    let helper = daemon.env.home().join("fake-helper");
    let script = format!("#!/bin/sh\necho started >> '{}'\nexit 4\n", starts.display());
    std::fs::write(&helper, script).unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    daemon.env.write_config(&format!(
        "[daemon]\nenabled = true\nautostart = false\n\n[desktop_capture]\nenabled = true\napps = \
         \"all\"\nhelper_path = \"{}\"\n",
        helper.display()
    ));
    daemon.start_foreground().await;
    wait_until("the first helper", || starts.exists());
    let heard =
        || daemon.foreground.as_ref().unwrap().logs().contains("a desktop session was reported");
    assert!(!heard());

    output(daemon.env.atuin(login));

    if reports {
        wait_until("the daemon heard of the session", heard);
    } else {
        // The login returns once a report would have reached the daemon.
        std::thread::sleep(Duration::from_millis(500));
        assert!(!heard());
    }
}

/// `desktop-capture start` prints the outcome of the helper that it starts, rather than the state
/// from before the start, and names the setting that keeps capture off.
#[cfg(feature = "desktop-capture")]
#[rstest]
#[case::no_desktop("\"all\"", "Desktop capture: waiting for a desktop session to start")]
#[case::no_apps("[]", "Desktop capture can't start because the `apps` setting")]
#[tokio::test]
async fn start_prints_its_outcome(mut daemon: Daemon, #[case] apps: &str, #[case] printed: &str) {
    use std::os::unix::fs::PermissionsExt as _;

    // A helper that finds no desktop session a second after its start, which
    // `CaptureExit::NoDesktop` reports as 4.
    let helper = daemon.env.home().join("fake-helper");
    std::fs::write(&helper, "#!/bin/sh\nsleep 1\nexit 4\n").unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    daemon.env.write_config(&format!(
        "[daemon]\nenabled = true\nautostart = false\n\n[desktop_capture]\nenabled = true\napps = \
         {apps}\nhelper_path = \"{}\"\n",
        helper.display()
    ));
    daemon.start_foreground().await;

    let started = output(daemon.env.atuin(&["desktop-capture", "start"]));

    assert!(started.starts_with(printed), "{started}");
}

/// With the daemon enabled but not running (and not allowed to start), history is saved locally
/// instead of being dropped (#3866). The fallback warns, unless `--hook` silences logging.
#[rstest]
#[tokio::test]
async fn history_falls_back_to_local_when_daemon_not_running(
    daemon: Daemon,
    #[values(false, true)] hook: bool,
) {
    daemon.env.write_config("[daemon]\nenabled = true\nautostart = false\n");
    let command = format!("echo {}", marker());
    let hook_arg: &[&str] = if hook {
        &["--hook"]
    } else {
        &[]
    };

    let mut start =
        daemon.env.atuin(&[&["history", "start"], hook_arg, &["--", &command]].concat());
    start.env("ATUIN_SESSION", SESSION);
    let out = Process::spawn(start).wait();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let start_stderr = String::from_utf8(out.stderr).unwrap();
    let id = String::from_utf8(out.stdout).unwrap().trim().to_owned();

    let end =
        daemon.env.atuin(&[&["history", "end", "--exit", "7"], hook_arg, &["--", &id]].concat());
    let out = Process::spawn(end).wait();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let end_stderr = String::from_utf8(out.stderr).unwrap();

    assert!(!daemon.env.socket().exists(), "the daemon should not have been started");
    for (stderr, verb) in [(start_stderr, "start"), (end_stderr, "end")] {
        let warned = stderr.contains(&format!("failed to {verb} history via the daemon"));
        assert_eq!(warned, !hook, "unexpected `history {verb}` stderr: {stderr}");
    }

    let mut list = daemon.env.atuin(&["history", "list", "--format", "{uuid}\t{exit}\t{command}"]);
    list.env("ATUIN_SESSION", SESSION);
    let expected = format!("{id}\t7\t{command}");
    assert!(output(list).lines().any(|line| line == expected), "history was not saved locally");
    assert!(daemon.env.data_dir().joined("store.db").is_file());
    assert!(!daemon.env.data_dir().joined("history.db").exists());
}

#[cfg(feature = "ai")]
struct SeededThread {
    store_path: PathBuf,
    session_id: String,
    title: String,
    search_token: String,
    input_tokens: u64,
}

/// Seeds a decoded thread with a titled prompt and a usage-bearing reply in `store.db`.
#[cfg(feature = "ai")]
async fn seed_thread_in_store_db(env: &FreshEnv) -> SeededThread {
    use atuin_client::ai_session::{
        AiSessionDatabase, AiSessionStore, HarnessKind, HarnessSession, Message, NativeSessionId,
        SourceId,
    };
    use atuin_client::record::sqlite_store::SqliteStore;
    use atuin_common::encryption::paseto_v4;
    use atuin_common::harnesstools::session::{Content, Role, TitleChange, TitleSource, Usage};
    use atuin_domain::record::{HostId, RecordId};

    std::fs::create_dir_all(env.data_dir()).unwrap();
    let key_path = env.data_dir().joined("key");
    if !key_path.exists() {
        paseto_v4::Key::generate().try_write_path(&key_path).unwrap();
    }

    let store_path = env.data_dir().joined("store.db");
    let store = SqliteStore::new(&store_path, common::LOCAL_TIMEOUT).await.unwrap();
    let db = AiSessionDatabase::from_store(&store).unwrap();
    let host_id = HostId(atuin_common::utils::uuid_v7());
    let session_store = AiSessionStore::builder().store(store).db(db).host_id(host_id).build();

    let session_id = format!("rebuild-session-{}", marker());
    let search_token = format!("rebuildtoken{}", marker().replace('-', ""));
    let title = format!("Rebuild title {search_token}");
    let input_tokens = 123;
    let handle = HarnessSession {
        harness: HarnessKind::ClaudeCode,
        session: NativeSessionId::from(session_id.clone()),
    };

    let now = jiff::Timestamp::now();
    let prompt = Message::builder()
        .id(RecordId(atuin_common::utils::uuid_v7()))
        .session(handle.clone())
        .source_id(SourceId::from("msg-1".to_owned()))
        .timestamp(now)
        .role(Role::User)
        .content(vec![Content::Text(format!("please investigate {search_token}"))])
        .session_title(Some(title.clone()))
        .session_title_source(Some(TitleSource::Generated))
        .title_change(Some(TitleChange::new(TitleSource::Generated, &title)))
        .host(Some(host_id))
        .build();
    let reply = Message::builder()
        .id(RecordId(atuin_common::utils::uuid_v7()))
        .session(handle)
        .source_id(SourceId::from("msg-2".to_owned()))
        .timestamp(now + jiff::SignedDuration::from_secs(1))
        .role(Role::Assistant)
        .content(vec![Content::Text("done investigating".to_owned())])
        .session_title(Some(title.clone()))
        .session_title_source(Some(TitleSource::Generated))
        .turn_id(Some("turn-1".to_owned()))
        .usage(Some(Usage {
            input: Some(input_tokens),
            output: Some(45),
            ..Usage::default()
        }))
        .host(Some(host_id))
        .build();

    session_store.push_all(vec![prompt, reply]).await.unwrap();

    SeededThread {
        store_path,
        session_id,
        title,
        search_token,
        input_tokens,
    }
}

/// Corrupts derived columns on `sessions` and clears `calls` and the search indexes, preserving
/// the canonical `thread_messages` and `sessions(id, harness, session_id)` identity mapping.
#[cfg(feature = "ai")]
fn corrupt_derived_thread_tables(store_path: &std::path::Path) {
    let conn = rusqlite::Connection::open(store_path).unwrap();
    conn.execute(
        "UPDATE sessions SET message_count = 0, title = NULL, title_source = NULL, preview = \
         NULL, last_reply = NULL, last_reply_at = NULL, usage_input = 0, usage_output = 0",
        [],
    )
    .unwrap();
    conn.execute("DELETE FROM calls", []).unwrap();
    conn.execute("DELETE FROM msg_meta", []).unwrap();
    conn.execute("INSERT INTO messages_fts (messages_fts) VALUES ('delete-all')", []).unwrap();
    conn.execute("INSERT INTO sessions_fts (sessions_fts) VALUES ('delete-all')", []).unwrap();
}

/// `atuin store rebuild ai-session` reconstructs derived thread tables from `thread_messages`.
///
/// Covers both routing through the daemon and rebuilding locally when the daemon is disabled.
#[cfg(feature = "ai")]
#[rstest]
#[tokio::test]
async fn ai_session_rebuild_reconstructs_derived_tables_in_records_db(
    daemon: Daemon,
    #[values(false, true)] daemon_enabled: bool,
) {
    use atuin_client::ai_session::{AiSessionDatabase, SearchTerms, SessionFilter};
    use futures_util::TryStreamExt as _;

    daemon.env.write_config(&format!(
        "[daemon]\nenabled = {daemon_enabled}\nautostart = {daemon_enabled}\n"
    ));
    let seeded = seed_thread_in_store_db(&daemon.env).await;
    corrupt_derived_thread_tables(&seeded.store_path);

    let before_db = AiSessionDatabase::open_read_only(&seeded.store_path).await.unwrap();
    let before_sessions = before_db.list_sessions(&SessionFilter::default()).await.unwrap();
    assert_eq!(before_sessions.len(), 1);
    assert_eq!(before_sessions[0].message_count, 0);
    assert_eq!(before_sessions[0].title, None);
    assert_eq!(before_sessions[0].usage.input, Some(0));
    let before_hits: Vec<_> = before_db
        .search(SearchTerms::All(vec![seeded.search_token.clone()]), &SessionFilter::default(), 10)
        .try_collect()
        .await
        .unwrap();
    assert!(before_hits.is_empty(), "FTS should be empty before rebuild");
    drop(before_db);

    let shown = messages(daemon.env.atuin(&["store", "rebuild", "ai-session"]));
    assert!(shown.contains("Rebuilt the threads index"), "{shown}");
    if daemon_enabled {
        assert!(daemon.env.socket().exists(), "the daemon should have handled the rebuild");
    } else {
        assert!(!daemon.env.socket().exists(), "the daemon should not have been started");
    }

    let after_db = AiSessionDatabase::open_read_only(&seeded.store_path).await.unwrap();
    let after_sessions = after_db.list_sessions(&SessionFilter::default()).await.unwrap();
    assert_eq!(after_sessions.len(), 1);
    assert_eq!(after_sessions[0].handle.session.as_ref(), seeded.session_id);
    assert_eq!(after_sessions[0].message_count, 2);
    assert_eq!(after_sessions[0].title.as_deref(), Some(seeded.title.as_str()));
    assert_eq!(after_sessions[0].usage.input, Some(seeded.input_tokens));

    let after_hits: Vec<_> = after_db
        .search(SearchTerms::All(vec![seeded.search_token]), &SessionFilter::default(), 10)
        .try_collect()
        .await
        .unwrap();
    assert_eq!(after_hits.len(), 1);
    assert_eq!(after_hits[0].session.handle.session.as_ref(), seeded.session_id);

    let status = daemon.env.run(&["store", "status"]);
    assert!(status.contains("store: ai-session"), "{status}");
}

/// Verifies that `atuin store purge` succeeds with the daemon disabled and without `key`.
///
/// Confirms that `wrong_key` and `corrupt` skipped rows are purged and that `unknown_version`
/// rows and decoded threads stay intact.
#[cfg(feature = "ai")]
#[rstest]
#[tokio::test]
async fn store_purge_succeeds_without_daemon_when_threads_exist(daemon: Daemon) {
    use atuin_client::ai_session::{AiSessionDatabase, SearchTerms, SessionFilter};
    use atuin_client::record::sqlite_store::SqliteStore;
    use atuin_client::record::{SkipReason, SkippedRecord};
    use atuin_domain::record::{HostId, RecordId, RecordSeriesKey, RecordTag, RecordVersion};
    use futures_util::TryStreamExt as _;

    daemon.env.write_config("[daemon]\nenabled = false\nautostart = false\n");
    let seeded = seed_thread_in_store_db(&daemon.env).await;
    // Removing the key file verifies that purging skipped rows on a clean store never reads `key`.
    std::fs::remove_file(daemon.env.data_dir().joined("key")).unwrap();

    let wrong_key_host = HostId(atuin_common::utils::uuid_v7());
    let corrupt_host = HostId(atuin_common::utils::uuid_v7());
    let unknown_host = HostId(atuin_common::utils::uuid_v7());
    let skipped = [
        SkippedRecord {
            id: RecordId(atuin_common::utils::uuid_v7()),
            idx: 0,
            host: wrong_key_host,
            tag: RecordTag::History,
            timestamp: 0,
            version: RecordVersion::V2,
            reason: SkipReason::WrongKey,
        },
        SkippedRecord {
            id: RecordId(atuin_common::utils::uuid_v7()),
            idx: 0,
            host: corrupt_host,
            tag: RecordTag::Kv,
            timestamp: 0,
            version: RecordVersion::V1,
            reason: SkipReason::Corrupt,
        },
        SkippedRecord {
            id: RecordId(atuin_common::utils::uuid_v7()),
            idx: 0,
            host: unknown_host,
            tag: RecordTag::History,
            timestamp: 0,
            version: RecordVersion::V3,
            reason: SkipReason::UnknownVersion,
        },
    ];

    let store = SqliteStore::new(&seeded.store_path, common::LOCAL_TIMEOUT).await.unwrap();
    store.push_skipped(&skipped).await.unwrap();
    let before = store.skipped_counts().await.unwrap();
    assert_eq!(before.wrong_key, 1);
    assert_eq!(before.corrupt, 1);
    assert_eq!(before.unknown_version, 1);
    drop(store);

    let out = Process::spawn(daemon.env.atuin(&["store", "purge"])).wait();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(!daemon.env.socket().exists(), "the daemon should not have been started");

    let store = SqliteStore::new(&seeded.store_path, common::LOCAL_TIMEOUT).await.unwrap();
    let after = store.skipped_counts().await.unwrap();
    assert_eq!(after.wrong_key, 0);
    assert_eq!(after.corrupt, 0);
    assert_eq!(after.unknown_version, 1);

    let retry = store.retry_series().await.unwrap();
    assert!(retry.contains(&RecordSeriesKey::new(wrong_key_host, RecordTag::History)));
    assert!(retry.contains(&RecordSeriesKey::new(corrupt_host, RecordTag::Kv)));
    assert!(!retry.contains(&RecordSeriesKey::new(unknown_host, RecordTag::History)));
    drop(store);

    let db = AiSessionDatabase::open_read_only(&seeded.store_path).await.unwrap();
    let sessions = db.list_sessions(&SessionFilter::default()).await.unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].handle.session.as_ref(), seeded.session_id);
    let hits: Vec<_> = db
        .search(SearchTerms::All(vec![seeded.search_token]), &SessionFilter::default(), 10)
        .try_collect()
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
}

/// `atuin store purge` deletes legacy records that the current key can't read, so that the store
/// verifies afterwards, and it migrates the legacy records that the current key can read.
#[rstest]
#[tokio::test]
async fn store_purge_deletes_legacy_records_under_another_key(daemon: Daemon) {
    use atuin_client::history::store::HistoryRecord;
    use atuin_client::history::{History, Version};
    use atuin_client::record::sqlite_store::SqliteStore;
    use atuin_common::encryption::paseto_v4;
    use atuin_domain::record::{CmdOrigin, Host, HostId, Record, RecordTag};

    daemon.env.write_config("[daemon]\nenabled = false\nautostart = false\n");
    std::fs::create_dir_all(daemon.env.data_dir()).unwrap();
    let key = paseto_v4::Key::generate();
    key.try_write_path(&daemon.env.data_dir().joined("key")).unwrap();
    let lost_key = paseto_v4::Key::generate();

    let readable = format!("echo readable-{}", marker());
    let host = Host::new(HostId(atuin_common::utils::uuid_v7()));
    let legacy_record = |idx, command: String, key: &paseto_v4::Key| {
        let entry: History = History::daemon()
            .timestamp(jiff::Timestamp::now())
            .command(command)
            .cwd("/legacy")
            .session(SESSION)
            .cmd_origin(CmdOrigin::try_from("legacy-host:legacy-user").unwrap())
            .shell("bash")
            .author("legacy-user")
            .build()
            .into();
        Record::builder()
            .host(host.clone())
            .idx(idx)
            .version(Version::LATEST.record_version())
            .tag(RecordTag::History)
            .data(HistoryRecord::Create(entry).serialize().unwrap())
            .build()
            .encrypt(key)
    };

    let store_path = daemon.env.data_dir().joined("store.db");
    let store = SqliteStore::new(&store_path, common::LOCAL_TIMEOUT).await.unwrap();
    store.push_legacy_record(&legacy_record(0, readable.clone(), &key)).await.unwrap();
    store
        .push_legacy_record(&legacy_record(1, format!("echo lost-{}", marker()), &lost_key))
        .await
        .unwrap();
    drop(store);

    let out = Process::spawn(daemon.env.atuin(&["store", "purge"])).wait();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");

    let store = SqliteStore::new(&store_path, common::LOCAL_TIMEOUT).await.unwrap();
    store.verify().await.expect("the purged store verifies");
    assert_eq!(store.skipped_counts().await.unwrap(), Default::default());
    drop(store);

    let mut list = daemon.env.atuin(&["history", "list", "--cmd-only"]);
    list.env("ATUIN_SESSION", SESSION);
    let listed = output(list);
    assert_eq!(listed.lines().collect::<Vec<_>>(), [readable.as_str()]);
}

/// `atuin store rekey` stops a running daemon, clears `wrong_key` rows, replaces the key file, and
/// restarts the daemon so that the daemon loads the new key.
#[rstest]
#[tokio::test]
async fn store_rekey_restarts_running_daemon_and_clears_wrong_key(mut daemon: Daemon) {
    use atuin_client::record::sqlite_store::SqliteStore;
    use atuin_client::record::{SkipReason, SkippedRecord};
    use atuin_common::encryption::paseto_v4;
    use atuin_domain::record::{HostId, RecordId, RecordTag, RecordVersion};

    daemon.env.write_config("[daemon]\nenabled = true\nautostart = false\n");
    std::fs::create_dir_all(daemon.env.data_dir()).unwrap();
    let key_path = daemon.env.data_dir().joined("key");
    let initial_key = paseto_v4::Key::generate();
    initial_key.try_write_path(&key_path).unwrap();

    daemon.start_foreground().await;
    let initial_pid =
        HistoryClient::new(daemon.env.socket()).await.unwrap().status().await.unwrap().pid;

    let store_path = daemon.env.data_dir().joined("store.db");
    let host = HostId(atuin_common::utils::uuid_v7());
    let skipped = [
        SkippedRecord {
            id: RecordId(atuin_common::utils::uuid_v7()),
            idx: 0,
            host,
            tag: RecordTag::History,
            timestamp: 0,
            version: RecordVersion::V2,
            reason: SkipReason::WrongKey,
        },
        SkippedRecord {
            id: RecordId(atuin_common::utils::uuid_v7()),
            idx: 1,
            host,
            tag: RecordTag::History,
            timestamp: 0,
            version: RecordVersion::V2,
            reason: SkipReason::Corrupt,
        },
    ];
    let store = SqliteStore::new(&store_path, common::LOCAL_TIMEOUT).await.unwrap();
    store.push_skipped(&skipped).await.unwrap();
    drop(store);

    let rekey_out = Process::spawn(daemon.env.atuin(&["store", "rekey"])).wait();
    assert!(
        rekey_out.status.success(),
        "store rekey failed: {}",
        String::from_utf8_lossy(&rekey_out.stderr)
    );

    let new_key = paseto_v4::Key::try_load_from_path(&key_path).unwrap();
    assert_ne!(new_key, initial_key);

    let status = HistoryClient::new(daemon.env.socket()).await.unwrap().status().await.unwrap();
    assert!(status.healthy);
    assert_ne!(status.pid, initial_pid, "daemon should have restarted onto a new process");

    let store = SqliteStore::new(&store_path, common::LOCAL_TIMEOUT).await.unwrap();
    let counts = store.skipped_counts().await.unwrap();
    assert_eq!(counts.wrong_key, 0);
    assert_eq!(counts.corrupt, 1);
}

#[cfg(feature = "ai")]
#[rstest]
#[tokio::test]
async fn mcp_starts_the_daemon_only_for_daemon_tools(
    daemon: Daemon,
    #[values(false, true)] replacement: bool,
    #[values(true, false)] autostart: bool,
) {
    use std::process::Stdio;

    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

    daemon.env.write_config(&format!("[daemon]\nenabled = true\nautostart = {autostart}\n"));
    let args: &[&str] = if replacement {
        &["mcp", "serve-local", "2026-01-01T00:00:00Z"]
    } else {
        &["mcp"]
    };
    let mut server = tokio::process::Command::from(daemon.env.atuin(args))
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = server.stdin.take().unwrap();
    let mut output = BufReader::new(server.stdout.take().unwrap()).lines();
    let mut request = async |id: i32, method: &str, params: Value| {
        let message = json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params});
        input.write_all(format!("{message}\n").as_bytes()).await.unwrap();
        let line =
            tokio::time::timeout(TIMEOUT, output.next_line()).await.unwrap().unwrap().unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], id, "{response}");
        if id == 1 {
            input
                .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
                .await
                .unwrap();
        }
        response["result"].clone()
    };
    let init = request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"test", "version":"1"}
        }),
    )
    .await;
    assert!(init["serverInfo"].is_object(), "{init}");
    let history =
        request(2, "tools/call", json!({"name":"atuin_history", "arguments":{"query":"xyz"}}))
            .await;
    assert_ne!(history["isError"], true, "{history}");
    assert!(!daemon.env.socket().exists());

    let result = request(
        3,
        "tools/call",
        json!({"name":"atuin_output",
        "arguments":{"history_id":"00000000000000000000000000000001"}}),
    )
    .await;
    assert_eq!(daemon.env.socket().exists(), autostart, "{result}");
    assert_eq!(result["isError"] == true, !autostart, "{result}");
}
