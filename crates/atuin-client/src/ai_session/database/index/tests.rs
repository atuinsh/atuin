use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use atuin_common::fs::lock::{LockMode, LockOptions};
use futures::TryStreamExt as _;
use proptest::prelude::*;
use rstest::{fixture, rstest};
use tempfile::TempDir;

use super::super::tests::{host, message_in, sample_handle, search, search_in, tree_row};
use super::super::{AiSessionDatabase, QueryTerms};
use super::worker::Held;
use super::{Cache, Candidates, Commit, FIELDS, FORMAT, IndexDir, Scope, worker};
use crate::ai_session::{SearchTerms, SessionFilter, ThreadDeletion};

#[fixture]
fn home() -> TempDir {
    tempfile::tempdir().unwrap()
}

async fn writer(home: &TempDir) -> AiSessionDatabase {
    let mut db = AiSessionDatabase::open(home.path().join("threads.db")).await.unwrap();
    // Drive publication explicitly to test queries between SQLite and Tantivy commits.
    db.indexer = None;
    db
}

async fn publish(home: &TempDir) -> Commit {
    refresh(home, true).await
}

async fn refresh(home: &TempDir, validate: bool) -> Commit {
    try_refresh(home, validate).await.unwrap()
}

/// Run the worker once. An empty database has no index.
async fn try_refresh(home: &TempDir, validate: bool) -> Option<Commit> {
    refresh_held(home, validate, &mut None).await
}

/// Run the worker once more, with the index that it kept open.
async fn refresh_held(home: &TempDir, validate: bool, held: &mut Option<Held>) -> Option<Commit> {
    let path = home.path().join("threads.db");
    let root = IndexDir::of(&path);
    atuin_common::fs::private::ensure_private_dir(&root).await.unwrap();
    let (_wake, stop) = tokio::sync::watch::channel(());
    *held =
        worker::refresh(&path, &root, validate, &stop, &Default::default(), held.take()).unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();
    let commit = Commit::read(&conn).unwrap()?;
    let index = tantivy::Index::open_in_dir(commit.path(&root)).unwrap();
    assert_eq!(commit.open(&index).unwrap().unwrap().0, commit);
    Some(commit)
}

