use std::num::NonZeroUsize;
use std::time::Duration;

use futures::{StreamExt, TryStreamExt};
use rstest::{fixture, rstest};
use serde_json::json;

use super::*;
use crate::harnesstools::session::SessionEvent;
use crate::harnesstools::session::model::{StopReason, ToolCallId};

pub const FIXTURE_ID: &str = "6f1c2a4e-8b3d-4c5e-9a7f-0d2e4b6c8a10";

/// The sessions directory of the redacted fixture session.
pub fn fixture_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).joined("tests/fixtures/droid/sessions")
}

pub fn fixture_path() -> PathBuf {
    fixture_root().joined("-work-demo").joined(format!("{FIXTURE_ID}.jsonl"))
}

#[fixture]
fn pool() -> BlockingPool {
    BlockingPool::new(NonZeroUsize::MIN)
}

async fn fixture_rows(pool: BlockingPool) -> Vec<DroidMessage> {
    let id = SessionId::from(FIXTURE_ID.to_owned());
    DroidSession::open(id, fixture_path(), pool).read().try_collect().await.unwrap()
}

fn parse(raw: &serde_json::Value) -> DroidMessage {
    DroidMessage::decode(raw.to_string().as_bytes()).unwrap()
}

#[rstest]
#[case::transcript("-work-demo/s.jsonl", true)]
#[case::settings("-work-demo/s.settings.json", false)]
#[case::settings_backup("-work-demo/s.settings.json.bak", false)]
#[case::top_level("s.jsonl", false)]
#[case::nested("-work-demo/sub/s.jsonl", false)]
fn transcripts_are_the_sessions(#[case] relative: &str, #[case] expected: bool) {
    let root = Path::new("/home/u/.factory/sessions");
    assert_eq!(is_transcript(root, &root.join(relative)), expected);
}

#[rstest]
fn locate_finds_the_transcript_in_any_project() {
    assert_eq!(locate(&fixture_root(), FIXTURE_ID), Some(fixture_path()));
    assert_eq!(locate(&fixture_root(), "missing"), None);
    assert_eq!(locate(&fixture_root(), "../sessions"), None);
}

/// Each line of the fixture, as capture sees it: its role and the kinds of its content.
#[rstest]
#[tokio::test]
async fn reads_each_line_of_a_session(pool: BlockingPool) {
    let rows = fixture_rows(pool).await;
    let roles: Vec<_> = rows.iter().map(Message::role).collect();
    assert_eq!(roles, [
        Role::Other("session_start".into()),
        Role::System,
        Role::User,
        Role::System,
        Role::Assistant,
        Role::Tool,
        Role::Other("todo_state".into()),
        Role::Assistant,
        Role::Tool,
        Role::Assistant,
        Role::Other("agent_turn_outcome".into()),
        Role::System,
        Role::User,
        Role::Assistant,
    ]);

    let prompt = &rows[2];
    assert_eq!(prompt.content(), [Content::Text("list the files here and read the readme".into())]);
    assert_eq!(
        prompt.parent_id().unwrap().as_ref(),
        "context-1b9e4f20-3c6d-4a8b-9e1f-2a3b4c5d6e7f"
    );

    let call = &rows[4];
    assert_eq!(call.model().as_deref(), Some("claude-opus-5-5"));
    assert_eq!(call.provider().as_deref(), Some("anthropic"));
    let content = call.content();
    assert!(matches!(content[0], Content::ReasoningSummary { .. }));
    assert_eq!(content[1], Content::Text("Listing the directory first.".into()));
    let Content::ToolUse(use_) = &content[2] else {
        panic!("{content:?}");
    };
    assert_eq!(use_.name, "Execute");
    assert_eq!(use_.input["command"], "ls -la");

    let Content::ToolResult(failed) = &rows[8].content()[0] else {
        panic!("{:?}", rows[8].content());
    };
    assert_eq!(failed.call, ToolCallId::from("0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d-2".to_owned()));
    assert!(failed.error);

    let summary = &rows[11];
    assert!(
        matches!(&summary.content()[..], [Content::Summary(text)] if text.contains("README.md"))
    );
    // The rows after the summary go on from the message before it.
    assert_eq!(rows[12].parent_id(), rows[9].id());
}

/// Only messages are nodes of the conversation: the summary and the bookkeeping lines stand
/// beside it.
#[rstest]
#[tokio::test]
async fn only_messages_have_ids(pool: BlockingPool) {
    let rows = fixture_rows(pool).await;
    for row in &rows {
        assert_eq!(row.id().is_some(), row.kind == "message", "{row:?}");
    }
    for row in rows.iter().filter(|r| matches!(r.role(), Role::Other(_))) {
        assert!(row.content().is_empty(), "{row:?}");
    }
}

