use std::num::NonZeroUsize;

use futures::{Stream, TryStreamExt as _};
use rstest::rstest;

use super::*;

const ID: &str = "e6HAmDK";

/// A redacted real-shaped conversation from `capture.md`.
const FIXTURE: &str = include_str!("../../../../tests/fixtures/autolith/e6HAmDK/00000000000000000001.sexp");

pub fn pool() -> BlockingPool {
    BlockingPool::new(NonZeroUsize::MIN)
}

/// The header of the sample `e6HAmDK` conversation (reported in capture.md §2.1).
const HEADER: &str = r#"(:CONVERSATION :VERSION 2 :ID #1="e6HAmDK" :CREATED-AT 4006818143 :DIRECTORY
 #A((11) BASE-CHAR . "/home/user/") :PROMPT-CACHE-KEY #1# :TITLE NIL
 :TITLE-SOURCE NIL :MODEL "deepseek-v4.1-flash-1214" :MODEL-PROVIDER
 "refuseless" :REASONING-EFFORT "low" :CHUNK-START-SEQUENCE 1
 :IMAGE-ARTIFACT-MANIFEST (:COMPLETE-P T :NAMES NIL) :WORKING-SECONDS 0
 :USER-TURN-COUNT 0 :LAST-ACTIVITY-AT NIL :PICKER-SEARCH-MESSAGE-COUNT 0
 :PICKER-PREVIEW NIL :PENDING-INPUT-IDENTIFIERS NIL :USER-OPERATION-RECORDS
 ((:USER-OPERATION :SEQ 1 :TIME 4006818160 :KIND :LISP :SOURCE "(models )"
   :STATUS :OK :RESULT "⇒ NIL"))
 :INPUT-HISTORY-LAST-SEQUENCE 0 :PROMPT-CACHE-USAGE NIL :USAGE-TOTALS
 (0 0 0 0 0 NIL) :PENDING-ASYNC-LISP-EVENTS NIL :LATEST-GOAL-RECORD NIL)"#;

const CONFIG: &str = r#"(:CONFIGURATION :SEQ 1 :TIME 4006818194 :MODEL "deepseek-v4.1-flash-1214"
 :MODEL-PROVIDER "refuseless" :REASONING-EFFORT "low")"#;

const USER_ONE: &str = r#"(:MESSAGE :SEQ 2 :TIME 4006818194 :ROLE :USER :CONTENT "hello" :SUBMISSION
 (:ID "077a5159-04bd-4c47-a804-19cec2238585" :CLIENT
  "0C3958CD41E2C6E36365D54F26F1F375CB14BF5E5CD44662D5774886DE28667C" :SOURCE
  :STEERING)
 :PENDING-INPUT-IDENTIFIER "channel:b37070d1-2ead-4dad-aaa2-469ab98a0f11"
 :WIRE-JSON
 "{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"hello\"}]}")"#;

const REASONING_ONE: &str = r#"(:PROVIDER-ITEM :SEQ 3 :TIME 4006818199 :WIRE-JSON
 "{\"type\":\"reasoning_content\",\"content\":\"The user says \\\"hello\\\".\"}"
 :TOOL-LABEL NIL)"#;

const REPLY_ONE: &str = r#"(:PROVIDER-ITEM :SEQ 4 :TIME 4006818199 :WIRE-JSON
 "{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Hello! What do you need?\"}]}"
 :TOOL-LABEL NIL)"#;

const PROVIDER_ONE: &str = r#"(:PROVIDER :SEQ 5 :TIME 4006818199 :METADATA
 (:REQUEST-NUMBER 1 :RESPONSE-ID "chatcmpl-e152e2d460c0" :USAGE
  (("completion_tokens" 454)
   ("completion_tokens_details" (("reasoning_tokens" 429)))
   ("input_tokens" 25019) ("output_tokens" 454) ("prompt_tokens" 25019)
   ("total_tokens" 25473))
  :REQUEST-IDENTITY (:REFUSELESS "deepseek-v4.1-flash-1214") :ANNEALING-TURN-P
  T))"#;

