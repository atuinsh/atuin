use std::collections::HashSet;
use std::path::{Path, PathBuf};

use atuin_client::ai_session::{
    AiSessionDatabase, HarnessKind, HarnessSession, Message, NativeSessionId, SourceId,
};
use atuin_common::harnesstools::session::{Content, Role};
use atuin_domain::record::{HostId, RecordId};
use jiff::{SignedDuration, Timestamp};
use rstest::{fixture, rstest};
use uuid::Uuid;

use super::{Fact, MOST_CHARS, Place, facts, newest_held, newest_of_thread, note, place_of};

fn host(n: u128) -> HostId {
    HostId(Uuid::from_u128(n))
}

fn place(host_n: u128, cwd: &str, branch: Option<&str>) -> Place {
    Place {
        host: Some(host(host_n)),
        cwd: Some(PathBuf::from(cwd)),
        branch: branch.map(str::to_owned),
    }
}

/// Where the session resumes in these tests: host 1, in `/src/atuin` on `main`.
#[fixture]
fn here() -> Place {
    place(1, "/src/atuin", Some("main"))
}

#[rstest]
#[case::the_same_place(place(1, "/src/atuin", Some("main")), &[])]
#[case::a_subdirectory_of_it(place(1, "/src/atuin/crates", Some("main")), &[])]
#[case::another_machine(place(2, "/src/atuin", Some("main")), &[Fact::OtherMachine])]
#[case::another_directory(
    place(1, "/home/b/atuin", Some("main")),
    &[Fact::Directory { was: Path::new("/home/b/atuin"), now: Path::new("/src/atuin") }],
)]
#[case::a_parent_directory(
    place(1, "/src", Some("main")),
    &[Fact::Directory { was: Path::new("/src"), now: Path::new("/src/atuin") }],
)]
#[case::another_branch(
    place(1, "/src/atuin", Some("feat/x")),
    &[Fact::Branch { was: "feat/x", now: "main" }],
)]
#[case::all_of_them(
    place(2, "/home/b/atuin", Some("feat/x")),
    &[
        Fact::OtherMachine,
        Fact::Directory { was: Path::new("/home/b/atuin"), now: Path::new("/src/atuin") },
        Fact::Branch { was: "feat/x", now: "main" },
    ],
)]
fn facts_say_what_differs(here: Place, #[case] last: Place, #[case] want: &[Fact<'_>]) {
    assert_eq!(facts(&last, &here), want);
}

/// A part of a place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Host,
    Cwd,
    Branch,
}

impl Part {
    fn forget(self, place: &mut Place) {
        match self {
            Self::Host => place.host = None,
            Self::Cwd => place.cwd = None,
            Self::Branch => place.branch = None,
        }
    }

    fn of(fact: &Fact<'_>) -> Self {
        match fact {
            Fact::OtherMachine => Self::Host,
            Fact::Directory { .. } => Self::Cwd,
            Fact::Branch { .. } => Self::Branch,
        }
    }
}

/// A part that either place doesn't know can't be said to differ.
#[rstest]
fn unknown_parts_are_left_out(
    mut here: Place,
    #[values(Part::Host, Part::Cwd, Part::Branch)] unknown: Part,
    #[values(true, false)] unknown_here: bool,
) {
    let mut last = place(2, "/home/b/atuin", Some("feat/x"));
    unknown.forget(if unknown_here {
        &mut here
    } else {
        &mut last
    });
    let found = facts(&last, &here);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found.iter().all(|fact| Part::of(fact) != unknown), "{found:?}");
}

/// When the session last ran in the note tests: 14 minutes before [`NOW`].
const RAN_AT: Timestamp = Timestamp::constant(1_800_000_000, 0);

/// When the note tests resume the session.
const NOW: Timestamp = Timestamp::constant(1_800_000_840, 0);

#[rstest]
fn no_facts_make_no_note() {
    assert_eq!(note(&[], RAN_AT, NOW), None);
}

#[rstest]
fn a_note_says_when_the_session_last_ran() {
    let text = note(&[Fact::OtherMachine], RAN_AT, NOW).unwrap();
    assert!(text.contains("It last ran 14 minutes ago, at 2027-01-15 08:00:00 UTC."), "{text}");
}

