//! Benchmarks of ranking fuzzy search results, and of preparing history records for sync.

#![allow(
    clippy::disallowed_methods,
    clippy::significant_drop_tightening,
    reason = "criterion_group! expands to both"
)]

use std::hint::black_box;
use std::num::NonZeroU64;

use atuin_client::database::{DbSearchMode, ranking_terms};
use atuin_client::history::store::HistoryRecord;
use atuin_client::history::{History, HistoryId, Version};
use atuin_client::ordering::reorder_fuzzy;
use atuin_common::encryption::paseto_v4;
use atuin_common::test_utils::corpus::Corpus;
use atuin_domain::record::{
    CmdOrigin, DecryptedData, Host, HostId, Record, RecordId, RecordTag, RecordVersion,
};
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use easy_cast::Conv;
use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

/// The number of results that the interactive search asks for.
const RESULTS: usize = 200;

/// The number of records in a page of a sync.
const RECORDS: usize = 100;

/// A different seed gives results that can't be compared to earlier ones.
const SEED: NonZeroU64 = NonZeroU64::new(42).unwrap();

/// The time of the newest command.
const NEWEST: Timestamp = Timestamp::constant(1_767_225_600, 0);

fn uuid(i: usize) -> Uuid {
    Uuid::from_u128(u128::conv(i))
}

fn history(i: usize, command: String) -> History {
    let mut history: History = History::import()
        .timestamp(NEWEST - SignedDuration::from_mins(i64::conv(i)))
        .command(command)
        .cwd("/home/user/src/atuin")
        .exit(0)
        .duration(1_234_567_890)
        .session("0198c1d2e3f47a5b8c6d7e8f9a0b1c2d")
        .cmd_origin("bench-host:bench-user".parse::<CmdOrigin>().expect("the origin is valid"))
        .author("bench-user")
        .shell("zsh")
        .build()
        .into();
    history.id = HistoryId::new(uuid(i));
    history
}

/// Whether fuzzy search would return `command` for `terms`, which are in lowercase.
fn matches(command: &str, terms: &[&str]) -> bool {
    terms.iter().all(|term| {
        let mut chars = command.chars().map(|c| c.to_ascii_lowercase());
        term.chars().all(|needle| chars.any(|c| c == needle))
    })
}

fn reorder(c: &mut Criterion) {
    // One term, several terms, and letters that are spread over the command.
    for query in ["git", "git commit", "crgo"] {
        let terms = ranking_terms(query);
        let results: Vec<_> = Corpus::new(SEED)
            .filter(|command| matches(command, &terms))
            .take(RESULTS)
            .enumerate()
            .map(|(i, command)| history(i, command))
            .collect();

        c.bench_function(&format!("client_reorder_fuzzy/{RESULTS}_results/{query}"), |b| {
            b.iter_batched(
                || results.clone(),
                |results| reorder_fuzzy(DbSearchMode::Fuzzy, black_box(&terms), results),
                BatchSize::SmallInput,
            );
        });
    }
}

fn records() -> Vec<HistoryRecord> {
    Corpus::new(SEED)
        .take(RECORDS)
        .enumerate()
        .map(|(i, command)| HistoryRecord::Create(history(i, command)))
        .collect()
}

fn serialize(record: &HistoryRecord) -> DecryptedData {
    record.serialize().expect("the record is valid")
}

fn serialization(c: &mut Criterion) {
    let records = records();
    let serialized: Vec<_> = records.iter().map(serialize).collect();

    c.bench_function(&format!("client_history_serialize/{RECORDS}_records"), |b| {
        b.iter(|| {
            for record in &records {
                black_box(serialize(black_box(record)));
            }
        });
    });
    c.bench_function(&format!("client_history_deserialize/{RECORDS}_records"), |b| {
        b.iter(|| {
            for data in &serialized {
                black_box(
                    HistoryRecord::deserialize(black_box(data), Version::LATEST.name())
                        .expect("the data was just serialized"),
                );
            }
        });
    });
}

fn encryption(c: &mut Criterion) {
    let key = paseto_v4::Key::from([0x42; 32]);
    let host = Host::new(HostId(uuid(0)));
    let decrypted: Vec<_> = records()
        .iter()
        .enumerate()
        .map(|(i, record)| {
            Record::builder()
                .id(RecordId(uuid(i)))
                .timestamp(u64::conv(NEWEST.as_nanosecond()))
                .host(host.clone())
                .version(RecordVersion::from(Version::LATEST.name().to_string()))
                .tag(RecordTag::History)
                .idx(u64::conv(i))
                .data(serialize(record))
                .build()
        })
        .collect();
    let encrypted: Vec<_> = decrypted.iter().map(|record| record.encrypt(&key)).collect();

    c.bench_function(&format!("client_record_encrypt/{RECORDS}_records"), |b| {
        b.iter(|| {
            for record in &decrypted {
                black_box(black_box(record).encrypt(&key));
            }
        });
    });
    c.bench_function(&format!("client_record_decrypt/{RECORDS}_records"), |b| {
        b.iter(|| {
            for record in &encrypted {
                black_box(black_box(record).decrypt(&key).expect("the key is the same"));
            }
        });
    });
}

criterion_group!(benches, reorder, serialization, encryption);
criterion_main!(benches);