const USER_TWO: &str = r#"(:MESSAGE :SEQ 7 :TIME 4006818212 :ROLE :USER :CONTENT "just say 'nano'"
 :SUBMISSION
 (:ID "3e553e09-5223-49dd-a762-e759acb069c0" :CLIENT
  "0C3958CD41E2C6E36365D54F26F1F375CB14BF5E5CD44662D5774886DE28667C" :SOURCE
  :STEERING)
 :PENDING-INPUT-IDENTIFIER "channel:63371963-24a2-4840-800a-80b2e63afb07"
 :WIRE-JSON
 "{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"just say 'nano'\"}]}")"#;

const REPLY_TWO: &str = r#"(:PROVIDER-ITEM :SEQ 8 :TIME 4006818214 :WIRE-JSON
 "{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"nano\"}]}"
 :TOOL-LABEL NIL)"#;

const PROVIDER_TWO: &str = r#"(:PROVIDER :SEQ 9 :TIME 4006818214 :METADATA
 (:REQUEST-NUMBER 1 :RESPONSE-ID "chatcmpl-32a8d180e6a5" :USAGE
  (("cached_input_tokens" 23552) ("completion_tokens" 4) ("input_tokens" 25052)
   ("output_tokens" 4) ("prompt_tokens" 25052)
   ("prompt_tokens_details" (("cached_tokens" 23552))) ("total_tokens" 25056))
  :REQUEST-IDENTITY (:REFUSELESS "deepseek-v4.1-flash-1214") :ANNEALING-TURN-P
  T))"#;

const TITLE: &str = r#"(:TITLE :SEQ 6 :TIME 4006814200 :VALUE "inbox" :SOURCE :INITIAL)"#;

fn conversation(id: &str, text: &str) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(FIRST_SEGMENT), text).unwrap();
    root
}

fn session(root: &Path, id: &str) -> AutolithSession {
    AutolithSession::open(SessionId::from(id.to_owned()), root.join(id), pool())
}

async fn read_all(root: &Path, id: &str) -> Vec<AutolithMessage> {
    session(root, id).read().try_collect().await.unwrap()
}

fn parse_one(text: &str) -> Sexp {
    let mut scanner = Scanner::new(text, 0);
    scanner.read_form().unwrap()
}

#[rstest]
#[case::list("(a b)", Sexp::List(vec![Sexp::Symbol("a".into()), Sexp::Symbol("b".into())]))]
#[case::dotted("(a . b)", Sexp::Dotted(vec![Sexp::Symbol("a".into())], Box::new(Sexp::Symbol("b".into()))))]
#[case::keywords(":SEQ", Sexp::Symbol(":SEQ".into()))]
#[case::negative("-42", Sexp::Int(-42))]
#[case::integer("4006818194", Sexp::Int(4_006_818_194))]
#[case::string(r#""a\"b\\c""#, Sexp::Str("a\"b\\c".into()))]
#[case::newline_escape(r#""a\nb""#, Sexp::Str("a\nb".into()))]
#[case::vector("#(1 2 3)", Sexp::Vector(vec![Sexp::Int(1), Sexp::Int(2), Sexp::Int(3)]))]
#[case::nil("NIL", Sexp::Nil)]
#[case::t("T", Sexp::T)]
#[case::char(r"#\c", Sexp::Char('c'))]
#[case::named_char(r"#\Space", Sexp::Char(' '))]
#[case::array(r#"#A((11) BASE-CHAR . "/home/user/")"#, Sexp::Str("/home/user/".into()))]
#[case::array_with_newline(
    "#A((66) BASE-CHAR . \"The provider returned model_unavailable.\nThe model is unavailable.\")",
    Sexp::Str("The provider returned model_unavailable.\nThe model is unavailable.".into()),
)]
#[case::empty_array("#A((0) BASE-CHAR . \"\")", Sexp::Str(String::new()))]
fn the_reader_reads_every_stored_form(#[case] text: &str, #[case] want: Sexp) {
    assert_eq!(parse_one(text), want);
}

