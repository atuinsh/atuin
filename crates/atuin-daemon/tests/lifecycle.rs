//! Integration tests for the daemon server lifecycle: every RPC round-trips through a real gRPC
//! server on a temporary unix socket.
#![cfg(unix)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use atuin_client::history::{History, HistoryId};
use atuin_client::settings::{CaptureLimits, CommandFilter, OutputCapture};
use atuin_common::range::PyStyleIdxRange;
use atuin_daemon::grpc::history::pb::tail_history_reply::Event;
use common::{TestEnv, history};
use regex::RegexSet;
use rstest::*;

#[fixture]
async fn env() -> TestEnv {
    TestEnv::builder().build().await
}

#[rstest]
#[case::key("atuin key", false)]
#[case::account_login("atuin account login -u me", false)]
#[case::gh_token("gh auth token", false)]
#[case::kubectl_secret("kubectl get secret db -o yaml", false)]
#[case::printenv("printenv", false)]
#[case::dotenv("cat .env", false)]
#[case::aws_credentials("cat ~/.aws/credentials", false)]
#[case::ssh_key("cat id_ed25519", false)]
#[case::ordinary("echo hello", true)]
#[tokio::test]
async fn output_is_stored_only_for_commands_that_cannot_print_a_credential(
    #[future(awt)] env: TestEnv,
    #[case] command: &str,
    #[case] stored: bool,
    #[values(false, true)] ended_before_capture: bool,
) {
    let mut client = env.history_client().await;
    let history: History = History::daemon()
        .timestamp(jiff::Timestamp::now())
        .command(command.to_string())
        .cwd("/tmp".to_string())
        .session("test-session".to_string())
        .cmd_origin(
            #[allow(deprecated)]
            atuin_domain::record::CmdOrigin::parse_lenient("test-host"),
        )
        .build()
        .into();
    let id: HistoryId =
        client.start_history(history).await.unwrap().id.unwrap().try_into().unwrap();
    if ended_before_capture {
        client.end_history(id, Some(Duration::from_nanos(1_000_000)), 0).await.unwrap();
    }

    client
        .register_command_output(id, "adapt amused able anxiety mother", None, 32, 80, 24)
        .await
        .unwrap();

    assert_eq!(client.get_command_output(id, vec![]).await.unwrap().is_some(), stored);
}

/// `[output] command_filter` keeps a command's output out of the store, not the command out of
/// history. The daemon reads the filter from its live settings, so a config reload applies to the
/// next capture.
#[rstest]
#[case::filtered("cat .env", false)]
#[case::not_filtered("echo hello", true)]
#[tokio::test]
async fn output_command_filter_drops_output_but_keeps_history(
    #[future(awt)] env: TestEnv,
    #[case] command: &str,
    #[case] stored: bool,
    #[values(false, true)] ended_before_capture: bool,
) {
    let mut settings = env.reload_settings();
    settings.output = OutputCapture::Enabled(CaptureLimits {
        command_filter: CommandFilter::from(RegexSet::new(["^cat "]).unwrap()),
        ..CaptureLimits::default()
    });
    env.handle.apply_settings(Arc::new(settings)).await;

    let mut client = env.history_client().await;
    let id: HistoryId =
        client.start_history(history(command)).await.unwrap().id.unwrap().try_into().unwrap();
    let end = Some(Duration::from_nanos(1_000_000));
    if ended_before_capture {
        client.end_history(id, end, 0).await.unwrap();
    }
    client
        .register_command_output(id, "adapt amused able anxiety mother", None, 32, 80, 24)
        .await
        .unwrap();
    if !ended_before_capture {
        client.end_history(id, end, 0).await.unwrap();
    }

    assert_eq!(client.get_command_output(id, vec![]).await.unwrap().is_some(), stored);
    assert!(env.history_db.load(id).await.unwrap().is_some(), "{command} left history");
}

