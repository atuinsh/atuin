use std::num::NonZeroUsize;

use futures::TryStreamExt as _;
use rstest::rstest;
use serde_json::json;

use super::*;
use crate::harnesstools::antigravity::session::{AntigravityMessage, AntigravitySession};
use crate::harnesstools::rehydrate::ForkOf;
use crate::harnesstools::session::{
    Message as _, Session as _, SessionId, ToolCallId, ToolResult, ToolUse,
};
use crate::sync::BlockingPool;

const ID: &str = "4e434cbc-56a8-4e22-b3e7-030e237ff4d6";

/// `session` written under agy's app data directory `app`, and read back by the reader capture
/// uses.
pub async fn written(app: &Path, session: &RehydrateSession) -> Vec<AntigravityMessage> {
    let db = rehydrate(app, session).await.unwrap();
    let brain = app.to_path_buf().joined("brain");
    assert_eq!(super::super::session::locate(&brain, &session.id), Some(db));
    let path = super::super::session::transcript_path(&brain, &session.id);
    let pool = BlockingPool::new(NonZeroUsize::MIN);
    AntigravitySession::open(SessionId::from(session.id.clone()), path, pool)
        .read()
        .try_collect()
        .await
        .unwrap()
}

/// The steps of the database atuin wrote for `id` under `app`, and its `user_version`.
async fn steps_of(app: &Path, id: &str) -> (i64, Vec<pb::Step>) {
    let db = app.to_path_buf().joined("conversations").joined(format!("{id}.db"));
    let opts = SqliteConnectOptions::new().filename(&db).read_only(true);
    let mut conn = SqliteConnection::connect_with(&opts).await.unwrap();
    let version: (i64,) =
        crate::db::query_as("PRAGMA user_version").fetch_one(&mut conn).await.unwrap();
    let rows: Vec<(Vec<u8>,)> = crate::db::query_as("SELECT step_payload FROM steps ORDER BY idx")
        .fetch_all(&mut conn)
        .await
        .unwrap();
    conn.close().await.unwrap();
    let steps = rows.iter().map(|(b,)| pb::Step::decode(b.as_slice()).unwrap()).collect();
    (version.0, steps)
}

fn row(id: &str, role: Role, content: Vec<Content>, at: i64) -> RehydrateMessage {
    RehydrateMessage {
        source_id: id.to_owned(),
        parent_source_id: None,
        timestamp: Timestamp::from_second(1_795_149_000 + at).unwrap(),
        role,
        content,
        model: None,
        provider: None,
        usage: None,
        stop_reason: None,
        turn_id: None,
        cwd: None,
        git_branch: None,
    }
}

fn call(id: &str) -> Content {
    Content::ToolUse(ToolUse {
        id: ToolCallId::from(id.to_owned()),
        name: "run_command".into(),
        input: json!({"CommandLine": "ls", "WaitMsBeforeAsync": 5000}),
    })
}

fn answer(id: &str, output: &str) -> Content {
    Content::ToolResult(ToolResult {
        call: ToolCallId::from(id.to_owned()),
        output: json!(output),
        error: false,
    })
}

fn session(messages: Vec<RehydrateMessage>) -> RehydrateSession {
    RehydrateSession {
        id: ID.to_owned(),
        title: Some("List the files".to_owned()),
        cwd: PathBuf::from("/work/proj"),
        original_cwd: None,
        git_branch: None,
        model: None,
        started_at: Timestamp::from_second(1_795_149_000).unwrap(),
        messages,
        fork_of: None,
    }
}