#[rstest]
#[tokio::test]
async fn the_worker_publishes_searchable_rows_for_an_independent_reader(home: TempDir) {
    let path = home.path().join("threads.db");
    let db = AiSessionDatabase::open(&path).await.unwrap();
    let reader = AiSessionDatabase::open_read_only(&path).await.unwrap();
    db.append(&message_in(&sample_handle(), 1, "running the telescope")).await.unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let index = reader.reader.index.clone();
            let (through, hits) = reader
                .reader
                .run(move |conn| {
                    let Candidates { through, hits, .. } = index.snapshot(conn)?.candidates(
                        &QueryTerms::parse(&SearchTerms::Typed("tele".into())),
                        Scope::Body,
                        None,
                    );
                    Ok((through, hits.collect::<Vec<_>>()))
                })
                .await
                .unwrap();
            if through == 1 {
                assert_eq!(hits.len(), 1);
                assert_eq!(hits[0], 1);
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(search(&reader, "telescope").await.len(), 1);
}

#[rstest]
#[case::short(0)]
#[case::long(1000)]
#[tokio::test]
async fn phrases_prefixes_and_filters_survive_publication(home: TempDir, #[case] padding: usize) {
    let db = writer(&home).await;
    let session = sample_handle();
    let mut msg = message_in(
        &session,
        1,
        &format!("{}Café — build failed at crates/atuin", "padding ".repeat(padding)),
    );
    msg.session_title = Some("Compiler".into());
    msg.git_branch = Some("wisteria".into());
    db.append(&msg).await.unwrap();
    let mut other = message_in(&session, 2, "build passed and then failed");
    other.session_title = msg.session_title.clone();
    db.append(&other).await.unwrap();
    for committed in [false, true] {
        if committed {
            publish(&home).await;
        }
        for query in ["cafe", "compiler wisteria", "compiler cafe", "crates/at", "cafe\0build"] {
            assert_eq!(search(&db, query).await.len(), 1, "{query}");
        }
        for query in ["crates/at ", "cafe-failed", "failed-build"] {
            assert!(search(&db, query).await.is_empty(), "{query}");
        }
        let hits =
            search_in(&db, &["build failed"], None, false).try_collect::<Vec<_>>().await.unwrap();
        assert_eq!(hits[0].message_index, 0);
        assert_eq!(
            search_in(&db, &["absent", "caf"], None, true)
                .try_collect::<Vec<_>>()
                .await
                .unwrap()
                .len(),
            1
        );
        let filter = SessionFilter {
            branch: Some("different".into()),
            ..SessionFilter::default()
        };
        assert!(
            db.search(SearchTerms::Typed("cafe".into()), &filter, 10)
                .try_collect::<Vec<_>>()
                .await
                .unwrap()
                .is_empty()
        );
    }
}

#[rstest]
#[case::beyond_default(100)]
#[case::hundreds(700)]
#[case::beyond_what_tantivy_expands(17_000)]
#[tokio::test]
async fn broad_prefixes_include_late_terms(home: TempDir, #[case] count: usize) {
    let db = writer(&home).await;
    let mut text = "padding ".repeat(1000);
    for i in 0..count {
        text.push_str(&format!("co{i} "));
    }
    text.push_str("look cobalt");
    db.append(&message_in(&sample_handle(), 0, &text)).await.unwrap();
    publish(&home).await;
    // A scan would find the same, so check that the index answers.
    let conn = rusqlite::Connection::open(home.path().join("threads.db")).unwrap();
    let query = QueryTerms::parse(&SearchTerms::Typed("look-co".into()));
    let found = db.reader.index.snapshot(&conn).unwrap().candidates(&query, Scope::Body, None);
    assert_eq!((found.through, found.hits.collect::<Vec<_>>()), (1, vec![1]));
    assert_eq!(search(&db, "look-co").await.len(), 1);
    assert!(search(&db, "cobalt-co").await.is_empty());
}

#[rstest]
#[tokio::test]
async fn unpublished_changes_override_older_hits_and_a_reset_can_reuse_ids(home: TempDir) {
    let db = writer(&home).await;
    let reader = AiSessionDatabase::open_read_only(home.path().join("threads.db")).await.unwrap();
    let s = sample_handle();
    let mut first = message_in(&s, 0, "oldbody");
    first.session_title = Some("sunflower".into());
    db.append(&first).await.unwrap();
    let before = publish(&home).await;
    assert_eq!(search(&reader, "sunflower").await.len(), 1);
    let mut second = message_in(&s, 1, "newbody");
    second.session_title = Some("lilac".into());
    db.append(&second).await.unwrap();
    for committed in [false, true] {
        if committed {
            let after = publish(&home).await;
            assert_eq!(before.directory, after.directory);
            assert_eq!(after.through, 2);
        }
        assert!(search(&reader, "sunflower").await.is_empty());
        assert_eq!(search(&reader, "lilac").await.len(), 1);
        assert_eq!(search(&reader, "newbody").await.len(), 1);
        assert_eq!(search(&reader, "oldbody").await.len(), 1);
    }
    db.reset().await.unwrap();
    db.append(&message_in(&s, 2, "replacement")).await.unwrap();
    assert!(search(&reader, "oldbody").await.is_empty());
    assert_eq!(search(&reader, "replacement").await.len(), 1);
    assert_ne!(before.directory, publish(&home).await.directory);
    assert!(search(&reader, "oldbody").await.is_empty());
}

#[rstest]
#[tokio::test]
async fn a_later_message_cannot_restore_a_deleted_title(
    home: TempDir,
    #[values(true, false)] missing: bool,
) {
    let db = writer(&home).await;
    let s = sample_handle();
    let mut first = message_in(&s, 0, "before");
    first.session_title = Some("obsolete".to_owned());
    let mut next = message_in(&s, 1, "after");
    next.session_title = first.session_title.clone();
    // A peer independently minted an earlier id. It can arrive before or after the deletion.
    next.atuin_id = Some(crate::ai_session::AtuinSessionId::default());
    if missing {
        // Another host sent the later snapshot and an empty slot for the deleted row.
        db.append(&next).await.unwrap();
        publish(&home).await;
        assert_eq!(search(&db, "obsolete").await.len(), 1);
    } else {
        db.append(&first).await.unwrap();
    }
    let original = crate::ai_session::AtuinSessionId::mint(first.timestamp);
    db.apply_deletion(ThreadDeletion::Message {
        session: s.clone(),
        source_id: first.source_id,
        parent_source_id: None,
        atuin_id: Some(original),
        cwd_at: None,
        calls: Vec::new(),
    })
    .await
    .unwrap();
    assert_eq!(db.capture_context(&s).await.unwrap().atuin_id, Some(original));
    if !missing {
        db.append(&next).await.unwrap();
    }
    next.id = atuin_domain::record::RecordId(atuin_common::utils::uuid_v7());
    db.append(&next).await.unwrap();
    let session = db.get_session(&s).await.unwrap().unwrap();
    assert_eq!(session.title, None);
    assert_eq!(session.atuin_id, original);
    publish(&home).await;
    assert!(search(&db, "obsolete").await.is_empty());
    assert_eq!(search(&db, "after").await.len(), 1);
}

#[rstest]
#[tokio::test]
async fn removing_interleaved_sessions_preserves_other_search_hits(home: TempDir) {
    let db = writer(&home).await;
    let mut remove = Vec::new();
    for i in 0..16 {
        let mut session = sample_handle();
        session.session = format!("thread-{i}").into();
        let word = if i % 2 == 0 {
            "deleted"
        } else {
            "retained"
        };
        let mut line = message_in(&session, i, word);
        line.session_title = Some(format!("title{word}"));
        db.append(&line).await.unwrap();
        if i % 2 == 0 {
            remove.push(session);
        }
    }
    let before = publish(&home).await;
    for term in ["deleted", "titledeleted", "retained", "titleretained"] {
        assert_eq!(search(&db, term).await.len(), 8, "{term}");
    }
    db.apply_deletion(ThreadDeletion::Threads(remove)).await.unwrap();
    let after = publish(&home).await;
    assert_eq!(before.directory, after.directory);
    for word in ["retained", "titleretained"] {
        assert_eq!(search(&db, word).await.len(), 8, "{word}");
    }
    let conn = rusqlite::Connection::open(home.path().join("threads.db")).unwrap();
    let index = db.reader.index.snapshot(&conn).unwrap();
    for (word, scope) in [("deleted", Scope::Body), ("titledeleted", Scope::Session)] {
        let query = QueryTerms::parse(&SearchTerms::Typed(word.to_owned()));
        assert_eq!(index.candidates(&query, scope, None).hits.count(), 0);
    }
}

#[rstest]
#[tokio::test]
async fn deletions_remove_hits_across_commits_without_replacing_the_index(home: TempDir) {
    let db = writer(&home).await;
    let reader = AiSessionDatabase::open_read_only(home.path().join("threads.db")).await.unwrap();
    let s = sample_handle();
    let mut keep = message_in(&s, 0, "preserved");
    keep.session_title = None;
    db.append(&keep).await.unwrap();
    let line = message_in(&s, 1, "discarded");
    db.append(&line).await.unwrap();
    let mut other = s.clone();
    other.session = "another".to_owned().into();
    let mut last = message_in(&other, 2, "removed");
    last.session_title = Some("forgotten".to_owned());
    db.append(&last).await.unwrap();
    let before = publish(&home).await;
    for word in ["discarded", "removed", "forgotten", "preserved"] {
        assert_eq!(search(&reader, word).await.len(), 1);
    }
    db.apply_deletion(ThreadDeletion::Message {
        session: s.clone(),
        source_id: line.source_id,
        parent_source_id: None,
        atuin_id: None,
        cwd_at: None,
        calls: Vec::new(),
    })
    .await
    .unwrap();
    db.apply_deletion(ThreadDeletion::Threads(vec![other.clone()])).await.unwrap();
    other.session = "replacement".to_owned().into();
    db.append(&message_in(&other, 3, "replacement")).await.unwrap();
    for committed in [false, true] {
        if committed {
            let after = publish(&home).await;
            assert_eq!(before.directory, after.directory);
            let conn = rusqlite::Connection::open(home.path().join("threads.db")).unwrap();
            let index = reader.reader.index.snapshot(&conn).unwrap();
            for word in ["discarded", "removed"] {
                let query = QueryTerms::parse(&SearchTerms::Typed(word.to_owned()));
                assert_eq!(index.candidates(&query, Scope::Body, None).hits.count(), 0);
            }
        }
        for word in ["discarded", "removed", "forgotten"] {
            assert!(search(&reader, word).await.is_empty(), "{word}");
        }
        for word in ["preserved", "replacement"] {
            assert_eq!(search(&reader, word).await.len(), 1);
        }
    }
}

#[rstest]
#[case::another_format("version")]
#[case::lost_directory("missing")]
#[case::damage("corrupt")]
#[case::missing_postings("segment")]
#[tokio::test]
async fn an_unusable_index_is_replaced_from_sqlite(
    home: TempDir,
    #[case] failure: &str,
    #[values(false, true)] keep_open: bool,
) {
    let db = writer(&home).await;
    db.append(&message_in(&sample_handle(), 1, "woodland")).await.unwrap();
    let mut held = None;
    let first = refresh_held(&home, true, &mut held).await.unwrap();
    assert_eq!(held.is_some(), cfg!(unix));
    if !keep_open {
        held = None;
    }
    let dir = first.path(&IndexDir::of(&home.path().join("threads.db")));
    let conn = rusqlite::Connection::open(home.path().join("threads.db")).unwrap();
    match failure {
        "version" => conn.execute_batch("UPDATE search_commit SET version='older'").unwrap(),
        "missing" => std::fs::remove_dir_all(&dir).unwrap(),
        "corrupt" => std::fs::write(dir.join("meta.json"), "broken").unwrap(),
        "segment" => {
            let postings = std::fs::read_dir(&dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|p| p.extension().is_some_and(|ext| ext == "idx"))
                .unwrap();
            std::fs::remove_file(postings).unwrap();
        }
        _ => unreachable!(),
    }
    assert_eq!(search(&db, "woodland").await.len(), 1);
    let next = refresh_held(&home, false, &mut held).await.unwrap();
    assert_ne!(first.directory, next.directory);
    assert!(!dir.exists());
    assert_eq!(search(&db, "woodland").await.len(), 1);
    assert_eq!(publish(&home).await, next);
}

#[rstest]
#[tokio::test]
async fn merges_keep_body_matches_newest_first_and_only_the_last_title(home: TempDir) {
    let db = writer(&home).await;
    let session = sample_handle();
    for batch in 0..10 {
        for n in 0..3 {
            let mut msg = message_in(&session, batch * 3 + n, "matching body");
            msg.session_title = Some(format!("revision{batch}"));
            db.append(&msg).await.unwrap();
        }
        publish(&home).await;
    }
    let conn = rusqlite::Connection::open(home.path().join("threads.db")).unwrap();
    let snapshot = db.reader.index.snapshot(&conn).unwrap();
    let query = QueryTerms::parse(&SearchTerms::Typed("match".into()));
    let Candidates {
        through, hits: ids, ..
    } = snapshot.candidates(&query, Scope::Body, None);
    assert_eq!(through, 30);
    assert!(ids.eq((1..=30).rev()));
    assert!(search(&db, "revision0").await.is_empty());
    assert_eq!(search(&db, "revision9").await.len(), 1);
    assert_eq!(search(&db, "matching").await[0].message_index, 29);
}

#[rstest]
#[tokio::test]
async fn forgetting_a_host_invalidates_cached_readers_and_retires_its_index(home: TempDir) {
    let db = writer(&home).await;
    let mut gone = tree_row("gone", None, 1, "willow");
    gone.host = Some(host(1));
    db.append(&gone).await.unwrap();
    let mut kept = tree_row("kept", None, 2, "aspen");
    kept.host = Some(host(2));
    db.append(&kept).await.unwrap();
    let old = publish(&home).await;
    let reader = AiSessionDatabase::open_read_only(home.path().join("threads.db")).await.unwrap();
    assert_eq!(search(&reader, "willow").await.len(), 1);
    db.forget_host(host(1)).await.unwrap();
    assert!(search(&reader, "willow").await.is_empty());
    assert_eq!(search(&reader, "aspen").await.len(), 1);
    let new = publish(&home).await;
    assert_ne!(new.directory, old.directory);
    assert!(!old.path(&IndexDir::of(&home.path().join("threads.db"))).exists());
    assert_eq!(search(&reader, "aspen").await.len(), 1);
    assert!(search(&reader, "willow").await.is_empty());
}

#[rstest]
#[tokio::test]
async fn a_rebuild_pages_past_sessions_with_the_same_revision(home: TempDir) {
    let db = writer(&home).await;
    for i in 1..=300 {
        let mut row = tree_row(&format!("thread{i}"), None, i, "rainfall");
        row.session_title = Some("stormcloud".into());
        if i <= 8 {
            row.git_branch = Some("eligible".into());
        }
        db.append(&row).await.unwrap();
    }
    // The migration assigns the high water mark to all existing sessions.
    let conn = rusqlite::Connection::open(home.path().join("threads.db")).unwrap();
    conn.execute("UPDATE session_terms SET changed = 300", []).unwrap();
    publish(&home).await;
    let snapshot = db.reader.index.snapshot(&conn).unwrap();
    for (text, scope) in [("stormcloud", Scope::Title), ("rainfall", Scope::Body)] {
        let query = QueryTerms::parse(&SearchTerms::Typed(text.into()));
        let Candidates {
            through, hits: ids, ..
        } = snapshot.candidates(&query, scope, None);
        assert_eq!(through, 300);
        assert!(ids.eq((1..=300).rev()));
    }
    // The first batch contains only ineligible sessions. A pending rename in the next
    // batch supersedes the title already in the index.
    let mut renamed = tree_row("thread8", None, 301, "cloudburst");
    renamed.session_title = Some("thunder".into());
    renamed.git_branch = Some("eligible".into());
    db.append(&renamed).await.unwrap();
    let filter = SessionFilter {
        branch: Some("eligible".into()),
        ..SessionFilter::default()
    };
    let results: Vec<_> = db
        .search(SearchTerms::Typed("stormcloud".into()), &filter, 10)
        .try_collect()
        .await
        .unwrap();
    assert_eq!(results.len(), 7);
}

#[rstest]
#[case::chinese("我们正在修复登录问题", "登录", true)]
#[case::japanese("このバグを修正する", "修正", true)]
#[case::mixed("修复login问题", "login", true)]
#[case::single("このバグを修正する", "グ", true)]
#[case::nonadjacent("登录问题", "登问", false)]
#[case::voiced("バグ", "ハク", false)]
#[case::semivoiced("ぱん", "ばん", false)]
#[case::decomposed("ハ\u{3099}ク\u{3099}", "バグ", true)]
#[case::uncomposed("あ\u{3099}", "あ", false)]
#[case::hangul("가\u{11a8}나", "각", true)]
#[case::jamo("ㄱㄴㄷ", "ㄴ", true)]
#[case::bopomofo("ㄅㄆㄇ", "ㄆ", true)]
#[tokio::test]
async fn cjk_search(
    home: TempDir,
    #[case] body: &str,
    #[case] query: &str,
    #[case] expected: bool,
    #[values(false, true)] indexed: bool,
) {
    let db = writer(&home).await;
    db.append(&message_in(&sample_handle(), 1, body)).await.unwrap();
    if indexed {
        publish(&home).await;
    }
    for any in [false, true] {
        let hits = search_in(&db, &[query], None, any).try_collect::<Vec<_>>().await.unwrap();
        assert_eq!(hits.len(), usize::from(expected));
        if expected {
            assert!(hits[0].preview.has_match());
        }
    }
}

/// Older builds wrote indexes that this build keeps as long as [`FORMAT`] is the same. If this test
/// fails, change [`FORMAT`] together with the expected values.
#[rstest]
fn what_an_index_holds_is_tied_to_its_format() {
    let fields: Vec<_> = FIELDS
        .schema
        .fields()
        .map(|(_, entry)| (entry.name(), entry.is_indexed(), entry.is_fast()))
        .collect();
    assert_eq!(
        (
            FORMAT,
            fields,
            worker::normalize("Café\u{301}s: don't-STOP crates/Straße_42 北京バグぱん한글")
                .as_str()
        ),
        (
            "2",
            vec![
                ("id", false, true),
                ("session", true, false),
                ("owner", false, true),
                ("body", true, false),
                ("title", true, false),
                ("meta", true, false),
            ],
            "cafes don t stop crates straße 42 北 京 バ グ ぱ ん 한 글",
        )
    );
}

#[rstest]
#[tokio::test]
async fn candidates_keep_to_the_given_sessions(home: TempDir) {
    let db = writer(&home).await;
    for i in 1..=6 {
        let mut row = tree_row(&format!("thread{}", i % 3), None, i, "rainfall");
        row.session_title = Some("stormcloud".into());
        db.append(&row).await.unwrap();
        // Publish twice, so that the ids come from more than one segment.
        if i % 3 == 0 {
            publish(&home).await;
        }
    }
    let conn = rusqlite::Connection::open(home.path().join("threads.db")).unwrap();
    let snapshot = db.reader.index.snapshot(&conn).unwrap();
    let first = Arc::new(HashSet::from([1]));
    for (text, scope, expected) in
        [("rainfall", Scope::Body, vec![4, 1]), ("stormcloud", Scope::Title, vec![1])]
    {
        let query = QueryTerms::parse(&SearchTerms::Typed(text.into()));
        let ids = snapshot.candidates(&query, scope, Some(&first)).hits;
        assert_eq!(ids.collect::<Vec<_>>(), expected);
    }
}

/// Text that folding, phrases and prefixes treat differently.
const VOCABULARY: [&str; 9] =
    ["café", "cafe", "crates/atuin", "crates atuin", "at", "ATUIN-client", "北京", "Straße", "c"];

#[derive(Debug, Clone)]
enum Step {
    Say {
        session: usize,
        body: (usize, usize),
        title: Option<usize>,
        branch: Option<usize>,
    },
    Publish,
    Forget(u128),
    Reset,
}

impl Step {
    fn any() -> impl Strategy<Value = Self> {
        let word = 0..VOCABULARY.len();
        prop_oneof![
            8 => (
                0..4usize,
                (word.clone(), word.clone()),
                proptest::option::of(word.clone()),
                proptest::option::of(word),
            )
                .prop_map(|(session, body, title, branch)| Self::Say { session, body, title, branch }),
            4 => Just(Self::Publish),
            1 => (0..2u128).prop_map(Self::Forget),
            1 => Just(Self::Reset),
        ]
    }

    /// Apply this to the database with an index, and to one that has to read every message.
    async fn apply(
        &self,
        at: i64,
        home: &TempDir,
        indexed: &AiSessionDatabase,
        scanned: &AiSessionDatabase,
        held: &mut Option<Held>,
    ) {
        match self {
            Self::Say {
                session,
                body,
                title,
                branch,
            } => {
                let text = format!("{} {}", VOCABULARY[body.0], VOCABULARY[body.1]);
                let mut row = tree_row(&format!("thread{session}"), None, at, &text);
                row.host = Some(host(*session as u128 % 2));
                row.session_title = title.map(|word| VOCABULARY[word].to_owned());
                row.git_branch = branch.map(|word| VOCABULARY[word].to_owned());
                for db in [indexed, scanned] {
                    db.append(&row).await.unwrap();
                }
            }
            Self::Publish => {
                refresh_held(home, false, held).await;
            }
            Self::Forget(n) => {
                for db in [indexed, scanned] {
                    db.forget_host(host(*n)).await.unwrap();
                }
            }
            Self::Reset => {
                for db in [indexed, scanned] {
                    db.reset().await.unwrap();
                }
            }
        }
    }
}

async fn found(
    db: &AiSessionDatabase,
    terms: &SearchTerms,
    filter: &SessionFilter,
) -> Vec<(String, u64)> {
    db.search(terms.clone(), filter, 0)
        .map_ok(|hit| (hit.session.handle.session.to_string(), hit.message_index))
        .try_collect()
        .await
        .unwrap()
}

#[rstest]
fn an_index_finds_what_reading_every_message_finds() {
    let steps = proptest::collection::vec(Step::any(), 1..24);
    proptest!(ProptestConfig::with_cases(48), |(steps in steps)| {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let home = home();
            let indexed = writer(&home).await;
            let scanned = AiSessionDatabase::in_memory().await.unwrap();
            let mut held = None;
            for (at, step) in (0..).zip(&steps) {
                step.apply(at, &home, &indexed, &scanned, &mut held).await;
            }
            let filters = [None, Some("café"), Some("at")].map(|branch| SessionFilter {
                branch: branch.map(str::to_owned),
                ..SessionFilter::default()
            });
            for text in ["cafe", "caf", "crates/at", "atuin c", "atuin ", "北", "cafe atuin", "client cafe", "strasse"] {
                let words = || text.split_whitespace().map(str::to_owned).collect();
                for terms in [
                    SearchTerms::Typed(text.to_owned()),
                    SearchTerms::All(words()),
                    SearchTerms::Any(words()),
                ] {
                    for filter in &filters {
                        assert_eq!(
                            found(&indexed, &terms, filter).await,
                            found(&scanned, &terms, filter).await,
                            "{terms:?} {:?}",
                            filter.branch
                        );
                    }
                }
            }
        });
    });
}

