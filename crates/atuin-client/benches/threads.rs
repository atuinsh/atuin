//! Benchmarks of saving the messages of AI agents, and of reading them back.

#![allow(
    clippy::disallowed_methods,
    clippy::significant_drop_tightening,
    reason = "criterion_group! expands to both"
)]

mod support;

use std::cell::LazyCell;
use std::hint::black_box;
use std::path::PathBuf;

use atuin_client::ai_session::{
    AiSessionDatabase, AiSessionRecord, Appended, HarnessKind, HarnessSession, Message,
    NativeSessionId, SessionFilter, SourceId,
};
use atuin_common::harnesstools::session::{Content, Role};
use atuin_common::test_utils::corpus::OutputLines;
use atuin_domain::record::RecordId;
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use easy_cast::Conv;
use jiff::SignedDuration;
use support::{NEWEST, RECORDS, SEED, uuid};

const SESSIONS: usize = 40;

const SESSION_MESSAGES: usize = 50;

/// How often to run each query in one iteration.
const QUERIES: usize = 20;

/// The messages of a session take turns: a prompt, a reply, and the output of a tool.
const TURNS: [(Role, usize); 3] = [(Role::User, 120), (Role::Assistant, 600), (Role::Tool, 4096)];

/// Messages with different text, which continue from one session to the next.
struct Messages {
    text: String,
}

impl Messages {
    fn new() -> Self {
        Self {
            text: OutputLines::new(SEED).text(64 * 1024, "\n"),
        }
    }

    fn session(i: usize) -> HarnessSession {
        HarnessSession {
            harness: HarnessKind::ClaudeCode,
            session: NativeSessionId::from(format!("session-{}", i / SESSION_MESSAGES)),
        }
    }

    fn get(&self, i: usize) -> Message {
        let (role, chars) = TURNS[i % TURNS.len()].clone();
        let text = self.text.chars().cycle().skip(i * 37 % 32_768).take(chars).collect();
        Message::builder()
            .id(RecordId(uuid(i)))
            .session(Self::session(i))
            .source_id(SourceId::from(format!("message-{i}")))
            .timestamp(NEWEST + SignedDuration::from_secs(i64::conv(i)))
            .role(role)
            .content(vec![Content::Text(text)])
            .cwd(Some(PathBuf::from("/home/user/src/atuin")))
            .git_branch(Some("main".to_owned()))
            .model(Some("bench-model".to_owned()))
            .build()
    }
}

fn records(c: &mut Criterion) {
    let records = LazyCell::new(|| {
        let messages = Messages::new();
        (0..RECORDS).map(|i| AiSessionRecord::Message(messages.get(i))).collect::<Vec<_>>()
    });

    c.bench_function(&format!("client_thread_serialize/{RECORDS}_messages"), |b| {
        let records = &*records;
        b.iter(|| {
            for record in records {
                black_box(black_box(record).serialize());
            }
        });
    });
    c.bench_function(&format!("client_thread_deserialize/{RECORDS}_messages"), |b| {
        let serialized: Vec<_> =
            records.iter().map(|record| (record.serialize(), record.version())).collect();
        b.iter(|| {
            for (data, version) in &serialized {
                black_box(
                    AiSessionRecord::deserialize(black_box(data), version)
                        .expect("the data was just serialized"),
                );
            }
        });
    });
}

/// A database that holds the first `count` messages.
async fn database_with(messages: &Messages, count: usize) -> AiSessionDatabase {
    let db = AiSessionDatabase::in_memory().await.expect("the database opens");
    for i in 0..count {
        db.append(&messages.get(i)).await.expect("the database is writable");
    }
    db
}

fn database(c: &mut Criterion) {
    let runtime = support::runtime();
    let messages = LazyCell::new(Messages::new);
    let db =
        LazyCell::new(|| runtime.block_on(database_with(&messages, SESSIONS * SESSION_MESSAGES)));

    c.bench_function(&format!("client_thread_read/{QUERIES}x{SESSION_MESSAGES}_messages"), |b| {
        let db = &*db;
        let session = Messages::session(0);
        let run = || {
            let conversation = runtime
                .block_on(db.conversation(black_box(&session)))
                .expect("the database is readable");
            assert_eq!(conversation.messages.len(), SESSION_MESSAGES);
            conversation
        };
        b.iter(|| support::repeat(QUERIES, run));
    });
    c.bench_function(&format!("client_thread_list/{QUERIES}x{SESSIONS}_sessions"), |b| {
        let db = &*db;
        let filter = SessionFilter::default();
        let run = || {
            let sessions = runtime
                .block_on(db.list_sessions(black_box(&filter)))
                .expect("the database is readable");
            assert_eq!(sessions.len(), SESSIONS);
            sessions
        };
        b.iter(|| support::repeat(QUERIES, run));
    });

    c.bench_function(&format!("client_thread_append/{RECORDS}_messages"), |b| {
        let new: Vec<_> = (SESSION_MESSAGES..).take(RECORDS).map(|i| messages.get(i)).collect();
        b.iter_batched(
            // A deleted session leaves a row behind, so start each iteration with a new database.
            || runtime.block_on(database_with(&messages, SESSION_MESSAGES)),
            |db| {
                for message in &new {
                    let appended =
                        runtime.block_on(db.append(message)).expect("the database is writable");
                    assert!(matches!(appended, Appended::New));
                }
                db
            },
            BatchSize::PerIteration,
        );
    });
}

criterion_group!(benches, records, database);
criterion_main!(benches);
