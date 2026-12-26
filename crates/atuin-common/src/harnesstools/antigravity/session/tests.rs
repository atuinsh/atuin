use std::num::NonZeroUsize;

use futures::TryStreamExt as _;
use rstest::{fixture, rstest};
use serde_json::json;

use super::*;
use crate::env::MockEnv;
use crate::harnesstools::Harness as _;
use crate::harnesstools::sync::{Liveness, SessionSync as _};

const ID: &str = "c5efc5c4-6406-4ebd-9d32-2f4e90314063";

fn pool() -> BlockingPool {
    BlockingPool::new(NonZeroUsize::MIN)
}

fn prompt(step: u64, text: &str) -> Value {
    json!({"step_index": step, "source": "USER_EXPLICIT", "type": "USER_INPUT", "status": "DONE",
        "created_at": "2026-11-20T04:35:43Z",
        "content": format!("<USER_REQUEST>\n{text}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-11-20T04:35:43Z.\n</ADDITIONAL_METADATA>")})
}

fn reply(step: u64, text: &str, calls: &Value) -> Value {
    json!({"step_index": step, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
        "created_at": "2026-11-20T04:35:44Z", "model": "gemini-3.8-flash-high",
        "input_tokens": 2113, "cache_read_tokens": 8890, "output_tokens": 446,
        "thinking": "Reading the file first.", "content": text, "tool_calls": calls})
}

fn output(step: u64, text: &str) -> Value {
    json!({"step_index": step, "source": "MODEL", "type": "GENERIC", "status": "DONE",
        "created_at": "2026-11-20T04:35:50Z",
        "content": format!("Created At: 2026-11-20T04:35:50Z\nCompleted At: 2026-11-20T04:35:50Z\n{text}")})
}

/// A conversation in `brain/` under a temporary app data directory, with `lines` as its
/// transcript.
fn conversation(lines: &[Value]) -> (tempfile::TempDir, PathBuf) {
    let app = tempfile::tempdir().unwrap();
    let path = write_transcript(app.path(), ID, lines);
    (app, path)
}

fn write_transcript(app: &Path, id: &str, lines: &[Value]) -> PathBuf {
    let path = transcript_path(&app.join("brain"), id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, jsonl(lines)).unwrap();
    path
}

fn jsonl(lines: &[Value]) -> String {
    lines.iter().map(|line| format!("{line}\n")).collect()
}

async fn read(path: &Path) -> Vec<AntigravityMessage> {
    AntigravitySession::open(SessionId::from(ID.to_owned()), path.to_path_buf(), pool())
        .read()
        .try_collect()
        .await
        .unwrap()
}

fn id(row: &AntigravityMessage) -> String {
    row.id().unwrap().to_string()
}

fn parent(row: &AntigravityMessage) -> Option<String> {
    row.parent_id().map(|id| id.to_string())
}

#[rstest]
#[tokio::test]
async fn a_turn_reads_as_a_prompt_a_reply_with_its_calls_and_their_outputs() {
    let calls = json!([
        {"name": "run_command", "args": {"CommandLine": "ls"}},
        {"name": "read_file", "args": {"Path": "/w/README.md"}},
    ]);
    let (_app, path) = conversation(&[
        prompt(0, "list and read"),
        reply(1, "", &calls),
        output(2, "Command exited with code 0.\n\nCommand output:\nREADME.md\r\n"),
        output(3, "1: hello"),
        reply(4, "Done.", &json!([])),
    ]);

    let rows = read(&path).await;

    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0].role(), Role::User);
    assert_eq!(rows[0].content(), [Content::Text("list and read".into())]);
    let call = |n: usize| ToolCallId::from(format!("{}:{n}", id(&rows[1])));
    assert_eq!(rows[1].content(), [
        Content::Reasoning("Reading the file first.".into()),
        Content::ToolUse(ToolUse {
            id: call(0),
            name: "run_command".into(),
            input: json!({"CommandLine": "ls"}),
        }),
        Content::ToolUse(ToolUse {
            id: call(1),
            name: "read_file".into(),
            input: json!({"Path": "/w/README.md"}),
        }),
    ]);
    assert_eq!(
        rows[1].usage(),
        Some(Usage {
            input: Some(2113),
            output: Some(446),
            cache_read: Some(8890),
            cache_write: None,
            reasoning: None,
        })
    );
    assert_eq!(rows[1].turn_id(), Some(id(&rows[1])));
    assert_eq!(rows[1].stop_reason(), Some(StopReason::ToolUse));
    assert_eq!(rows[2].content(), [Content::ToolResult(ToolResult {
        call: call(0),
        output: json!("Command exited with code 0.\n\nCommand output:\nREADME.md\r\n"),
        error: false,
    })]);
    assert_eq!(rows[3].content(), [Content::ToolResult(ToolResult {
        call: call(1),
        output: json!("1: hello"),
        error: false,
    })]);
    assert_eq!(rows[4].stop_reason(), Some(StopReason::EndTurn));
    for pair in rows.windows(2) {
        assert_eq!(parent(&pair[1]), Some(id(&pair[0])));
    }
}

