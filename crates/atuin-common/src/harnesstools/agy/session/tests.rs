use std::num::NonZeroUsize;

use futures::TryStreamExt;
use rstest::rstest;

use super::*;
use crate::harnesstools::agy::summary::tests::{home_with_summaries, write_summaries};

/// Three turns of an interactive conversation (Antigravity CLI 1.5.20), resumed once, with the
/// context two hooks and the CLI gave the model.
pub const PROBE: &str = include_str!("../../../../tests/fixtures/agy/probe.jsonl");
pub const PROBE_ID: &str = "8141ce0a-5f2f-4a67-8f3b-3247c78f09fb";
/// A print-mode conversation that wrote, edited and read a file, and ran a command that failed.
pub const TOOLS: &str = include_str!("../../../../tests/fixtures/agy/tools.jsonl");
pub const TOOLS_ID: &str = "92b5bf1a-b490-485c-a98e-ae2965d1a41b";
/// A print-mode conversation whose reply made two calls at once, resumed from another directory.
pub const PARALLEL: &str = include_str!("../../../../tests/fixtures/agy/parallel.jsonl");
pub const PARALLEL_ID: &str = "4d1a4e7c-7306-4edc-a958-76539bb0996b";

pub fn pool() -> BlockingPool {
    BlockingPool::new(NonZeroUsize::MIN)
}

/// Write `transcript` as conversation `id`'s in the data directory `home`, returning its path.
pub fn write_transcript(home: &Path, id: &str, transcript: &str) -> PathBuf {
    let path = super::transcript(home, id).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, transcript).unwrap();
    path
}

/// The rows a whole read of `transcript` yields, as conversation `id` in `home`.
async fn read_all(home: &Path, id: &str, transcript: &str) -> Vec<AgyMessage> {
    let path = write_transcript(home, id, transcript);
    AgySession::open(SessionId::from(id.to_owned()), path, home.to_path_buf(), pool())
        .read()
        .try_collect()
        .await
        .unwrap()
}

fn texts(rows: &[AgyMessage], role: &Role) -> Vec<String> {
    rows.iter()
        .filter(|row| &row.role() == role)
        .flat_map(Message::content)
        .filter_map(|content| match content {
            Content::Text(text) => Some(text),
            _ => None,
        })
        .collect()
}

#[rstest]
#[case::transcript("brain/abc/.system_generated/logs/transcript_full.jsonl", Some("abc"))]
#[case::compact("brain/abc/.system_generated/logs/transcript.jsonl", None)]
#[case::chunk("brain/abc/.system_generated/logs/chunks/transcript_full/00000000.jsonl", None)]
#[case::scratch("brain/abc/scratch/transcript_full.jsonl", None)]
#[case::outside("conversations/abc.db", None)]
fn only_the_full_transcript_is_a_conversation(#[case] relative: &str, #[case] id: Option<&str>) {
    let brain = Path::new("/h/brain");
    let path = Path::new("/h").join(relative);
    assert_eq!(conversation_of(brain, &path), id.map(|id| SessionId::from(id.to_owned())));
}

#[rstest]
fn locate_finds_the_transcript_by_id() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(locate(home.path(), PROBE_ID), None);
    let path = write_transcript(home.path(), PROBE_ID, PROBE);
    assert_eq!(locate(home.path(), PROBE_ID), Some(path));
    assert_eq!(locate(home.path(), "../brain"), None);
}

/// The user's turns are what they typed, without the blocks the CLI adds; the context hooks gave
/// the model is a system row each.
#[rstest]
#[tokio::test]
async fn user_turns_are_what_was_typed() {
    let home = tempfile::tempdir().unwrap();
    let rows = read_all(home.path(), PROBE_ID, PROBE).await;
    assert_eq!(texts(&rows, &Role::User), [
        "Two questions, answer in one line each, no tools: 1) What is the project mascot? 2) What \
         is the secret word for this turn?",
        "In one line: what mascot did you name earlier? No tools.",
        "Line one of a pasted prompt.\nLine two says: reply with exactly PASTE-OK\nLine three \
         ends here.",
    ]);
    let system = texts(&rows, &Role::System);
    assert_eq!(system.len(), 5);
    assert_eq!(
        system[0],
        "The following system message was injected by a SessionStart hook:\nMemory note: the \
         project mascot is a HEDGEHOG."
    );
    assert_eq!(texts(&rows, &Role::Assistant).last().map(String::as_str), Some("PASTE-OK"));
}

