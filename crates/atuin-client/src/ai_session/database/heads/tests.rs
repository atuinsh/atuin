use std::collections::HashSet;

use atuin_common::harnesstools::kimi::session::UNDO_PREFIX;
use atuin_common::harnesstools::session::{Content, Role};
use atuin_common::harnesstools::sync::{LocalTip, Stamp};
use atuin_domain::record::{HostId, RecordId};
use jiff::Timestamp;
use proptest::prelude::*;
use rstest::rstest;

use super::{Analysis, FastForward};
use crate::ai_session::{
    AiSessionDatabase, HarnessKind, HarnessSession, Message, NativeSessionId, SourceId,
};

/// What a row is, as far as branches go.
#[derive(Clone, Copy, Debug)]
enum Kind {
    /// A user prompt.
    Prompt,
    /// Assistant text.
    Reply,
    /// A tool call or its result: substantive neither.
    Tool,
    /// A Pi session header.
    Header,
    /// Session metadata: a title.
    Title,
    /// Context an extension gave the model (pi's `custom_message`): no metadata.
    Custom,
    /// The files a call changed (a Codex patch's row).
    Patched,
    /// A Kimi Code undo marker, named for the tip it withdrew.
    Undo,
}
use Kind::{Custom, Header, Patched, Prompt, Reply, Title, Tool, Undo};

/// A row: its source id, parent, host, timestamp (ms) and kind.
type Row<'a> = (&'a str, Option<&'a str>, u8, i64, Kind);

fn host(n: u8) -> HostId {
    HostId(uuid::Uuid::from_u128(u128::from(n)))
}

fn handle(harness: HarnessKind) -> HarnessSession {
    HarnessSession {
        harness,
        session: NativeSessionId::from("s".to_owned()),
    }
}

fn message(harness: HarnessKind, (id, parent, on, at, kind): Row<'_>) -> Message {
    let (role, content) = match kind {
        Prompt => (Role::User, vec![Content::Text(format!("hi {id}"))]),
        Reply => (Role::Assistant, vec![Content::Text(format!("ok {id}"))]),
        Tool => (Role::Tool, vec![Content::Other(serde_json::json!(id))]),
        Header => (Role::Other("session".to_owned()), Vec::new()),
        Title => (Role::Other("session_info".to_owned()), Vec::new()),
        Custom => (Role::Other("custom".to_owned()), vec![Content::Text(format!("ctx {id}"))]),
        Patched => (Role::Tool, vec![Content::Patch(atuin_common::harnesstools::session::Patch {
            call: format!("{id}-call").into(),
            files: Vec::new(),
        })]),
        Undo => (Role::Other("kimi-undo".to_owned()), Vec::new()),
    };
    let id = match kind {
        Undo => format!("{UNDO_PREFIX}{id}"),
        _ => id.to_owned(),
    };
    Message::builder()
        .id(RecordId(atuin_common::utils::uuid_v7()))
        .session(handle(harness))
        .source_id(SourceId::from(id))
        .parent_source_id(parent.map(|p| SourceId::from(p.to_owned())))
        .timestamp(Timestamp::UNIX_EPOCH + jiff::SignedDuration::from_millis(at))
        .role(role)
        .content(content)
        .host(Some(host(on)))
        .build()
}

