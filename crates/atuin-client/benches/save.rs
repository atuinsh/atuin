//! Benchmarks of what Atuin does for every command that a shell runs.

#![allow(
    clippy::disallowed_methods,
    clippy::significant_drop_tightening,
    reason = "criterion_group! expands to both"
)]

mod support;

use std::cell::LazyCell;
use std::hint::black_box;

use atuin_client::history::History;
use atuin_client::history::store::HistoryStore;
use atuin_client::settings::Settings;
use atuin_common::env::MockEnv;
use atuin_common::test_utils::corpus::Corpus;
use atuin_domain::record::{RecordSeriesKey, RecordTag};
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use easy_cast::Conv;
use support::{HISTORY_LINES, SEED, history};
use tempfile::TempDir;

/// The number of commands to filter at once, because the time depends on the command.
const FILTERED: usize = 1_000;

/// The number of commands to save at once. The work for one command is so small that the time to wake
/// SQLite's thread would change the results between runs.
const SAVED: usize = 100;

/// A home directory with the config file that Atuin creates on its first run.
struct Home {
    _env: MockEnv,
    _dir: TempDir,
}

impl Home {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("the directory can be created");
        let env = MockEnv::install();
        env.set("HOME", dir.path());
        env.set("ATUIN_HOME", dir.path());
        env.set("ATUIN_CONFIG_DIR", dir.path());
        // The first load writes the config file, and the later ones read it.
        Settings::new().expect("the default config is valid");
        Self {
            _env: env,
            _dir: dir,
        }
    }
}

fn settings(c: &mut Criterion) {
    let _home = Home::new();

    c.bench_function("client_settings_load/default_config", |b| {
        b.iter(|| Settings::new().expect("the default config is valid"));
    });
}

fn filter(c: &mut Criterion) {
    let _home = Home::new();
    let settings = Settings::new().expect("the default config is valid");
    let entries: Vec<_> =
        Corpus::new(SEED).take(FILTERED).enumerate().map(|(i, cmd)| history(i, cmd)).collect();
    let saved = |mut entries: Vec<History>| -> usize {
        entries.iter_mut().map(|h| usize::from(h.prepare_for_storage(black_box(&settings)))).sum()
    };

    c.bench_function(&format!("client_save_filter/{FILTERED}_commands"), |b| {
        // A command that isn't saved can skip the slower checks.
        assert_eq!(saved(entries.clone()), FILTERED);
        b.iter_batched(|| entries.clone(), saved, BatchSize::SmallInput);
    });
}

/// The database writes of `atuin history start` and `atuin history end` without the daemon.
fn save(c: &mut Criterion) {
    let runtime = support::runtime();
    let entries = LazyCell::new(|| support::entries(HISTORY_LINES));
    let db = LazyCell::new(|| runtime.block_on(support::database(&entries)));
    let store = LazyCell::new(|| {
        let records = support::encrypted(HISTORY_LINES);
        HistoryStore::new(
            runtime.block_on(support::store(&records)),
            support::host().id,
            support::key(),
        )
    });

    let new = LazyCell::new(|| -> Vec<_> {
        (0..SAVED).map(|i| history(HISTORY_LINES + i, entries[i].command.clone())).collect()
    });

    c.bench_function(&format!("client_history_start/{SAVED}_commands"), |b| {
        let (db, new) = (&*db, &*new);
        b.iter_batched(
            // Delete what the previous iteration saved, so that the database doesn't grow.
            || {
                let rows = runtime.block_on(async {
                    let ids = new.iter().map(|entry| entry.id);
                    db.delete_rows(ids).await.expect("the database is writable");
                    db.history_count(true).await.expect("the database is readable")
                });
                assert_eq!(rows, i64::conv(HISTORY_LINES));
            },
            |()| {
                for entry in new {
                    runtime.block_on(db.save(entry)).expect("the database is writable");
                }
            },
            BatchSize::PerIteration,
        );
    });
    c.bench_function(&format!("client_history_end/{SAVED}_commands"), |b| {
        let (db, store, new) = (&*db, &*store, &*new);
        runtime.block_on(db.save_bulk(new)).expect("the database is writable");
        let series = RecordSeriesKey::new(store.host_id, RecordTag::History);
        b.iter_batched(
            // Delete what the previous iteration saved, so that the store doesn't grow.
            || {
                let records = runtime.block_on(async {
                    let saved =
                        store.store.next(&series, u64::conv(HISTORY_LINES), u64::conv(SAVED));
                    for record in saved.await.expect("the store is readable") {
                        store.store.delete(record.id).await.expect("the store is writable");
                    }
                    store.store.len(&series).await.expect("the store is readable")
                });
                assert_eq!(records, u64::conv(HISTORY_LINES));
            },
            |()| {
                for entry in new {
                    runtime.block_on(async {
                        let entry = db.load(entry.id).await.expect("the database is readable");
                        let entry = entry.expect("the command was saved");
                        db.update(&entry).await.expect("the database is writable");
                        store.push(entry).await.expect("the store is writable");
                    });
                }
            },
            BatchSize::PerIteration,
        );
    });
}

criterion_group!(benches, settings, filter, save);
criterion_main!(benches);
