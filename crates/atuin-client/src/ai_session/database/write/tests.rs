use std::path::PathBuf;

use atuin_common::db;
use atuin_common::encryption::paseto_v4::Key;
use atuin_common::harnesstools::session::{Content, Role, TitleSource, Usage};
use atuin_domain::record::{HostId, RecordId, RecordTag, RecordVersion};
use jiff::Timestamp;
use proptest::prelude::*;
use rstest::rstest;
use uuid::Uuid;

use crate::ai_session::{
    AiSessionDatabase, AtuinSessionId, HarnessKind, HarnessSession, Message, NativeSessionId,
    PreparedMessage, SourceId, SyncedThreadEntry,
};
use crate::record::sqlite_store::{RecordMeta, SqliteStore};
use crate::record::{SkipReason, SkippedRecord};
use crate::settings::test_local_timeout;

const HOST: HostId = HostId(Uuid::from_u128(0xA1));

/// The words that titles are made of, which [`DerivedSnapshot`] searches the index for.
const TITLES: [&str; 3] = ["alpha", "beta", "gamma"];

/// One generated message and the number of extra records that carry a copy of it.
#[derive(Debug, Clone)]
struct Spec {
    session: u8,
    millis: i64,
    role: Role,
    text: &'static str,
    cwd: Option<&'static str>,
    git_branch: Option<&'static str>,
    model: Option<&'static str>,
    title: Option<(&'static str, TitleSource)>,
    turn: Option<&'static str>,
    output: Option<u64>,
    copies: u8,
}

fn arb_spec() -> impl Strategy<Value = Spec> {
    (
        (
            0u8..2,
            0i64..4,
            prop_oneof![Just(Role::User), Just(Role::Assistant), Just(Role::Tool)],
            prop::sample::select(vec!["first words", "later words", "  "]),
            prop::option::of(prop::sample::select(vec!["/w/a", "/w/b"])),
            prop::option::of(prop::sample::select(vec!["main", "topic"])),
            prop::option::of(prop::sample::select(vec!["m1", "m2"])),
        ),
        (
            prop::option::of((prop::sample::select(TITLES.to_vec()), prop_oneof![
                Just(TitleSource::Generated),
                Just(TitleSource::Named)
            ])),
            prop::option::of(prop::sample::select(vec!["t1", "t2"])),
            prop::option::of(1u64..5),
            0u8..3,
        ),
    )
        .prop_map(
            |(
                (session, millis, role, text, cwd, git_branch, model),
                (title, turn, output, copies),
            )| Spec {
                session,
                millis,
                role,
                text,
                cwd,
                git_branch,
                model,
                title,
                turn,
                output,
                copies,
            },
        )
}

fn session_handle(session: u8) -> HarnessSession {
    HarnessSession {
        harness: HarnessKind::ClaudeCode,
        session: NativeSessionId::from(format!("s{session}")),
    }
}

fn message_of(index: usize, spec: &Spec) -> Message {
    Message::builder()
        .id(RecordId(Uuid::from_u128(1_000 + index as u128)))
        .session(session_handle(spec.session))
        .source_id(SourceId::from(format!("m{index}")))
        .timestamp(Timestamp::from_millisecond(spec.millis).unwrap())
        .role(spec.role.clone())
        .content(vec![Content::Text(spec.text.to_owned())])
        .cwd(spec.cwd.map(PathBuf::from))
        .git_branch(spec.git_branch.map(str::to_owned))
        .model(spec.model.map(str::to_owned))
        .session_title(spec.title.map(|(title, _)| title.to_owned()))
        .session_title_source(spec.title.map(|(_, source)| source))
        .turn_id(spec.turn.map(str::to_owned))
        .usage(spec.output.map(|output| Usage {
            output: Some(output),
            ..Usage::default()
        }))
        .atuin_id(Some(AtuinSessionId::from(Uuid::from_u128(u128::from(spec.session) + 1))))
        .build()
}

/// One synced record per message, plus each message's extra copies under their own record ids,
/// plus one record delivered twice.
fn entries_of(specs: &[Spec]) -> Vec<SyncedThreadEntry> {
    let mut entries = Vec::new();
    let mut idx = 0;
    for (index, spec) in specs.iter().enumerate() {
        let msg = message_of(index, spec);
        for copy in 0..=spec.copies {
            let id = RecordId(Uuid::from_u128(((1_000 + index as u128) << 8) | u128::from(copy)));
            entries.push(SyncedThreadEntry::Message {
                meta: RecordMeta {
                    id,
                    idx,
                    host: HOST,
                    tag: RecordTag::AiSession,
                    timestamp: idx,
                    version: RecordVersion::V2,
                },
                prepared: Box::new(PreparedMessage::new(msg.clone()).unwrap()),
            });
            idx += 1;
        }
    }
    if let Some(first) = entries.first().cloned() {
        entries.push(first);
    }
    entries
}

/// The terms of [`arb_spec`]'s directories, branches and models.
const META_TERMS: [&str; 6] = ["a", "b", "main", "topic", "m1", "m2"];

/// The derived thread tables as JSON, keyed by what identifies each row across databases.
///
/// Indexed messages are named by session and source id because the arrival order decides which
/// copy of a message is canonical.
#[derive(Debug, PartialEq, Eq)]
struct DerivedSnapshot {
    sessions: Vec<String>,
    calls: Vec<String>,
    indexed: Vec<String>,
    session_hits: Vec<String>,
}

impl DerivedSnapshot {
    async fn of(db: &AiSessionDatabase) -> Self {
        let pool = db.db.pool();
        let sessions = db::query_scalar(
            "SELECT json_object('harness', harness, 'session_id', session_id, 'atuin_id', \
             hex(atuin_id), 'parent_harness', parent_harness, 'parent_session_id', \
             parent_session_id, 'parent_kind', parent_kind, 'root_harness', root_harness, \
             'root_session_id', root_session_id, 'copy_of', copy_of_session_id, 'cwd', cwd, \
             'git_branch', git_branch, 'model', model, 'host_id', host_id, 'started_at', \
             started_at, 'updated_at', updated_at, 'message_count', message_count, 'usage_input', \
             usage_input, 'usage_output', usage_output, 'usage_cache_read', usage_cache_read, \
             'usage_cache_write', usage_cache_write, 'usage_reasoning', usage_reasoning, 'title', \
             title, 'title_source', title_source, 'preview', preview, 'last_reply', last_reply, \
             'last_reply_at', last_reply_at) FROM sessions ORDER BY harness, session_id",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        let calls = db::query_scalar(
            "SELECT json_array(harness, turn_id, scope, session_id, usage_input, usage_output, \
             usage_cache_read, usage_cache_write, usage_reasoning) FROM calls ORDER BY harness, \
             turn_id, scope",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        let indexed = db::query_scalar(
            "SELECT json_array(s.session_id, m.source_id, r.value, i.blocks) FROM msg_meta i JOIN \
             thread_messages m ON m.seq = i.seq JOIN sessions s ON s.id = i.session JOIN interned \
             r ON r.id = i.role ORDER BY s.session_id, m.source_id",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        let queries = TITLES
            .iter()
            .map(|title| format!("title:{title}"))
            .chain(META_TERMS.iter().map(|term| format!("meta:{term}")));
        let mut session_hits = Vec::new();
        for query in queries {
            let ids: String = db::query_scalar(
                "SELECT COALESCE(group_concat(session_id, ','), '') FROM (SELECT s.session_id \
                 FROM sessions_fts f JOIN sessions s ON s.id = f.rowid WHERE sessions_fts MATCH \
                 ?1 ORDER BY s.session_id)",
            )
            .bind(&query)
            .fetch_one(pool)
            .await
            .unwrap();
            session_hits.push(format!("{query}: {ids}"));
        }
        Self {
            sessions,
            calls,
            indexed,
            session_hits,
        }
    }
}

async fn applied_one_by_one(entries: Vec<SyncedThreadEntry>) -> AiSessionDatabase {
    let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
    let db = AiSessionDatabase::from_store(&store).unwrap();
    for entry in entries {
        db.apply_synced_page(vec![entry]).await.unwrap();
    }
    db
}

/// The same records in the order that they were generated in and in a shuffled order.
#[derive(Debug)]
struct Arrivals {
    in_order: Vec<SyncedThreadEntry>,
    shuffled: Vec<SyncedThreadEntry>,
}

fn arb_arrivals() -> impl Strategy<Value = Arrivals> {
    prop::collection::vec(arb_spec(), 1..10).prop_flat_map(|specs| {
        let entries = entries_of(&specs);
        Just(entries.clone()).prop_shuffle().prop_map(move |shuffled| Arrivals {
            in_order: entries.clone(),
            shuffled,
        })
    })
}

/// The derived thread tables depend only on the set of stored records: every arrival order of
/// the same records, copies and redeliveries included, derives the same rows, and so does a
/// rebuild.
#[rstest]
fn derived_tables_do_not_depend_on_arrival_order() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    proptest!(ProptestConfig::with_cases(96), |(arrivals in arb_arrivals())| {
        runtime.block_on(async {
            let expected = DerivedSnapshot::of(&applied_one_by_one(arrivals.in_order).await).await;
            let db = applied_one_by_one(arrivals.shuffled).await;
            prop_assert_eq!(&DerivedSnapshot::of(&db).await, &expected);
            db.rebuild_derived().await.unwrap();
            prop_assert_eq!(&DerivedSnapshot::of(&db).await, &expected);
            Ok(())
        })?;
    });
}

/// A local append continues above the indexes that a retry deleted from the series, because the
/// server may already hold records at the deleted indexes.
#[rstest]
#[tokio::test]
async fn append_records_stays_above_rows_that_a_retry_deleted() {
    let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
    let skipped: Vec<SkippedRecord> = (0..3)
        .map(|idx| SkippedRecord {
            id: RecordId(Uuid::now_v7()),
            idx,
            host: HOST,
            tag: RecordTag::AiSession,
            timestamp: idx,
            version: RecordVersion::V2,
            reason: SkipReason::WrongKey,
        })
        .collect();
    store.push_skipped(&skipped).await.unwrap();
    let key_id = Key::generate().key_id();
    assert_eq!(store.record_key_and_clear_wrong_key(&key_id).await.unwrap(), 3);

    let db = AiSessionDatabase::from_store(&store).unwrap();
    let spec = Spec {
        session: 0,
        millis: 1,
        role: Role::User,
        text: "first words",
        cwd: None,
        git_branch: None,
        model: None,
        title: None,
        turn: None,
        output: None,
        copies: 0,
    };
    let prepared = PreparedMessage::new(message_of(0, &spec)).unwrap();
    let appended = db.append_records(HOST, vec![prepared]).await.unwrap();

    assert_eq!(appended.records[0].idx, 3);
}