fn analyse(harness: HarnessKind, rows: &[Row<'_>]) -> Analysis {
    Analysis::new(harness, rows.iter().map(|&r| message(harness, r)).collect(), &HashSet::new())
}

/// (tip, messages) of each head, newest first.
fn tips(analysis: &Analysis) -> Vec<(String, u64)> {
    analysis.heads().iter().map(|h| (h.source_id.to_string(), h.messages)).collect()
}

fn path(analysis: &Analysis, to: &str) -> Vec<String> {
    let to = SourceId::from(to.to_owned());
    analysis.path_to(&to).iter().map(|m| m.source_id.to_string()).collect()
}

const CC: HarnessKind = HarnessKind::ClaudeCode;
const CODEX: HarnessKind = HarnessKind::Codex;
const OPENCODE: HarnessKind = HarnessKind::Opencode;

/// A base every Claude Code case grows from: a prompt, a reply and a tool call, on host 1.
const BASE: &[Row<'static>] =
    &[("u1", None, 1, 0, Prompt), ("a1", Some("u1"), 1, 1, Reply), ("t1", Some("a1"), 1, 2, Tool)];

#[rstest]
#[case::linear(CC, &[], &[("t1", 2)], false)]
// Parallel tool calls fork the tree without making a branch: the side holding only a tool call
// stays on the line, and the newest leaf is the tip.
#[case::tool_calls_continued(
    CC,
    &[("t2", Some("a1"), 1, 3, Tool), ("r1", Some("t1"), 1, 4, Tool), ("a2", Some("r1"), 1, 5, Reply)],
    &[("a2", 3)],
    false
)]
#[case::tool_calls_ended(
    CC,
    &[("t2", Some("a1"), 1, 3, Tool), ("r1", Some("t1"), 1, 4, Tool)],
    &[("r1", 2)],
    false
)]
// A reply beside a tool call stays on the line too, but is its tip even when a result of the tool
// call came later: the head's path holds the reply.
#[case::reply_beside_a_newer_tool_result(
    CC,
    &[("a2", Some("a1"), 1, 3, Reply), ("r1", Some("t1"), 1, 4, Tool)],
    &[("a2", 3)],
    false
)]
// A rewind on one host leaves two heads, newest first; one host's heads are no divergence.
#[case::rewind(
    CC,
    &[("u2", Some("t1"), 1, 3, Prompt), ("u2b", Some("t1"), 1, 10, Prompt), ("a2b", Some("u2b"), 1, 11, Reply)],
    &[("a2b", 4), ("u2", 3)],
    false
)]
// Two hosts continuing the same row are diverged.
#[case::two_hosts(
    CC,
    &[("u2", Some("t1"), 1, 10, Prompt), ("v2", Some("t1"), 2, 20, Prompt), ("b2", Some("v2"), 2, 21, Reply)],
    &[("b2", 4), ("u2", 3)],
    true
)]
// One host carrying on a line another left is not, even past a rewind of the first host.
#[case::carried_on_past_a_rewind(
    CC,
    &[("u2", Some("t1"), 1, 10, Prompt), ("v2", Some("t1"), 1, 20, Prompt), ("v3", Some("v2"), 2, 30, Prompt)],
    &[("v3", 4), ("u2", 3)],
    false
)]
// A side's host is the one that made it substantive, not whichever host's tool row came first:
// host 2 prompting below host 1's tool call, while host 1 rewound past it, is diverged ...
#[case::second_host_below_a_tool_row(
    CC,
    &[("u2", Some("a1"), 1, 10, Prompt), ("v2", Some("t1"), 2, 20, Prompt)],
    &[("v2", 3), ("u2", 3)],
    true
)]
// ... while host 1 prompting there itself is a rewind ...
#[case::rewind_below_a_tool_row(
    CC,
    &[("u2", Some("a1"), 1, 10, Prompt), ("u3", Some("t1"), 1, 20, Prompt)],
    &[("u3", 3), ("u2", 3)],
    false
)]
// ... and host 2 carrying on from there is no divergence either.
#[case::carried_on_below_a_tool_row(
    CC,
    &[("u2", Some("a1"), 1, 10, Prompt), ("u3", Some("t1"), 1, 20, Prompt), ("v4", Some("u3"), 2, 30, Prompt)],
    &[("v4", 4), ("u2", 3)],
    false
)]
// Titles and other content-addressed rows are no node of a Claude Code tree.
#[case::content_addressed_off_the_tree(CC, &[("syn-title", None, 1, 50, Prompt)], &[("t1", 2)], false)]
// A row whose parent was never captured continues the line rather than starting a branch.
#[case::missing_parent(
    CC,
    &[("u2", Some("not-captured"), 1, 10, Prompt), ("a2", Some("u2"), 1, 11, Reply)],
    &[("a2", 4)],
    false
)]
// ... from its own host's row before it, not another host's that came between.
#[case::missing_parent_follows_its_host(
    CC,
    &[("v2", Some("t1"), 2, 10, Prompt), ("u2", Some("not-captured"), 1, 20, Prompt)],
    &[("u2", 3), ("v2", 3)],
    true
)]
// A host's first row follows the row before it at all: it carries on what it restored.
#[case::missing_parent_first_on_its_host(
    CC,
    &[("v2", Some("not-captured"), 2, 10, Prompt), ("b2", Some("v2"), 2, 11, Reply)],
    &[("b2", 4)],
    false
)]
fn claude_code_heads(
    #[case] harness: HarnessKind,
    #[case] more: &[Row<'static>],
    #[case] heads: &[(&str, u64)],
    #[case] diverged: bool,
) {
    let rows: Vec<Row<'_>> = BASE.iter().chain(more).copied().collect();
    let analysis = analyse(harness, &rows);
    let want: Vec<(String, u64)> = heads.iter().map(|&(id, n)| (id.to_owned(), n)).collect();
    assert_eq!(tips(&analysis), want);
    assert_eq!(analysis.diverged(), diverged);
}

/// Codex rows name the row captured before them. Two hosts continuing the same row (say both
/// restored the session and carried on) part there; one host carrying on another's line follows
/// it. Rows captured before parents were (none) follow on from their host's row before them (or
/// the row before them at all, for a host's first), and new rows chain onto them.
#[rstest]
#[case::one_line(
    &[("meta", None, 1, 0, Tool), ("p0", Some("meta"), 1, 1, Prompt), ("r0", Some("p0"), 1, 2, Reply),
      ("p1", Some("r0"), 2, 10, Prompt), ("r1", Some("p1"), 2, 11, Reply)],
    &[("r1", 4)],
    false
)]
#[case::two_hosts_continue_one_row(
    &[("meta", None, 1, 0, Tool), ("p0", Some("meta"), 1, 1, Prompt), ("r0", Some("p0"), 1, 2, Reply),
      ("p1", Some("r0"), 2, 10, Prompt), ("r1", Some("p1"), 2, 11, Reply),
      ("q1", Some("r0"), 1, 20, Prompt), ("usage", Some("q1"), 1, 21, Tool)],
    &[("usage", 3), ("r1", 4)],
    true
)]
#[case::old_rows_in_time_order(
    &[("meta", None, 1, 0, Tool), ("p0", None, 1, 1, Prompt), ("r0", None, 1, 2, Reply),
      ("p1", Some("r0"), 2, 10, Prompt), ("q1", None, 2, 20, Prompt)],
    &[("q1", 4)],
    false
)]
#[case::old_rows_follow_their_host(
    &[("meta", None, 1, 0, Tool), ("p0", None, 1, 1, Prompt), ("r0", None, 1, 2, Reply),
      ("p1", None, 2, 10, Prompt), ("q1", None, 1, 20, Prompt)],
    &[("q1", 3), ("p1", 3)],
    true
)]
#[case::old_rows_then_two_hosts(
    &[("meta", None, 1, 0, Tool), ("p0", None, 1, 1, Prompt), ("r0", None, 1, 2, Reply),
      ("p1", Some("r0"), 2, 10, Prompt), ("q1", Some("r0"), 1, 20, Prompt)],
    &[("q1", 3), ("p1", 3)],
    true
)]
fn codex_heads(
    #[case] rows: &[Row<'static>],
    #[case] heads: &[(&str, u64)],
    #[case] diverged: bool,
) {
    let analysis = analyse(CODEX, rows);
    let want: Vec<(String, u64)> = heads.iter().map(|&(id, n)| (id.to_owned(), n)).collect();
    assert_eq!(tips(&analysis), want);
    assert_eq!(analysis.diverged(), diverged);
}