#[rstest]
#[tokio::test]
async fn replies_carry_their_model_usage_and_turn() {
    let home = tempfile::tempdir().unwrap();
    let rows = read_all(home.path(), PROBE_ID, PROBE).await;
    let reply = rows.iter().find(|row| row.role() == Role::Assistant).unwrap();
    assert_eq!(reply.id(), Some(MessageId::from("3".to_owned())));
    assert_eq!(reply.model().as_deref(), Some("gemini-3.8-flash-low"));
    assert_eq!(
        reply.usage(),
        Some(Usage {
            input: Some(10522),
            output: Some(25),
            cache_read: Some(0),
            cache_write: None,
            reasoning: None,
        })
    );
    assert_eq!(reply.stop_reason(), Some(StopReason::EndTurn));
    assert_eq!(reply.turn_id().as_deref(), Some("8141ce0a-5f2f-4a67-8f3b-3247c78f09fb/3"));
    let prompt = rows.iter().find(|row| row.role() == Role::User).unwrap();
    assert_eq!((prompt.model(), prompt.usage(), prompt.turn_id()), (None, None, None));
}

/// Each output answers the call before it, in order, without the timing lines at its top; a
/// command that failed is still an output, its exit code in the text.
#[rstest]
#[tokio::test]
async fn outputs_answer_the_calls_in_order() {
    let home = home_with_summaries().await;
    let rows = read_all(home.path(), PARALLEL_ID, PARALLEL).await;
    let calls: Vec<ToolUse> = rows
        .iter()
        .flat_map(Message::content)
        .filter_map(|content| match content {
            Content::ToolUse(call) => Some(call),
            _ => None,
        })
        .collect();
    assert_eq!(calls.iter().map(|c| (c.id.as_ref(), c.name.as_str())).collect::<Vec<_>>(), [
        ("1:0", "run_command"),
        ("1:1", "run_command")
    ]);
    assert_eq!(calls[1].input["CommandLine"], "printf two");
    let replies: Vec<_> = rows.iter().filter(|row| row.role() == Role::Assistant).collect();
    assert_eq!(replies[0].stop_reason(), Some(StopReason::ToolUse));

    let results: Vec<ToolResult> = rows
        .iter()
        .flat_map(Message::content)
        .filter_map(|content| match content {
            Content::ToolResult(result) => Some(result),
            _ => None,
        })
        .collect();
    assert_eq!(results.iter().map(|r| r.call.as_ref()).collect::<Vec<_>>(), ["1:0", "1:1"]);
    assert_eq!(
        results[1].output_text().as_deref(),
        Some("Command exited with code 0.\n\nCommand output:\ntwo")
    );
    assert!(results.iter().all(|r| !r.error));

    let rows = read_all(home.path(), TOOLS_ID, TOOLS).await;
    let failed = rows
        .iter()
        .flat_map(Message::content)
        .filter_map(|content| match content {
            Content::ToolResult(result) => Some(result),
            _ => None,
        })
        .next_back()
        .unwrap();
    assert_eq!(failed.call.as_ref(), "7:0");
    assert!(failed.output_text().unwrap().starts_with("Command exited with code 1."));
    assert!(failed.error, "a command that exited 1 failed");
}

/// Each row names the row before it; the first names none.
#[rstest]
#[tokio::test]
async fn rows_name_the_row_before_them() {
    let home = tempfile::tempdir().unwrap();
    let rows = read_all(home.path(), TOOLS_ID, TOOLS).await;
    let links: Vec<(String, Option<String>)> = rows
        .iter()
        .map(|row| (row.id().unwrap().to_string(), row.parent_id().map(|p| p.to_string())))
        .collect();
    let ids: Vec<String> = (0..10).map(|n| n.to_string()).collect();
    assert_eq!(links[0], (ids[0].clone(), None));
    for n in 1..10 {
        assert_eq!(links[n], (ids[n].clone(), Some(ids[n - 1].clone())));
    }
}