/// The daemon can exit, or wait for SQLite, between the two commits that publish an index.
#[rstest]
#[tokio::test]
async fn an_index_ahead_of_sqlite_is_used_and_kept(home: TempDir) {
    let db = writer(&home).await;
    db.append(&message_in(&sample_handle(), 1, "woodland")).await.unwrap();
    let first = publish(&home).await;
    db.append(&message_in(&sample_handle(), 2, "meadow")).await.unwrap();
    let second = publish(&home).await;
    let conn = rusqlite::Connection::open(home.path().join("threads.db")).unwrap();
    conn.execute("UPDATE search_commit SET through_seq = 1", []).unwrap();
    assert_eq!(Commit::read(&conn).unwrap().unwrap(), first);

    let query = QueryTerms::parse(&SearchTerms::Typed("meadow".into()));
    let found = Cache::default().snapshot(&conn).unwrap().candidates(&query, Scope::Body, None);
    assert_eq!((found.through, found.hits.collect::<Vec<_>>()), (2, vec![2]));
    assert_eq!(publish(&home).await, second);
}

#[rstest]
#[tokio::test]
async fn an_index_ahead_of_its_database_is_replaced(home: TempDir) {
    let db = writer(&home).await;
    for i in 1..=2 {
        db.append(&message_in(&sample_handle(), i, "woodland")).await.unwrap();
    }
    let before = publish(&home).await;
    // As after a restore of an older copy of the database file alone.
    let conn = rusqlite::Connection::open(home.path().join("threads.db")).unwrap();
    conn.execute_batch(
        "DELETE FROM msg_meta WHERE seq = 2; DELETE FROM messages WHERE seq = 2;
         UPDATE search_commit SET through_seq = 1",
    )
    .unwrap();
    assert_ne!(publish(&home).await.directory, before.directory);
}