/// Copilot rows name the row before them in their lane, and Kiro rows the row before them; those
/// captured before the readers linked them (none) follow on from their host's row before them,
/// as Codex's do, so the old history of a session two hosts went on with stays on both branches.
/// Their title rows (`syn-`) are no node: they go with the branch of the host's row before them.
#[rstest]
#[case::old_rows_then_two_hosts(
    &[("p0", None, 1, 0, Prompt), ("r0", None, 1, 1, Reply), ("syn-title", None, 1, 2, Title),
      ("p1", Some("r0"), 2, 10, Prompt), ("r1", Some("p1"), 2, 11, Reply),
      ("q1", Some("r0"), 1, 20, Prompt), ("s1", Some("q1"), 1, 21, Reply)],
    &[("s1", 4), ("r1", 4)],
    true,
    "s1",
    &["p0", "r0", "syn-title", "q1", "s1"]
)]
#[case::old_rows_follow_their_host(
    &[("p0", None, 1, 0, Prompt), ("r0", None, 1, 1, Reply),
      ("p1", None, 2, 10, Prompt), ("q1", None, 1, 20, Prompt)],
    &[("q1", 3), ("p1", 3)],
    true,
    "q1",
    &["p0", "r0", "q1"]
)]
fn copilot_and_kiro_heads(
    #[values(HarnessKind::Copilot, HarnessKind::Kiro)] harness: HarnessKind,
    #[case] rows: &[Row<'static>],
    #[case] heads: &[(&str, u64)],
    #[case] diverged: bool,
    #[case] head: &str,
    #[case] branch: &[&str],
) {
    let analysis = analyse(harness, rows);
    let want: Vec<(String, u64)> = heads.iter().map(|&(id, n)| (id.to_owned(), n)).collect();
    assert_eq!(tips(&analysis), want);
    assert_eq!(analysis.diverged(), diverged);
    let rows: Vec<_> = analysis
        .rows_for(&SourceId::from(head.to_owned()))
        .iter()
        .map(|m| m.source_id.to_string())
        .collect();
    assert_eq!(rows, branch);
}

/// Two hosts' rows that share a timestamp still part where the hosts went different ways.
#[rstest]
fn two_hosts_at_one_time() {
    let rows: &[Row<'_>] = &[
        ("atuin-meta-s", None, 1, 0, Title),
        ("05", Some("atuin-meta-s"), 1, 0, Tool),
        ("19", Some("05"), 1, 0, Prompt),
        ("b8", Some("19"), 1, 0, Reply),
        ("30", Some("b8"), 1, 0, Prompt),
        ("aa", Some("30"), 1, 0, Reply),
        ("gk-1", Some("b8"), 2, 0, Prompt),
        ("gk-2", Some("gk-1"), 2, 0, Reply),
    ];
    let analysis = analyse(HarnessKind::Grok, rows);
    assert_eq!(tips(&analysis), [("gk-2".to_owned(), 4), ("aa".to_owned(), 4)]);
    assert!(analysis.diverged());
}

/// A row whose parent isn't stored goes on from a tied row of the line before it, regardless of
/// their ids.
#[rstest]
fn a_row_with_an_unstored_parent_follows_its_tied_line(
    #[values(CC, CODEX)] harness: HarnessKind,
    #[values("a", "z")] reply: &str,
) {
    let rows: &[Row<'_>] = &[
        ("u1", None, 1, 0, Prompt),
        (reply, Some("u1"), 1, 1, Reply),
        ("q", Some("skipped"), 1, 1, Prompt),
        ("q2", Some("q"), 1, 2, Reply),
    ];
    let analysis = analyse(harness, rows);
    assert_eq!(tips(&analysis), [("q2".to_owned(), 4)]);
    assert_eq!(path(&analysis, "q2"), ["u1", reply, "q", "q2"]);
}

/// opencode and linear sessions don't build their tree from parent links, so rows that share a
/// timestamp stay in source id order. A prompt that ties with the reply before it still comes
/// after that reply.
#[rstest]
fn opencode_and_linear_rows_at_one_time_keep_their_id_order(
    #[values(OPENCODE, HarnessKind::Unknown)] harness: HarnessKind,
) {
    let rows: &[Row<'_>] = &[
        ("msg_1", None, 1, 0, Prompt),
        ("msg_2", Some("msg_1"), 1, 1, Reply),
        ("msg_3", None, 1, 1, Prompt),
    ];
    let analysis = analyse(harness, rows);
    assert_eq!(tips(&analysis), [("msg_3".to_owned(), 3)]);
    assert_eq!(path(&analysis, "msg_3"), ["msg_1", "msg_2", "msg_3"]);
}

/// A row that isn't a node of the tree goes after the tied rows of the tree, so the row goes with
/// the branch of its host's row before it.
#[rstest]
fn a_row_off_the_tree_goes_after_its_tied_rows(
    #[values(CC, HarnessKind::Pi)] harness: HarnessKind,
) {
    let rows: &[Row<'_>] = &[
        ("a", None, 1, 0, Prompt),
        ("b", Some("a"), 1, 1, Reply),
        ("c", Some("b"), 2, 2, Prompt),
        ("syn-1", None, 2, 2, Custom),
        ("d", Some("c"), 2, 3, Reply),
    ];
    let analysis = analyse(harness, rows);
    let rows: Vec<String> = analysis
        .rows_for(&SourceId::from("d".to_owned()))
        .iter()
        .map(|m| m.source_id.to_string())
        .collect();
    assert_eq!(rows, ["a", "b", "c", "syn-1", "d"]);
}

/// A long line whose rows all share one timestamp is still one line.
#[rstest]
fn a_long_line_at_one_time_has_one_head() {
    let ids: Vec<String> = (0..20_000_u64)
        .map(|i| format!("{:016x}", i.wrapping_mul(0x9E37_79B9_7F4A_7C15)))
        .collect();
    let rows: Vec<Message> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| {
            let parent = i.checked_sub(1).map(|p| ids[p].as_str());
            message(
                CODEX,
                (
                    id.as_str(),
                    parent,
                    1,
                    0,
                    if i % 2 == 0 {
                        Prompt
                    } else {
                        Reply
                    },
                ),
            )
        })
        .collect();
    let analysis = Analysis::new(CODEX, rows, &HashSet::new());
    assert_eq!(tips(&analysis), [(ids[19_999].clone(), 20_000)]);
}