/// With the summary there, every row carries the conversation's directory, and a context row
/// after the first line names it and the title.
#[rstest]
#[tokio::test]
async fn the_summary_names_the_directory_and_title() {
    let home = home_with_summaries().await;
    let rows = read_all(home.path(), PROBE_ID, PROBE).await;
    let cwd = Path::new("/tmp/agy-play/work");
    if cfg!(unix) {
        assert!(rows.iter().all(|row| row.cwd().as_deref() == Some(cwd)));
    }
    let context: Vec<_> = rows.iter().filter(|row| row.title().is_some()).collect();
    assert_eq!(context.len(), 1);
    assert_eq!(rows[1].id(), context[0].id());
    assert_eq!(
        context[0].title(),
        Some(TitleChange::new(TitleSource::Generated, "Project Mascot And Secret Word"))
    );
    assert!(context[0].id().unwrap().as_ref().starts_with(SYNTHETIC));
    assert_eq!(context[0].parent_id(), None);
    assert_eq!(rows[2].parent_id(), rows[0].id());

    // An untitled conversation still names its directory.
    let rows = read_all(home.path(), TOOLS_ID, TOOLS).await;
    let context: Vec<_> =
        rows.iter().filter(|row| row.role() == Role::Other(CONTEXT_ROW.to_owned())).collect();
    assert_eq!(context.len(), 1);
    assert_eq!(context[0].title(), None);
    assert!(context[0].cwd().is_some());
}

#[rstest]
#[tokio::test]
async fn without_a_summary_rows_name_no_directory() {
    let home = tempfile::tempdir().unwrap();
    let rows = read_all(home.path(), PROBE_ID, PROBE).await;
    assert!(rows.iter().all(|row| row.cwd().is_none() && row.title().is_none()));
}

/// A read resumed from a checkpoint keeps what the steps before it said: its first output still
/// answers the call before the checkpoint, and its first row names the row before it.
#[rstest]
#[tokio::test]
async fn resuming_from_a_checkpoint_keeps_the_state_before_it() {
    let home = tempfile::tempdir().unwrap();
    let path = write_transcript(home.path(), PARALLEL_ID, PARALLEL);
    let session = || {
        AgySession::open(
            SessionId::from(PARALLEL_ID.to_owned()),
            path.clone(),
            home.path().to_path_buf(),
            pool(),
        )
    };
    let all: Vec<(Checkpoint, AgyMessage)> =
        session().messages_from(None).try_collect().await.unwrap();
    // Just past the reply that made both calls.
    let resumed: Vec<(Checkpoint, AgyMessage)> =
        session().messages_from(Some(all[1].0)).try_collect().await.unwrap();
    assert_eq!(resumed.len(), all.len() - 2);
    let first = &resumed[0].1;
    assert_eq!(first.parent_id(), Some(MessageId::from("1".to_owned())));
    assert!(matches!(
        &first.content()[..],
        [Content::ToolResult(result)] if result.call.as_ref() == "1:0"
    ));
}

#[rstest]
#[tokio::test]
async fn existing_lists_every_conversation() {
    let home = tempfile::tempdir().unwrap();
    write_transcript(home.path(), PROBE_ID, PROBE);
    write_transcript(home.path(), TOOLS_ID, TOOLS);
    // The compact transcript beside it is not a conversation of its own.
    let compact =
        super::transcript(home.path(), TOOLS_ID).unwrap().with_file_name("transcript.jsonl");
    std::fs::write(compact, TOOLS).unwrap();
    let sessions = AgySessions::builder().home(home.path().to_path_buf()).pool(pool()).build();
    let mut ids: Vec<String> = sessions
        .existing()
        .unwrap()
        .map_ok(|session| session.id().to_string())
        .try_collect()
        .await
        .unwrap();
    ids.sort();
    assert_eq!(ids, [PROBE_ID, TOOLS_ID]);
    assert!(sessions.last_active().is_some());

    let empty = tempfile::tempdir().unwrap();
    let none = AgySessions::builder().home(empty.path().to_path_buf()).pool(pool()).build();
    assert!(matches!(none.listener(), Err(RuntimeError::NotFound(_))));
    assert_eq!(none.last_active(), None);
}

#[rstest]
#[case::wrapped(
    "<USER_REQUEST>\nhi\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nx\n</ADDITIONAL_METADATA>",
    "hi"
)]
#[case::bare("  hi  ", "hi")]
#[case::unclosed("<USER_REQUEST>\nhi", "hi")]
fn a_request_is_the_text_the_user_typed(#[case] content: &str, #[case] want: &str) {
    assert_eq!(user_request(content), want);
}