/// `/rewind` appends the new turn under the step indexes of the one it dropped: the dropped turn
/// is a dead branch, and the new one goes on from where they part.
#[rstest]
#[tokio::test]
async fn a_rewound_turn_is_a_branch_beside_the_one_that_replaced_it() {
    let (_app, path) = conversation(&[
        prompt(0, "first"),
        reply(1, "one", &json!([])),
        prompt(2, "banana"),
        reply(3, "banana", &json!([])),
        prompt(2, "cherry"),
        reply(3, "cherry", &json!([])),
    ]);

    let rows = read(&path).await;

    let ids: Vec<_> = rows.iter().map(id).collect();
    assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), 6);
    assert_eq!(parent(&rows[2]), Some(ids[1].clone()));
    assert_eq!(parent(&rows[4]), Some(ids[1].clone()));
    assert_eq!(parent(&rows[5]), Some(ids[4].clone()));
}

/// A read resumed from a checkpoint yields only the rows after it, still linked to those before.
#[rstest]
#[tokio::test]
async fn a_read_resumed_from_a_checkpoint_keeps_its_links() {
    let lines = [prompt(0, "first"), reply(1, "one", &json!([{"name": "ls", "args": {}}]))];
    let (_app, path) = conversation(&lines);
    let session = || AntigravitySession::open(SessionId::from(ID.to_owned()), path.clone(), pool());
    let first: Vec<_> = session().messages_from(None).try_collect().await.unwrap();
    let (at, call_row) = first.last().cloned().unwrap();

    let more = [output(2, "a.txt"), reply(3, "two", &json!([]))];
    std::fs::write(&path, jsonl(&lines) + &jsonl(&more)).unwrap();
    let rest: Vec<_> = session().messages_from(Some(at)).try_collect().await.unwrap();

    assert_eq!(rest.len(), 2);
    assert_eq!(parent(&rest[0].1), Some(id(&call_row)));
    let call = ToolCallId::from(format!("{}:0", id(&call_row)));
    assert!(matches!(&rest[0].1.content()[..], [Content::ToolResult(r)] if r.call == call));
}

/// A line still being written is left for the next read.
#[rstest]
#[tokio::test]
async fn a_partial_line_is_not_read() {
    let (_app, path) = conversation(&[prompt(0, "first")]);
    let partial = reply(1, "one", &json!([])).to_string();
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.extend_from_slice(&partial.as_bytes()[..20]);
    std::fs::write(&path, bytes).unwrap();

    assert_eq!(read(&path).await.len(), 1);
}

#[rstest]
#[case::metadata(
    "<USER_REQUEST>\nhi\n</USER_REQUEST>\n<ADDITIONAL_METADATA>x</ADDITIONAL_METADATA>",
    "hi"
)]
#[case::bare("just text", "just text")]
fn a_prompt_is_what_the_user_asked(#[case] content: &str, #[case] expected: &str) {
    assert_eq!(request(content), expected);
}

/// The title, workspace and subagent parent come from `conversation_summaries.db`.
#[rstest]
#[tokio::test]
async fn a_subagent_names_its_parent_and_the_conversation_its_title() {
    let (app, path) = conversation(&[prompt(0, "first")]);
    let workspace = app.path().join("project");
    let workspaces =
        serde_json::to_string(&[url::Url::from_file_path(&workspace).unwrap().as_str()]).unwrap();
    write_summary(app.path(), SummaryRow {
        title: "Edit File",
        workspaces: &workspaces,
        parent: "parent-1",
        raw_summary: None,
    })
    .await;

    let rows = read(&path).await;

    assert_eq!(rows[0].cwd(), Some(workspace));
    assert_eq!(rows[0].parent_session(), Some(SessionId::from("parent-1".to_owned())));
    assert_eq!(rows[0].parent_kind(), Some(ParentKind::Subagent));
    let title = rows.last().unwrap().title().unwrap();
    assert_eq!(title.text.as_deref(), Some("Edit File"));
}