/// opencode is linear: one host carrying on from another continues it, a host coming back after
/// another's rows is interleaving, parting where it left off. Rows are `r0`, `r1`, ... in time
/// order, given as (host, kind); the path checked is the newest head's.
#[rstest]
#[case::handed_on(&[(1, Prompt), (1, Prompt), (2, Prompt), (2, Prompt)], &["r3"], &["r0", "r1", "r2", "r3"], false)]
#[case::interleaved(
    &[(1, Prompt), (1, Prompt), (2, Prompt), (1, Prompt), (2, Prompt)],
    &["r4", "r3"],
    &["r0", "r1", "r2", "r4"],
    true
)]
// Another host's tool row between a host's rows is on none of its paths, and, substantive
// neither, makes no head or divergence of its own.
#[case::tool_row_between(
    &[(1, Prompt), (1, Reply), (2, Prompt), (1, Tool), (2, Reply)],
    &["r4"],
    &["r0", "r1", "r2", "r4"],
    false
)]
#[case::late_tool_row(&[(1, Prompt), (2, Prompt), (1, Tool)], &["r1"], &["r0", "r1"], false)]
// A host whose first row there was a tool row was active from then on: its later prompt parts from
// the other host's reply that came between.
#[case::tool_row_opens_a_side(
    &[(1, Prompt), (2, Tool), (1, Reply), (2, Prompt)],
    &["r3", "r2"],
    &["r0", "r1", "r3"],
    true
)]
// A third host carries on the second's line; the first coming back parts from both.
#[case::three_hosts(
    &[(1, Prompt), (2, Prompt), (3, Prompt), (1, Prompt)],
    &["r3", "r2"],
    &["r0", "r3"],
    true
)]
fn opencode_parts_where_hosts_interleave(
    #[case] rows: &[(u8, Kind)],
    #[case] heads: &[&str],
    #[case] newest_path: &[&str],
    #[case] diverged: bool,
) {
    let ids: Vec<String> = (0..rows.len()).map(|i| format!("r{i}")).collect();
    let rows: Vec<Row<'_>> = rows
        .iter()
        .zip(&ids)
        .zip(0..)
        .map(|((&(on, kind), id), at)| (id.as_str(), None, on, at, kind))
        .collect();
    let analysis = analyse(OPENCODE, &rows);
    let tips: Vec<String> = analysis.heads().iter().map(|h| h.source_id.to_string()).collect();
    assert_eq!(tips, heads);
    assert_eq!(path(&analysis, heads[0]), newest_path);
    assert_eq!(analysis.diverged(), diverged);
}

/// A Pi header is never a tip while anything else can be; a session of nothing but
/// content-addressed rows is linear; a parent cycle (a corrupt transcript) is cut rather than
/// looping.
#[rstest]
#[case::header(
    HarnessKind::Pi,
    &[("hdr", None, 1, -1, Header), ("u1", None, 1, 0, Prompt), ("a1", Some("u1"), 1, 1, Reply)],
    "a1"
)]
#[case::only_content_addressed(HarnessKind::Pi, &[("syn-1", None, 1, 0, Prompt), ("syn-2", None, 1, 1, Reply)], "syn-2")]
#[case::cycle(
    CC,
    &[("a", Some("c"), 1, 0, Prompt), ("b", Some("a"), 1, 1, Reply), ("c", Some("b"), 1, 2, Prompt)],
    "c"
)]
#[case::cycle_at_one_time(
    CC,
    &[("a", Some("c"), 1, 0, Prompt), ("b", Some("a"), 1, 0, Reply), ("c", Some("b"), 1, 0, Prompt)],
    "c"
)]
fn odd_sessions_keep_one_head(
    #[case] harness: HarnessKind,
    #[case] rows: &[Row<'static>],
    #[case] tip: &str,
) {
    let analysis = analyse(harness, rows);
    assert_eq!(analysis.heads().len(), 1, "{:?}", analysis.heads());
    assert_eq!(analysis.heads()[0].source_id.as_ref(), tip);
}

/// A compaction synced as a parent cycle (the boundary's parent came from `logicalParentUuid`,
/// attachments between it and the summary) stays one line with the history before it, so a copy
/// from before the compaction still fast-forwards across it. The cycle follows on from the row
/// before it, even one first reached after a row below the cycle stamped earlier than it.
#[rstest]
#[case::in_order(&[])]
#[case::below_stamped_earlier(&[("d", Some("3a06"), 1, 1, Tool)])]
fn a_compaction_cycle_stays_on_the_line(#[case] extra: &[Row<'static>]) {
    let mut rows = vec![
        ("u1", None, 1, 0, Prompt),
        ("a1", Some("u1"), 1, 2, Reply),
        // The attachment, boundary, attachments and summary: substantive none of them.
        ("590a", Some("3a06"), 1, 10, Tool),
        ("8750", Some("590a"), 1, 11, Tool),
        ("b118", Some("8750"), 1, 12, Tool),
        ("ec2c", Some("b118"), 1, 13, Tool),
        ("3a06", Some("ec2c"), 1, 14, Tool),
        ("u2", Some("3a06"), 1, 15, Prompt),
        ("a2", Some("u2"), 1, 16, Reply),
    ];
    rows.extend_from_slice(extra);
    let analysis = analyse(CC, &rows);

    assert_eq!(tips(&analysis), [("a2".to_owned(), 4)]);
    assert!(!analysis.diverged());
    assert_eq!(path(&analysis, "a2"), [
        "u1", "a1", "590a", "8750", "b118", "ec2c", "3a06", "u2", "a2"
    ]);
}