#[rstest]
#[case::timed(
    "Created At: a\nCompleted At: b\nCreated At: a\nCompleted At: b\nCreated file.",
    "Created file."
)]
#[case::untimed("Created file.", "Created file.")]
#[case::only_times("Created At: a\nCompleted At: b", "")]
fn an_output_leaves_out_its_timing(#[case] content: &str, #[case] want: &str) {
    assert_eq!(tool_output(content), want);
}

/// A step the reader doesn't know, or one without an index, is skipped.
#[rstest]
#[case::unknown(r#"{"step_index":0,"type":"CHECKPOINT","content":"x"}"#)]
#[case::no_index(r#"{"type":"USER_INPUT","content":"<USER_REQUEST>hi</USER_REQUEST>"}"#)]
#[case::empty_request(
    r#"{"step_index":0,"type":"USER_INPUT","content":"<USER_REQUEST>\n</USER_REQUEST>"}"#
)]
fn a_step_that_is_no_conversation_is_skipped(#[case] line: &str) {
    let step = Step::decode(line.as_bytes()).unwrap();
    let id = SessionId::from("s".to_owned());
    assert!(Reading::default().absorb(&step, &id, &Summary::default()).is_none());
}

/// A reply's reasoning comes before its text, and an output of a step that didn't finish is an
/// error.
#[rstest]
fn reasoning_and_unfinished_outputs() {
    let id = SessionId::from("s".to_owned());
    let mut reading = Reading::default();
    let reply = Step::decode(
        br#"{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","thinking":"hmm","content":"ok","tool_calls":[{"name":"read_file","args":{"Path":"/a"}}]}"#,
    )
    .unwrap();
    let reply = reading.absorb(&reply, &id, &Summary::default()).unwrap();
    assert!(matches!(
        &reply.content()[..],
        [Content::Reasoning(r), Content::Text(t), Content::ToolUse(_)] if r == "hmm" && t == "ok"
    ));
    let output = Step::decode(
        br#"{"step_index":2,"type":"GENERIC","status":"CANCELED","content":"denied"}"#,
    )
    .unwrap();
    let output = reading.absorb(&output, &id, &Summary::default()).unwrap();
    assert!(
        matches!(&output.content()[..], [Content::ToolResult(r)] if r.error && r.call.as_ref() == "1:0")
    );
}

#[rstest]
#[case::failed("Command exited with code 1.\n\nCommand output:\nno such file", true)]
#[case::killed("Command exited with code -1.", true)]
#[case::succeeded("Command exited with code 0.\n\nCommand output:\nok", false)]
#[case::not_a_command("Made 1 replacement in /w/a.rs", false)]
#[case::mentions_a_code("Showing lines 1-1 of 1\n1: Command exited with code 2.", false)]
fn a_command_that_exited_nonzero_failed(#[case] output: &str, #[case] failed: bool) {
    assert_eq!(command_failed(output), failed);
}

/// The conversation `id` with transcript `transcript` in the data directory `home`, as the
/// listener reports it: followed for as long as the listener's stream, returned beside it, lives.
async fn followed(
    home: &Path,
    id: &str,
    transcript: &str,
) -> (AgySession, impl Stream<Item = Result<AgySession, WatchError>>) {
    write_transcript(home, id, transcript);
    let listener = AgySessions::builder().home(home.to_path_buf()).pool(pool()).build();
    let mut sessions = Box::pin(listener.listener().unwrap().watch());
    let session = tokio::time::timeout(Duration::from_secs(10), sessions.next())
        .await
        .expect("the listener reports the transcript")
        .unwrap()
        .unwrap();
    assert!(session.changes.is_some());
    (session, sessions)
}

/// The next `n` items of `rows`, which must come within a few polls of the summary.
async fn next_rows(
    rows: &mut (impl Stream<Item = Result<(Checkpoint, AgyMessage), MessageError>> + Unpin),
    n: usize,
) -> Vec<AgyMessage> {
    let mut out = Vec::new();
    for _ in 0..n {
        let next = tokio::time::timeout(SUMMARY_POLL * 4, rows.next()).await;
        out.push(next.expect("a row in time").unwrap().unwrap().1);
    }
    out
}

