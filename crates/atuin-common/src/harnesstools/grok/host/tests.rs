use std::num::NonZeroUsize;
use std::path::Path;

use futures::TryStreamExt as _;
use rstest::{fixture, rstest};
use serde_json::{Value, json};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions as _, Connection as _};

use super::store::tests::blob_id;
use super::store::{Root, hex};
use super::*;
use crate::harnesstools::grok::session::{GrokSession, SUMMARY_FILE, TRANSCRIPT_FILE};
use crate::harnesstools::session::{Session as _, StopReason};
use crate::sync::BlockingPool;

const SID: &str = "01a25241-7a73-7a53-a315-b6d1331afcb8";
const STARTED_MS: i64 = 1_796_000_000_000;

struct Dirs {
    _dir: tempfile::TempDir,
    transcripts: PathBuf,
    host: PathBuf,
}

#[fixture]
fn dirs() -> Dirs {
    let dir = tempfile::tempdir().unwrap();
    let (transcripts, host) = (dir.path().join("sessions"), dir.path().join("agent-host/sessions"));
    std::fs::create_dir_all(&transcripts).unwrap();
    std::fs::create_dir_all(&host).unwrap();
    Dirs {
        _dir: dir,
        transcripts,
        host,
    }
}

fn prompt(text: &str) -> Value {
    json!({"role": "user", "content": [{"type": "text", "text": format!("<user_query>\n{text}\n</user_query>")}]})
}

fn said(text: &str) -> Value {
    json!({"role": "assistant", "content": [{"type": "text", "text": text}]})
}

fn calls(id: &str, name: &str, input: &Value) -> Value {
    json!({"role": "assistant", "content": [{"type": "tool-call", "toolCallId": id, "toolName": name, "args": input}]})
}

fn result(id: &str, name: &str, text: &str, digest: &Value) -> Value {
    json!({
        "role": "tool",
        "content": [{"type": "tool-result", "toolCallId": id, "toolName": name, "result": text}],
        "providerOptions": {"cursor": {"highLevelToolCallResult": {"outputDigest": digest}}},
    })
}

/// A store holding `messages` (or holding them now, when it held others), as Grok Build's agent
/// host writes one; `origin` is what the
/// manifest says it came from.
async fn write_store(host: &Path, messages: &[Value], origin: &str) -> PathBuf {
    let dir = host.join(SID);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(STORE);
    let mut conn = SqliteConnectOptions::new()
        .filename(&path)
        .create_if_missing(true)
        .connect()
        .await
        .unwrap();
    for table in ["cursorDiskKV", "ItemTable"] {
        crate::db::query(sqlx::AssertSqlSafe(format!(
            "CREATE TABLE IF NOT EXISTS {table} (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)"
        )))
        .execute(&mut conn)
        .await
        .unwrap();
    }
    let mut put = async |key: String, value: Vec<u8>, table: &str| {
        crate::db::query(sqlx::AssertSqlSafe(format!("INSERT INTO {table} VALUES (?, ?)")))
            .bind(key)
            .bind(value)
            .execute(&mut conn)
            .await
            .unwrap();
    };
    let mut ids = Vec::new();
    for message in messages {
        let blob = message.to_string().into_bytes();
        let id = blob_id(&blob);
        put(format!("agentKv:blob:{}", hex(&id)), blob, "cursorDiskKV").await;
        ids.push(id);
    }
    let root = if messages.is_empty() {
        Vec::new()
    } else {
        Root::encode(&ids, Some(Path::new("/w")))
    };
    let root_id = blob_id(&root);
    put(format!("agentKv:blob:{}", hex(&root_id)), root, "cursorDiskKV").await;
    let manifest = json!({"sessionId": SID, "origin": origin, "createdAtMs": STARTED_MS, "latestRootBlobIdHex": hex(&root_id)});
    put("agentHost:sessionManifest".to_owned(), manifest.to_string().into_bytes(), "ItemTable")
        .await;
    put(
        "agentHost:turnModel".to_owned(),
        json!({"modelId": "grok-4.7"}).to_string().into_bytes(),
        "ItemTable",
    )
    .await;
    conn.close().await.unwrap();
    path
}

async fn read_all(dirs: &Dirs) -> Vec<GrokRecord> {
    let pool = BlockingPool::new(NonZeroUsize::MIN);
    GrokSession::open_hosted(SessionId::from(SID.to_owned()), &dirs.transcripts, &dirs.host, pool)
        .unwrap()
        .read()
        .try_collect()
        .await
        .unwrap()
}