/// Each row is a step agy takes back: a prompt, a response with its calls, each call's result
/// naming it, and a call left unanswered answered with a note.
#[rstest]
#[tokio::test]
async fn rows_become_the_steps_agy_resumes() {
    let app = tempfile::tempdir().unwrap();
    let rows = vec![
        row("u1", Role::User, vec![Content::Text("list the files".into())], 1),
        row(
            "a1",
            Role::Assistant,
            vec![Content::Reasoning("ls it".into()), call("c1"), call("c2")],
            2,
        ),
        row("t1", Role::Tool, vec![answer("c1", "README.md")], 3),
        row("u2", Role::User, vec![Content::Text("thanks".into())], 4),
        row("a2", Role::Assistant, vec![Content::Text("Done.".into())], 5),
    ];
    let session = session(rows);
    rehydrate(app.path(), &session).await.unwrap();

    let (version, steps) = steps_of(app.path(), ID).await;
    assert_eq!(version, 1);
    let kinds: Vec<_> = steps.iter().map(|s| s.r#type).collect();
    assert_eq!(kinds, [
        pb::USER_INPUT,
        pb::PLANNER_RESPONSE,
        pb::GENERIC,
        pb::GENERIC,
        pb::USER_INPUT,
        pb::PLANNER_RESPONSE
    ]);
    let response = steps[1].planner_response.as_ref().unwrap();
    assert_eq!(response.thinking, "ls it");
    let ids: Vec<_> = response.tool_calls.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["c1", "c2"]);
    let answered = |n: usize| {
        let step = &steps[n];
        let call = step.metadata.as_ref().unwrap().tool_call.as_ref().unwrap().id.clone();
        let output = step.generic.as_ref().unwrap().result.as_ref().unwrap().result.clone();
        (call, output)
    };
    assert_eq!(answered(2), ("c1".to_owned(), "README.md".to_owned()));
    assert_eq!(answered(3), ("c2".to_owned(), NO_RESULT.to_owned()));
    assert_eq!(steps[2].generic.as_ref().unwrap().args["CommandLine"], "ls");
    for (n, step) in steps.iter().enumerate() {
        let info = step.metadata.as_ref().unwrap().source_trajectory_step_info.as_ref().unwrap();
        assert_eq!((info.step_index, info.cascade_id.as_str()), (u32::try_from(n).unwrap(), ID));
    }
}

/// The reader yields the rows written, under their own ids, and agy's first step goes on from
/// the last step written.
#[rstest]
#[tokio::test]
async fn agys_next_step_goes_on_from_the_rows_written() {
    let app = tempfile::tempdir().unwrap();
    let rows = vec![
        row("u1", Role::User, vec![Content::Text("hi".into())], 1),
        row("a1", Role::Assistant, vec![Content::Text("hello".into())], 2),
    ];
    let session = session(rows);
    let read = written(app.path(), &session).await;
    let ids: Vec<_> =
        read.iter().filter(|m| m.title().is_none()).map(|m| m.id().unwrap().to_string()).collect();
    assert_eq!(ids, ["u1", "a1"]);

    let brain = app.path().join("brain");
    let path = crate::harnesstools::antigravity::session::transcript_path(&brain, ID);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let next = json!({"step_index": 2, "source": "USER_EXPLICIT", "type": "USER_INPUT",
        "status": "DONE", "created_at": "2026-11-20T05:38:48Z",
        "content": "<USER_REQUEST>\nmore\n</USER_REQUEST>"});
    std::fs::write(&path, format!("{next}\n")).unwrap();
    let pool = BlockingPool::new(NonZeroUsize::MIN);
    let read: Vec<_> = AntigravitySession::open(SessionId::from(ID.to_owned()), path, pool)
        .read()
        .try_collect()
        .await
        .unwrap();
    let new = read.iter().find(|m| m.id().unwrap().as_ref().starts_with("2-")).unwrap();
    assert_eq!(new.parent_id().map(|id| id.to_string()).as_deref(), Some("a1"));
}

