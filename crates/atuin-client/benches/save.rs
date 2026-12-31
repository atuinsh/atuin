//! Benchmarks of what Atuin does for every command that a shell runs.

#![allow(
    clippy::disallowed_methods,
    clippy::significant_drop_tightening,
    reason = "criterion_group! expands to both"
)]

mod support;

use std::cell::{Cell, LazyCell};
use std::hint::black_box;

use atuin_client::history::History;
use atuin_client::history::store::HistoryStore;
use atuin_client::settings::Settings;
use atuin_common::env::MockEnv;
use atuin_common::test_utils::corpus::Corpus;
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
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

    // Each iteration saves commands that aren't in the database yet.
    let next = Cell::new(HISTORY_LINES);
    let new_entries = || -> Vec<_> {
        let first = next.replace(next.get() + SAVED);
        (first..first + SAVED)
            .map(|i| history(i, entries[i % HISTORY_LINES].command.clone()))
            .collect()
    };

    c.bench_function(&format!("client_history_start/{SAVED}_commands"), |b| {
        let db = &*db;
        b.iter_batched(
            new_entries,
            |entries| {
                for entry in &entries {
                    runtime.block_on(db.save(entry)).expect("the database is writable");
                }
            },
            BatchSize::SmallInput,
        );
    });
    c.bench_function(&format!("client_history_end/{SAVED}_commands"), |b| {
        let (db, store) = (&*db, &*store);
        b.iter_batched(
            || {
                let entries = new_entries();
                runtime.block_on(db.save_bulk(&entries)).expect("the database is writable");
                entries
            },
            |entries| {
                for entry in &entries {
                    runtime.block_on(async {
                        let entry = db.load(entry.id).await.expect("the database is readable");
                        let entry = entry.expect("the command was just saved");
                        db.update(&entry).await.expect("the database is writable");
                        store.push(entry).await.expect("the store is writable");
                    });
                }
            },
            BatchSize::SmallInput,
        );
    });
}

criterion_group!(benches, settings, filter, save);
criterion_main!(benches);