#[cfg(unix)]
#[rstest]
#[tokio::test]
async fn readers_find_the_index_through_a_link_and_without_write_access(home: TempDir) {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    let db = writer(&home).await;
    db.append(&message_in(&sample_handle(), 1, "woodland")).await.unwrap();
    let commit = publish(&home).await;
    let path = home.path().join("threads.db");
    let link = home.path().join("link.db");
    symlink(&path, &link).unwrap();
    assert_eq!(IndexDir::of(&link), IndexDir::of(&path));

    let dir = commit.path(&IndexDir::of(&path));
    for entry in std::fs::read_dir(&dir).unwrap() {
        let file = entry.unwrap().path();
        // Lock files are what a reader would need to write.
        if file.extension().is_some_and(|ext| ext == "lock") {
            std::fs::remove_file(file).unwrap();
        } else {
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o400)).unwrap();
        }
    }
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let conn = rusqlite::Connection::open(&link).unwrap();
    let query = QueryTerms::parse(&SearchTerms::Typed("woodland".into()));
    let found = Cache::default().snapshot(&conn).unwrap().candidates(&query, Scope::Body, None);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(found.through, 1);
}

/// A paused build exposes only committed hits. Once it finishes, ordinary appends are
/// searchable immediately, even before the next commit.
#[rstest]
#[tokio::test]
async fn searches_skip_the_backlog_only_during_reindexing(home: TempDir) {
    let db = writer(&home).await;
    let path = home.path().join("threads.db");
    let root = IndexDir::of(&path);
    let reader = AiSessionDatabase::open_read_only(&path).await.unwrap();
    db.append(&tree_row("first", None, 1, "woodland")).await.unwrap();
    let (wake, stop) = tokio::sync::watch::channel(());
    drop(wake);
    let progress = parking_lot::Mutex::default();
    atuin_common::fs::private::ensure_private_dir(&root).await.unwrap();
    worker::refresh(&path, &root, false, &stop, &progress, None).unwrap();
    assert_eq!(*progress.lock(), Some(0));
    let picked = async |reindexing| {
        reader
            .search_for_picker(
                SearchTerms::Typed("wood".into()),
                &SessionFilter::default(),
                10,
                1,
                reindexing,
            )
            .try_collect::<Vec<_>>()
            .await
            .unwrap()
            .len()
    };
    assert_eq!(picked(true).await, 0);
    assert_eq!(picked(false).await, 1);
    let mut commit = publish(&home).await;

    // Mark the first commit as part of a larger build without inserting 200,000 rows.
    commit.reindexing = true;
    let index = tantivy::Index::open_in_dir(commit.path(&root)).unwrap();
    let mut writer =
        index.writer_with_num_threads::<tantivy::TantivyDocument>(1, 32 * 1024 * 1024).unwrap();
    let mut prepared = writer.prepare_commit().unwrap();
    prepared.set_payload(&commit.payload());
    prepared.commit().unwrap();
    writer.wait_merging_threads().unwrap();

    let mut pending = tree_row("second", None, 2, "meadow");
    pending.session_title = Some("hilltop".into());
    db.append(&pending).await.unwrap();
    worker::refresh(&path, &root, false, &stop, &progress, None).unwrap();
    assert_eq!(*progress.lock(), Some(50));
    let displayed = async |word: &str, reindexing| {
        reader
            .search_for_display(
                SearchTerms::All(vec![word.into()]),
                &SessionFilter::default(),
                10,
                None,
                reindexing,
            )
            .try_collect::<Vec<_>>()
            .await
            .unwrap()
            .len()
    };
    assert_eq!(displayed("woodland", true).await, 1);
    assert_eq!(displayed("meadow", true).await, 0);
    assert_eq!(displayed("hilltop", true).await, 0);
    // The daemon stopped or is waiting to retry. The cached commit is still partial.
    assert_eq!(displayed("meadow", false).await, 1);
    assert_eq!(displayed("hilltop", false).await, 1);

    publish(&home).await;
    assert_eq!(displayed("meadow", true).await, 1);
    db.append(&tree_row("third", None, 3, "river")).await.unwrap();
    assert_eq!(displayed("river", true).await, 1);
}