/// A fork names the conversation it was made from, as agy's `/fork` does.
#[rstest]
#[tokio::test]
async fn a_fork_names_its_original() {
    let app = tempfile::tempdir().unwrap();
    let mut session = session(vec![row("u1", Role::User, vec![Content::Text("hi".into())], 1)]);
    session.fork_of = Some(ForkOf {
        id: "c5efc5c4-6406-4ebd-9d32-2f4e90314063".to_owned(),
        atuin_id: None,
        path: None,
    });
    let read = written(app.path(), &session).await;
    assert_eq!(
        read[0].parent_session().map(|id| id.to_string()).as_deref(),
        Some("c5efc5c4-6406-4ebd-9d32-2f4e90314063")
    );
}

/// A conversation already here is never written over.
#[rstest]
#[tokio::test]
async fn an_existing_conversation_is_left_alone() {
    let app = tempfile::tempdir().unwrap();
    let session = session(vec![row("u1", Role::User, vec![Content::Text("hi".into())], 1)]);
    rehydrate(app.path(), &session).await.unwrap();
    let again = rehydrate(app.path(), &session).await.unwrap_err();
    assert!(matches!(again, RehydrateError::AlreadyExists(_)), "{again}");
}

/// An orphaned sidecar with no conversation database beside it does not block restore.
#[rstest]
#[tokio::test]
async fn a_stale_sidecar_without_a_database_does_not_block_restore() {
    let app = tempfile::tempdir().unwrap();
    let stale = app.path().join("brain").join(ID).join(SIDECAR);
    std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
    std::fs::write(&stale, b"{}").unwrap();

    let session = session(vec![row("u1", Role::User, vec![Content::Text("hi".into())], 1)]);
    rehydrate(app.path(), &session).await.unwrap();
}

/// A workspace path with spaces or non-ASCII characters is percent-encoded as a `file://` URI.
#[rstest]
#[tokio::test]
async fn workspace_uri_percent_encodes_spaces_and_unicode() {
    let app = tempfile::tempdir().unwrap();
    let workspace = app.path().join("work sp").joined("\u{e9}");
    let mut session = session(vec![row("u1", Role::User, vec![Content::Text("hi".into())], 1)]);
    session.cwd.clone_from(&workspace);
    rehydrate(app.path(), &session).await.unwrap();

    let db = app.path().join("conversations").join(format!("{ID}.db"));
    let opts = SqliteConnectOptions::new().filename(&db).read_only(true);
    let mut conn = SqliteConnection::connect_with(&opts).await.unwrap();
    let (blob,): (Vec<u8>,) =
        crate::db::query_as("SELECT data FROM trajectory_metadata_blob WHERE id = 'main'")
            .fetch_one(&mut conn)
            .await
            .unwrap();
    conn.close().await.unwrap();
    let meta = pb::TrajectoryMetadata::decode(blob.as_slice()).unwrap();
    let expected = url::Url::from_file_path(&workspace).unwrap().to_string();
    assert!(expected.ends_with("/work%20sp/%C3%A9"));
    assert_eq!(meta.workspace_uris, [expected]);
}

