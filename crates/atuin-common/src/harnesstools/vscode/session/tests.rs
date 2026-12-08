use std::num::NonZeroUsize;

use futures::TryStreamExt;
use proptest::prelude::*;
use rstest::{fixture, rstest};
use serde_json::{Value, json};

use super::*;

const SESSION: &str = "0484e47e-253d-41b4-a948-ff95f9bcb676";
const WORKSPACE: &str = "05e8d74d9c978c907f1314fcd4e6a385";

fn pool() -> BlockingPool {
    BlockingPool::new(NonZeroUsize::MIN)
}

/// A user data directory, with a workspace whose window has `/work/project` open.
#[fixture]
fn user() -> tempfile::TempDir {
    let user = tempfile::tempdir().unwrap();
    let workspace = user.path().join(WORKSPACE_STORAGE).joined(WORKSPACE);
    std::fs::create_dir_all(workspace.join(CHAT_SESSIONS)).unwrap();
    let folder = url::Url::from_directory_path(project()).unwrap();
    std::fs::write(
        workspace.join(WORKSPACE_FILE),
        json!({ "folder": folder.as_str() }).to_string(),
    )
    .unwrap();
    user
}

fn project() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\work\project")
    } else {
        PathBuf::from("/work/project")
    }
}

fn chat_path(user: &Path, extension: &str) -> PathBuf {
    user.join(WORKSPACE_STORAGE)
        .joined(WORKSPACE)
        .joined(CHAT_SESSIONS)
        .joined(format!("{SESSION}.{extension}"))
}

fn session_json(requests: &[Value]) -> Value {
    json!({
        "version": 3,
        "sessionId": SESSION,
        "creationDate": 1_768_422_000_000_i64,
        "lastMessageDate": 1_768_422_100_000_i64,
        "customTitle": "Fix the build",
        "requests": requests,
    })
}

fn write_chat(user: &Path, requests: &[Value]) -> PathBuf {
    let path = chat_path(user, "json");
    std::fs::write(&path, session_json(requests).to_string()).unwrap();
    path
}

async fn read_all(path: PathBuf) -> Vec<VscodeMessage> {
    VscodeSession::open(path, pool()).unwrap().read().try_collect().await.unwrap()
}

/// A request in agent mode, as VS Code 1.10x and Copilot Chat record one: the model thought,
/// ran a command that failed, read a file, and answered.
fn agent_request(id: &str, prompt: &str) -> Value {
    json!({
        "requestId": id,
        "timestamp": 1_768_422_039_000_i64,
        "modelId": "copilot/gpt-5-mini",
        "message": { "text": prompt, "parts": [] },
        "response": [{ "value": "shown text", "supportHtml": false }],
        "result": {
            "timings": { "firstProgress": 500, "totalElapsed": 4000 },
            "metadata": {
                "toolCallRounds": [
                    {
                        "id": "round-1",
                        "response": "Building first.",
                        "thinking": { "id": "t1", "text": "Try cargo build." },
                        "toolCalls": [
                            { "id": "call_a", "name": "run_in_terminal", "arguments": "{\"command\":\"cargo build\",\"explanation\":\"Build\",\"isBackground\":false}" },
                            { "id": "call_b", "name": "create_file", "arguments": "{\"filePath\":\"/work/project/notes.md\",\"content\":\"hi\\n\"}" },
                        ],
                        "toolInputRetry": 0,
                    },
                    { "id": "round-2", "response": "The build fails.", "toolCalls": [], "toolInputRetry": 0 },
                ],
                "toolCallResults": {
                    "call_a": { "$mid": 20, "content": [{ "$mid": 21, "value": "error[E0425]\n\nCommand exited with code 101" }] },
                    "call_b": { "$mid": 20, "content": [{ "$mid": 21, "value": { "node": {
                        "type": 1,
                        "children": [
                            { "type": 2, "text": "Created " },
                            { "type": 2, "text": "notes.md" },
                            { "type": 2, "text": "Done", "lineBreakBefore": true },
                        ],
                    } } }] },
                },
            },
        },
    })
}