#[rstest]
#[tokio::test]
async fn a_failed_build_leaves_nothing_behind(home: TempDir) {
    let db = writer(&home).await;
    db.append(&message_in(&sample_handle(), 1, "woodland")).await.unwrap();
    let path = home.path().join("threads.db");
    let root = IndexDir::of(&path);
    atuin_common::fs::private::ensure_private_dir(&root).await.unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER fail BEFORE INSERT ON search_commit WHEN NEW.through_seq > 0
         BEGIN SELECT RAISE(ABORT, 'full'); END",
    )
    .unwrap();
    let (_wake, stop) = tokio::sync::watch::channel(());
    worker::refresh(&path, &root, true, &stop, &Default::default(), None).unwrap_err();
    let left = std::fs::read_dir(&root).unwrap().filter(|entry| {
        entry.as_ref().unwrap().file_name().to_string_lossy().starts_with("index-")
    });
    assert_eq!(left.count(), 0);
    assert_eq!(search(&db, "woodland").await.len(), 1);
    conn.execute_batch("DROP TRIGGER fail").unwrap();
    assert_eq!(publish(&home).await.through, 1);
}

#[rstest]
#[tokio::test]
async fn a_search_survives_postings_that_make_tantivy_panic(home: TempDir) {
    let db = writer(&home).await;
    for i in 1..=300 {
        db.append(&message_in(&sample_handle(), i, &format!("woodland {i}"))).await.unwrap();
    }
    let dir = publish(&home).await.path(&IndexDir::of(&home.path().join("threads.db")));
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "idx") {
            let mut data = std::fs::read(&path).unwrap();
            // The end of the file says where each part of it is.
            let end = data.len() - 200;
            data[..end].fill(0xff);
            std::fs::remove_file(&path).unwrap();
            std::fs::write(&path, data).unwrap();
        }
    }
    let conn = rusqlite::Connection::open(home.path().join("threads.db")).unwrap();
    let index = Cache::default();
    let query = QueryTerms::parse(&SearchTerms::Typed("woodland".into()));
    let snapshot = index.snapshot(&conn).unwrap();
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        snapshot.candidates(&query, Scope::Body, None).hits.count()
    }))
    .unwrap_err();
    assert_eq!(search(&db, "woodland").await[0].message_index, 299);
}