#[rstest]
fn a_label_is_read_from_its_reference() {
    let form = parse_one(r#"(:CONVERSATION :ID #1="e6HAmDK" :PROMPT-CACHE-KEY #1#)"#);
    assert_eq!(prop(&form, ":ID"), Some(&Sexp::Str("e6HAmDK".into())));
    assert_eq!(prop(&form, ":PROMPT-CACHE-KEY"), Some(&Sexp::Str("e6HAmDK".into())));
}

#[rstest]
fn nested_labels_and_comments_are_read() {
    let form = parse_one(
        r#"(#1=#2="x" #2# #1# ; trailing comment
          #| block #| nested |# comment |#)"#,
    );
    assert_eq!(
        form,
        Sexp::List(vec![
            Sexp::Str("x".into()),
            Sexp::Str("x".into()),
            Sexp::Str("x".into()),
        ])
    );
}

#[rstest]
#[case::unterminated_list("(:BAD 1 2\n(:GOOD 3)\n")]
#[case::unterminated_string("(:BAD \"oops\n(:GOOD 3)\n")]
fn a_malformed_record_is_skipped_without_losing_the_next(
    #[case] text: &str,
) {
    let forms = parse_forms(text);
    assert_eq!(forms.len(), 1, "{forms:?}");
    assert_eq!(forms[0].form, Sexp::List(vec![Sexp::Symbol(":GOOD".into()), Sexp::Int(3)]));
}

#[rstest]
#[tokio::test]
async fn a_turn_maps_the_prompt_reasoning_reply_and_usage() {
    let text = [HEADER, CONFIG, USER_ONE, REASONING_ONE, REPLY_ONE, PROVIDER_ONE].join("\n");
    let root = conversation(ID, &text);

    let rows = read_all(root.path(), ID).await;

    assert_eq!(rows.len(), 3, "{rows:?}");
    let user = &rows[0];
    assert_eq!(user.role(), Role::User);
    assert_eq!(user.id().unwrap().as_ref(), "077a5159-04bd-4c47-a804-19cec2238585");
    assert_eq!(user.parent_id(), None);
    assert_eq!(user.content(), [Content::Text("hello".into())]);
    assert_eq!(user.timestamp(), Some(Timestamp::from_second(1_797_829_394).unwrap()));
    assert_eq!(user.model().as_deref(), Some("deepseek-v4.1-flash-1214"));
    assert_eq!(user.provider().as_deref(), Some("refuseless"));
    assert_eq!(user.cwd(), Some(PathBuf::from("/home/user/")));

    let reasoning = &rows[1];
    assert_eq!(reasoning.role(), Role::Assistant);
    assert_eq!(reasoning.id().unwrap().as_ref(), "seq-3");
    assert_eq!(reasoning.parent_id().unwrap().as_ref(), user.id().unwrap().as_ref());
    assert_eq!(reasoning.content(), [Content::Reasoning("The user says \"hello\".".into())]);
    assert_eq!(reasoning.usage(), None);
    assert_eq!(reasoning.turn_id().as_deref(), Some("chatcmpl-e152e2d460c0"));

    let reply = &rows[2];
    assert_eq!(reply.role(), Role::Assistant);
    assert_eq!(reply.id().unwrap().as_ref(), "seq-4");
    assert_eq!(reply.parent_id().unwrap().as_ref(), "seq-3");
    assert_eq!(reply.content(), [Content::Text("Hello! What do you need?".into())]);
    assert_eq!(
        reply.usage(),
        Some(Usage {
            input: Some(25019),
            output: Some(454),
            cache_read: None,
            cache_write: None,
            reasoning: Some(429),
        })
    );
    assert_eq!(reply.stop_reason(), Some(StopReason::EndTurn));
    assert_eq!(reply.turn_id().as_deref(), Some("chatcmpl-e152e2d460c0"));
    assert_eq!(reply.timestamp(), Some(Timestamp::from_second(1_797_829_399).unwrap()));
}

#[rstest]
#[tokio::test]
async fn the_redacted_fixture_reads_as_the_expected_conversation() {
    let root = conversation(ID, FIXTURE);

    let rows = read_all(root.path(), ID).await;

    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[0].id().unwrap().as_ref(), "077a5159-04bd-4c47-a804-19cec2238585");
    assert_eq!(rows[0].role(), Role::User);
    assert_eq!(rows[0].content(), [Content::Text("hello".into())]);
    assert_eq!(rows[0].cwd(), Some(PathBuf::from("/home/user/")));
    assert_eq!(rows[1].id().unwrap().as_ref(), "seq-3");
    assert_eq!(rows[1].content(), [Content::Reasoning("The user says \"hello\".".into())]);
    assert_eq!(rows[2].id().unwrap().as_ref(), "seq-4");
    assert_eq!(rows[2].content(), [Content::Text("Hello! What do you need?".into())]);
    assert_eq!(
        rows[2].usage(),
        Some(Usage {
            input: Some(25019),
            output: Some(454),
            cache_read: None,
            cache_write: None,
            reasoning: Some(429),
        })
    );
    assert_eq!(rows[2].turn_id().as_deref(), Some("chatcmpl-e152e2d460c0"));
    assert_eq!(rows[2].stop_reason(), Some(StopReason::EndTurn));
}