/// The header names the directory, and every row carries it.
#[rstest]
#[tokio::test]
async fn every_row_takes_the_headers_directory(pool: BlockingPool) {
    let rows = fixture_rows(pool).await;
    assert!(rows.iter().all(|r| r.cwd().as_deref() == Some(Path::new("/work/demo"))));
}

/// A read resumed past the header still knows the directory.
#[rstest]
#[tokio::test]
async fn a_resumed_read_takes_the_headers_directory(pool: BlockingPool) {
    let id = SessionId::from(FIXTURE_ID.to_owned());
    let session = DroidSession::open(id, fixture_path(), pool);
    let all: Vec<_> = session.clone().messages_from(None).try_collect().await.unwrap();
    let (from, _) = all[4];
    let rest: Vec<_> = session.messages_from(Some(from)).try_collect().await.unwrap();
    assert_eq!(rest.len(), all.len() - 5);
    assert!(rest.iter().all(|(_, m)| m.cwd().as_deref() == Some(Path::new("/work/demo"))));
}

#[rstest]
#[case::generated(false, TitleSource::Generated)]
#[case::named(true, TitleSource::Named)]
fn the_header_names_the_title(#[case] manual: bool, #[case] source: TitleSource) {
    let header = parse(&json!({
        "type": "session_start",
        "id": "s",
        "title": " Fix the build ",
        "isSessionTitleManuallySet": manual,
        "cwd": "/w",
    }));
    assert_eq!(header.title(), Some(TitleChange::new(source, "Fix the build")));
    assert_eq!(header.id(), None);
}

#[rstest]
#[case::string(json!("plain text"), vec![Content::Text("plain text".into())])]
#[case::image(
    json!([{"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}}]),
    vec![Content::Other(json!({"type": "image", "source": {"type": "base64", "media_type": "image/png"}}))],
)]
fn user_content_in_either_shape(#[case] content: serde_json::Value, #[case] want: Vec<Content>) {
    let line = parse(&json!({
        "type": "message",
        "id": "m",
        "message": {"role": "user", "content": content},
    }));
    assert_eq!(line.role(), Role::User);
    assert_eq!(line.content(), want);
}

#[rstest]
fn a_message_names_no_stop_reason() {
    let line = parse(&json!({
        "type": "message",
        "id": "m",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "hi"}]},
    }));
    assert_eq!(line.stop_reason(), None::<StopReason>);
}

#[rstest]
fn listener_reports_not_found_for_a_missing_root(pool: BlockingPool) {
    let sessions = DroidSessions::builder().root("/nonexistent/droid").pool(pool).build();
    assert!(matches!(sessions.listener(), Err(RuntimeError::NotFound(_))));
}

#[rstest]
#[tokio::test]
async fn existing_finds_only_transcripts(pool: BlockingPool) {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("-work-demo");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::copy(fixture_path(), project.join(format!("{FIXTURE_ID}.jsonl"))).unwrap();
    std::fs::write(project.join(format!("{FIXTURE_ID}.settings.json")), "{}").unwrap();

    let sessions = DroidSessions::builder().root(dir.path()).pool(pool).build();
    let found: Vec<_> = sessions.existing().unwrap().try_collect().await.unwrap();
    let ids: Vec<_> = found.iter().map(Session::id).collect();
    assert_eq!(ids, [SessionId::from(FIXTURE_ID.to_owned())]);
    assert!(sessions.last_active().is_some());
}

/// Capture follows each transcript under the root, and tags its rows with the session.
#[rstest]
#[tokio::test]
async fn events_yield_rows_tagged_with_their_session(pool: BlockingPool) {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("-work-demo");
    std::fs::create_dir_all(&project).unwrap();
    let body = std::fs::read(fixture_path()).unwrap();
    std::fs::write(project.join("s1.jsonl"), &body).unwrap();

    let sessions = DroidSessions::builder().root(dir.path()).pool(pool).build();
    let events: Vec<SessionEvent<DroidMessage>> = tokio::time::timeout(
        Duration::from_secs(10),
        sessions
            .listener()
            .unwrap()
            .events(std::time::SystemTime::UNIX_EPOCH, |_| std::future::ready(None))
            .take(3)
            .try_collect(),
    )
    .await
    .expect("events within 10s")
    .unwrap();

    assert!(events.iter().all(|event| event.session == SessionId::from("s1".to_owned())));
    let title = TitleChange::new(TitleSource::Generated, "List the demo files");
    assert_eq!(events[0].message.title(), Some(title));
    assert_eq!(events[2].message.role(), Role::User);
    assert!(events[0].checkpoint.at < events[2].checkpoint.at);
}