#[rstest]
#[tokio::test]
async fn a_build_waits_for_a_long_vacuum(home: TempDir) {
    let db = writer(&home).await;
    db.append(&message_in(&sample_handle(), 1, "telescope")).await.unwrap();
    let vacuum = rusqlite::Connection::open(home.path().join("threads.db")).unwrap();
    vacuum.execute_batch("BEGIN IMMEDIATE").unwrap();
    // Longer than the writer waits for a lock.
    let vacuum = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(6));
        vacuum.execute_batch("COMMIT").unwrap();
    });
    assert_eq!(publish(&home).await.through, 1);
    vacuum.join().unwrap();
}

#[rstest]
#[tokio::test]
async fn the_worker_tries_again_soon_after_a_failure(home: TempDir) {
    let path = home.path().join("threads.db");
    let root = IndexDir::of(&path);
    std::fs::write(&root, "not a directory").unwrap();
    let db = AiSessionDatabase::open(&path).await.unwrap();
    db.append(&message_in(&sample_handle(), 1, "telescope")).await.unwrap();
    // Long enough for the first attempt to fail.
    tokio::time::sleep(Duration::from_secs(1)).await;
    std::fs::remove_file(&root).unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let conn = rusqlite::Connection::open(&path).unwrap();
            if Commit::read(&conn).unwrap().is_some_and(|commit| commit.through == 1) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
}