/// A request from before the model's record of its calls was kept: only what VS Code showed.
fn shown_request() -> Value {
    json!({
        "message": { "text": "What does main do?", "parts": [] },
        "response": [
            { "kind": "thinking", "value": "Look at main." },
            { "value": "It calls ", "supportHtml": false },
            { "kind": "inlineReference", "inlineReference": { "path": "/work/project/src/run.rs", "scheme": "file" } },
            { "value": " and exits.", "supportHtml": false },
            { "kind": "toolInvocationSerialized", "toolCallId": "ui-1", "toolId": "run_in_terminal",
              "toolSpecificData": { "kind": "terminal", "commandLine": { "original": "cargo run" } } },
            { "kind": "undoStop", "id": "u1" },
        ],
        "result": { "timings": { "totalElapsed": 10 }, "metadata": {} },
    })
}

fn summary(rows: &[VscodeMessage]) -> Vec<(String, Role, Vec<Content>, Option<StopReason>)> {
    rows.iter()
        .filter(|row| row.title().is_none())
        .map(|row| (row.id.clone(), row.role(), row.content(), row.stop_reason()))
        .collect()
}

#[rstest]
#[tokio::test]
async fn an_agent_request_reads_as_the_model_made_its_calls(user: tempfile::TempDir) {
    let path = write_chat(user.path(), &[agent_request("request_1", "Fix the build")]);
    let rows = read_all(path).await;

    let result = |call: &str, output: &str, error: bool| {
        Content::ToolResult(ToolResult {
            call: ToolCallId::from(call.to_owned()),
            output: Value::String(output.to_owned()),
            error,
        })
    };
    let call = |id: &str, name: &str, input: Value| {
        Content::ToolUse(ToolUse {
            id: ToolCallId::from(id.to_owned()),
            name: name.to_owned(),
            input,
        })
    };
    assert_eq!(summary(&rows), vec![
        ("request_1".into(), Role::User, vec![Content::Text("Fix the build".into())], None),
        (
            "request_1:round-1:thinking".into(),
            Role::Assistant,
            vec![Content::Reasoning("Try cargo build.".into())],
            None
        ),
        (
            "request_1:round-1".into(),
            Role::Assistant,
            vec![
                Content::Text("Building first.".into()),
                call(
                    "call_a",
                    "run_in_terminal",
                    json!({"command": "cargo build", "explanation": "Build", "isBackground": false})
                ),
                call(
                    "call_b",
                    "create_file",
                    json!({"filePath": "/work/project/notes.md", "content": "hi\n"})
                ),
            ],
            Some(StopReason::ToolUse)
        ),
        (
            "request_1:call_a".into(),
            Role::Tool,
            vec![result("call_a", "error[E0425]\n\nCommand exited with code 101", true)],
            None
        ),
        (
            "request_1:call_b".into(),
            Role::Tool,
            vec![
                result("call_b", "Created notes.md\nDone", false),
                Content::Patch(Patch {
                    call: ToolCallId::from("call_b".to_owned()),
                    files: vec![FilePatch::added("/work/project/notes.md".into(), "hi\n")],
                }),
            ],
            None
        ),
        (
            "request_1:round-2".into(),
            Role::Assistant,
            vec![Content::Text("The build fails.".into())],
            Some(StopReason::EndTurn)
        ),
    ]);

    // The title comes first, so capture stamps the rows after it with it.
    assert_eq!(rows[0].title(), Some(TitleChange::new(TitleSource::Generated, "Fix the build")));
    assert_eq!(rows.iter().filter_map(Message::title).count(), 1);
    let rows = &rows[1..];
    let asked = Timestamp::from_millisecond(1_768_422_039_000).unwrap();
    assert_eq!(rows[0].timestamp(), Some(asked));
    assert_eq!(rows[1].timestamp(), Some(asked + SignedDuration::from_secs(4)));
    assert_eq!(rows[0].model(), None);
    assert_eq!(rows[2].model().as_deref(), Some("gpt-5-mini"));
    assert_eq!(rows[2].provider().as_deref(), Some("copilot"));
    assert!(rows.iter().all(|row| row.cwd() == Some(project())));
    // Each row goes on from the one before it.
    assert_eq!(rows[0].parent_id(), None);
    for pair in rows.windows(2) {
        assert_eq!(pair[1].parent_id(), pair[0].id());
    }
}