/// A conversation's row in `conversation_summaries.db`.
struct SummaryRow<'a> {
    title: &'a str,
    workspaces: &'a str,
    parent: &'a str,
    raw_summary: Option<Vec<u8>>,
}

/// Write conversation `ID`'s row into `conversation_summaries.db` under the app data directory
/// `app`.
async fn write_summary(app: &Path, row: SummaryRow<'_>) {
    let db = app.join("conversation_summaries.db");
    let opts = SqliteConnectOptions::new().filename(&db).create_if_missing(true);
    let mut conn = SqliteConnection::connect_with(&opts).await.unwrap();
    crate::db::query::<Sqlite>(
        "CREATE TABLE conversation_summaries (conversation_id text, title text, workspace_uris \
         text, parent_conversation_id text, raw_summary blob)",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    crate::db::query::<Sqlite>("INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5)")
        .bind(ID)
        .bind(row.title)
        .bind(row.workspaces)
        .bind(row.parent)
        .bind(row.raw_summary)
        .execute(&mut conn)
        .await
        .unwrap();
    conn.close().await.unwrap();
}

/// Field `tag` of a protobuf message, holding `bytes`.
fn pb_field(tag: u32, bytes: &[u8]) -> Vec<u8> {
    let mut field = Vec::new();
    prost::encoding::encode_key(tag, prost::encoding::WireType::LengthDelimited, &mut field);
    prost::encoding::encode_varint(u64::try_from(bytes.len()).unwrap(), &mut field);
    field.extend_from_slice(bytes);
    field
}

/// A `raw_summary` shaped like agy's: field 17 is the trajectory metadata, whose field 6 names the
/// root conversation and whose field 12 holds the call that started a subagent. Other fields come
/// before and between the ones read.
fn raw_summary(root: &str, spawner: Option<&str>) -> Vec<u8> {
    let mut trajectory = [
        pb_field(4, &pb_field(1, b"self")),
        pb_field(6, root.as_bytes()),
        b"\xc8\x01\x02".to_vec(),
    ]
    .concat();
    if let Some(spawner) = spawner {
        let invocation = [
            pb_field(1, spawner.as_bytes()),
            b"\x10\x1b".to_vec(),
            pb_field(3, &[pb_field(1, b"call_1"), pb_field(2, b"run_workflow")].concat()),
            pb_field(4, b"Batch 1"),
        ]
        .concat();
        trajectory.extend(pb_field(12, &[pb_field(1, &invocation), b"\x18\x01".to_vec()].concat()));
    }
    [pb_field(1, b"id"), b"\x10\x05".to_vec(), pb_field(17, &trajectory)].concat()
}

/// A subagent that a `run_workflow` script started leaves `parent_conversation_id` empty, and its
/// `raw_summary` names the conversation that made the call. The root conversation that the summary
/// also names is the parent only for a subagent one level down. A fork's own reference outranks a
/// spawn in its summary, which may be the spawn of the conversation that it was forked from.
#[rstest]
#[case::subagent("parent-1", Some("parent-1"), None, Some(("parent-1", ParentKind::Subagent)))]
#[case::nested_subagent("root-1", Some("parent-1"), None, Some(("parent-1", ParentKind::Subagent)))]
#[case::top_level(ID, None, None, None)]
#[case::spawned_by_itself(ID, Some(ID), None, None)]
#[case::fork_of_a_subagent(
    "parent-1",
    Some("parent-1"),
    Some("original-1"),
    Some(("original-1", ParentKind::Fork))
)]
#[tokio::test]
async fn a_workflow_subagent_names_its_parent_in_the_raw_summary(
    #[case] root: &str,
    #[case] spawner: Option<&str>,
    #[case] forked_from: Option<&str>,
    #[case] expected: Option<(&str, ParentKind)>,
) {
    let (app, path) = conversation(&[prompt(0, "first")]);
    write_summary(app.path(), SummaryRow {
        title: "Batch 1",
        workspaces: "[]",
        parent: "",
        raw_summary: Some(raw_summary(root, spawner)),
    })
    .await;
    if let Some(original) = forked_from {
        let db = app.path().join("conversations").joined(format!("{ID}.db"));
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let opts = SqliteConnectOptions::new().filename(&db).create_if_missing(true);
        let mut conn = SqliteConnection::connect_with(&opts).await.unwrap();
        crate::db::query::<Sqlite>("CREATE TABLE parent_references (idx integer, data blob)")
            .execute(&mut conn)
            .await
            .unwrap();
        crate::db::query::<Sqlite>("INSERT INTO parent_references VALUES (0, ?1)")
            .bind(pb_field(6, original.as_bytes()))
            .execute(&mut conn)
            .await
            .unwrap();
        conn.close().await.unwrap();
    }

    let rows = read(&path).await;

    let parent = rows[0].parent_session().zip(rows[0].parent_kind());
    let expected = expected.map(|(id, kind)| (SessionId::from(id.to_owned()), kind));
    assert_eq!(parent, expected);
}