/// The index can commit a rename after a search has started to read the database.
#[rstest]
#[tokio::test]
async fn titles_come_from_the_database_if_the_index_is_ahead_of_it(home: TempDir) {
    let db = writer(&home).await;
    let titled = |index, text, title: &str| {
        let mut msg = message_in(&sample_handle(), index, text);
        msg.session_title = Some(title.into());
        msg
    };
    db.append(&titled(1, "woodland", "alpha")).await.unwrap();
    publish(&home).await;

    let mut conn = rusqlite::Connection::open(home.path().join("threads.db")).unwrap();
    let before = conn.transaction().unwrap();
    let count: i64 = before.query_row("SELECT count(*) FROM messages", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 1);
    db.append(&titled(2, "meadow", "beta")).await.unwrap();
    publish(&home).await;

    let snapshot = Cache::default().snapshot(&before).unwrap();
    let found = |query: &str, scope| {
        let query = QueryTerms::parse(&SearchTerms::Typed(query.into()));
        let Candidates { through, hits, .. } = snapshot.candidates(&query, scope, None);
        (through, hits.count())
    };
    // The search reads every title itself if the index covers nothing.
    assert_eq!(found("beta", Scope::Title), (0, 0));
    assert_eq!(found("alpha", Scope::Session), (0, 0));
    assert_eq!(found("woodland", Scope::Body), (2, 1));

    before.commit().unwrap();
    let snapshot = Cache::default().snapshot(&conn).unwrap();
    let query = QueryTerms::parse(&SearchTerms::Typed("beta".into()));
    assert_eq!(snapshot.candidates(&query, Scope::Title, None).hits.count(), 1);
}

/// The files of the segments in `dir`, without what Tantivy rewrites.
#[cfg(unix)]
fn segment_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext != "json" && ext != "lock"))
        .collect()
}