#[rstest]
#[tokio::test]
async fn a_second_turn_links_on_from_the_first_and_subtracts_cached_input() {
    let text = [
        HEADER,
        CONFIG,
        USER_ONE,
        REASONING_ONE,
        REPLY_ONE,
        PROVIDER_ONE,
        USER_TWO,
        REPLY_TWO,
        PROVIDER_TWO,
    ]
    .join("\n");
    let root = conversation(ID, &text);

    let rows = read_all(root.path(), ID).await;

    assert_eq!(rows.len(), 5, "{rows:?}");
    assert_eq!(rows[3].id().unwrap().as_ref(), "3e553e09-5223-49dd-a762-e759acb069c0");
    assert_eq!(rows[3].parent_id().unwrap().as_ref(), "seq-4");
    assert_eq!(rows[4].id().unwrap().as_ref(), "seq-8");
    assert_eq!(rows[4].parent_id().unwrap().as_ref(), "3e553e09-5223-49dd-a762-e759acb069c0");
    assert_eq!(
        rows[4].usage(),
        Some(Usage {
            input: Some(1500),
            output: Some(4),
            cache_read: Some(23552),
            cache_write: None,
            reasoning: None,
        })
    );
}

#[rstest]
#[tokio::test]
async fn an_aborted_turn_becomes_an_assistant_error_row() {
    let header = r#"(:CONVERSATION :VERSION 2 :ID #1="E3W9jrr" :DIRECTORY
 #A((11) BASE-CHAR . "/home/user/") :PROMPT-CACHE-KEY #1# :TITLE NIL :TITLE-SOURCE NIL
 :MODEL "deepseek-v4.1-flash-1214" :MODEL-PROVIDER "refuseless")"#;
    let config = r#"(:CONFIGURATION :SEQ 1 :TIME 4006816864 :MODEL "deepseek-v4.1-flash-1214"
 :MODEL-PROVIDER "refuseless" :REASONING-EFFORT "low")"#;
    let message = r#"(:MESSAGE :SEQ 2 :TIME 4006816864 :ROLE :USER :CONTENT "hello" :SUBMISSION
 (:ID "018ebe39-4ef1-4c9f-8bde-3052574ec8f2" :SOURCE :STEERING))"#;
    let failed = r#"(:PROVIDER :SEQ 3 :TIME 4006816879 :METADATA
 (:REQUEST-NUMBER 1 :RESPONSE-ID NIL :FAILURE
  (:MESSAGE #A((66) BASE-CHAR . "The provider returned model_unavailable.
The model is unavailable.")
   :CODE #A((17) BASE-CHAR . "model_unavailable"))))"#;
    let aborted = r##"(:TURN-ABORTED :SEQ 5 :TIME 4006816879 :TURN-START-SEQ 2 :LAST-COMPLETE-SEQ 4
 :REASON :APPLICATION-ERROR :CONDITION-TYPE
 #A((34) BASE-CHAR . "CL-LLM-PROVIDER-API:PROVIDER-ERROR") :MESSAGE
 #A((50) BASE-CHAR . "#<CL-LLM-PROVIDER-API:PROVIDER-ERROR {1209E7E7A3}>"))"##;
    let root = conversation("E3W9jrr", &[header, config, message, failed, failed, aborted].join("\n"));

    let rows = read_all(root.path(), "E3W9jrr").await;

    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].role(), Role::User);
    let error = &rows[1];
    assert_eq!(error.role(), Role::Assistant);
    assert_eq!(error.id().unwrap().as_ref(), "err-5");
    assert_eq!(error.parent_id().unwrap().as_ref(), "018ebe39-4ef1-4c9f-8bde-3052574ec8f2");
    assert_eq!(
        error.content(),
        [Content::Error("The provider returned model_unavailable.\nThe model is unavailable.".into())]
    );
    assert_eq!(error.stop_reason(), Some(StopReason::Error));
    assert_eq!(error.timestamp(), Some(Timestamp::from_second(1_797_828_079).unwrap()));
}