/// A fork's `parent_references` name its own conversation (from a rewind) and, last, the one it
/// was forked from, in field 6. These are agy's own bytes.
#[rstest]
fn a_parent_reference_names_its_conversation() {
    let own = "0A2435363333616564352D393066332D346563302D616130382D306465623836653438386539100A1804\
               200F2802322463356566633563342D363430362D346562642D396433322D326634653930333134303633";
    let bytes: Vec<u8> = (0..own.len())
        .step_by(2)
        .map(|n| u8::from_str_radix(&own[n..n + 2], 16).unwrap())
        .collect();
    assert_eq!(referenced_conversation(&bytes).as_deref(), Some(ID));
}

#[rstest]
fn only_transcripts_and_sidecars_are_sessions() {
    let root = Path::new("/brain");
    let path = transcript_path(root, ID);
    assert_eq!(session_of(root, &path), Some(SessionId::from(ID.to_owned())));
    let sidecar = root.join(ID).join(SIDECAR);
    assert_eq!(session_of(root, &sidecar), Some(SessionId::from(ID.to_owned())));
    let compact = path.with_file_name("transcript.jsonl");
    assert_eq!(session_of(root, &compact), None);
    assert_eq!(
        session_of(
            root,
            &root.join(ID).join(".system_generated/logs/chunks/transcript_full/00000000.jsonl")
        ),
        None
    );
}

/// A saved fork or continuation with only `atuin.json` (no transcript yet) is discovered by `scan`.
#[rstest]
fn scan_discovers_sidecar_only_conversations() {
    let app = tempfile::tempdir().unwrap();
    let brain = app.path().join("brain");
    let dir = brain.join(ID);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(SIDECAR), b"{}").unwrap();

    let found: Vec<_> = scan(&brain, &pool()).into_iter().map(|s| s.unwrap().id()).collect();
    assert_eq!(found, [SessionId::from(ID.to_owned())]);
}

#[fixture]
fn home() -> (tempfile::TempDir, MockEnv) {
    let dir = tempfile::tempdir().unwrap();
    let env = MockEnv::install();
    env.set("HOME", dir.path());
    (dir, env)
}

#[rstest]
#[case::cli("antigravity-cli")]
#[case::desktop("antigravity")]
#[tokio::test]
async fn either_app_alone_has_sessions(home: (tempfile::TempDir, MockEnv), #[case] name: &str) {
    let app = home.0.path().join(".gemini").joined(name);
    let sessions = Antigravity.sessions(pool());
    assert!(matches!(sessions.listener(), Err(RuntimeError::NotFound(_))));
    assert!(matches!(sessions.existing(), Err(RuntimeError::NotFound(_))));
    let path = write_transcript(&app, ID, &[prompt(0, "hello")]);
    let found: Vec<_> = sessions.existing().unwrap().try_collect().await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].path, path);
    assert_eq!(sessions.last_active(), Some(std::fs::metadata(&path).unwrap().modified().unwrap()));
    assert!(sessions.listener().is_ok());
    assert_eq!(Antigravity.locate(ID).await.as_ref(), Some(&path));
    let tip = Antigravity.local_tip(ID).await.unwrap().unwrap();
    assert_eq!(tip.native_path, path);
    assert_eq!(tip.tip_source_id, Some(id(&read(&path).await[0])));

    let lock = app.join("presence").joined(format!("{ID}.lock"));
    std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
    let held = std::fs::File::create(lock).unwrap();
    held.lock().unwrap();
    assert!(matches!(Antigravity.is_live(ID, None).await, Liveness::Live { .. }));
    drop(held);
    assert_eq!(Antigravity.is_live(ID, None).await, Liveness::NotLive);
}