/// Nobody can open the files of the earlier segments here, so an update that opened one would fail
/// and build another index.
#[cfg(unix)]
#[rstest]
#[tokio::test]
async fn updates_do_not_open_unchanged_segments_again(home: TempDir) {
    use std::os::unix::fs::PermissionsExt as _;

    let db = writer(&home).await;
    let session = sample_handle();
    let titled = |index, text: &str, title: &str| {
        let mut msg = message_in(&session, index, text);
        msg.session_title = Some(title.into());
        msg
    };
    let path = home.path().join("threads.db");
    let conn = rusqlite::Connection::open(&path).unwrap();
    let mut held = None;
    let mut directory = None;
    // Enough updates for a merge, which reads the segments that it replaces.
    for i in 0..20 {
        // Each new title deletes the previous one from its segment.
        db.append(&titled(i, "woodland", &format!("title{i}"))).await.unwrap();
        let root = IndexDir::of(&path);
        atuin_common::fs::private::ensure_private_dir(&root).await.unwrap();
        let (_wake, stop) = tokio::sync::watch::channel(());
        held = worker::refresh(&path, &root, i == 0, &stop, &Default::default(), held).unwrap();
        let commit = Commit::read(&conn).unwrap().unwrap();
        assert_eq!(commit.through, i + 1);
        assert_eq!(*directory.get_or_insert(commit.directory), commit.directory);
        for file in segment_files(&commit.path(&root)) {
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
    }
}

/// Another daemon can take over the index and give it back, and it can exit before it publishes its
/// last commit. Its segments are not in the list of files that this process read earlier.
#[rstest]
#[tokio::test]
async fn an_index_that_another_daemon_updated_is_opened_again(
    home: TempDir,
    #[values(true, false)] published: bool,
) {
    let db = writer(&home).await;
    let mut held = None;
    db.append(&message_in(&sample_handle(), 1, "woodland")).await.unwrap();
    refresh_held(&home, true, &mut held).await;
    db.append(&message_in(&sample_handle(), 2, "woodland")).await.unwrap();
    publish(&home).await;
    if !published {
        let conn = rusqlite::Connection::open(home.path().join("threads.db")).unwrap();
        conn.execute("UPDATE search_commit SET through_seq = 1", []).unwrap();
    }
    db.append(&message_in(&sample_handle(), 3, "woodland")).await.unwrap();
    let last = refresh_held(&home, false, &mut held).await.unwrap();
    assert_eq!(last.through, 3);
    let dir = last.path(&IndexDir::of(&home.path().join("threads.db")));
    let index = tantivy::Index::open_in_dir(dir).unwrap();
    let managed = index.directory().list_managed_files();
    for segment in index.load_metas().unwrap().segments {
        let postings = segment.relative_path(tantivy::index::SegmentComponent::Postings);
        assert!(managed.contains(&postings));
    }
}

/// Another daemon can also exit before Tantivy commits. Its files are only in Tantivy's list of
/// managed files, and they hold text that nothing else would delete.
#[rstest]
#[tokio::test]
async fn files_that_another_daemon_abandoned_are_deleted(home: TempDir) {
    let db = writer(&home).await;
    db.append(&message_in(&sample_handle(), 1, "woodland")).await.unwrap();
    let mut held = None;
    let first = refresh_held(&home, true, &mut held).await.unwrap();
    let dir = first.path(&IndexDir::of(&home.path().join("threads.db")));
    let postings = || {
        std::fs::read_dir(&dir)
            .unwrap()
            .filter(|entry| {
                entry.as_ref().unwrap().path().extension().is_some_and(|ext| ext == "idx")
            })
            .count()
    };
    {
        let other = tantivy::Index::open_in_dir(&dir).unwrap();
        let mut writer = other.writer_with_num_threads(1, 32 * 1024 * 1024).unwrap();
        let mut doc = tantivy::TantivyDocument::default();
        doc.add_i64(FIELDS.id, 2);
        doc.add_text(FIELDS.body, "abandoned");
        writer.add_document(doc).unwrap();
        drop(writer.prepare_commit().unwrap());
    }
    assert_eq!(postings(), 2);
    db.append(&message_in(&sample_handle(), 2, "woodland")).await.unwrap();
    let next = refresh_held(&home, false, &mut held).await.unwrap();
    assert_eq!(next.directory, first.directory);
    // The two that hold the messages.
    assert_eq!(postings(), 2);
}

/// While another daemon has the lock, this one must not write, and must not keep old files open.
#[rstest]
#[tokio::test]
async fn an_index_that_another_daemon_is_writing_is_left_alone(home: TempDir) {
    let db = writer(&home).await;
    db.append(&message_in(&sample_handle(), 1, "woodland")).await.unwrap();
    let mut held = None;
    let first = refresh_held(&home, false, &mut held).await.unwrap();
    let root = IndexDir::of(&home.path().join("threads.db"));
    let lock = LockOptions {
        create: true,
        mode: LockMode::Exclusive,
    }
    .try_open(&root.join("writer.lock"))
    .unwrap();
    db.append(&message_in(&sample_handle(), 2, "woodland")).await.unwrap();
    assert_eq!(refresh_held(&home, false, &mut held).await.unwrap(), first);
    assert!(held.is_none());
    drop(lock);
    assert_eq!(refresh_held(&home, false, &mut held).await.unwrap().through, 2);
}