#[rstest]
#[tokio::test]
async fn title_and_configuration_update_the_conversation() {
    let header = r#"(:CONVERSATION :VERSION 2 :ID #1="H5Y2nKz" :DIRECTORY
 #A((11) BASE-CHAR . "/home/user/") :PROMPT-CACHE-KEY #1# :TITLE NIL :TITLE-SOURCE NIL
 :MODEL NIL :MODEL-PROVIDER NIL)"#;
    let title = r#"(:TITLE :SEQ 1 :TIME 4006814227 :VALUE "inbox" :SOURCE :INITIAL)"#;
    let config = r#"(:CONFIGURATION :SEQ 2 :TIME 4006814230 :MODEL "model-b" :MODEL-PROVIDER "provider-b")"#;
    let message = r#"(:MESSAGE :SEQ 3 :TIME 4006814300 :ROLE :USER :CONTENT "hi" :SUBMISSION (:ID "u-1"))"#;
    let skipped = [
        r#"(:USER-OPERATION :SEQ 4 :TIME 4006814301 :KIND :LISP :SOURCE "(models )" :STATUS :OK :RESULT "⇒ NIL")"#,
        r"(:CONTEXT-USAGE :SEQ 5 :TIME 4006814302 :SAMPLE (:FORMAT 2))",
        r#"(:TOOL-RESULT :SEQ 6 :TIME 4006814303 :CALL-ID "call-1" :OUTPUT "out")"#,
    ];
    let text = [header, title, config, message, skipped[0], skipped[1], skipped[2]].join("\n");
    let root = conversation("H5Y2nKz", &text);

    let rows = read_all(root.path(), "H5Y2nKz").await;

    assert_eq!(rows.len(), 2, "{rows:?}");
    let title_row = &rows[0];
    assert_eq!(title_row.role(), Role::Other(TITLE_ROW.to_owned()));
    assert_eq!(title_row.id().unwrap().as_ref(), format!("{SYNTHETIC}title-{:016x}", 1));
    assert_eq!(title_row.parent_id(), None);
    assert_eq!(
        title_row.title(),
        Some(TitleChange {
            source: TitleSource::Generated,
            text: Some("inbox".into()),
        })
    );
    let user = &rows[1];
    assert_eq!(user.role(), Role::User);
    assert_eq!(user.model().as_deref(), Some("model-b"));
    assert_eq!(user.provider().as_deref(), Some("provider-b"));
    assert_eq!(user.parent_id(), None, "a title row is no one's parent");
    assert_eq!(user.cwd(), Some(PathBuf::from("/home/user/")));
}

#[rstest]
#[tokio::test]
async fn checkpoints_resume_just_past_the_named_record_and_keep_the_context() {
    let text = [
        HEADER,
        CONFIG,
        USER_ONE,
        REASONING_ONE,
        REPLY_ONE,
        PROVIDER_ONE,
        USER_TWO,
        REPLY_TWO,
        PROVIDER_TWO,
    ]
    .join("\n");
    let root = conversation(ID, &text);

    let first: Vec<_> = session(root.path(), ID)
        .messages_from(None)
        .try_collect()
        .await
        .unwrap();
    let ordinals: Vec<u64> = first.iter().map(|(at, _)| at.at).collect();
    assert_eq!(ordinals, [3, 4, 5, 7, 8]);

    // Resuming past the second row's record keeps the rows after it, including the link from a
    // row that was replayed silently.
    let after_user: Vec<_> = session(root.path(), ID)
        .messages_from(Some(first[0].0))
        .try_collect()
        .await
        .unwrap();
    assert_eq!(after_user.len(), 4);
    assert_eq!(after_user[0].1.id().unwrap().as_ref(), "seq-3");
    assert_eq!(
        after_user[0].1.parent_id().unwrap().as_ref(),
        "077a5159-04bd-4c47-a804-19cec2238585"
    );
    assert_eq!(after_user[0].0.generation, 0);

    // Resuming past the reply's record skips the whole first turn, usage included.
    let after_reply: Vec<_> = session(root.path(), ID)
        .messages_from(Some(first[2].0))
        .try_collect()
        .await
        .unwrap();
    assert_eq!(after_reply.len(), 2);
    assert_eq!(after_reply[0].1.id().unwrap().as_ref(), "3e553e09-5223-49dd-a762-e759acb069c0");
    assert_eq!(after_reply[0].1.parent_id().unwrap().as_ref(), "seq-4");
}