#[rstest]
#[tokio::test]
async fn a_cross_indexed_subagent_uses_its_own_apps_summary(home: (tempfile::TempDir, MockEnv)) {
    let gemini = home.0.path().join(".gemini");
    let cli = gemini.join("antigravity-cli");
    let desktop = gemini.joined("antigravity");
    let cli_path = write_transcript(&cli, "cli", &[prompt(0, "cli")]);
    std::fs::File::options()
        .write(true)
        .open(&cli_path)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH)
        .unwrap();
    let desktop_path = write_transcript(&desktop, ID, &[prompt(0, "desktop")]);
    for (app, title, parent) in [(&cli, "Stale", ""), (&desktop, "Desktop", "parent")] {
        write_summary(app, SummaryRow {
            title,
            workspaces: "[]",
            parent,
            raw_summary: None,
        })
        .await;
    }

    let sessions = Antigravity.sessions(pool());
    let latest = std::fs::metadata(&desktop_path).unwrap().modified().unwrap();
    assert_eq!(sessions.last_active(), Some(latest));
    let found: Vec<_> = sessions.existing().unwrap().try_collect().await.unwrap();
    assert_eq!(found.len(), 2);
    assert!(found.iter().any(|s| s.path == cli_path));
    let subagent = found.iter().find(|s| s.path == desktop_path).unwrap();
    let rows: Vec<_> = subagent.read().try_collect().await.unwrap();
    assert_eq!(rows[0].parent_session(), Some(SessionId::from("parent".to_owned())));
    assert_eq!(rows[0].parent_kind(), Some(ParentKind::Subagent));
    assert_eq!(rows.last().unwrap().title().unwrap().text.as_deref(), Some("Desktop"));
}

#[cfg(unix)]
#[rstest]
#[tokio::test]
async fn linked_app_directories_are_scanned_and_watched_once(home: (tempfile::TempDir, MockEnv)) {
    let gemini = home.0.path().join(".gemini");
    let desktop = gemini.join("antigravity");
    write_transcript(&desktop, ID, &[prompt(0, "shared")]);
    std::os::unix::fs::symlink(&desktop, gemini.joined("antigravity-cli")).unwrap();

    let sessions = Antigravity.sessions(pool());
    let found: Vec<_> = sessions.existing().unwrap().try_collect().await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(sessions.listener().unwrap().roots.len(), 1);
}

/// A background command's completion system message becomes a tool result linked to the original
/// call, so it survives tool-capture sanitization.
#[rstest]
#[tokio::test]
async fn background_task_completion_links_to_original_tool_call() {
    let calls = json!([{"name": "run_command", "args": {"CommandLine": "sleep 5 && echo done"}}]);
    let running = json!({
        "step_index": 2, "source": "MODEL", "type": "GENERIC", "status": "RUNNING",
        "created_at": "2026-11-20T04:36:29Z",
        "content": "Created At: 2026-11-20T04:36:29Z\nTool is running as a background task with task id: c/task-5\n"
    });
    let finished = json!({
        "step_index": 3, "source": "SYSTEM", "type": "SYSTEM_MESSAGE", "status": "DONE",
        "created_at": "2026-11-20T04:36:49Z",
        "content": "<SYSTEM_MESSAGE>\n[Message] sender=c/task-5 content=Task id \"c/task-5\" finished with result:\nCommand exited with code 0.\n\nCommand output:\ndone\n</SYSTEM_MESSAGE>"
    });
    let (_app, path) =
        conversation(&[prompt(0, "run it"), reply(1, "", &calls), running, finished]);

    let rows = read(&path).await;
    let call_id = ToolCallId::from(format!("{}:0", id(&rows[1])));
    // The RUNNING notice must not emit a ToolResult, so unsafe-call withholding stays armed until
    // the real completion arrives.
    assert_eq!(rows[2].role(), Role::System);
    assert!(rows[2].content().iter().all(|c| !matches!(c, Content::ToolResult(_))));
    assert_eq!(rows[3].role(), Role::Tool);
    assert_eq!(rows[3].content(), [Content::ToolResult(ToolResult {
        call: call_id,
        output: json!("Command exited with code 0.\n\nCommand output:\ndone"),
        error: false,
    })]);
}