/// Turning `[output]` off on a running daemon stops it storing captures at once. Proxies started
/// before the change keep sending them, and none may land -- least of all one `command_filter`
/// excluded while capture was on.
#[rstest]
#[case::filtered("cat .env")]
#[case::not_filtered("echo hello")]
#[tokio::test]
async fn disabling_output_on_a_live_daemon_stores_no_captures(
    #[future(awt)] env: TestEnv,
    #[case] command: &str,
) {
    let mut settings = env.reload_settings();
    settings.output = OutputCapture::Enabled(CaptureLimits {
        command_filter: CommandFilter::from(RegexSet::new(["^cat "]).unwrap()),
        ..CaptureLimits::default()
    });
    env.handle.apply_settings(Arc::new(settings)).await;
    let mut settings = env.reload_settings();
    settings.output = OutputCapture::default();
    env.handle.apply_settings(Arc::new(settings)).await;

    let mut client = env.history_client().await;
    let id: HistoryId =
        client.start_history(history(command)).await.unwrap().id.unwrap().try_into().unwrap();
    client
        .register_command_output(id, "adapt amused able anxiety mother", None, 32, 80, 24)
        .await
        .unwrap();

    assert!(client.get_command_output(id, vec![]).await.unwrap().is_none());
}

/// A capture whose middle was discarded has to survive the whole round trip -- proto, storage
/// schema, and chunking -- with its two halves still distinguishable. Storing only the first
/// bytes, as the capture used to, threw away the end of every long-running command's output.
#[rstest]
#[tokio::test]
async fn a_capture_that_lost_its_middle_round_trips(#[future(awt)] env: TestEnv) {
    let mut client = env.history_client().await;
    let history: History = History::daemon()
        .timestamp(jiff::Timestamp::now())
        .command("seq 1 10000000".to_string())
        .cwd("/tmp".to_string())
        .session("test-session".to_string())
        .cmd_origin(
            #[allow(deprecated)]
            atuin_domain::record::CmdOrigin::parse_lenient("test-host"),
        )
        .build()
        .into();
    let id: HistoryId =
        client.start_history(history).await.unwrap().id.unwrap().try_into().unwrap();

    client
        .register_command_output(
            id,
            "first\nsecond",
            Some("penultimate\nlast".to_string()),
            9_000_000,
            80,
            24,
        )
        .await
        .unwrap();

    // Ask for the whole thing: both kept halves come back, and the caller is told the middle is
    // missing rather than being handed four lines as if they were the entire output.
    let whole = vec![PyStyleIdxRange::new(0, -1)];
    let response = client.get_command_output(id, whole).await.unwrap().expect("stored");
    assert!(response.truncated);
    assert_eq!(response.total_lines, 4);

    let lines: Vec<(i64, &str)> = response.lines().map(|view| (view.line, view.content)).collect();
    assert_eq!(lines, vec![
        (0, "first"),
        (1, "second"),
        // Numbered from the end: how many lines the discarded middle held is not knowable.
        (-2, "penultimate"),
        (-1, "last"),
    ]);

    // The observed byte count is of everything the terminal saw, not of what survived.
    assert_eq!(response.meta.expect("meta").output_observed_bytes, 9_000_000);

    // Asking only for the tail is answered from the tail alone, with nothing reported missing.
    let tail = vec![PyStyleIdxRange::new(-1, -1)];
    let response = client.get_command_output(id, tail).await.unwrap().expect("stored");
    assert!(!response.truncated);
    let lines: Vec<(i64, &str)> = response.lines().map(|view| (view.line, view.content)).collect();
    assert_eq!(lines, vec![(-1, "last")]);
}

#[rstest]
#[tokio::test]
async fn end_history_without_duration_derives_from_start(#[future(awt)] env: TestEnv) {
    let mut client = env.history_client().await;
    let history: History = History::daemon()
        .timestamp(jiff::Timestamp::now() - Duration::from_millis(20))
        .command("sleep 0".to_string())
        .cwd("/tmp".to_string())
        .session("no-duration-session".to_string())
        .cmd_origin(atuin_domain::record::CmdOrigin::try_from("test-host:ellie").unwrap())
        .build()
        .into();

    let start_reply = client.start_history(history).await.unwrap();
    let id: HistoryId = start_reply.id.unwrap().try_into().unwrap();

    // The timeout guards against a regression that hangs while reading the start time and
    // finishing the same entry (the old self-deadlock).
    let end_reply = tokio::time::timeout(Duration::from_secs(5), client.end_history(id, None, 0))
        .await
        .expect("end_history deadlocked on the in-flight borrow")
        .unwrap();
    assert!(end_reply.record_id.is_some());
    let row = env.history_db.load(id).await.unwrap().expect("row saved");
    assert!(row.duration >= 20_000_000, "derived duration too small: {}", row.duration);
}