#[rstest]
#[tokio::test]
async fn a_changed_record_starts_the_read_over_with_a_later_generation() {
    let text = [HEADER, CONFIG, USER_ONE, REPLY_ONE, PROVIDER_ONE].join("\n");
    let root = conversation(ID, &text);
    let first: Vec<_> = session(root.path(), ID)
        .messages_from(None)
        .try_collect()
        .await
        .unwrap();
    let checkpoint = first[0].0;

    // Change the record the checkpoint names while keeping its format.
    std::fs::write(
        root.path().join(ID).joined(FIRST_SEGMENT),
        text.replace("\"hello\"", "\"hello!\""),
    )
    .unwrap();
    let resumed: Vec<_> = session(root.path(), ID)
        .messages_from(Some(checkpoint))
        .try_collect()
        .await
        .unwrap();
    assert_eq!(resumed.len(), 2);
    assert_eq!(resumed[0].1.content(), [Content::Text("hello!".into())]);
    assert!(resumed.iter().all(|(at, _)| at.generation == 1));
}

#[rstest]
#[tokio::test]
async fn a_malformed_record_in_a_conversation_is_skipped() {
    let text = [
        HEADER,
        "(:BROKEN 1 2",
        r#"(:MESSAGE :SEQ 2 :TIME 4006818194 :ROLE :USER :CONTENT "hi" :SUBMISSION (:ID "u-1"))"#,
    ]
    .join("\n");
    let root = conversation(ID, &text);

    let rows = read_all(root.path(), ID).await;

    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].content(), [Content::Text("hi".into())]);
}

#[rstest]
fn locate_finds_the_first_segment_only_for_a_plain_name() {
    let root = conversation(ID, "x");
    let conversations = root.path();
    let first = conversations.join(ID).joined(FIRST_SEGMENT);
    assert_eq!(locate(conversations, ID), Some(first));
    assert_eq!(locate(conversations, "missing"), None);
    assert_eq!(locate(conversations, "../e6HAmDK"), None);
}

#[rstest]
#[case::segment("e6HAmDK/00000000000000000001.sexp", Some("e6HAmDK"))]
#[case::second_segment("e6HAmDK/00000000000000000002.sexp", Some("e6HAmDK"))]
#[case::other_file("e6HAmDK/notes.txt", None)]
#[case::nested("e6HAmDK/sub/00000000000000000001.sexp", None)]
#[case::wrong_name("../e6HAmDK/00000000000000000001.sexp", None)]
#[case::at_root("00000000000000000001.sexp", None)]
fn only_segment_files_name_a_conversation(
    #[case] relative: &str,
    #[case] want: Option<&str>,
) {
    let root = Path::new("/conversations");
    let found = session_of(root, &root.join(relative));
    assert_eq!(found.as_ref().map(AsRef::as_ref), want);
}

#[rstest]
#[tokio::test]
async fn sessions_lists_conversations_and_reports_the_newest_file() {
    let root = tempfile::tempdir().unwrap();
    let conversations = root.path().join("conversations");
    let dir = conversations.join(ID);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(FIRST_SEGMENT), [HEADER, CONFIG].join("\n")).unwrap();

    let sessions = AutolithSessions::builder()
        .root(conversations.clone())
        .pool(pool())
        .build();
    assert!(sessions.last_active().is_some());
    let found: Vec<_> = sessions.existing().unwrap().try_collect().await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id(), SessionId::from(ID.to_owned()));
}

#[rstest]
fn an_unreadable_conversation_directory_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let not_a_dir = dir.path().join("file");
    std::fs::write(&not_a_dir, "x").unwrap();
    assert!(has_segment(&not_a_dir).is_err());
}

async fn next_row<S>(rows: &mut S, what: &str, secs: u64) -> (Checkpoint, AutolithMessage)
where
    S: Stream<Item = Result<(Checkpoint, AutolithMessage), MessageError>> + Unpin,
{
    tokio::time::timeout(std::time::Duration::from_secs(secs), rows.next())
        .await
        .unwrap_or_else(|_| panic!("the next row didn't arrive: {what}"))
        .expect("the stream ended")
        .expect("the row read")
}