#[rstest]
#[tokio::test]
async fn an_older_request_reads_as_vs_code_showed_it(user: tempfile::TempDir) {
    let path = write_chat(user.path(), &[shown_request()]);
    let rows = read_all(path).await;
    let key = request_key(&shown_request(), 1);

    assert_eq!(summary(&rows), vec![
        (key.clone(), Role::User, vec![Content::Text("What does main do?".into())], None),
        (
            format!("{key}:thinking"),
            Role::Assistant,
            vec![Content::Reasoning("Look at main.".into())],
            None
        ),
        (
            format!("{key}:response"),
            Role::Assistant,
            vec![
                Content::Text("It calls `run.rs` and exits.".into()),
                Content::ToolUse(ToolUse {
                    id: ToolCallId::from("ui-1".to_owned()),
                    name: "run_in_terminal".into(),
                    input: json!({"command": "cargo run"}),
                }),
            ],
            Some(StopReason::EndTurn)
        ),
    ]);
    // A request that doesn't say when it was made was made as the session was created.
    let prompt = rows.iter().find(|row| row.role() == Role::User).unwrap();
    assert_eq!(prompt.timestamp(), Timestamp::from_millisecond(1_768_422_000_000).ok());
}

#[rstest]
#[case::cancelled(json!({"isCanceled": true, "result": {"errorDetails": {"message": "Canceled", "code": "canceled"}}}), StopReason::Aborted, None)]
#[case::failed(json!({"result": {"errorDetails": {"message": "Rate limited", "code": "rate_limited"}}}), StopReason::Error, Some("Rate limited"))]
#[tokio::test]
async fn an_answer_that_did_not_finish_says_why(
    user: tempfile::TempDir,
    #[case] outcome: Value,
    #[case] stop: StopReason,
    #[case] error: Option<&str>,
) {
    let mut request = json!({
        "requestId": "request_1",
        "message": { "text": "Go", "parts": [] },
        "response": [{ "value": "Partly", "supportHtml": false }],
    });
    request.as_object_mut().unwrap().extend(outcome.as_object().unwrap().clone());
    let rows = read_all(write_chat(user.path(), &[request])).await;

    let last = summary(&rows).pop().unwrap();
    let mut content = vec![Content::Text("Partly".into())];
    content.extend(error.map(|error| Content::Error(error.into())));
    assert_eq!(last, ("request_1:response".into(), Role::Assistant, content, Some(stop)));
}

/// A request is read once it's done: the last one only once it has its result.
#[rstest]
#[tokio::test]
async fn a_request_still_running_is_left_for_later(user: tempfile::TempDir) {
    let mut running = agent_request("request_2", "And now?");
    running.as_object_mut().unwrap().remove("result");
    let path = write_chat(user.path(), &[agent_request("request_1", "Fix the build"), running]);

    let rows = read_all(path.clone()).await;
    assert!(rows.iter().all(|row| !row.id.starts_with("request_2")));

    let first = agent_request("request_1", "Fix the build");
    let unfinished =
        json!({ "requestId": "request_3", "message": { "text": "Wait" }, "response": [] });
    write_chat(user.path(), &[first, agent_request("request_2", "And now?"), unfinished]);
    let rows = read_all(path).await;
    assert!(rows.iter().any(|row| row.id == "request_2"));
    assert!(rows.iter().all(|row| row.id != "request_3"));
}