/// A system message between a tool call and its result leaves the call open for its result.
#[rstest]
#[tokio::test]
async fn a_system_message_between_call_and_result_keeps_the_result() {
    let app = tempfile::tempdir().unwrap();
    let rows = vec![
        row("u1", Role::User, vec![Content::Text("list".into())], 1),
        row("a1", Role::Assistant, vec![call("c1")], 2),
        row("s1", Role::System, vec![Content::Text("reminder".into())], 3),
        row("t1", Role::Tool, vec![answer("c1", "README.md")], 4),
    ];
    rehydrate(app.path(), &session(rows)).await.unwrap();

    let (_, steps) = steps_of(app.path(), ID).await;
    let kinds: Vec<_> = steps.iter().map(|s| s.r#type).collect();
    assert_eq!(kinds, [pb::USER_INPUT, pb::PLANNER_RESPONSE, pb::SYSTEM_MESSAGE, pb::GENERIC]);
    let output = steps[3].generic.as_ref().unwrap().result.as_ref().unwrap().result.as_str();
    assert_eq!(output, "README.md");
}

/// Concurrent restores of the same conversation keep the winner's database and sidecar intact.
#[rstest]
#[tokio::test]
async fn concurrent_restores_keep_the_winners_sidecar() {
    let app = tempfile::tempdir().unwrap();
    let session = session(vec![row("u1", Role::User, vec![Content::Text("hi".into())], 1)]);
    let (a, b) = tokio::join!(rehydrate(app.path(), &session), rehydrate(app.path(), &session));
    assert!(
        (a.is_ok() && matches!(b, Err(RehydrateError::AlreadyExists(_))))
            || (b.is_ok() && matches!(a, Err(RehydrateError::AlreadyExists(_)))),
        "expected one Ok and one AlreadyExists, got {a:?} and {b:?}"
    );
    let sidecar = Sidecar::read(&app.path().join("brain").join(ID));
    assert!(sidecar.is_some(), "winning sidecar must survive losing restore cleanup");
}

/// A continuation's session-level git branch is preserved in the sidecar and exposed on readback.
#[rstest]
#[tokio::test]
async fn session_git_branch_is_preserved_in_sidecar() {
    let app = tempfile::tempdir().unwrap();
    let mut session = session(vec![row("u1", Role::User, vec![Content::Text("hi".into())], 1)]);
    session.git_branch = Some("feat/branch-meta".to_owned());

    let read = written(app.path(), &session).await;
    assert_eq!(read[0].git_branch().as_deref(), Some("feat/branch-meta"));
}

/// Failed tool results are written with `pb::ERROR` status in the database.
#[rstest]
#[tokio::test]
async fn failed_tool_result_preserves_error_status() {
    let app = tempfile::tempdir().unwrap();
    let err_answer = |id: &str, output: &str| {
        Content::ToolResult(ToolResult {
            call: ToolCallId::from(id.to_owned()),
            output: json!(output),
            error: true,
        })
    };
    let rows = vec![
        row("u1", Role::User, vec![Content::Text("run commands".into())], 1),
        row("a1", Role::Assistant, vec![call("c1"), call("c2")], 2),
        row("t1", Role::Tool, vec![err_answer("c1", "Command exited with code 7.")], 3),
        row("t2", Role::Tool, vec![answer("c2", "Command exited with code 0.")], 4),
        row("a2", Role::Assistant, vec![Content::Text("waiting".into())], 5),
        row("t3", Role::Tool, vec![err_answer("c2", "background failure")], 6),
    ];
    rehydrate(app.path(), &session(rows)).await.unwrap();

    let (_, steps) = steps_of(app.path(), ID).await;
    assert_eq!(steps[2].status, pb::ERROR);
    assert_eq!(steps[3].status, pb::DONE);
    assert_eq!(steps[5].status, pb::ERROR);

    let db = app.path().join("conversations").joined(format!("{ID}.db"));
    let opts = SqliteConnectOptions::new().filename(&db).read_only(true);
    let mut conn = SqliteConnection::connect_with(&opts).await.unwrap();
    let statuses: Vec<(i32,)> = crate::db::query_as("SELECT status FROM steps ORDER BY idx")
        .fetch_all(&mut conn)
        .await
        .unwrap();
    let (mode,): (String,) =
        crate::db::query_as("PRAGMA journal_mode").fetch_one(&mut conn).await.unwrap();
    conn.close().await.unwrap();

    assert_eq!(statuses.into_iter().map(|(s,)| s).collect::<Vec<_>>(), [
        pb::DONE,
        pb::DONE,
        pb::ERROR,
        pb::DONE,
        pb::DONE,
        pb::ERROR
    ]);
    assert_eq!(mode, "delete");
    assert!(!app.path().join("conversations").joined(format!("{ID}.db-wal")).exists());
    assert!(!app.path().join("conversations").joined(format!("{ID}.db-shm")).exists());
}