fn texts(records: &[GrokRecord]) -> Vec<String> {
    records
        .iter()
        .flat_map(Message::content)
        .filter_map(|c| match c {
            Content::Text(t) => Some(t),
            Content::ToolUse(u) => Some(format!("call {}", u.id)),
            Content::ToolResult(r) => Some(format!("result {}", r.call)),
            _ => None,
        })
        .collect()
}

#[rstest]
#[tokio::test]
async fn a_native_session_reads_its_messages_diffs_and_turn_usage(dirs: Dirs) {
    let diff = "--- a/w/a.txt\n+++ b/w/a.txt\n@@ -1,2 +1,2 @@\n one\n-two\n+three";
    write_store(
        &dirs.host,
        &[
            prompt("edit a.txt"),
            calls(
                "c1",
                "StrReplace",
                &json!({"path": "/w/a.txt", "old_string": "two", "new_string": "three"}),
            ),
            result(
                "c1",
                "StrReplace",
                "updated",
                &json!({"success": {"path": "/w/a.txt", "diffString": diff}}),
            ),
            said("done"),
        ],
        "native",
    )
    .await;
    let ended = Timestamp::from_millisecond(STARTED_MS + 5_000).unwrap();
    std::fs::write(
        dirs.host.join(SID).join(USAGE),
        json!({"turns": [{"turnId": "t1", "endedAt": ended.to_string(), "inputTokens": 100, "cachedReadTokens": 60, "outputTokens": 9}]})
            .to_string(),
    )
    .unwrap();

    let records = read_all(&dirs).await;
    assert_eq!(texts(&records), ["edit a.txt", "call c1", "result c1", "done"]);
    assert_eq!(records[0].cwd().as_deref(), Some(Path::new("/w")));
    assert_eq!(records[1].follows(), None);
    assert_eq!(records[2].follows(), records[1].id(), "a resumed read links on");
    let patch = records.iter().flat_map(Message::content).find_map(|c| match c {
        Content::Patch(p) => Some(p),
        _ => None,
    });
    assert_eq!(patch.unwrap().files[0].hunks[0].lines, [" one", "-two", "+three"]);
    let reply = records.last().unwrap();
    assert_eq!(reply.stop_reason(), Some(StopReason::EndTurn));
    let usage = reply.usage().unwrap();
    assert_eq!((usage.input, usage.cache_read, usage.output), (Some(40), Some(60), Some(9)));
    assert_eq!(reply.turn_id().as_deref(), Some("t1"));
}

#[rstest]
#[tokio::test]
async fn a_session_left_before_its_first_prompt_reads_nothing(dirs: Dirs) {
    write_store(&dirs.host, &[], "native").await;
    assert!(read_all(&dirs).await.is_empty());
}

/// Resuming a Grok Build 1.0 session copies it into the agent host's store: what the transcript
/// holds is read from it once, and only what follows the copy from the store.
#[rstest]
#[tokio::test]
async fn a_migrated_session_reads_its_transcript_then_only_what_followed(dirs: Dirs) {
    let sdir = dirs.transcripts.join("%2Fw").joined(SID);
    std::fs::create_dir_all(&sdir).unwrap();
    std::fs::write(sdir.join(SUMMARY_FILE), json!({"info": {"id": SID, "cwd": "/w"}}).to_string())
        .unwrap();
    let lines = [
        json!({"type": "system", "content": "You are Grok."}),
        json!({"type": "user", "content": [{"type": "text", "text": "<user_query>\nfirst\n</user_query>"}], "prompt_index": 0}),
        json!({"type": "assistant", "content": "", "tool_calls": [
            {"id": "a", "name": "read_file", "arguments": "{\"target_file\":\"x\"}"},
            {"id": "b", "name": "read_file", "arguments": "{\"target_file\":\"y\"}"},
        ]}),
        json!({"type": "tool_result", "tool_call_id": "a", "content": "x"}),
        json!({"type": "tool_result", "tool_call_id": "b", "content": "y"}),
        json!({"type": "assistant", "content": "one"}),
    ];
    std::fs::write(
        sdir.join(TRANSCRIPT_FILE),
        lines.iter().map(|l| format!("{l}\n")).collect::<String>(),
    )
    .unwrap();
    // The copy folds the calls' results into one message, in another order.
    let folded = json!({"role": "tool", "content": [
        {"type": "tool-result", "toolCallId": "b", "toolName": "Read", "result": "y"},
        {"type": "tool-result", "toolCallId": "a", "toolName": "Read", "result": "x"},
    ]});
    let both = json!({"role": "assistant", "content": [
        {"type": "tool-call", "toolCallId": "a", "toolName": "Read", "args": {"path": "x"}},
        {"type": "tool-call", "toolCallId": "b", "toolName": "Read", "args": {"path": "y"}},
    ]});
    write_store(
        &dirs.host,
        &[
            json!({"role": "system", "content": "rewritten"}),
            prompt("first"),
            both,
            folded,
            said("one"),
            prompt("second"),
            said("two"),
        ],
        "migrated-from-renderer-cas",
    )
    .await;

    let texts = texts(&read_all(&dirs).await);
    assert_eq!(texts, [
        "first", "call a", "call b", "result a", "result b", "one", "second", "two"
    ]);
}