/// A message from another conversation is that agent's: the task from the conversation that
/// started this one, or any first step, is its prompt, and a subagent's report is the assistant's.
/// A background task's message is no such message.
#[rstest]
#[case::task_from_parent("9334b78e-0e78-4efa-b89a-e5d7836122cb", false, Some(Role::User))]
#[case::report_from_subagent("468c128e-95ea-49f7-826e-35c201b167b5", false, Some(Role::Assistant))]
#[case::task_before_agy_names_the_parent(
    "468c128e-95ea-49f7-826e-35c201b167b5",
    true,
    Some(Role::User)
)]
#[case::background_task("9334b78e-0e78-4efa-b89a-e5d7836122cb/task-2", false, None)]
#[case::agy_itself("system", false, None)]
fn messages_between_agents_are_their_words(
    #[case] sender: &str,
    #[case] first: bool,
    #[case] want: Option<Role>,
) {
    let content = format!(
        "The following is a <SYSTEM_MESSAGE> not actually sent by the \
         user.\n\n<SYSTEM_MESSAGE>\n[Message] timestamp=2026-12-01T22:24:48Z sender={sender} \
         priority=MESSAGE_PRIORITY_HIGH content=Look at </SYSTEM_MESSAGE> in the \
         docs.\n</SYSTEM_MESSAGE>"
    );
    let meta = Meta {
        parent: Some((
            SessionId::from("9334b78e-0e78-4efa-b89a-e5d7836122cb".to_owned()),
            ParentKind::Subagent,
        )),
        ..Meta::default()
    };
    let row = agent_message(&content).map(|(sender, body)| agent_row(sender, body, first, &meta));
    assert_eq!(row.as_ref().map(|(role, _)| role.clone()), want);
    if let Some((_, content)) = row {
        let text = "Look at </SYSTEM_MESSAGE> in the docs.";
        assert_eq!(content, [Content::Text(text.to_owned())]);
    }
}

/// A subagent's report reaches the conversation that started it as a system message, and is kept.
#[rstest]
#[tokio::test]
async fn a_subagents_report_is_a_reply() {
    let report = json!({
        "step_index": 1, "source": "SYSTEM", "type": "SYSTEM_MESSAGE", "status": "DONE",
        "created_at": "2026-11-20T04:36:49Z",
        "content": "<SYSTEM_MESSAGE>\n[Message] timestamp=2026-11-20T04:36:49Z sender=468c128e-95ea-49f7-826e-35c201b167b5 priority=MESSAGE_PRIORITY_HIGH content=Found 3 files.\n</SYSTEM_MESSAGE>"
    });
    let (_app, path) = conversation(&[prompt(0, "explore"), report]);

    let rows = read(&path).await;
    assert_eq!(rows[1].role(), Role::Assistant);
    assert_eq!(rows[1].content(), [Content::Text("Found 3 files.".to_owned())]);
}

/// A native fork whose transcript starts after step 0 reads its inherited prefix from
/// `conversations/<id>.db` and chains the first transcript line onto it.
#[rstest]
#[tokio::test]
async fn native_fork_reads_inherited_steps_from_database() {
    use crate::harnesstools::rehydrate::{RehydrateMessage, RehydrateSession};

    let app = tempfile::tempdir().unwrap();
    let base = RehydrateSession {
        id: ID.to_owned(),
        title: None,
        cwd: app.path().to_path_buf(),
        original_cwd: None,
        git_branch: None,
        model: None,
        started_at: Timestamp::from_second(1_795_149_000).unwrap(),
        messages: vec![
            RehydrateMessage {
                source_id: "u0".into(),
                parent_source_id: None,
                timestamp: Timestamp::from_second(1_795_149_001).unwrap(),
                role: Role::User,
                content: vec![Content::Text("inherited prompt".into())],
                model: None,
                provider: None,
                usage: None,
                stop_reason: None,
                turn_id: None,
                cwd: None,
                git_branch: None,
            },
            RehydrateMessage {
                source_id: "a1".into(),
                parent_source_id: Some("u0".into()),
                timestamp: Timestamp::from_second(1_795_149_002).unwrap(),
                role: Role::Assistant,
                content: vec![Content::Text("inherited reply".into())],
                model: None,
                provider: None,
                usage: None,
                stop_reason: None,
                turn_id: None,
                cwd: None,
                git_branch: None,
            },
        ],
        fork_of: None,
    };
    super::super::rehydrate::rehydrate(app.path(), &base).await.unwrap();
    // Simulate a native agy `/fork`: database has steps 0..2, no atuin sidecar, transcript starts at 2.
    std::fs::remove_file(app.path().join("brain").join(ID).join(SIDECAR)).unwrap();
    let path = transcript_path(&app.path().join("brain"), ID);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, jsonl(&[prompt(2, "after fork")])).unwrap();

    let rows = read(&path).await;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].content(), [Content::Text("inherited prompt".into())]);
    assert_eq!(rows[1].content(), [Content::Text("inherited reply".into())]);
    assert_eq!(rows[2].content(), [Content::Text("after fork".into())]);
    assert_eq!(parent(&rows[1]), Some(id(&rows[0])));
    assert_eq!(parent(&rows[2]), Some(id(&rows[1])));
}