/// A `.jsonl` chat is the session its log describes, its last line left until VS Code ends it.
#[rstest]
#[tokio::test]
async fn a_jsonl_chat_replays_its_log(user: tempfile::TempDir) {
    let mut request = agent_request("request_1", "Fix the build");
    let result = request.as_object_mut().unwrap().remove("result").unwrap();
    let lines = [
        json!({ "kind": 0, "v": session_json(&[]) }),
        json!({ "kind": 2, "k": ["requests"], "v": [request] }),
        json!({ "kind": 1, "k": ["requests", 0, "result"], "v": result }),
        json!({ "kind": 2, "k": ["requests", 0, "response"], "v": [{ "value": "more" }], "i": 0 }),
        json!({ "kind": 1, "k": ["customTitle"], "v": "Renamed" }),
    ];
    let mut log: String = lines.iter().map(|line| format!("{line}\n")).collect();
    log.push_str(r#"{"kind":1,"k":["customTitle"],"v":"Half"#);
    let path = chat_path(user.path(), "jsonl");
    std::fs::write(&path, log).unwrap();

    let rows = read_all(path).await;
    assert_eq!(rows.iter().filter(|row| row.title().is_none()).count(), 6);
    let titles: Vec<_> = rows.iter().filter_map(Message::title).collect();
    assert_eq!(titles, [TitleChange::new(TitleSource::Generated, "Renamed")]);
}

#[rstest]
fn a_log_sets_appends_cuts_and_deletes() {
    let mut session = Value::Null;
    let change = |value: Value| serde_json::from_value::<Change>(value).unwrap();
    apply(&mut session, change(json!({ "kind": 0, "v": { "a": [1, 2, 3], "b": { "c": 1 } } })));
    apply(&mut session, change(json!({ "kind": 2, "k": ["a"], "v": [9], "i": 1 })));
    apply(&mut session, change(json!({ "kind": 1, "k": ["b", "d"], "v": 2 })));
    apply(&mut session, change(json!({ "kind": 1, "k": ["a", 2], "v": 7 })));
    apply(&mut session, change(json!({ "kind": 2, "k": ["e"], "v": [1] })));
    apply(&mut session, change(json!({ "kind": 3, "k": ["b", "c"] })));
    apply(&mut session, change(json!({ "kind": 1, "k": ["missing", "x"], "v": 1 })));
    apply(&mut session, change(json!({ "kind": 9, "k": ["a"] })));
    assert_eq!(session, json!({ "a": [1, 9, 7], "b": { "d": 2 }, "e": [1] }));
}

proptest! {
    /// A log that pushes requests one at a time and sets each one's result replays to the session
    /// that holds them all.
    #[test]
    fn a_log_of_pushes_replays_to_the_whole_session(prompts in prop::collection::vec("[a-z ]{0,8}", 0..6)) {
        let requests: Vec<Value> = prompts.iter().enumerate().map(|(n, prompt)| {
            json!({ "requestId": format!("r{n}"), "message": { "text": prompt }, "result": { "n": n } })
        }).collect();
        let mut log = format!("{}\n", json!({ "kind": 0, "v": session_json(&[]) }));
        for (n, request) in requests.iter().enumerate() {
            let mut pushed = request.clone();
            let result = pushed.as_object_mut().unwrap().remove("result").unwrap();
            log += &format!("{}\n", json!({ "kind": 2, "k": ["requests"], "v": [pushed] }));
            log += &format!("{}\n", json!({ "kind": 1, "k": ["requests", n, "result"], "v": result }));
        }
        prop_assert_eq!(replay(log.as_bytes()), session_json(&requests));
    }
}

/// A read from a checkpoint goes on past the request it names, and starts over once that request
/// is gone.
#[rstest]
#[tokio::test]
async fn a_read_goes_on_from_its_checkpoint(user: tempfile::TempDir) {
    let first = agent_request("request_1", "One");
    let path = write_chat(user.path(), &[first.clone(), agent_request("request_2", "Two")]);
    let session = VscodeSession::open(path.clone(), pool()).unwrap();
    let all: Vec<_> = session.clone().messages_from(None).try_collect().await.unwrap();
    let after_first = all.iter().find(|(_, row)| row.id == "request_1:round-2").unwrap().0;

    let rest: Vec<_> =
        session.clone().messages_from(Some(after_first)).try_collect().await.unwrap();
    let first_row = rest.iter().find(|(_, row)| row.title().is_none()).unwrap();
    assert_eq!(first_row.1.id, "request_2");
    assert_eq!(first_row.1.parent_id(), Some(MessageId::from("request_1:round-2".to_owned())));
    assert!(rest.iter().all(|(at, _)| at.generation == 0));

    // The user edited the first request and sent it again.
    write_chat(user.path(), &[agent_request("request_9", "One, again")]);
    let over: Vec<_> = session.messages_from(Some(after_first)).try_collect().await.unwrap();
    // The read starts over with the title, as capture forgets it when the session starts over.
    assert!(over[0].1.title().is_some());
    assert_eq!(over[1].1.id, "request_9");
    assert!(over.iter().all(|(at, _)| at.generation == 1));
}

/// A title that the chat is renamed back to while no one reads it is a new row after the read
/// goes on. The same file read again gives the same title row.
#[rstest]
#[tokio::test]
async fn a_title_renamed_back_is_a_new_row(user: tempfile::TempDir) {
    let titled = |title: &str, secs: u64| {
        let mut session = session_json(&[agent_request("request_1", "One")]);
        session["customTitle"] = json!(title);
        let path = chat_path(user.path(), "json");
        std::fs::write(&path, session.to_string()).unwrap();
        let written = SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(written).unwrap();
        path
    };
    let title_ids = |rows: &[(Checkpoint, VscodeMessage)]| -> Vec<String> {
        rows.iter()
            .filter(|(_, row)| row.title().is_some())
            .map(|(_, row)| row.id.clone())
            .collect()
    };

    let session = VscodeSession::open(titled("A", 1_000), pool()).unwrap();
    let first: Vec<_> = session.clone().messages_from(None).try_collect().await.unwrap();
    let again: Vec<_> = session.clone().messages_from(None).try_collect().await.unwrap();
    assert_eq!(title_ids(&first), title_ids(&again));
    let resume = first.last().unwrap().0;

    titled("B", 2_000);
    let renamed: Vec<_> = session.clone().messages_from(Some(resume)).try_collect().await.unwrap();
    titled("A", 3_000);
    let back: Vec<_> = session.messages_from(Some(resume)).try_collect().await.unwrap();

    let ids = [title_ids(&first), title_ids(&renamed), title_ids(&back)].concat();
    assert_eq!(ids.len(), 3);
    assert!(ids[0] != ids[1] && ids[1] != ids[2] && ids[0] != ids[2], "{ids:?}");
}

#[rstest]
#[tokio::test]
async fn sessions_are_found_in_both_stores(user: tempfile::TempDir) {
    write_chat(user.path(), &[shown_request()]);
    let empty = empty_window_dir(user.path());
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::write(
        empty.join("a04ce664-ae20-490e-91c0-692dcddbccb6.json"),
        session_json(&[]).to_string(),
    )
    .unwrap();
    std::fs::write(empty.join("notes.txt"), "").unwrap();
    std::fs::write(user.path().join(WORKSPACE_STORAGE).joined("stray.json"), "{}").unwrap();

    let sessions = VscodeSessions::builder().root(user.path()).pool(pool()).build();
    let mut found: Vec<_> = Sessions::existing(&sessions)
        .unwrap()
        .map_ok(|session| (session.id().to_string(), session.context.cwd.clone()))
        .try_collect()
        .await
        .unwrap();
    found.sort();
    assert_eq!(found, [
        (SESSION.to_owned(), Some(project())),
        ("a04ce664-ae20-490e-91c0-692dcddbccb6".to_owned(), None),
    ]);
    assert!(sessions.last_active().is_some());
}

#[rstest]
fn locate_prefers_the_log(user: tempfile::TempDir) {
    assert_eq!(locate(user.path(), SESSION), None);
    let json = write_chat(user.path(), &[]);
    assert_eq!(locate(user.path(), SESSION), Some(json));
    let jsonl = chat_path(user.path(), "jsonl");
    std::fs::write(&jsonl, "").unwrap();
    assert_eq!(locate(user.path(), SESSION), Some(jsonl));
    assert_eq!(locate(user.path(), "../escape"), None);
}

#[rstest]
fn missing_stores_are_not_found() {
    let user = tempfile::tempdir().unwrap();
    let sessions = VscodeSessions::builder().root(user.path()).pool(pool()).build();
    assert!(matches!(sessions.listener(), Err(RuntimeError::NotFound(_))));
}

#[rstest]
#[case::folder(json!({ "folder": "file:///work/my%20project" }), Some("/work/my project"))]
#[case::workspace(json!({ "workspace": "file:///work/all.code-workspace" }), Some("/work"))]
#[case::remote(json!({ "folder": "vscode-remote://ssh-remote%2Bbox/home/me" }), None)]
#[case::none(json!({}), None)]
#[cfg_attr(windows, ignore = "Unix paths")]
fn a_workspace_names_its_folder(#[case] workspace: Value, #[case] want: Option<&str>) {
    assert_eq!(workspace_folder(&workspace), want.map(PathBuf::from));
}

/// A store that VS Code makes after the listener starts is watched once it appears.
#[rstest]
#[tokio::test]
async fn the_listener_watches_a_store_made_later(user: tempfile::TempDir) {
    let listener = VscodeListener {
        root: user.path().to_owned(),
        pool: pool(),
        store_poll: Duration::from_millis(50),
    };
    let mut watched = Box::pin(listener.watch());
    let empty = empty_window_dir(user.path());
    assert!(!empty.exists());

    // The stream is lazy: polling it starts the listener, which finds only the workspace store.
    let started = tokio::time::timeout(Duration::from_millis(200), watched.next()).await;
    assert!(started.is_err(), "no chat yet");
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::write(empty.join(format!("{SESSION}.json")), session_json(&[]).to_string()).unwrap();

    let found = tokio::time::timeout(Duration::from_secs(15), watched.next())
        .await
        .expect("the new store's chat")
        .unwrap()
        .unwrap();
    assert_eq!(found.id().as_ref(), SESSION);
    assert!(found.path.parent().is_some_and(|dir| dir.ends_with("emptyWindowChatSessions")));
}

#[rstest]
#[case::created("The following files were successfully edited:\n/work/notes.md", false)]
#[case::linted(
    "The edit to /work/a.sh was applied successfully.\nThe edit resulted in the following lint \
     errors:\nerror: x already exists",
    false
)]
#[case::exists("File already exists. You must use an edit tool to modify it.", true)]
#[case::thrown("ERROR while calling tool: invalid path", true)]
#[case::empty("", false)]
fn a_write_fails_by_its_first_line(#[case] output: &str, #[case] failed: bool) {
    assert_eq!(write_failed(output), failed);
}

