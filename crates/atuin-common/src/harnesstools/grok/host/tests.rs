use std::num::NonZeroUsize;
use std::path::Path;

use futures::TryStreamExt as _;
use rstest::{fixture, rstest};
use serde_json::{Value, json};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions as _, Connection as _};

use super::store::tests::{WORKSPACE, blob_id, turn_blob, with_turns};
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
    write_store_with_turns(host, messages, origin, &[]).await
}

/// [`write_store`], with `turns` (see [`super::store::tests::turn_blob`]) saying when its steps
/// happened.
async fn write_store_with_turns(
    host: &Path,
    messages: &[Value],
    origin: &str,
    turns: &[(Vec<u8>, Vec<Vec<u8>>)],
) -> PathBuf {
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
    let mut turn_ids = Vec::new();
    for (turn, inner) in turns {
        for blob in inner {
            put(format!("agentKv:blob:{}", hex(&blob_id(blob))), blob.clone(), "cursorDiskKV")
                .await;
        }
        turn_ids.push(blob_id(turn));
        put(format!("agentKv:blob:{}", hex(&blob_id(turn))), turn.clone(), "cursorDiskKV").await;
    }
    let root = if messages.is_empty() {
        Vec::new()
    } else {
        with_turns(Root::encode(&ids, Some(Path::new(WORKSPACE))), &turn_ids)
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
        dirs.host.join(SID).joined(USAGE),
        json!({"turns": [{"turnId": "t1", "endedAt": ended.to_string(), "inputTokens": 100, "cachedReadTokens": 60, "outputTokens": 9}]})
            .to_string(),
    )
    .unwrap();

    let records = read_all(&dirs).await;
    assert_eq!(texts(&records), ["edit a.txt", "call c1", "result c1", "done"]);
    assert_eq!(records[0].cwd().as_deref(), Some(Path::new(WORKSPACE)));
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

/// Two turns that say the same thing each keep their own turn's time and usage.
#[rstest]
#[tokio::test]
async fn a_reply_said_in_two_turns_keeps_each_turns_time_and_usage(dirs: Dirs) {
    let asked = |text: &str, request: &str| {
        let mut prompt = prompt(text);
        prompt["providerOptions"] = json!({"cursor": {"requestId": request}});
        prompt
    };
    let ms = |s: i64| u64::try_from(STARTED_MS + s * 1_000).unwrap();
    write_store_with_turns(
        &dirs.host,
        &[asked("one", "r1"), said("Done."), asked("two", "r2"), said("Done.")],
        "native",
        &[
            turn_blob("r1", ms(1), &[("Done.", ms(2))]),
            turn_blob("r2", ms(60), &[("Done.", ms(61))]),
        ],
    )
    .await;
    let turns = [("r1", 3, 10), ("r2", 62, 20)].map(|(id, ended, input)| {
        let ended = Timestamp::from_millisecond(STARTED_MS + ended * 1_000).unwrap();
        json!({"turnId": id, "endedAt": ended.to_string(), "inputTokens": input, "outputTokens": 1})
    });
    std::fs::write(dirs.host.join(SID).joined(USAGE), json!({"turns": turns}).to_string()).unwrap();

    let records = read_all(&dirs).await;
    let replies: Vec<_> = records.iter().filter(|r| r.role() == Role::Assistant).collect();
    let at = |s: i64| Timestamp::from_millisecond(STARTED_MS + s * 1_000).unwrap();
    assert_eq!(replies[0].timestamp(), Some(at(2)));
    assert_eq!(replies[1].timestamp(), Some(at(61)));
    assert_eq!(replies[0].turn_id().as_deref(), Some("r1"));
    assert_eq!(replies[1].turn_id().as_deref(), Some("r2"));
    assert_eq!(replies[1].usage().unwrap().input, Some(20));
}

fn asked(text: &str, request: &str) -> Value {
    let mut prompt = prompt(text);
    prompt["providerOptions"] = json!({"cursor": {"requestId": request}});
    prompt
}

/// A read resumed past a turn gives the next reply its own turn's usage, though the turn before
/// ended a moment before the reply was given.
#[rstest]
#[tokio::test]
async fn a_resumed_read_gives_a_reply_its_own_turns_usage(dirs: Dirs) {
    let ms = |s: i64| u64::try_from(STARTED_MS + s * 1_000).unwrap();
    let first = said("A");
    let path = write_store_with_turns(
        &dirs.host,
        &[asked("one", "r1"), first.clone(), asked("two", "r2"), said("B")],
        "native",
        &[turn_blob("r1", ms(1), &[("A", ms(2))]), turn_blob("r2", ms(5), &[("B", ms(6))])],
    )
    .await;
    let turns = [("r1", 5_500, 10), ("r2", 7_000, 20)].map(|(id, ended, input)| {
        let ended = Timestamp::from_millisecond(STARTED_MS + ended).unwrap();
        json!({"turnId": id, "endedAt": ended.to_string(), "inputTokens": input, "outputTokens": 1})
    });
    std::fs::write(dirs.host.join(SID).joined(USAGE), json!({"turns": turns}).to_string()).unwrap();
    let host = HostStore {
        path,
        changes: None,
    };
    let from = checkpoint(1, &blob_id(first.to_string().as_bytes()));
    let read: Vec<GrokRecord> =
        read(SessionId::from(SID.to_owned()), host, Start::Resume(from), None, 0)
            .map(|item| item.unwrap().1)
            .collect()
            .await;
    let reply = read.iter().find(|r| r.role() == Role::Assistant).unwrap();
    assert_eq!(reply.turn_id().as_deref(), Some("r2"));
    assert_eq!(reply.usage().unwrap().input, Some(20));
}

/// A turn that replaces a rewound one can give a reply blob for blob as the rewound turn did:
/// it is still a message of its own, following its own prompt.
#[rstest]
#[tokio::test]
async fn a_reply_after_a_rewind_is_its_own_though_the_rewound_turn_gave_it_too(dirs: Dirs) {
    let path = write_store(&dirs.host, &[asked("one", "r1"), said("Done.")], "native").await;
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
    let done = |r: &GrokRecord| texts(std::slice::from_ref(r)) == ["Done."];
    let mut before = Vec::new();
    while !before.iter().any(done) {
        before.push(stream.next().await.unwrap());
    }
    write_store(&dirs.host, &[asked("one, again", "r2"), said("Done.")], "native").await;
    tx.send(Some(SystemTime::now())).unwrap();
    let mut after = Vec::new();
    while !after.iter().any(done) {
        let next = tokio::time::timeout(Duration::from_secs(5), stream.next()).await;
        after.push(next.expect("the turn after the rewind is read").unwrap());
    }
    let (old, new) =
        (before.iter().find(|r| done(r)).unwrap(), after.iter().find(|r| done(r)).unwrap());
    assert_ne!(new.id(), old.id());
    let prompt = after.iter().find(|r| r.role() == Role::User).unwrap();
    assert_eq!(new.follows(), prompt.id());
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

/// A session copied mid-turn times the turn's reply after the copy from that turn.
#[rstest]
#[tokio::test]
async fn a_session_migrated_mid_turn_times_the_reply_after_the_copy(dirs: Dirs) {
    let sdir = dirs.transcripts.join("%2Fw").joined(SID);
    std::fs::create_dir_all(&sdir).unwrap();
    std::fs::write(sdir.join(SUMMARY_FILE), json!({"info": {"id": SID, "cwd": "/w"}}).to_string())
        .unwrap();
    let lines = [
        json!({"type": "system", "content": "You are Grok."}),
        json!({"type": "user", "content": [{"type": "text", "text": "<user_query>\nfirst\n</user_query>"}], "prompt_index": 0}),
    ];
    std::fs::write(
        sdir.join(TRANSCRIPT_FILE),
        lines.iter().map(|l| format!("{l}\n")).collect::<String>(),
    )
    .unwrap();
    let mut first = prompt("first");
    first["providerOptions"] = json!({"cursor": {"requestId": "r1"}});
    let ms = |s: i64| u64::try_from(STARTED_MS + s * 1_000).unwrap();
    write_store_with_turns(
        &dirs.host,
        &[json!({"role": "system", "content": "rewritten"}), first, said("one")],
        "migrated-from-renderer-cas",
        &[turn_blob("r1", ms(1), &[("one", ms(2))])],
    )
    .await;

    let records = read_all(&dirs).await;
    let reply = records.iter().find(|r| r.role() == Role::Assistant).unwrap();
    assert_eq!(texts(&records), ["first", "one"]);
    assert_eq!(reply.timestamp(), Timestamp::from_millisecond(STARTED_MS + 2_000).ok());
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

/// A session Grok Build has just copied from its transcript holds nothing new yet. What it goes
/// on follows the transcript's last line, not the message of the copy that holds it, which
/// capture knows only as that line.
#[rstest]
#[tokio::test]
async fn what_follows_a_fresh_copy_follows_the_transcript(dirs: Dirs) {
    let lines = [
        json!({"type": "system", "content": "You are Grok."}),
        json!({"type": "user", "content": [{"type": "text", "text": "<user_query>\nfirst\n</user_query>"}], "prompt_index": 0}),
        json!({"type": "assistant", "content": "one"}),
    ];
    let keys = transcript_keys(
        lines.iter().map(|l| GrokMessage::decode(l.to_string().as_bytes()).unwrap()),
    );
    let copy = [json!({"role": "system", "content": "rewritten"}), prompt("first"), said("one")];
    let path = write_store(&dirs.host, &copy, "migrated-from-renderer-cas").await;
    let (tx, rx) = watch::channel(None);
    let host = HostStore {
        path,
        changes: Some(rx),
    };
    let start = Start::Fresh {
        safe: Checkpoint::new(0, b""),
    };
    let mut stream = Box::pin(
        read(
            SessionId::from(SID.to_owned()),
            host,
            start,
            Some(Copied {
                keys,
                last: Some("the last line".to_owned()),
            }),
            0,
        )
        .map(|item| item.unwrap().1),
    );
    let quiet = tokio::time::timeout(Duration::from_millis(300), stream.next()).await;
    assert!(quiet.is_err(), "the copy was read again: {quiet:?}");

    let more = [copy.as_slice(), &[prompt("second"), said("two")]].concat();
    write_store(&dirs.host, &more, "migrated-from-renderer-cas").await;
    tx.send(Some(SystemTime::now())).unwrap();
    let second = stream.next().await.unwrap();
    assert_eq!(texts(std::slice::from_ref(&second)), ["second"]);
    assert_eq!(second.follows().as_ref().map(AsRef::as_ref), Some("the last line"));
}

/// A read resumed past a message atuin wrote links what follows it to the row it was written
/// from, as the read that took the checkpoint did.
#[rstest]
#[tokio::test]
async fn a_resumed_read_follows_a_written_message_by_its_row(dirs: Dirs) {
    let mut written = said("two");
    written["providerOptions"] = json!({"atuin": {"id": "row-2"}});
    let path =
        write_store(&dirs.host, &[prompt("one"), written.clone(), prompt("three")], "native").await;
    let host = HostStore {
        path,
        changes: None,
    };
    let from = checkpoint(1, &blob_id(written.to_string().as_bytes()));
    let read: Vec<GrokRecord> =
        read(SessionId::from(SID.to_owned()), host, Start::Resume(from), None, 0)
            .map(|item| item.unwrap().1)
            .collect()
            .await;
    assert_eq!(texts(&read), ["three"]);
    assert_eq!(read[0].follows().as_ref().map(AsRef::as_ref), Some("row-2"));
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

/// A home reached through a symlink (`/var` is one on macOS) still finds its sessions.
#[cfg(unix)]
#[rstest]
#[tokio::test]
async fn a_symlinked_home_finds_its_sessions(dirs: Dirs) {
    let link = dirs.host.with_file_name("linked");
    std::os::unix::fs::symlink(&dirs.host, &link).unwrap();
    let mut found = std::pin::pin!(watch(link));
    write_store(&dirs.host, &[prompt("hi")], "native").await;
    let next = tokio::time::timeout(std::time::Duration::from_secs(5), found.next());
    let (id, _) = next.await.expect("a session").unwrap().unwrap();
    assert_eq!(id, SessionId::from(SID.to_owned()));
}

mod writing {
    use super::*;
    use crate::harnesstools::grok::host::store::{self, turn_parts, wire};
    use crate::harnesstools::grok::host::write::{self, WriteError};
    use crate::harnesstools::rehydrate::RehydrateMessage;
    use crate::harnesstools::session::model::{ToolResult, ToolUse};
    use crate::harnesstools::session::{FilePatch, Patch};

    fn row(id: &str, role: Role, at_s: i64, content: Vec<Content>) -> RehydrateMessage {
        RehydrateMessage {
            source_id: id.to_owned(),
            parent_source_id: None,
            timestamp: Timestamp::from_millisecond(STARTED_MS + at_s * 1_000).unwrap(),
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

    fn asked(text: &str, request: &str) -> Value {
        let mut asked = prompt(text);
        asked["providerOptions"] = json!({"cursor": {"requestId": request}});
        asked
    }

    /// The session's root, and its turns: each one's request id and the steps it has.
    async fn root_and_turns(path: &Path) -> (String, Vec<(Option<String>, usize)>) {
        let mut conn = store::connect_read(path).await.unwrap();
        let meta = store::read_meta(&mut conn).await.unwrap();
        let root = store::blob(&mut conn, meta.root.unwrap()).await.unwrap();
        let root = Root::decode(&root).unwrap();
        let blobs = store::blobs(&mut conn, root.turns.iter().copied()).await.unwrap();
        let turns = root
            .turns
            .iter()
            .map(|id| {
                let (_, steps, request) = turn_parts(&blobs[id]).unwrap();
                (request, steps.len())
            })
            .collect();
        (store::hex(&meta.root.unwrap()), turns)
    }

    /// A session of two turns: "one", answered "a", and "two", answered "b".
    async fn two_turns(dirs: &Dirs) -> PathBuf {
        let ms = |s: i64| u64::try_from(STARTED_MS + s * 1_000).unwrap();
        write_store_with_turns(
            &dirs.host,
            &[asked("one", "r1"), said("a"), asked("two", "r2"), said("b")],
            "host-native",
            &[turn_blob("r1", ms(1), &[("a", ms(2))]), turn_blob("r2", ms(3), &[("b", ms(4))])],
        )
        .await
    }

    #[rstest]
    #[tokio::test]
    async fn rows_written_into_a_session_read_back_as_themselves(dirs: Dirs) {
        let path = two_turns(&dirs).await;
        let (root, _) = root_and_turns(&path).await;
        let rows = [
            row("u1", Role::User, 10, vec![Content::Text("run it".to_owned())]),
            row("a1", Role::Assistant, 11, vec![
                Content::Text("calling".to_owned()),
                Content::ToolUse(ToolUse {
                    id: ToolCallId::from("c9".to_owned()),
                    name: "Bash".to_owned(),
                    input: json!({"command": "echo kiwi"}),
                }),
            ]),
            row("t1", Role::Tool, 12, vec![Content::ToolResult(ToolResult {
                call: ToolCallId::from("c9".to_owned()),
                output: json!("kiwi"),
                error: false,
            })]),
            row("a2", Role::Assistant, 13, vec![Content::Text("it said kiwi".to_owned())]),
        ];
        let written = write::write(&path, &root, None, &rows).await.unwrap();
        assert_eq!(written, ["u1", "a1", "t1", "a2"]);

        let records = read_all(&dirs).await;
        let tail: Vec<_> = records.iter().rev().take(4).rev().collect();
        let ids: Vec<_> = tail.iter().map(|r| r.id().unwrap().to_string()).collect();
        assert_eq!(ids, ["u1", "a1", "t1", "a2"]);
        assert_eq!(tail[0].role(), Role::User, "a prompt reads back as one");
        assert_eq!(texts(&records)[4..], [
            "run it",
            "calling",
            "call c9",
            "result c9",
            "it said kiwi"
        ]);
        let at = |s: i64| Timestamp::from_millisecond(STARTED_MS + s * 1_000).ok();
        assert_eq!(tail[3].timestamp(), at(13));

        let (_, turns) = root_and_turns(&path).await;
        assert_eq!(turns.len(), 3, "a turn for the prompt written");
        assert_eq!(turns[2].1, 3, "its text, its call and its reply");
    }

    #[rstest]
    #[tokio::test]
    async fn rows_before_a_prompt_go_on_the_last_turn(dirs: Dirs) {
        let path = two_turns(&dirs).await;
        let (root, _) = root_and_turns(&path).await;
        let rows = [row("a1", Role::Assistant, 10, vec![Content::Text("and more".to_owned())])];
        write::write(&path, &root, None, &rows).await.unwrap();
        let (_, turns) = root_and_turns(&path).await;
        assert_eq!(turns.iter().map(|t| t.1).collect::<Vec<_>>(), [1, 2]);
    }

    #[rstest]
    #[tokio::test]
    async fn a_cut_keeps_the_turns_of_the_messages_it_keeps(dirs: Dirs) {
        let path = two_turns(&dirs).await;
        let (root, _) = root_and_turns(&path).await;
        let rows = [row("u1", Role::User, 10, vec![Content::Text("three".to_owned())])];
        write::write(&path, &root, Some(2), &rows).await.unwrap();
        assert_eq!(texts(&read_all(&dirs).await), ["one", "a", "three"]);
        let (_, turns) = root_and_turns(&path).await;
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0], (Some("r1".to_owned()), 1));
    }

    #[rstest]
    #[tokio::test]
    async fn a_cut_inside_a_turn_drops_its_later_steps(dirs: Dirs) {
        let ms = |s: i64| u64::try_from(STARTED_MS + s * 1_000).unwrap();
        let path = write_store_with_turns(
            &dirs.host,
            &[asked("one", "r1"), said("a"), said("b")],
            "host-native",
            &[turn_blob("r1", ms(1), &[("a", ms(2)), ("b", ms(3))])],
        )
        .await;
        let (root, _) = root_and_turns(&path).await;
        let rows = [row("a1", Role::Assistant, 10, vec![Content::Text("c".to_owned())])];
        write::write(&path, &root, Some(2), &rows).await.unwrap();
        assert_eq!(texts(&read_all(&dirs).await), ["one", "a", "c"]);
        let (_, turns) = root_and_turns(&path).await;
        assert_eq!(turns, [(Some("r1".to_owned()), 2)], "\"a\", then \"c\" written after it");
    }

    #[rstest]
    #[tokio::test]
    async fn a_cut_before_a_repeated_reply_drops_the_repeat(dirs: Dirs) {
        let ms = |s: i64| u64::try_from(STARTED_MS + s * 1_000).unwrap();
        let path = write_store_with_turns(
            &dirs.host,
            &[asked("one", "r1"), said("a"), said("b"), said("a")],
            "host-native",
            &[turn_blob("r1", ms(1), &[("a", ms(2)), ("b", ms(3)), ("a", ms(4))])],
        )
        .await;
        let (root, _) = root_and_turns(&path).await;
        let rows = [row("a1", Role::Assistant, 10, vec![Content::Text("c".to_owned())])];
        write::write(&path, &root, Some(2), &rows).await.unwrap();
        assert_eq!(texts(&read_all(&dirs).await), ["one", "a", "c"]);
        let (_, turns) = root_and_turns(&path).await;
        assert_eq!(turns, [(Some("r1".to_owned()), 2)], "the first \"a\", then \"c\"");
    }

    /// The steps of the session's last turn: each one's tool (its `ToolCall` field; `None` for
    /// text) and call id, and the diff of each edit.
    async fn last_turn_tools(path: &Path) -> (Vec<(Option<u32>, String, u32)>, Vec<String>) {
        let mut conn = store::connect_read(path).await.unwrap();
        let meta = store::read_meta(&mut conn).await.unwrap();
        let root =
            Root::decode(&store::blob(&mut conn, meta.root.unwrap()).await.unwrap()).unwrap();
        let turn = store::blob(&mut conn, *root.turns.last().unwrap()).await.unwrap();
        let (_, steps, _) = turn_parts(&turn).unwrap();
        let (mut tools, mut diffs) = (Vec::new(), Vec::new());
        for step in steps {
            let step = store::blob(&mut conn, step).await.unwrap();
            let Some(tool) = wire::bytes(&wire::fields(&step).unwrap(), 2) else {
                tools.push((None, String::new(), 0));
                continue;
            };
            let tool = wire::fields(tool).unwrap();
            let kind = tool.iter().map(|f| f.number).find(|n| *n < 50).unwrap();
            let call = wire::fields(wire::bytes(&tool, kind).unwrap()).unwrap();
            let result = wire::fields(wire::bytes(&call, 2).unwrap()).unwrap();
            let ended = result.first().unwrap().number;
            tools.push((Some(kind), wire::string(&tool, 57).unwrap().clone(), ended));
            if kind == 12 {
                let call = wire::fields(wire::bytes(&tool, 12).unwrap()).unwrap();
                let result = wire::fields(wire::bytes(&call, 2).unwrap()).unwrap();
                let edited = wire::fields(wire::bytes(&result, 1).unwrap()).unwrap();
                diffs.push(wire::string(&edited, 5).unwrap().clone());
            }
        }
        (tools, diffs)
    }

    fn call(id: &str, at: i64, name: &str, input: Value, said: &str) -> [RehydrateMessage; 2] {
        let id = ToolCallId::from(id.to_owned());
        let result = ToolResult {
            call: id.clone(),
            output: json!(said),
            error: false,
        };
        [
            row(&format!("a-{id}"), Role::Assistant, at, vec![Content::ToolUse(ToolUse {
                id: id.clone(),
                name: name.to_owned(),
                input,
            })]),
            row(&format!("t-{id}"), Role::Tool, at + 1, vec![Content::ToolResult(result)]),
        ]
    }

    /// Calls Grok Build has a tool of its own for show as its own, an edit with its diff, one
    /// step to a file; others as MCP calls. A cut after a call keeps every file it edited.
    #[rstest]
    #[tokio::test]
    async fn calls_show_as_grok_builds_own_where_it_has_the_tool(dirs: Dirs) {
        let path = two_turns(&dirs).await;
        let (root, _) = root_and_turns(&path).await;
        let mut edit = call("c4", 18, "apply_patch", json!({"input": "*** Begin Patch"}), "Done");
        edit[1].content.push(Content::Patch(Patch {
            call: ToolCallId::from("c4".to_owned()),
            files: vec![
                FilePatch::between("a.txt".to_owned(), Some("hello\n"), "bye\n"),
                FilePatch::added("b.txt".to_owned(), "new\n"),
            ],
        }));
        let rows: Vec<RehydrateMessage> = [
            vec![row("u1", Role::User, 10, vec![Content::Text("go".to_owned())])],
            call("c1", 12, "Bash", json!({"command": "ls", "description": "List"}), "a.txt\n")
                .into(),
            call("c2", 14, "Read", json!({"file_path": "/w/a.txt"}), "hello\n").into(),
            call("c3", 16, "Glob", json!({"pattern": "*.txt"}), "a.txt\nb.txt\n").into(),
            edit.into(),
            call("c5", 20, "web_fetch", json!({"url": "https://example.invalid"}), "page").into(),
        ]
        .concat();
        write::write(&path, &root, None, &rows).await.unwrap();
        let (tools, diffs) = last_turn_tools(&path).await;
        let shown: Vec<(Option<u32>, &str)> =
            tools.iter().map(|(k, id, _)| (*k, id.as_str())).collect();
        assert_eq!(shown, [
            (Some(1), "c1"),
            (Some(8), "c2"),
            (Some(4), "c3"),
            (Some(12), "c4"),
            (Some(12), "c4#1"),
            (Some(15), "c5"),
        ]);
        assert!(diffs[0].contains("-hello\n+bye"), "{}", diffs[0]);
        assert!(diffs[1].starts_with("--- /dev/null\n+++ b.txt"), "{}", diffs[1]);
        let records = read_all(&dirs).await;
        assert!(
            texts(&records).contains(&"call c4".to_owned()),
            "the model's calls are as they were"
        );

        let (root, _) = root_and_turns(&path).await;
        let kept = records.len() - 1 - 2;
        let more = [row("a9", Role::Assistant, 30, vec![Content::Text("then".to_owned())])];
        write::write(&path, &root, Some(kept), &more).await.unwrap();
        let (tools, _) = last_turn_tools(&path).await;
        let ids: Vec<&str> = tools.iter().map(|(_, id, _)| id.as_str()).collect();
        assert_eq!(ids, ["c1", "c2", "c3", "c4", "c4#1", ""]);
    }

    /// The changes a call made show as its edit wherever its rows have them: a reader can give
    /// them to the reply after the call.
    #[rstest]
    #[tokio::test]
    async fn an_edit_on_the_reply_after_its_call_shows_with_the_call(dirs: Dirs) {
        let path = two_turns(&dirs).await;
        let (root, _) = root_and_turns(&path).await;
        let patch = Patch {
            call: ToolCallId::from("c1".to_owned()),
            files: vec![FilePatch::between("a.txt".to_owned(), Some("hello\n"), "bye\n")],
        };
        let rows: Vec<RehydrateMessage> = [
            vec![row("u1", Role::User, 10, vec![Content::Text("go".to_owned())])],
            call("c1", 12, "StrReplace", json!({"path": "a.txt"}), "updated").into(),
            vec![row("a2", Role::Assistant, 14, vec![
                Content::Text("done".to_owned()),
                Content::Patch(patch),
            ])],
        ]
        .concat();
        write::write(&path, &root, None, &rows).await.unwrap();
        let (tools, diffs) = last_turn_tools(&path).await;
        assert_eq!(tools[0].0, Some(12), "the call's edit");
        assert!(diffs[0].contains("-hello\n+bye"), "{}", diffs[0]);
    }

    /// A call that failed shows as failed: a shell's failure, any other tool's error.
    #[rstest]
    #[tokio::test]
    async fn a_failed_call_shows_as_failed(dirs: Dirs) {
        let path = two_turns(&dirs).await;
        let (root, _) = root_and_turns(&path).await;
        let failing = |id: &str, at: i64, name: &str, input: Value| {
            let mut made = call(id, at, name, input, "it failed");
            let Content::ToolResult(result) = &mut made[1].content[0] else {
                unreachable!()
            };
            result.error = true;
            made
        };
        let rows: Vec<RehydrateMessage> = [
            vec![row("u1", Role::User, 10, vec![Content::Text("go".to_owned())])],
            failing("c1", 12, "Bash", json!({"command": "false"})).into(),
            failing("c2", 14, "Read", json!({"path": "/w/gone"})).into(),
            failing("c3", 16, "Glob", json!({"pattern": "*.x"})).into(),
            failing("c4", 18, "web_fetch", json!({"url": "https://example.invalid"})).into(),
            call("c5", 20, "Read", json!({"path": "/w/a"}), "a").into(),
        ]
        .concat();
        write::write(&path, &root, None, &rows).await.unwrap();
        let (tools, _) = last_turn_tools(&path).await;
        let ended: Vec<u32> = tools.iter().map(|(_, _, ended)| *ended).collect();
        assert_eq!(ended, [2, 2, 2, 2, 1], "failed, failed, failed, failed, then a success");
    }

    #[rstest]
    #[tokio::test]
    async fn a_write_is_refused_once_the_session_moved_on(dirs: Dirs) {
        let path = two_turns(&dirs).await;
        let rows = [row("u1", Role::User, 10, vec![Content::Text("hi".to_owned())])];
        let err = write::write(&path, "0000", None, &rows).await.unwrap_err();
        assert!(matches!(err, WriteError::Changed));
        assert_eq!(read_all(&dirs).await.len(), 5, "the header and its four messages");
    }

    #[rstest]
    fn an_edited_root_keeps_what_it_does_not_change() {
        let (a, b, c, t) = (blob_id(b"a"), blob_id(b"b"), blob_id(b"c"), blob_id(b"t"));
        let blob = with_turns(Root::encode(&[a, b], Some(Path::new(WORKSPACE))), &[t]);
        let edited = Root::decode(&Root::edit(&blob, 1, &[c], &[]).unwrap()).unwrap();
        assert_eq!(edited.messages, [a, c]);
        assert!(edited.turns.is_empty());
        assert_eq!(edited.workspace.as_deref(), Some(Path::new(WORKSPACE)));
        assert!(Root::edit(&blob, 3, &[], &[]).is_none());
    }
}
