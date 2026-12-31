//! Benchmarks of `atuin stats`.

#![allow(
    clippy::disallowed_methods,
    clippy::significant_drop_tightening,
    reason = "criterion_group! expands to both"
)]

use std::hint::black_box;
use std::num::NonZeroU64;

use atuin_client::history::History;
use atuin_client::settings::Settings;
use atuin_common::env::MockEnv;
use atuin_common::test_utils::corpus::Corpus;
use atuin_history::stats::compute;
use criterion::{Criterion, criterion_group, criterion_main};
use jiff::Timestamp;

const HISTORY_LINES: usize = 10_000;

/// The number of commands that `atuin stats` lists.
const COUNT: usize = 10;

/// A different seed gives results that can't be compared to earlier ones.
const SEED: NonZeroU64 = NonZeroU64::new(42).unwrap();

/// The statistics don't depend on the time.
const TIME: Timestamp = Timestamp::constant(1_767_225_600, 0);

fn stats(c: &mut Criterion) {
    // Settings from the environment would change the results.
    let env = MockEnv::install();
    env.set("HOME", std::env::temp_dir());
    let settings = Settings::default();

    let history: Vec<History> = Corpus::new(SEED)
        .take(HISTORY_LINES)
        .map(|command| History::import().timestamp(TIME).command(command).build().into())
        .collect();

    for ngram_size in [1, 2] {
        let id = format!("history_stats/{HISTORY_LINES}_lines/ngram_{ngram_size}");
        c.bench_function(&id, |b| {
            b.iter(|| {
                compute(&settings, black_box(&history), COUNT, ngram_size)
                    .expect("the history isn't empty")
            });
        });
    }
}

criterion_group!(benches, stats);
criterion_main!(benches);