/// Claude Code leaves out context that is the same as context it already gave, so a session that
/// moves back to where it ran before needs a note of its own.
#[rstest]
fn notes_from_different_runs_differ() {
    let later = RAN_AT + SignedDuration::from_secs(1);
    assert_ne!(note(&[Fact::OtherMachine], RAN_AT, NOW), note(&[Fact::OtherMachine], later, NOW));
}

#[rstest]
fn a_note_says_each_fact() {
    let facts = [
        Fact::OtherMachine,
        Fact::Directory {
            was: Path::new("/home/b/atuin"),
            now: Path::new("/src/atuin"),
        },
        Fact::Branch {
            was: "feat/x",
            now: "main",
        },
    ];
    let text = note(&facts, RAN_AT, NOW).unwrap();
    assert!(text.starts_with("[atuin] "), "{text}");
    assert!(text.contains("another machine"), "{text}");
    assert!(text.contains("/home/b/atuin") && text.contains("/src/atuin"), "{text}");
    assert!(text.contains("`feat/x`") && text.contains("`main`"), "{text}");
}

#[rstest]
fn a_long_note_is_cut_to_the_limit() {
    let long = format!("/{}", "é".repeat(MOST_CHARS * 2));
    let facts = [Fact::Directory {
        was: Path::new(&long),
        now: Path::new("/src/atuin"),
    }];
    let text = note(&facts, RAN_AT, NOW).unwrap();
    assert_eq!(text.chars().count(), MOST_CHARS);
    assert!(text.ends_with('…'), "{text}");
}

fn handle(harness: HarnessKind, id: &str) -> HarnessSession {
    HarnessSession {
        harness,
        session: NativeSessionId::from(id.to_owned()),
    }
}

/// A row of `session` captured on host `host_n` at second `at`, with the directory and branch it
/// names, if any.
fn row(
    session: &HarnessSession,
    id: &str,
    at: i64,
    host_n: u128,
    cwd: Option<&str>,
    branch: Option<&str>,
) -> Message {
    Message::builder()
        .id(RecordId(atuin_common::utils::uuid_v7()))
        .session(session.clone())
        .source_id(SourceId::from(id.to_owned()))
        .timestamp(Timestamp::UNIX_EPOCH + SignedDuration::from_secs(at))
        .role(Role::User)
        .content(vec![Content::Text("x".to_owned())])
        .cwd(cwd.map(PathBuf::from))
        .git_branch(branch.map(str::to_owned))
        .host(Some(host(host_n)))
        .build()
}

#[fixture]
async fn db() -> AiSessionDatabase {
    AiSessionDatabase::in_memory().await.unwrap()
}

async fn stored(db: &AiSessionDatabase, rows: &[Message]) {
    for row in rows {
        db.append(row).await.unwrap();
    }
}

async fn tip(db: &AiSessionDatabase, session: &HarnessSession, id: &str) -> Message {
    db.message(session, &SourceId::from(id.to_owned())).await.unwrap().unwrap()
}

/// A tip that names its directory says where it ran, with its own branch.
#[rstest]
#[tokio::test]
async fn a_tip_that_names_its_directory_is_where_it_ran(#[future] db: AiSessionDatabase) {
    let db = db.await;
    let session = handle(HarnessKind::ClaudeCode, "s");
    stored(&db, &[
        row(&session, "a", 0, 1, Some("/old"), Some("old")),
        row(&session, "b", 1, 2, Some("/home/b/atuin"), Some("feat/x")),
    ])
    .await;
    let found = place_of(&db, &session, tip(&db, &session, "b").await).await;
    assert_eq!(found, place(2, "/home/b/atuin", Some("feat/x")));
}