/// Appending lines reads only the appended tail; rewriting the file triggers a full read.
#[rstest]
fn incremental_read_returns_only_appended_bytes() {
    let (_app, path) = conversation(&[prompt(0, "first")]);
    let initial = std::fs::read(&path).unwrap();
    let line0 = initial.strip_suffix(b"\n").unwrap();
    let cp = Checkpoint::new(initial.len() as u64, line0);

    let extra = jsonl(&[reply(1, "second", &json!([]))]);
    let mut updated = initial.clone();
    updated.extend_from_slice(extra.as_bytes());
    std::fs::write(&path, &updated).unwrap();

    match read_transcript(&path, initial.len() as u64, Some(cp), line0.len()).unwrap() {
        ReadChunk::Appended(tail) => assert_eq!(tail, extra.as_bytes()),
        ReadChunk::Full(_) => panic!("expected incremental Appended read"),
    }

    std::fs::write(&path, jsonl(&[prompt(0, "rewritten")])).unwrap();
    assert!(matches!(
        read_transcript(&path, initial.len() as u64, Some(cp), line0.len()).unwrap(),
        ReadChunk::Full(_)
    ));
}

/// Workspace URIs with percent-encoded spaces or non-ASCII characters decode to the real path.
#[rstest]
#[tokio::test]
async fn percent_encoded_workspace_uri_decodes_to_path() {
    let (app, path) = conversation(&[prompt(0, "first")]);
    let workspace = app.path().join("work sp").joined("\u{e9}");
    let uri = url::Url::from_file_path(&workspace).unwrap();
    assert!(uri.as_str().ends_with("/work%20sp/%C3%A9"));
    let workspaces = serde_json::to_string(&[uri.as_str()]).unwrap();
    write_summary(app.path(), SummaryRow {
        title: "Space",
        workspaces: &workspaces,
        parent: "",
        raw_summary: None,
    })
    .await;

    let rows = read(&path).await;
    assert_eq!(rows[0].cwd(), Some(workspace));
}

/// Resuming from the empty sidecar checkpoint skips the already-yielded sidecar rows and reads
/// agy's new lines without restarting the generation.
#[rstest]
#[tokio::test]
async fn resuming_from_sidecar_checkpoint_skips_sidecar_and_reads_new_lines() {
    let app = tempfile::tempdir().unwrap();
    let brain = app.path().join("brain");
    let dir = brain.join(ID);
    std::fs::create_dir_all(&dir).unwrap();
    let sidecar = Sidecar {
        title: Some("Restored".into()),
        git_branch: None,
        steps: vec!["u1".into()],
        rows: vec![WrittenRow {
            id: "u1".into(),
            parent: None,
            role: Role::User,
            time: Timestamp::from_second(1_795_149_000).unwrap(),
            content: vec![Content::Text("hi".into())],
            model: None,
            stop: None,
            cwd: None,
            git_branch: None,
        }],
    };
    std::fs::write(
        dir.join(super::super::rehydrate::SIDECAR),
        serde_json::to_vec(&sidecar).unwrap(),
    )
    .unwrap();
    let path = transcript_path(&brain, ID);
    let open = || AntigravitySession::open(SessionId::from(ID.to_owned()), path.clone(), pool());

    let first: Vec<_> = open().messages_from(None).try_collect().await.unwrap();
    let at = first.last().unwrap().0;
    assert_eq!(at.at, 0);

    let again: Vec<_> = open().messages_from(Some(at)).try_collect().await.unwrap();
    assert!(again.iter().all(|(_, m)| m.title().is_some()));

    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, jsonl(&[prompt(1, "next")])).unwrap();
    let next: Vec<_> = open().messages_from(Some(at)).try_collect().await.unwrap();
    let rows: Vec<_> = next.iter().filter(|(_, m)| m.title().is_none()).collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0.generation, 0);
    assert_eq!(parent(&rows[0].1), Some("u1".to_owned()));
}