/// A request too old to have an id is keyed by its position and by what was asked.
#[rstest]
fn a_request_without_an_id_is_keyed_by_what_was_asked() {
    let first = shown_request();
    let mut edited = first.clone();
    edited["message"]["text"] = json!("What does run do?");

    assert!(request_key(&first, 1).starts_with("request-1-"));
    assert_eq!(request_key(&first, 1), request_key(&shown_request(), 1));
    assert_ne!(request_key(&first, 1), request_key(&edited, 1));
    assert_ne!(request_key(&first, 1), request_key(&first, 2));
}

#[rstest]
#[tokio::test]
async fn a_failed_write_has_no_patch(user: tempfile::TempDir) {
    let mut request = agent_request("request_1", "Fix the build");
    request["result"]["metadata"]["toolCallResults"]["call_b"] = json!({
        "content": [{ "value": "ERROR while calling tool: File already exists." }],
    });
    let rows = read_all(write_chat(user.path(), &[request])).await;

    let written = rows.iter().find(|row| row.id.ends_with(":call_b")).unwrap();
    assert_eq!(written.content(), vec![Content::ToolResult(ToolResult {
        call: ToolCallId::from("call_b".to_owned()),
        output: Value::String("ERROR while calling tool: File already exists.".to_owned()),
        error: true,
    })]);
}