/// The CLI writes a conversation's summary only once its first turn ends: a followed transcript
/// holds every row, tool calls and results among them, until the summary names the directory,
/// and then lets them all go, in order, each naming it, so capture can tell what to leave out.
#[rstest]
#[tokio::test]
async fn a_followed_transcript_holds_its_rows_until_the_directory_is_known() {
    let home = tempfile::tempdir().unwrap();
    let (session, _watching) = followed(home.path(), TOOLS_ID, TOOLS).await;
    let rows = session.messages_from(None);
    futures::pin_mut!(rows);
    let early = tokio::time::timeout(SUMMARY_POLL * 2, rows.next()).await;
    assert!(early.is_err(), "a row went before the directory was known: {early:?}");

    write_summaries(home.path()).await;
    let rows = next_rows(&mut rows, 11).await;
    let ids: Vec<String> = rows.iter().map(|row| row.id().unwrap().to_string()).collect();
    assert_eq!(&ids[..10], (0..10).map(|n| n.to_string()).collect::<Vec<_>>());
    assert!(ids[10].starts_with(SYNTHETIC), "{ids:?}");
    if cfg!(unix) {
        let cwd = Path::new("/tmp/agy-play/work");
        assert!(rows.iter().all(|row| row.cwd().as_deref() == Some(cwd)), "{rows:#?}");
    }
}

/// A read resumed past the transcript's last line, with no line to come, still names the
/// conversation once the summary does: with the line the checkpoint was taken after.
#[rstest]
#[tokio::test]
async fn a_read_resumed_at_the_end_names_the_conversation_without_a_new_line() {
    let home = tempfile::tempdir().unwrap();
    let path = write_transcript(home.path(), PROBE_ID, PROBE);
    let id = SessionId::from(PROBE_ID.to_owned());
    let read: Vec<(Checkpoint, AgyMessage)> =
        AgySession::open(id, path, home.path().to_path_buf(), pool())
            .messages_from(None)
            .try_collect()
            .await
            .unwrap();
    let (end, _) = read.last().unwrap().clone();

    let (session, _watching) = followed(home.path(), PROBE_ID, PROBE).await;
    let rows = session.messages_from(Some(end));
    futures::pin_mut!(rows);
    write_summaries(home.path()).await;
    let next = tokio::time::timeout(SUMMARY_POLL * 4, rows.next()).await;
    let (at, row) = next.expect("the context in time").unwrap().unwrap();
    assert_eq!(at, end);
    assert_eq!(
        row.title(),
        Some(TitleChange::new(TitleSource::Generated, "Project Mascot And Secret Word"))
    );
    assert_eq!(row.timestamp(), read.last().unwrap().1.timestamp());
}

/// Every tool call's input and output in `rows`.
fn payloads(rows: &[AgyMessage]) -> Vec<serde_json::Value> {
    rows.iter()
        .flat_map(Message::content)
        .filter_map(|content| match content {
            Content::ToolUse(call) => Some(call.input),
            Content::ToolResult(result) => Some(result.output),
            _ => None,
        })
        .collect()
}

/// A conversation whose summary names no directory goes without its tool calls' input and
/// output: they may have run in a directory history ignores. Which tools ran is kept.
#[rstest]
#[tokio::test]
async fn a_read_without_a_directory_keeps_no_tool_payloads() {
    let home = tempfile::tempdir().unwrap();
    let rows = read_all(home.path(), TOOLS_ID, TOOLS).await;
    let payloads = payloads(&rows);
    assert_eq!(payloads.len(), 8);
    assert!(payloads.iter().all(serde_json::Value::is_null), "{payloads:?}");
    let names: Vec<String> = rows
        .iter()
        .flat_map(Message::content)
        .filter_map(|content| match content {
            Content::ToolUse(call) => Some(call.name),
            _ => None,
        })
        .collect();
    assert_eq!(names, ["write_file", "edit_file", "read_file", "run_command"]);
}

/// A followed transcript whose summary never comes lets its rows go once it has been quiet long
/// enough, without a directory, and so without its tool calls' input and output.
#[rstest]
#[tokio::test]
async fn a_followed_transcript_whose_summary_never_comes_keeps_no_tool_payloads() {
    let home = tempfile::tempdir().unwrap();
    let (session, _watching) = followed(home.path(), TOOLS_ID, TOOLS).await;
    let rows = session.waiting_for_the_summary(SUMMARY_POLL).messages_from(None);
    futures::pin_mut!(rows);
    let rows = next_rows(&mut rows, 10).await;
    assert!(rows.iter().all(|row| row.cwd().is_none()), "{rows:#?}");
    let payloads = payloads(&rows);
    assert_eq!(payloads.len(), 8);
    assert!(payloads.iter().all(serde_json::Value::is_null), "{payloads:?}");
}
