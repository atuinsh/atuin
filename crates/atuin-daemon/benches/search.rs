//! Benchmarks of the daemon's fuzzy search over synthetic shell history, and of building its index.

#![allow(
    clippy::disallowed_methods,
    clippy::significant_drop_tightening,
    reason = "criterion_group! expands to both"
)]

use std::cell::LazyCell;
use std::hint::black_box;
use std::num::NonZeroU64;

use atuin_client::history::History;
use atuin_common::path::DisplayRichExt as _;
use atuin_common::test_utils::corpus::Corpus;
use atuin_daemon::search::{IndexFilterMode, SearchIndex};
use criterion::{Criterion, criterion_group, criterion_main};
use easy_cast::Conv;
use jiff::{SignedDuration, Timestamp};

/// How many lines of history to index.
///
/// The index searches 10,000 or more unique commands with several threads, and the number of
/// threads depends on the machine. CodSpeed gets only the sizes that stay below that, so that its
/// results don't depend on the machine.
const HISTORY_LINES: &[usize] = if cfg!(codspeed) {
    &[10_000, 40_000]
} else {
    &[10_000, 40_000, 100_000, 1_000_000]
};

/// How many lines of history to build an index from.
const BUILD_LINES: usize = 10_000;

/// Queries as people type them: nothing yet, short prefixes, several words, and no match.
const QUERIES: &[&str] =
    &["", "g", "git", "git p", "cargo build", "docker compose up", "zzznomatchzzz"];

/// The number of results that the interactive search asks for.
const LIMIT: usize = 200;

const DIRS: &[&str] = &[
    "/home/user/src/atuin",
    "/home/user/src/backend",
    "/home/user/src/frontend",
    "/home/user/dotfiles",
    "/home/user",
    "/tmp/scratch",
    "/var/log",
    "/opt/deploy",
];

/// A different seed gives results that can't be compared to earlier ones.
const SEED: NonZeroU64 = NonZeroU64::new(42).unwrap();

/// The time of the newest command. It is fixed because frecency depends on the time.
const NOW: Timestamp = Timestamp::constant(1_767_225_600, 0);

fn history(lines: usize) -> impl Iterator<Item = History> {
    const INTERVAL_SECS: i64 = 37;
    const YEAR_SECS: i64 = 365 * 24 * 60 * 60;

    Corpus::new(SEED).take(lines).enumerate().map(|(i, command)| {
        let age = SignedDuration::from_secs(i64::conv(i) * INTERVAL_SECS % YEAR_SECS);
        History::from(
            History::import()
                .timestamp(NOW - age)
                .command(command)
                .cwd(DIRS[i % DIRS.len()])
                // The index skips commands that an agent ran. Without an explicit author, the
                // author comes from the environment, which can name an agent.
                .author("bench-user")
                .build(),
        )
    })
}

fn index(lines: usize) -> SearchIndex {
    let mut index = SearchIndex::default();
    index.add_history_at(history(lines), NOW);
    index
}

fn search(c: &mut Criterion) {
    let directory =
        IndexFilterMode::Directory(DIRS[0].display_rich().trailing_slash(true).to_string());
    let cases = QUERIES.iter().map(|&query| (query, "global", &IndexFilterMode::Global)).chain([(
        "git",
        "directory",
        &directory,
    )]);

    for &lines in HISTORY_LINES {
        // Built on first use, so that a filtered run skips the indexes that it doesn't need.
        let index = LazyCell::new(|| index(lines));

        for (query, filter_name, filter) in cases.clone() {
            let count = |query: &str| {
                index.search(query, filter, LIMIT).expect("the filter needs no database").count()
            };
            let name = if query.is_empty() {
                "empty"
            } else {
                query
            };

            let id = format!("daemon_search/{lines}_lines/{filter_name}/{name}");
            c.bench_function(&id, |b| {
                // A broken query or filter would otherwise look like a fast search.
                assert_eq!(count(query) == 0, query == "zzznomatchzzz", "{query:?}");
                b.iter(|| count(black_box(query)));
            });
        }
    }
}

/// The daemon indexes the whole history when it starts, and each command when it ends.
fn build(c: &mut Criterion) {
    c.bench_function(&format!("daemon_index_build/{BUILD_LINES}_lines"), |b| {
        let history: Vec<_> = history(BUILD_LINES).collect();
        b.iter_with_large_drop(|| {
            let mut index = SearchIndex::default();
            index.add_history_at(black_box(&history), NOW);
            index
        });
    });
}

criterion_group!(benches, search, build);
criterion_main!(benches);