#[rstest]
#[case::ok("done\n\nCommand exited with code 0", false)]
#[case::failed("boom\n\nCommand exited with code 2", true)]
#[case::skipped(
    "The user chose to skip the tool call, they want to proceed without running it",
    true
)]
#[case::plain("output", false)]
fn a_command_fails_by_its_exit_code(#[case] output: &str, #[case] failed: bool) {
    assert_eq!(command_failed(output), failed);
}

#[rstest]
#[case::workspace(&["ws", CHAT_SESSIONS, "id.json"], Store::Workspace, true)]
#[case::workspace_log(&["ws", CHAT_SESSIONS, "id.jsonl"], Store::Workspace, true)]
#[case::other_dir(&["ws", "chatEditingSessions", "id.json"], Store::Workspace, false)]
#[case::other_file(&["ws", CHAT_SESSIONS, "id.txt"], Store::Workspace, false)]
#[case::empty_window(&["id.json"], Store::EmptyWindow, true)]
#[case::nested(&["x", "id.json"], Store::EmptyWindow, false)]
fn a_store_holds_its_chat_files(#[case] parts: &[&str], #[case] store: Store, #[case] holds: bool) {
    let root = Path::new("/root");
    let path = parts.iter().fold(root.to_path_buf(), |path, part| path.joined(part));
    assert_eq!(store.holds(root, &path), holds);
}