#[rstest]
#[case::zero("Command exited with code 0.\n\nCommand output:\nok\n", false)]
#[case::nonzero("Command exited with code 7.\n\nCommand output:\nAGY_FAIL_E2E\r\n", true)]
#[case::negative("Command exited with code -1.", true)]
#[case::nonzero_only_in_body(
    "Command exited with code 0.\n\nCommand output:\nCommand exited with code 7.\n",
    false
)]
#[case::plain_output("1: hello", false)]
fn command_exit_status_detects_nonzero_codes(#[case] out: &str, #[case] failed: bool) {
    assert_eq!(command_failed(out), failed);
}

/// A shell command that exits with a non-zero code is recorded as a tool error even when agy logs
/// the step status as `DONE`.
#[rstest]
#[tokio::test]
async fn nonzero_command_exit_marks_tool_result_as_error() {
    let calls = json!([
        {"name": "run_command", "args": {"CommandLine": "exit 7"}},
        {"name": "run_command", "args": {"CommandLine": "exit 0"}},
        {"name": "read_file", "args": {"Path": "/tmp/log.txt"}},
        {"name": "run_command", "args": {"CommandLine": "sleep 5 && exit 2"}},
    ]);
    let bg_running = json!({
        "step_index": 5, "source": "MODEL", "type": "GENERIC", "status": "RUNNING",
        "created_at": "2026-11-20T04:36:29Z",
        "content": "Created At: 2026-11-20T04:36:29Z\nTool is running as a background task with task id: c/task-9\n"
    });
    let bg_failed = json!({
        "step_index": 6, "source": "SYSTEM", "type": "SYSTEM_MESSAGE", "status": "DONE",
        "created_at": "2026-11-20T04:36:49Z",
        "content": "<SYSTEM_MESSAGE>\n[Message] sender=c/task-9 content=Task id \"c/task-9\" finished with result:\nCommand exited with code 2.\n\nCommand output:\nboom\n</SYSTEM_MESSAGE>"
    });
    let (_app, path) = conversation(&[
        prompt(0, "run commands"),
        reply(1, "", &calls),
        output(2, "Command exited with code 7.\n\nCommand output:\nAGY_FAIL_E2E\r\n"),
        output(3, "Command exited with code 0.\n\nCommand output:\nok\r\n"),
        output(4, "Command exited with code 7.\n"),
        bg_running,
        bg_failed,
    ]);

    let rows = read(&path).await;
    let call = |n: usize| ToolCallId::from(format!("{}:{n}", id(&rows[1])));
    assert_eq!(rows[2].content(), [Content::ToolResult(ToolResult {
        call: call(0),
        output: json!("Command exited with code 7.\n\nCommand output:\nAGY_FAIL_E2E\r\n"),
        error: true,
    })]);
    assert_eq!(rows[3].content(), [Content::ToolResult(ToolResult {
        call: call(1),
        output: json!("Command exited with code 0.\n\nCommand output:\nok\r\n"),
        error: false,
    })]);
    assert_eq!(rows[4].content(), [Content::ToolResult(ToolResult {
        call: call(2),
        output: json!("Command exited with code 7.\n"),
        error: false,
    })]);
    assert_eq!(rows[6].content(), [Content::ToolResult(ToolResult {
        call: call(3),
        output: json!("Command exited with code 2.\n\nCommand output:\nboom"),
        error: true,
    })]);
}

/// A planner response with no token fields leaves usage and turn id unset.
#[rstest]
#[case::all_absent(json!({}), None)]
#[case::only_output(
    json!({"output_tokens": 5}),
    Some(Usage {
        input: None,
        output: Some(5),
        cache_read: None,
        cache_write: None,
        reasoning: None,
    })
)]
#[tokio::test]
async fn planner_response_without_tokens_has_no_usage(
    #[case] tokens: Value,
    #[case] expected: Option<Usage>,
) {
    let mut step = json!({
        "step_index": 1, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
        "created_at": "2026-11-20T04:35:44Z", "model": "gemini-3.8-flash-high",
        "content": "hello", "tool_calls": []
    });
    if let (Some(dst), Some(src)) = (step.as_object_mut(), tokens.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    let (_app, path) = conversation(&[prompt(0, "hi"), step]);

    let rows = read(&path).await;
    assert_eq!(rows[1].usage(), expected);
    assert_eq!(rows[1].turn_id().is_some(), expected.is_some());
}