/// A branch's path runs from the root to its head, through the rows it shares with the others;
/// a row off the tree has none. Read from the database, as fork and fast-forward will.
#[rstest]
#[tokio::test]
async fn a_stored_sessions_branches_and_their_paths() {
    let rows = [
        ("u1", None, 1, 0, Prompt),
        ("a1", Some("u1"), 1, 1, Reply),
        ("u2", Some("a1"), 1, 2, Prompt),
        ("v2", Some("a1"), 2, 10, Prompt),
        ("b2", Some("v2"), 2, 11, Reply),
        ("syn-title", None, 1, 12, Prompt),
    ];
    let db = AiSessionDatabase::in_memory().await.unwrap();
    for row in rows {
        db.append(&message(CC, row)).await.unwrap();
    }
    let analysis = db.analyse(&handle(CC)).await.unwrap();
    assert!(analysis.diverged());
    assert_eq!(tips(&analysis), [("b2".to_owned(), 4), ("u2".to_owned(), 3)]);
    assert_eq!(analysis.heads()[0].host, Some(host(2)));
    assert_eq!(path(&analysis, "b2"), ["u1", "a1", "v2", "b2"]);
    assert_eq!(path(&analysis, "a1"), ["u1", "a1"]);
    assert!(path(&analysis, "syn-title").is_empty());
    assert!(path(&analysis, "nope").is_empty());

    let empty = db.analyse(&handle(CODEX)).await.unwrap();
    assert!(empty.heads().is_empty());
}

#[rstest]
#[tokio::test]
async fn deleting_a_middle_line_keeps_the_surviving_branches_separate() {
    use crate::ai_session::ThreadDeletion;

    let db = AiSessionDatabase::in_memory().await.unwrap();
    let rows = [
        ("root", None, 1, 0, Prompt),
        ("first", Some("root"), 1, 1, Reply),
        ("second", Some("first"), 1, 2, Prompt),
        ("other", Some("root"), 1, 3, Prompt),
        ("tip", Some("second"), 1, 4, Reply),
    ];
    for row in rows {
        db.append(&message(CC, row)).await.unwrap();
    }
    for row in [rows[1], rows[2]] {
        let msg = message(CC, row);
        db.apply_deletion(ThreadDeletion::Message {
            session: msg.session,
            source_id: msg.source_id,
            parent_source_id: msg.parent_source_id,
            atuin_id: None,
            cwd_at: None,
            calls: Vec::new(),
        })
        .await
        .unwrap();
    }
    let analysis = db.analyse(&handle(CC)).await.unwrap();
    assert_eq!(path(&analysis, "tip"), ["root", "tip"]);
    assert_eq!(path(&analysis, "other"), ["root", "other"]);
}

/// Once their shared root is gone, neither host continues the other host's branch.
#[rstest]
#[tokio::test]
async fn deleting_a_shared_root_keeps_chained_branches_separate(
    #[values(CODEX, HarnessKind::Copilot)] harness: HarnessKind,
) {
    let db = AiSessionDatabase::in_memory().await.unwrap();
    let root = message(harness, ("root", None, 1, 0, Prompt));
    db.append(&root).await.unwrap();
    for row in [
        ("left", Some("root"), 1, 1, Reply),
        ("right", Some("root"), 2, 2, Reply),
        ("next", None, 2, 3, Prompt), // A legacy row still follows its host's previous row.
    ] {
        db.append(&message(harness, row)).await.unwrap();
    }
    let id = root.id.0.simple().to_string();
    let mut targets = db.message_deletions(&root.session, &id).await.unwrap();
    db.apply_deletion(targets.pop().unwrap().1).await.unwrap();

    let analysis = db.analyse(&root.session).await.unwrap();
    assert!(analysis.diverged());
    assert_eq!(path(&analysis, "left"), ["left"]);
    assert_eq!(path(&analysis, "next"), ["right", "next"]);
}

/// An arbitrary forest of rows: each row's parent is an earlier one (or none, or one not
/// stored), on one of three hosts, of any kind. With a coarse clock, rows share timestamps.
fn arb_rows() -> impl Strategy<Value = Vec<(String, Option<String>, u8, i64, Kind)>> {
    let kind = prop_oneof![Just(Prompt), Just(Reply), Just(Tool)];
    let specs = prop::collection::vec((0..8_usize, 1..4_u8, kind, 0..4_i64, 0..6_u8), 1..24);
    (specs, 1..=16_i64).prop_map(|(specs, tick)| {
        specs
            .into_iter()
            .enumerate()
            .map(|(i, (up, on, kind, jitter, link))| {
                let parent = match link {
                    0 => None,
                    1 => Some("missing".to_owned()),
                    _ => i.checked_sub(up + 1).map(|p| format!("n{p:02}")),
                };
                let at = (i64::try_from(i).unwrap() * 4 + jitter) / tick;
                (format!("n{i:02}"), parent, on, at, kind)
            })
            .collect()
    })
}

fn arb_harness() -> impl Strategy<Value = HarnessKind> {
    prop_oneof![
        Just(CC),
        Just(CODEX),
        Just(OPENCODE),
        Just(HarnessKind::Copilot),
        Just(HarnessKind::Grok),
        Just(HarnessKind::Kiro),
        Just(HarnessKind::Amp),
    ]
}

fn messages(
    harness: HarnessKind,
    rows: &[(String, Option<String>, u8, i64, Kind)],
) -> Vec<Message> {
    rows.iter()
        .map(|(id, parent, on, at, kind)| {
            message(harness, (id.as_str(), parent.as_deref(), *on, *at, *kind))
        })
        .collect()
}

/// `rows` in an order that `seed` picks.
fn shuffled(mut rows: Vec<Message>, mut seed: u64) -> Vec<Message> {
    for i in (1..rows.len()).rev() {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        rows.swap(i, usize::try_from((seed >> 33) % (i as u64 + 1)).unwrap());
    }
    rows
}

/// Ten distinct hex ids, like the hashes that Grok Build 2.0's session store uses as ids.
fn arb_hex_ids() -> impl Strategy<Value = Vec<String>> {
    prop::collection::vec(any::<u64>(), 10)
        .prop_filter("distinct ids", |ids| {
            ids.iter().collect::<std::collections::HashSet<_>>().len() == ids.len()
        })
        .prop_map(|ids| ids.into_iter().map(|id| format!("{id:016x}")).collect())
}