/// A compaction replaces the list with a summary and the prompts it keeps: the summary and the
/// prompt after it go on from the reply the read before ended on.
#[rstest]
#[tokio::test]
async fn a_compacted_session_goes_on_from_where_the_read_before_ended(dirs: Dirs) {
    let (first, reply, kept) = (prompt("first"), said("one"), prompt("second"));
    let second = said("two");
    let path = write_store(
        &dirs.host,
        &[json!({"role": "system", "content": "s"}), first, reply, kept.clone(), second.clone()],
        "native",
    )
    .await;
    let (tx, rx) = watch::channel(None);
    let host = HostStore {
        path,
        changes: Some(rx),
    };
    let start = Start::Fresh {
        safe: Checkpoint::new(0, b""),
    };
    let mut stream = Box::pin(
        read(SessionId::from(SID.to_owned()), host, start, None, 0).map(|item| item.unwrap().1),
    );
    let mut before = Vec::new();
    while before.len() < 6 {
        before.push(stream.next().await.unwrap());
    }
    let ended = before.last().unwrap().id();
    assert_eq!(
        ended.as_ref().map(AsRef::as_ref),
        Some(store::hex(&blob_id(second.to_string().as_bytes())).as_str())
    );

    let summary =
        json!({"role": "user", "content": "[Previous conversation summary]: we said one and two"});
    write_store(
        &dirs.host,
        &[json!({"role": "system", "content": "s"}), summary, kept, prompt("third"), said("three")],
        "native",
    )
    .await;
    tx.send(Some(SystemTime::now())).unwrap();
    let mut after = Vec::new();
    while !after.iter().any(|r: &GrokRecord| texts(std::slice::from_ref(r)) == ["three"]) {
        after.push(stream.next().await.unwrap());
    }
    let find = |pred: &dyn Fn(&GrokRecord) -> bool| after.iter().find(|r| pred(r)).unwrap();
    let summarised = find(
        &|r| matches!(r.content().first(), Some(Content::Summary(s)) if s == "we said one and two"),
    );
    assert_eq!(summarised.follows(), ended);
    let third = find(&|r| texts(std::slice::from_ref(r)) == ["third"]);
    assert_eq!(third.follows(), summarised.id(), "the repeated prompt is passed over");
}

/// Grok Build's agent host names a subagent only under its parent, in its daemon's records.
#[rstest]
#[tokio::test]
async fn a_subagent_names_the_session_that_spawned_it(dirs: Dirs) {
    write_store(&dirs.host, &[prompt("run it"), said("ran")], "host-native").await;
    let mut conn = SqliteConnectOptions::new()
        .filename(dirs.host.parent().unwrap().join(DAEMON_DATA))
        .create_if_missing(true)
        .connect()
        .await
        .unwrap();
    crate::db::query("CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)")
        .execute(&mut conn)
        .await
        .unwrap();
    let parent = "5b501cb0-f700-4697-a9d0-1f48a16fd16f";
    crate::db::query("INSERT INTO ItemTable VALUES (?, ?)")
        .bind(format!("agentHostDaemon:subagentChild:{parent}:call-1-0"))
        .bind(format!("\"{SID}\""))
        .execute(&mut conn)
        .await
        .unwrap();
    conn.close().await.unwrap();

    let records = read_all(&dirs).await;
    assert_eq!(records[0].parent_session(), Some(SessionId::from(parent.to_owned())));
    assert_eq!(records[0].parent_kind(), Some(ParentKind::Subagent));
}