const USER_THREE: &str = r#"(:MESSAGE :SEQ 10 :TIME 4006818220 :ROLE :USER :CONTENT "third"
 :SUBMISSION
 (:ID "11111111-2222-3333-4444-555555555555" :CLIENT
  "0C3958CD41E2C6E36365D54F26F1F375CB14BF5E5CD44662D5774886DE28667C" :SOURCE
  :STEERING)
 :WIRE-JSON
 "{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"third\"}]}")"#;

/// A followed read wakes for a write to another segment of the same conversation: the listener
/// feeds one change channel per conversation from every segment, so the single stream `events`
/// keeps for the session id is woken by all of them. A later write yields only the new rows.
#[rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_followed_read_wakes_on_a_write_to_another_segment() {
    let root = conversation(ID, &[HEADER, CONFIG, USER_ONE].join("\n"));
    let sessions = AutolithSessions::builder()
        .root(root.path().to_path_buf())
        .pool(pool())
        .build();
    let mut watched = Box::pin(sessions.listener().unwrap().watch());
    let first = tokio::time::timeout(std::time::Duration::from_secs(5), watched.next())
        .await
        .expect("a segment is reported")
        .unwrap()
        .unwrap();
    let mut rows = Box::pin(first.messages_from(None));
    let (_, hello) = next_row(&mut rows, "the first row", 5).await;
    assert_eq!(hello.content(), [Content::Text("hello".into())]);

    let second = root.path().join(ID).joined("00000000000000000002.sexp");
    std::fs::write(&second, [USER_TWO, REPLY_TWO, PROVIDER_TWO].join("\n")).unwrap();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), watched.next())
        .await
        .expect("the new segment is reported")
        .unwrap()
        .unwrap();
    let (_, nano) = next_row(&mut rows, "the row in the second segment", 10).await;
    assert_eq!(nano.content(), [Content::Text("just say 'nano'".into())]);
    let (_, reply) = next_row(&mut rows, "the reply in the second segment", 10).await;
    assert_eq!(reply.content(), [Content::Text("nano".into())]);

    // A write to yet another segment yields only the new row, not the earlier rows again.
    let third = root.path().join(ID).joined("00000000000000000003.sexp");
    std::fs::write(&third, USER_THREE).unwrap();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), watched.next())
        .await
        .expect("the third segment is reported")
        .unwrap()
        .unwrap();
    let (_, third_row) = next_row(&mut rows, "the row in the third segment", 10).await;
    assert_eq!(third_row.content(), [Content::Text("third".into())]);
}

/// A `:TITLE` record written between a provider item and its `:PROVIDER` does not hide the
/// held reply: rows come through in record order, and the title waits for the item before it.
#[rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_title_between_a_provider_item_and_its_provider_keeps_the_reply() {
    let root = conversation(ID, &[HEADER, CONFIG, USER_ONE, REASONING_ONE, TITLE].join("\n"));
    let sessions = AutolithSessions::builder()
        .root(root.path().to_path_buf())
        .pool(pool())
        .build();
    let mut watched = Box::pin(sessions.listener().unwrap().watch());
    let first = tokio::time::timeout(std::time::Duration::from_secs(5), watched.next())
        .await
        .expect("a segment is reported")
        .unwrap()
        .unwrap();
    let mut rows = Box::pin(first.messages_from(None));
    let (_, hello) = next_row(&mut rows, "the user row", 5).await;
    assert_eq!(hello.content(), [Content::Text("hello".into())]);

    let segment = root.path().join(ID).joined(FIRST_SEGMENT);
    let mut file = std::fs::OpenOptions::new().append(true).open(&segment).unwrap();
    std::io::Write::write_all(&mut file, format!("\n{REPLY_ONE}\n{PROVIDER_ONE}\n").as_bytes())
        .unwrap();
    let (_, reasoning) = next_row(&mut rows, "the held reasoning row", 10).await;
    assert_eq!(reasoning.content(), [Content::Reasoning("The user says \"hello\".".into())]);
    let (_, title) = next_row(&mut rows, "the title row", 10).await;
    assert_eq!(
        title.title(),
        Some(TitleChange {
            source: TitleSource::Generated,
            text: Some("inbox".into()),
        })
    );
    let (_, reply) = next_row(&mut rows, "the reply row", 10).await;
    assert_eq!(reply.content(), [Content::Text("Hello! What do you need?".into())]);
    assert_eq!(reply.usage().and_then(|usage| usage.output), Some(454));
}