proptest! {
    /// Heads depend only on the rows, never on the order they are handed over in; each head's
    /// path ends at it and holds as many messages as it says, and every substantive row is on some
    /// head's path; a divergence leaves two heads.
    #[rstest]
    fn heads_hold_their_invariants(
        rows in arb_rows(),
        harness in arb_harness(),
        seed in any::<u64>(),
    ) {
        let rows = messages(harness, &rows);
        let analysis = Analysis::new(harness, rows.clone(), &HashSet::new());
        let again = Analysis::new(harness, shuffled(rows, seed), &HashSet::new());
        prop_assert_eq!(analysis.heads(), again.heads());
        prop_assert_eq!(analysis.diverged(), again.diverged());

        prop_assert!(!analysis.heads().is_empty());
        // Newest first: in reverse of the rows' time order.
        let at = |head: &super::Head| analysis.rows.iter().position(|m| m.source_id == head.source_id);
        for pair in analysis.heads().windows(2) {
            prop_assert!(at(&pair[0]) > at(&pair[1]), "{:?}", analysis.heads());
        }
        for head in analysis.heads() {
            let path = analysis.path_to(&head.source_id);
            prop_assert_eq!(path.last().map(|m| &m.source_id), Some(&head.source_id));
            let messages = path
                .iter()
                .filter(|m| atuin_common::harnesstools::session::is_substantive(&m.role, &m.content))
                .count();
            prop_assert_eq!(head.messages, messages as u64);
        }
        let on_a_head: std::collections::HashSet<&SourceId> = analysis
            .heads()
            .iter()
            .flat_map(|h| analysis.path_to(&h.source_id))
            .map(|m| &m.source_id)
            .collect();
        for row in &analysis.rows {
            let substantive = atuin_common::harnesstools::session::is_substantive(&row.role, &row.content);
            prop_assert!(!substantive || on_a_head.contains(&row.source_id), "{} is on no head", row.source_id);
        }
        if analysis.diverged() {
            prop_assert!(analysis.heads().len() > 1, "{:?}", analysis.heads());
        }
    }

    /// A chained session's line whose rows all share one timestamp has one head, at its last row,
    /// regardless of the rows' ids and of the order that they arrive in.
    #[rstest]
    fn a_chained_line_at_one_time_has_one_head(
        ids in arb_hex_ids(),
        harness in prop_oneof![
            Just(HarnessKind::Grok), Just(CODEX), Just(HarnessKind::Copilot), Just(HarnessKind::Kiro)
        ],
        seed in any::<u64>(),
    ) {
        // A system prompt and context, then two turns: a prompt, a call, its result and a reply.
        let kinds = [Tool, Tool, Prompt, Tool, Tool, Reply, Prompt, Tool, Tool, Reply];
        let mut rows = vec![("atuin-meta-s".to_owned(), None, 1, 0, Title)];
        let mut parent = "atuin-meta-s".to_owned();
        for (id, kind) in ids.iter().zip(kinds) {
            rows.push((id.clone(), Some(parent), 1, 0, kind));
            parent = id.clone();
        }
        let rows = messages(harness, &rows);
        let analysis = Analysis::new(harness, rows.clone(), &HashSet::new());
        prop_assert_eq!(tips(&analysis), [(ids[9].clone(), 4)]);
        let want: Vec<&str> =
            std::iter::once("atuin-meta-s").chain(ids.iter().map(String::as_str)).collect();
        prop_assert_eq!(path(&analysis, &ids[9]), want);
        let again = Analysis::new(harness, shuffled(rows, seed), &HashSet::new());
        prop_assert_eq!(analysis.heads(), again.heads());
    }
}

/// A copy on this machine holding `held` (the last its tip, unless `tip` says otherwise), with
/// `merged` rows folded into its tip's line.
fn local(held: &[&str], tip: Option<&str>, merged: &[&str]) -> LocalTip {
    let tip = tip.or(held.last().copied()).map(str::to_owned);
    let merged: std::collections::HashMap<String, String> =
        merged.iter().map(|m| ((*m).to_owned(), tip.clone().unwrap_or_default())).collect();
    LocalTip {
        native_path: std::path::PathBuf::new(),
        known_source_ids: held
            .iter()
            .map(|h| (*h).to_owned())
            .chain(merged.keys().cloned())
            .collect(),
        merged,
        tip_source_id: tip,
        stamp: Stamp::of(b""),
        modified: None,
        cwd: None,
        unswitchable: None,
    }
}

/// The base, then a2 and u3 on host 1, and a fork off a1 from host 2.
const GROWN: &[Row<'static>] = &[
    ("u1", None, 1, 0, Prompt),
    ("a1", Some("u1"), 1, 1, Reply),
    ("t1", Some("a1"), 1, 2, Tool),
    ("a2", Some("t1"), 1, 3, Reply),
    ("u3", Some("a2"), 1, 4, Prompt),
    ("u9", Some("a1"), 2, 5, Prompt),
];

#[rstest]
#[case::behind(local(&["u1", "a1"], None, &[]), "u3", Some(&["t1", "a2", "u3"][..]))]
#[case::behind_past_rows_merged_into_the_tip(local(&["u1", "a1"], None, &["t1"]), "u3", Some(&["a2", "u3"][..]))]
#[case::up_to_date(local(&["u1", "a1", "t1", "a2", "u3"], None, &[]), "u3", Some(&[][..]))]
#[case::on_another_line(local(&["u1", "a1", "t1", "a2"], None, &[]), "u9", None)]
#[case::went_on_here(local(&["u1", "a1", "u5"], None, &[]), "u3", None)]
#[case::rewound_here(local(&["u1", "a1", "t1", "a2"], Some("a1"), &[]), "u3", None)]
#[case::empty(local(&[], None, &[]), "u3", None)]
fn a_copy_fast_forwards_only_along_the_heads_line(
    #[case] local: LocalTip,
    #[case] head: &str,
    #[case] behind: Option<&[&str]>,
) {
    let analysis = analyse(CC, GROWN);
    let found = match analysis.fast_forward(&SourceId::from(head.to_owned()), &local) {
        FastForward::Elsewhere => None,
        FastForward::NotBehind => Some(Vec::new()),
        FastForward::Behind(rows) => Some(rows.into_iter().map(|r| r.source_id).collect()),
    };
    assert_eq!(found, behind.map(|rows| rows.iter().map(|r| (*r).to_owned()).collect::<Vec<_>>()));
}