/// A session that doesn't say when it last changed is titled as of its creation, so capture never
/// holds the title back for want of a time.
#[rstest]
#[tokio::test]
async fn a_title_without_a_time_takes_the_sessions_creation(user: tempfile::TempDir) {
    let mut session = session_json(&[agent_request("request_1", "Fix the build")]);
    session.as_object_mut().unwrap().remove("lastMessageDate");
    let path = chat_path(user.path(), "json");
    std::fs::write(&path, session.to_string()).unwrap();

    let rows = read_all(path).await;
    assert!(rows[0].title().is_some());
    assert_eq!(rows[0].timestamp(), Timestamp::from_millisecond(1_768_422_000_000).ok());
}

/// A title waits for the first request that's done, so a chat with nothing to read yet makes no
/// thread.
#[rstest]
#[tokio::test]
async fn a_title_waits_for_a_request(user: tempfile::TempDir) {
    let mut running = agent_request("request_1", "One");
    running.as_object_mut().unwrap().remove("result");
    assert!(read_all(write_chat(user.path(), &[running])).await.is_empty());
}

/// When both `.json` and `.jsonl` exist for the same session, `existing` reads only the `.jsonl`
/// log.
#[rstest]
#[tokio::test]
async fn existing_prefers_the_log_when_both_files_exist(user: tempfile::TempDir) {
    write_chat(user.path(), &[shown_request()]);
    let jsonl = chat_path(user.path(), "jsonl");
    std::fs::write(
        &jsonl,
        format!("{}\n", json!({ "kind": 0, "v": session_json(&[agent_request("r1", "One")]) })),
    )
    .unwrap();

    let sessions = VscodeSessions::builder().root(user.path()).pool(pool()).build();
    let found: Vec<_> = Sessions::existing(&sessions).unwrap().try_collect().await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id().as_ref(), SESSION);
    assert_eq!(found[0].path, jsonl);
}

/// When both `.json` and `.jsonl` exist for the same session at startup, the listener yields only
/// the `.jsonl` log so the older `.json` file never aborts the active log watcher.
#[rstest]
#[tokio::test]
async fn the_listener_ignores_json_when_a_log_exists_beside_it(user: tempfile::TempDir) {
    write_chat(user.path(), &[shown_request()]);
    let jsonl = chat_path(user.path(), "jsonl");
    std::fs::write(
        &jsonl,
        format!("{}\n", json!({ "kind": 0, "v": session_json(&[agent_request("r1", "One")]) })),
    )
    .unwrap();

    let listener = VscodeListener {
        root: user.path().to_owned(),
        pool: pool(),
        store_poll: Duration::from_millis(50),
    };
    let mut watched = Box::pin(listener.watch());
    let first = tokio::time::timeout(Duration::from_secs(15), watched.next())
        .await
        .expect("the log session")
        .unwrap()
        .unwrap();
    assert_eq!(first.id().as_ref(), SESSION);
    assert!(first.path.extension().is_some_and(|ext| ext == "jsonl"), "{:?}", first.path);

    let extra = tokio::time::timeout(Duration::from_millis(300), watched.next()).await;
    assert!(extra.is_err(), "unexpected duplicate session for .json");
}
