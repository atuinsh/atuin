//! Benchmarks of the `smart_sort` setting, which reorders the results of each interactive search.

#![allow(
    clippy::disallowed_methods,
    clippy::significant_drop_tightening,
    reason = "criterion_group! expands to both"
)]

use std::hint::black_box;
use std::num::NonZeroU64;

use atuin_client::history::History;
use atuin_common::test_utils::corpus::Corpus;
use atuin_history::sort::sort;
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use easy_cast::Conv;
use jiff::{SignedDuration, Timestamp};

/// The number of results that the interactive search asks for.
const RESULTS: usize = 200;

/// A different seed gives results that can't be compared to earlier ones.
const SEED: NonZeroU64 = NonZeroU64::new(42).unwrap();

/// The time of the newest command. It is in the past because the sort compares it to the clock.
const NEWEST: Timestamp = Timestamp::constant(1_767_225_600, 0);

/// Search results for `query`, newest first.
fn results(query: &str) -> Vec<History> {
    Corpus::new(SEED)
        .filter(|command| command.contains(query))
        .take(RESULTS)
        .enumerate()
        .map(|(i, command)| {
            History::import()
                .timestamp(NEWEST - SignedDuration::from_mins(i64::conv(i)))
                .command(command)
                .build()
                .into()
        })
        .collect()
}

fn smart_sort(c: &mut Criterion) {
    for query in ["git", "cargo"] {
        let results = results(query);
        c.bench_function(&format!("history_smart_sort/{RESULTS}_results/{query}"), |b| {
            b.iter_batched(
                || results.clone(),
                |results| sort(black_box(query), results),
                BatchSize::SmallInput,
            );
        });
    }
}

criterion_group!(benches, smart_sort);
criterion_main!(benches);