/// A Codex session's rows with a patch beside the line, hanging from its call.
const PATCHED: &[Row<'static>] = &[
    ("u1", None, 1, 0, Prompt),
    ("a1", Some("u1"), 1, 1, Reply),
    ("c1", Some("a1"), 1, 2, Tool),
    ("patch", Some("c1"), 1, 3, Patched),
    ("o1", Some("c1"), 1, 4, Tool),
    ("a2", Some("o1"), 1, 5, Reply),
];

/// A copy fast-forwarded past a call gets the patch beside it too, unless it holds it already.
#[rstest]
#[case::behind_the_call(local(&["u1", "a1"], None, &[]), &["c1", "patch", "o1", "a2"][..])]
#[case::at_the_call(local(&["u1", "a1", "c1"], None, &[]), &["patch", "o1", "a2"][..])]
#[case::holding_the_patch(local(&["u1", "a1", "c1", "patch"], Some("c1"), &[]), &["o1", "a2"][..])]
#[case::up_to_date(local(&["u1", "a1", "c1", "patch", "o1", "a2"], None, &[]), &[][..])]
fn a_fast_forward_takes_the_patches_beside_the_line(
    #[case] local: LocalTip,
    #[case] behind: &[&str],
) {
    let analysis = analyse(CODEX, PATCHED);
    let found = match analysis.fast_forward(&SourceId::from("a2".to_owned()), &local) {
        FastForward::Elsewhere => panic!("not on the head's line"),
        FastForward::NotBehind => Vec::new(),
        FastForward::Behind(rows) => rows.into_iter().map(|r| r.source_id).collect(),
    };
    assert_eq!(found, behind);
}

/// Rows of one moment sort by id, which can put a row before its parent: a fast-forward keeps
/// them in the order the line links them.
#[rstest]
fn a_fast_forward_keeps_the_lines_order() {
    let rows: &[Row<'static>] = &[
        ("u1", None, 1, 0, Prompt),
        ("a1", Some("u1"), 1, 1, Reply),
        ("z2", Some("a1"), 1, 2, Tool),
        ("b3", Some("z2"), 1, 2, Reply),
    ];
    let analysis = analyse(CC, rows);
    let FastForward::Behind(found) =
        analysis.fast_forward(&SourceId::from("b3".to_owned()), &local(&["u1", "a1"], None, &[]))
    else {
        panic!("behind the head");
    };
    let found: Vec<String> = found.into_iter().map(|r| r.source_id).collect();
    assert_eq!(found, ["z2", "b3"]);
}

/// A copy is held whole by sync only when every row of it is synced, its own line's and those
/// merged into its lines alike, wherever they are in the tree.
#[rstest]
#[case::on_the_heads_line(local(&["u1", "a1", "t1", "a2", "u3"], None, &[]), true)]
#[case::on_another_line(local(&["u1", "a1", "u9"], None, &[]), true)]
#[case::a_row_not_synced(local(&["u1", "a1", "u5"], None, &[]), false)]
#[case::a_merged_row_not_synced(local(&["u1", "a1"], None, &["t5"]), false)]
#[case::empty(local(&[], None, &[]), true)]
fn a_copy_is_held_by_sync_only_whole(#[case] local: LocalTip, #[case] held: bool) {
    assert_eq!(analyse(CC, GROWN).holds_all(&local), held);
}

/// A Pi session from before ids (its first prompts and replies content-addressed, so no node),
/// then ids, diverged off a1: host 2's side, a reply of it with no id, and a title host 2 named.
const PRE_IDS: &[Row<'static>] = &[
    ("syn-p0", None, 1, 0, Prompt),
    ("syn-r0", None, 1, 1, Reply),
    ("u1", None, 1, 2, Prompt),
    ("a1", Some("u1"), 1, 3, Reply),
    ("syn-r1", None, 1, 4, Reply),
    ("u2", Some("a1"), 1, 5, Prompt),
    ("syn-r2", None, 1, 6, Reply),
    ("v2", Some("a1"), 2, 10, Prompt),
    ("b2", Some("v2"), 2, 11, Reply),
    ("syn-r3", None, 2, 12, Reply),
    ("syn-title", None, 2, 13, Title),
    ("syn-c3", None, 2, 14, Custom),
];

/// The rows for a branch are its path with the rows off the tree that go with it: those before
/// any row of the tree, those following on from a row on the path (by their host's row before
/// them), and session metadata wherever it is; never another branch's own, even context an
/// extension gave the model, which is no metadata.
#[rstest]
#[case::host_2s(
    "b2",
    &["syn-p0", "syn-r0", "u1", "a1", "syn-r1", "v2", "b2", "syn-r3", "syn-title", "syn-c3"]
)]
#[case::host_1s("u2", &["syn-p0", "syn-r0", "u1", "a1", "syn-r1", "u2", "syn-r2", "syn-title"])]
#[case::before_the_split("a1", &["syn-p0", "syn-r0", "u1", "a1", "syn-r1", "syn-title"])]
#[case::no_node("syn-r1", &[])]
#[case::not_stored("nope", &[])]
fn a_branchs_rows_hold_what_goes_with_it(#[case] head: &str, #[case] want: &[&str]) {
    let analysis = analyse(HarnessKind::Pi, PRE_IDS);
    assert!(analysis.diverged());
    let rows: Vec<&str> = analysis
        .rows_for(&SourceId::from(head.to_owned()))
        .iter()
        .map(|m| m.source_id.as_ref())
        .collect();
    assert_eq!(rows, want);
}

/// Host 2 joins a session host 1 started with rows from before ids (its own pi), then branches
/// off a1 with ids: its rows from before ids go with its own branch, not host 1's, though host 1
/// wrote the row of the tree before them.
const HOST_2_PRE_IDS: &[Row<'static>] = &[
    ("u1", None, 1, 0, Prompt),
    ("a1", Some("u1"), 1, 1, Reply),
    ("u2", Some("a1"), 1, 2, Prompt),
    ("syn-p2", None, 2, 3, Prompt),
    ("syn-r2", None, 2, 4, Reply),
    ("a2", Some("u2"), 1, 5, Reply),
    ("v2", Some("a1"), 2, 6, Prompt),
    ("b2", Some("v2"), 2, 7, Reply),
];

