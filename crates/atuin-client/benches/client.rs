//! Benchmarks of searching the history database, of ranking fuzzy search results, and of preparing
//! history records for sync.

#![allow(
    clippy::disallowed_methods,
    clippy::significant_drop_tightening,
    reason = "criterion_group! expands to both"
)]

mod support;

use std::cell::LazyCell;
use std::hint::black_box;

use atuin_client::database::{DbSearchMode, HISTORY_COLUMNS, OptFilters, ranking_terms};
use atuin_client::history::store::HistoryRecord;
use atuin_client::history::{Version, all_user_author_filter};
use atuin_client::ordering::reorder_fuzzy;
use atuin_client::settings::FilterMode;
use atuin_common::filter::OrFilter;
use atuin_common::test_utils::corpus::Corpus;
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use easy_cast::Conv;
use support::{HISTORY_LINES, RECORDS, SEED, history, serialize};

/// The number of results that the interactive search asks for.
const RESULTS: usize = 200;

/// A query that matches none of the commands, so that the search reads all of them.
const NO_MATCH: &str = "zzznomatchzzz";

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

/// Searches of 10,000 commands, as the interactive search and the shell plugins run them.
///
/// sqlx always runs SQLite on a thread of its own, so these benchmarks use two threads. CodSpeed
/// counts the work of both. Its counts for `directory` differ by up to 8% between runs, and those of
/// the others by less than 1%.
fn search(c: &mut Criterion) {
    let runtime = support::runtime();
    let entries = LazyCell::new(|| support::entries(HISTORY_LINES));
    let db = LazyCell::new(|| runtime.block_on(support::database(&entries)));
    let context = LazyCell::new(|| support::context(&entries[0]));
    let search = |mode, filter, query: &str, filters: OptFilters<'_>| {
        runtime
            .block_on(db.search(mode, filter, &context, black_box(query), filters))
            .expect("the search succeeds")
    };

    // An empty query, for a directory that holds half of the history, and for all of it.
    for (name, filter, limit) in [
        ("directory", FilterMode::Directory, Some(RESULTS)),
        ("directory_no_limit", FilterMode::Directory, None),
        ("global", FilterMode::Global, Some(RESULTS)),
    ] {
        let run = || {
            search(DbSearchMode::Fuzzy, filter, "", OptFilters {
                limit: limit.map(i64::conv),
                authors: all_user_author_filter(),
                ..OptFilters::default()
            })
        };
        c.bench_function(&format!("client_search/{HISTORY_LINES}_lines/{name}"), |b| {
            assert!(!run().is_empty());
            support::warm_up(run);
            b.iter(run);
        });
    }

    // The interactive search also returns commands that have no recorded shell.
    let shells = ["".to_owned(), "zsh".to_owned()];
    let shells = OrFilter::new_unchecked(shells.as_slice());

    for (mode_name, mode, query) in [
        ("fuzzy", DbSearchMode::Fuzzy, "git"),
        ("fuzzy", DbSearchMode::Fuzzy, "git commit"),
        ("fuzzy", DbSearchMode::Fuzzy, "HEAD"),
        ("fuzzy", DbSearchMode::Fuzzy, NO_MATCH),
        ("full_text", DbSearchMode::FullText, "git commit"),
    ] {
        let run = || {
            search(mode, FilterMode::Global, query, OptFilters {
                limit: Some(i64::conv(RESULTS)),
                authors: all_user_author_filter(),
                shells,
                ..OptFilters::default()
            })
        };
        let id = format!("client_search/{HISTORY_LINES}_lines/{mode_name}/{query}");
        c.bench_function(&id, |b| {
            // A broken query would otherwise look like a fast search.
            assert_eq!(run().is_empty(), query == NO_MATCH, "{query:?}");
            support::warm_up(run);
            b.iter(run);
        });
    }

    // zsh-autosuggestions and ble.sh ask for one command at each keystroke. A search that finds one
    // stops early, and does so little work that its count changes by 11% between runs.
    let run = || {
        search(DbSearchMode::Prefix, FilterMode::Global, NO_MATCH, OptFilters {
            limit: Some(1),
            authors: all_user_author_filter(),
            ..OptFilters::default()
        })
    };
    c.bench_function(&format!("client_autosuggest/{HISTORY_LINES}_lines/{NO_MATCH}"), |b| {
        assert!(run().is_empty());
        support::warm_up(run);
        b.iter(run);
    });
}

/// The other reads of the history database.
fn read(c: &mut Criterion) {
    let runtime = support::runtime();
    let entries = LazyCell::new(|| support::entries(HISTORY_LINES));
    let db = LazyCell::new(|| runtime.block_on(support::database(&entries)));

    // The daemon answers a search with ids, and the search UI reads those commands.
    c.bench_function(&format!("client_read_ids/{RESULTS}_ids"), |b| {
        let db = &*db;
        let ids: Vec<_> = entries
            .iter()
            .step_by(HISTORY_LINES / RESULTS)
            .map(|entry| format!("'{}'", entry.id))
            .collect();
        let query =
            format!("select {HISTORY_COLUMNS} from history where id in ({})", ids.join(","));
        let run = || {
            let found =
                runtime.block_on(db.query_history(black_box(&query))).expect("the query succeeds");
            assert_eq!(found.len(), RESULTS);
            found
        };
        support::warm_up(run);
        b.iter(run);
    });

    // `atuin history list` and `atuin stats` read every command.
    c.bench_function(&format!("client_list/{HISTORY_LINES}_lines"), |b| {
        let db = &*db;
        let context = support::context(&entries[0]);
        b.iter(|| {
            let found = runtime
                .block_on(db.list([], &context, None, false, false, None))
                .expect("the query succeeds");
            assert_eq!(found.len(), HISTORY_LINES);
            found
        });
    });
}

fn records() -> Vec<HistoryRecord> {
    Corpus::new(SEED)
        .take(RECORDS)
        .enumerate()
        .map(|(i, command)| HistoryRecord::Create(history(i, command)))
        .collect()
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
    let key = support::key();
    let decrypted: Vec<_> = Corpus::new(SEED)
        .take(RECORDS)
        .enumerate()
        .map(|(i, command)| support::record(i, history(i, command)))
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

criterion_group!(benches, search, read, reorder, serialization, encryption);
criterion_main!(benches);