/// An end that the client abandons mid-call still runs to completion. Tonic drops the RPC future
/// when the client disconnects. The entry is still persisted atomically to `store.db` and added
/// to the search index.
#[rstest]
#[tokio::test]
async fn abandoned_end_still_saves_and_indexes(#[future(awt)] env: TestEnv) {
    let mut client = env.history_client().await;
    let start_reply = client.start_history(history("echo abandoned")).await.unwrap();
    let id: HistoryId = start_reply.id.unwrap().try_into().unwrap();

    let lock = env.lock_record_store().await;
    // Let the RPC reach the daemon and block on the locked `store.db`. Then drop the client
    // call. Dropping it resets the stream, which is how tonic learns that a client went away and
    // drops the handler future.
    let abandoned = tokio::time::timeout(
        Duration::from_millis(200),
        client.end_history(id, Some(Duration::from_millis(1)), 0),
    )
    .await;
    assert!(abandoned.is_err(), "the end must still be waiting on store.db");
    lock.release().await;

    // The detached end finishes atomically on its own.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while env.history_db.load(id).await.unwrap().is_none() {
        assert!(tokio::time::Instant::now() < deadline, "abandoned end never saved the entry");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while env.index_hits("echo abandoned") != [id] {
        assert!(tokio::time::Instant::now() < deadline, "abandoned end never indexed the entry");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(env.journal.get(id).is_err(), "abandoned end cleared active_cmds");
    assert_eq!(env.history_records().await.len(), 1, "abandoned end wrote the store record");
}

#[rstest]
#[tokio::test]
async fn test_tail_history_streams_started_and_ended_events(#[future(awt)] env: TestEnv) {
    let mut client = env.history_client().await;
    let mut stream = client.tail_history().await.unwrap();

    let history = History::daemon()
        .timestamp(jiff::Timestamp::now())
        .command("git status".to_string())
        .cwd("/tmp/repo".to_string())
        .session("tail-session".to_string())
        .cmd_origin(atuin_domain::record::CmdOrigin::try_from("test-host:ellie").unwrap())
        .author("claude".to_string())
        .intent("inspect repository state".to_string())
        .shell("bash")
        .build()
        .into();

    let start_reply = client.start_history(history).await.unwrap();

    let started = stream.message().await.unwrap().unwrap();
    let started_history = match started.event {
        Some(Event::Started(history)) => history,
        other => panic!("expected a Started event, got {other:?}"),
    };
    assert_eq!(started_history.id, start_reply.id);
    assert_eq!(started_history.command, "git status");
    assert_eq!(started_history.cwd, "/tmp/repo");
    assert_eq!(started_history.hostname, "test-host:ellie");
    assert_eq!(started_history.author, "claude");
    assert_eq!(started_history.intent, "inspect repository state");

    let end_id: HistoryId = start_reply.id.clone().unwrap().try_into().unwrap();
    client.end_history(end_id, Some(Duration::from_nanos(1_000_000)), 0).await.unwrap();

    let ended = stream.message().await.unwrap().unwrap();
    let ended_history = match ended.event {
        Some(Event::Ended(history)) => history,
        other => panic!("expected an Ended event, got {other:?}"),
    };
    assert_eq!(ended_history.id, start_reply.id);
    assert_eq!(ended_history.exit, 0);
    assert_eq!(ended_history.duration, 1_000_000);
}

#[rstest]
#[tokio::test]
async fn test_end_unknown_history_fails(#[future(awt)] env: TestEnv) {
    let mut client = env.history_client().await;
    let result = client
        .end_history(HistoryId::from_bytes([0u8; 16]), Some(Duration::from_nanos(1000)), 0)
        .await;
    assert!(result.is_err());
}

#[rstest]
#[tokio::test]
async fn test_shutdown(#[future(awt)] env: TestEnv) {
    let mut client = env.history_client().await;
    assert!(client.shutdown().await.unwrap());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(client.status().await.is_err());
}

/// The daemon filters and normalizes commands on `StartHistory` using its live settings,
/// returning `id: None` for dropped commands without tracking them in the journal.
#[rstest]
#[case::empty("", "/tmp", false)]
#[case::leading_space(" echo secret", "/tmp", false)]
#[case::nul_byte("echo a\0b", "/tmp", false)]
#[case::secret("export AWS_SECRET_ACCESS_KEY=hunter2", "/tmp", false)]
#[case::history_filter("psql mydb", "/tmp", false)]
#[case::cwd_filter("echo hi", "/supasecret/proj", false)]
#[case::normal("echo ok", "/tmp", true)]
#[tokio::test]
async fn start_history_applies_daemon_filters(
    #[future(awt)] env: TestEnv,
    #[case] command: &str,
    #[case] cwd: &str,
    #[case] expected_saved: bool,
) {
    let mut settings = env.reload_settings();
    settings.history_filter = RegexSet::new(["^psql"]).unwrap();
    settings.cwd_filter = RegexSet::new(["^/supasecret"]).unwrap();
    settings.secrets_filter = true;
    env.handle.apply_settings(Arc::new(settings)).await;

    let mut client = env.history_client().await;
    let mut entry = history(command);
    entry.cwd = cwd.to_owned();
    let reply = client.start_history(entry).await.unwrap();

    assert_eq!(reply.id.is_some(), expected_saved, "command={command:?}, cwd={cwd:?}");
    if let Some(id) = reply.id {
        let id: HistoryId = id.try_into().unwrap();
        client.end_history(id, Some(Duration::from_millis(1)), 0).await.unwrap();
        assert!(env.history_db.load(id).await.unwrap().is_some());
    } else {
        assert_eq!(env.active_rows().await, 0);
    }
}

#[rstest]
#[case::strips_by_default(true, "ls   \t", "ls")]
#[case::keeps_when_disabled(false, "ls   \t", "ls   \t")]
#[tokio::test]
async fn start_history_normalizes_trailing_whitespace_from_daemon_settings(
    #[future(awt)] env: TestEnv,
    #[case] strip: bool,
    #[case] input: &str,
    #[case] expected: &str,
) {
    let mut settings = env.reload_settings();
    settings.strip_trailing_whitespace = strip;
    env.handle.apply_settings(Arc::new(settings)).await;

    let mut client = env.history_client().await;
    let id: HistoryId =
        client.start_history(history(input)).await.unwrap().id.unwrap().try_into().unwrap();
    client.end_history(id, Some(Duration::from_millis(1)), 0).await.unwrap();

    let saved = env.history_db.load(id).await.unwrap().unwrap();
    assert_eq!(saved.command, expected);
}

/// A caller whose shell environment sets `secrets_filter` or `strip_trailing_whitespace`
/// differently from the daemon's own environment must have its effective settings honored.
#[rstest]
#[case::daemon_off_caller_on(false, true, false)]
#[case::daemon_on_caller_off(true, false, true)]
#[tokio::test]
async fn start_history_honors_caller_secrets_filter_override(
    #[future(awt)] env: TestEnv,
    #[case] daemon_secrets_filter: bool,
    #[case] caller_secrets_filter: bool,
    #[case] expected_saved: bool,
) {
    let mut daemon_settings = env.reload_settings();
    daemon_settings.secrets_filter = daemon_secrets_filter;
    env.handle.apply_settings(Arc::new(daemon_settings)).await;

    let mut caller_settings = env.reload_settings();
    caller_settings.secrets_filter = caller_secrets_filter;

    let mut client = env.history_client().await;
    let reply = client
        .start_history_with_settings(
            history("export AWS_SECRET_ACCESS_KEY=hunter2"),
            &caller_settings,
        )
        .await
        .unwrap();

    assert_eq!(reply.id.is_some(), expected_saved);
}

#[rstest]
#[tokio::test]
async fn start_history_honors_caller_strip_trailing_whitespace_override(
    #[future(awt)] env: TestEnv,
) {
    let mut daemon_settings = env.reload_settings();
    daemon_settings.strip_trailing_whitespace = true;
    env.handle.apply_settings(Arc::new(daemon_settings)).await;

    let mut caller_settings = env.reload_settings();
    caller_settings.strip_trailing_whitespace = false;

    let mut client = env.history_client().await;
    let id: HistoryId = client
        .start_history_with_settings(history("ls   \t"), &caller_settings)
        .await
        .unwrap()
        .id
        .unwrap()
        .try_into()
        .unwrap();
    client.end_history(id, Some(Duration::from_millis(1)), 0).await.unwrap();

    let saved = env.history_db.load(id).await.unwrap().unwrap();
    assert_eq!(saved.command, "ls   \t");
}