#[rstest]
#[case::host_2s("b2", &["u1", "a1", "syn-p2", "syn-r2", "v2", "b2"])]
#[case::host_1s("a2", &["u1", "a1", "u2", "a2"])]
fn a_hosts_rows_before_its_first_node_go_with_its_branch(
    #[case] head: &str,
    #[case] want: &[&str],
) {
    let analysis = analyse(HarnessKind::Pi, HOST_2_PRE_IDS);
    assert!(analysis.diverged());
    let rows: Vec<&str> = analysis
        .rows_for(&SourceId::from(head.to_owned()))
        .iter()
        .map(|m| m.source_id.as_ref())
        .collect();
    assert_eq!(rows, want);
}

/// A Codex patch's row hangs beside the line, from the call it patched: it goes with the
/// branch that call is on, and is no head of its own.
#[rstest]
#[case::its_branch("r1", &["p0", "r0", "c1", "patch", "o1", "r1"])]
#[case::the_other("r2", &["p0", "r0", "p2", "r2"])]
fn a_patch_beside_the_line_goes_with_its_calls_branch(#[case] head: &str, #[case] want: &[&str]) {
    let rows: &[Row<'static>] = &[
        ("p0", None, 1, 0, Prompt),
        ("r0", Some("p0"), 1, 1, Reply),
        ("c1", Some("r0"), 1, 2, Tool),
        ("patch", Some("c1"), 1, 3, Patched),
        ("o1", Some("c1"), 1, 4, Tool),
        ("r1", Some("o1"), 1, 5, Reply),
        ("p2", Some("r0"), 2, 6, Prompt),
        ("r2", Some("p2"), 2, 7, Reply),
    ];
    let analysis = analyse(CODEX, rows);
    let mut heads: Vec<String> = tips(&analysis).into_iter().map(|(tip, _)| tip).collect();
    heads.sort();
    assert_eq!(heads, ["r1", "r2"]);
    let got: Vec<&str> = analysis
        .rows_for(&SourceId::from(head.to_owned()))
        .iter()
        .map(|m| m.source_id.as_ref())
        .collect();
    assert_eq!(got, want);
}

/// A Hermes session `/undo`ne on one host and gone on with. The undone turn, u2 and a2, hangs from
/// a1 as a dead end. The new turn, from u3 on, hangs from a1 too. One host wrote both, so the
/// session didn't diverge. A call of the new turn has two results: the second hangs from the call
/// beside the first, a twig with nothing substantive.
const UNDONE: &[Row<'static>] = &[
    ("syn-title", None, 1, 0, Title),
    ("u1", None, 1, 1, Prompt),
    ("a1", Some("u1"), 1, 2, Reply),
    ("u2", Some("a1"), 1, 3, Prompt),
    ("a2", Some("u2"), 1, 4, Reply),
    ("u3", Some("a1"), 1, 5, Prompt),
    ("c3", Some("u3"), 1, 6, Tool),
    ("t3", Some("c3"), 1, 7, Tool),
    ("t3b", Some("c3"), 1, 8, Tool),
    ("a3", Some("t3"), 1, 9, Reply),
];

/// The branch a harness resuming one branch alone keeps: the newest head's rows, the twig its
/// path leaves out among them, the title with them, and none of the undone turn.
#[rstest]
fn a_branchs_rows_keep_its_twigs_and_leave_the_undone_turn() {
    let analysis = analyse(HarnessKind::Hermes, UNDONE);
    assert!(!analysis.diverged(), "a rewind on one host is no divergence");
    let newest = analysis.heads()[0].source_id.clone();
    assert_eq!(newest.as_ref(), "a3");
    let ids = |rows: Vec<&Message>| -> Vec<String> {
        rows.iter().map(|m| m.source_id.to_string()).collect()
    };
    assert_eq!(ids(analysis.path_to(&newest)), ["u1", "a1", "u3", "c3", "t3", "a3"]);
    assert_eq!(ids(analysis.branch_rows(&newest)), [
        "syn-title",
        "u1",
        "a1",
        "u3",
        "c3",
        "t3",
        "t3b",
        "a3"
    ]);
    // The undone turn's own branch, and nothing of the new one.
    assert_eq!(ids(analysis.branch_rows(&SourceId::from("a2".to_owned()))), [
        "syn-title",
        "u1",
        "a1",
        "u2",
        "a2"
    ]);
    assert!(analysis.branch_rows(&SourceId::from("nope".to_owned())).is_empty());
}

/// A Kimi Code turn undone with nothing in its place: the undo marker hangs from the turn before
/// it, so the session goes on from there and the withdrawn reply is no head.
#[rstest]
fn a_kimi_undo_without_a_replacement_withdraws_its_tip() {
    let analysis = analyse(HarnessKind::Kimi, &[
        ("p1", None, 1, 0, Prompt),
        ("r1", Some("p1"), 1, 1, Reply),
        ("p2", Some("r1"), 1, 2, Prompt),
        ("r2", Some("p2"), 1, 3, Reply),
        ("r2", Some("r1"), 1, 4, Undo),
    ]);
    assert_eq!(tips(&analysis), [(format!("{UNDO_PREFIX}r2"), 2)]);
}

/// Two Kimi Code turns undone one after the other: the first undo's marker hangs inside the range
/// the second withdrew, so the session goes on from the first turn.
#[rstest]
fn consecutive_kimi_undos_withdraw_every_turn() {
    let analysis = analyse(HarnessKind::Kimi, &[
        ("p1", None, 1, 0, Prompt),
        ("r1", Some("p1"), 1, 1, Reply),
        ("p2", Some("r1"), 1, 2, Prompt),
        ("r2", Some("p2"), 1, 3, Reply),
        ("p3", Some("r2"), 1, 4, Prompt),
        ("r3", Some("p3"), 1, 5, Reply),
        ("r3", Some("r2"), 1, 6, Undo),
        ("r2", Some("r1"), 1, 7, Undo),
    ]);
    assert_eq!(tips(&analysis), [(format!("{UNDO_PREFIX}r2"), 2)]);
}