/// A tip that names no directory takes it, and its branch, from the newest earlier row of its
/// own machine. A later row, or one from another machine, doesn't count.
#[rstest]
#[tokio::test]
async fn a_tip_without_a_directory_takes_its_machines_last_one(#[future] db: AiSessionDatabase) {
    let db = db.await;
    let session = handle(HarnessKind::Codex, "t");
    stored(&db, &[
        row(&session, "meta", 0, 2, Some("/home/b/first"), Some("main")),
        row(&session, "turn", 1, 2, Some("/home/b/atuin"), None),
        row(&session, "elsewhere", 2, 3, Some("/other"), Some("other")),
        row(&session, "reply", 3, 2, None, None),
        row(&session, "later", 4, 2, Some("/later"), Some("later")),
    ])
    .await;
    let found = place_of(&db, &session, tip(&db, &session, "reply").await).await;
    assert_eq!(found, Place {
        host: Some(host(2)),
        cwd: Some(PathBuf::from("/home/b/atuin")),
        branch: None,
    });
}

/// A tip whose machine named no directory before it says only which machine it ran on.
#[rstest]
#[tokio::test]
async fn a_tip_with_no_directory_known_says_only_its_machine(#[future] db: AiSessionDatabase) {
    let db = db.await;
    let session = handle(HarnessKind::Codex, "t");
    stored(&db, &[
        row(&session, "elsewhere", 0, 3, Some("/other"), None),
        row(&session, "reply", 1, 2, None, None),
    ])
    .await;
    let found = place_of(&db, &session, tip(&db, &session, "reply").await).await;
    assert_eq!(found, Place {
        host: Some(host(2)),
        cwd: None,
        branch: None,
    });
}

/// A reverted Codex thread is stored as a session for each rollout: the newest row of any of them
/// is the thread's. Another thread whose id starts the same, or another agent's session, doesn't
/// count.
#[rstest]
#[tokio::test]
async fn a_codex_threads_newest_row_is_found_in_any_of_its_rollouts(
    #[future] db: AiSessionDatabase,
) {
    let db = db.await;
    let thread = handle(HarnessKind::Codex, "019a");
    let segment = handle(HarnessKind::Codex, "019a_0002");
    let lookalike = handle(HarnessKind::Codex, "019ab");
    let claude = handle(HarnessKind::ClaudeCode, "019a");
    stored(&db, &[
        row(&thread, "first", 0, 1, Some("/a"), None),
        row(&segment, "second", 1, 1, Some("/a"), None),
        row(&lookalike, "lookalike", 5, 1, Some("/a"), None),
        row(&claude, "claude", 6, 1, Some("/a"), None),
    ])
    .await;
    let (session, newest) = newest_of_thread(&db, "019a").await.unwrap();
    assert_eq!(session, segment);
    assert_eq!(newest.source_id, SourceId::from("second".to_owned()));
}

#[rstest]
#[tokio::test]
async fn a_codex_thread_not_captured_has_no_newest_row(#[future] db: AiSessionDatabase) {
    assert!(newest_of_thread(&db.await, "019a").await.is_none());
}

/// The copy goes on from its newest row that capture stored. A newer row of another machine's
/// branch isn't the copy's, and a row the agent wrote as it resumed isn't stored yet.
#[rstest]
#[case::the_newest_of_any_rollout(&["first", "second", "resuming"], Some(("019a_0002", "second")))]
#[case::an_older_row(&["first"], Some(("019a", "first")))]
#[case::nothing_stored(&["resuming"], None)]
#[tokio::test]
async fn a_copy_goes_on_from_its_newest_stored_row(
    #[future] db: AiSessionDatabase,
    #[case] held: &[&str],
    #[case] want: Option<(&str, &str)>,
) {
    let db = db.await;
    let thread = handle(HarnessKind::Codex, "019a");
    let segment = handle(HarnessKind::Codex, "019a_0002");
    stored(&db, &[
        row(&thread, "first", 0, 1, Some("/a"), None),
        row(&segment, "second", 1, 1, Some("/a"), None),
        row(&thread, "their-branch", 2, 2, Some("/b"), None),
    ])
    .await;
    let held: HashSet<String> = held.iter().map(|id| (*id).to_owned()).collect();
    let found = newest_held(&db, &[thread, segment], &held).await;
    let found = found.map(|(session, row)| {
        (session.session.as_ref().to_owned(), row.source_id.as_ref().to_owned())
    });
    assert_eq!(found.as_ref().map(|(s, r)| (s.as_str(), r.as_str())), want);
}
