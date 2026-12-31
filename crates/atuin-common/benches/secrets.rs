//! Benchmarks of finding credentials in the commands that Atuin saves, and in the output and agent
//! messages that it captures.

#![allow(
    clippy::disallowed_methods,
    clippy::significant_drop_tightening,
    reason = "criterion_group! expands to both"
)]

use std::hint::black_box;
use std::num::NonZeroU64;

use atuin_common::secrets::{Redactor, contains_secret, output_unsafe};
use atuin_common::test_utils::corpus::{Corpus, OutputLines};
use criterion::{Criterion, criterion_group, criterion_main};

const COMMANDS: usize = 1_000;

/// The sizes of an agent's message, and of the output of a long build.
const TEXT_BYTES: [usize; 2] = [4 * 1024, 64 * 1024];

/// A different seed gives results that can't be compared to earlier ones.
const SEED: NonZeroU64 = NonZeroU64::new(42).unwrap();

fn commands(c: &mut Criterion) {
    let commands: Vec<_> = Corpus::new(SEED).take(COMMANDS).collect();
    let count = |check: fn(&str) -> bool| {
        commands.iter().filter(|command| check(black_box(command))).count()
    };

    c.bench_function(&format!("common_contains_secret/{COMMANDS}_commands"), |b| {
        // A command with a match stops the scan early.
        assert_eq!(count(contains_secret), 0);
        b.iter(|| count(contains_secret));
    });

    c.bench_function(&format!("common_output_unsafe/{COMMANDS}_commands"), |b| {
        assert_eq!(count(output_unsafe), 0);
        b.iter(|| count(output_unsafe));
    });
}

fn redact(c: &mut Criterion) {
    let redactor = Redactor::default();

    for bytes in TEXT_BYTES {
        let clean = OutputLines::new(SEED).text(bytes, "\n");
        let secret = format!("{clean}DB_PASSWORD=correct-horse-battery-staple\n");

        for (name, text, redacts) in [("clean", &clean, false), ("secret", &secret, true)] {
            c.bench_function(&format!("common_redact/{bytes}_bytes/{name}"), |b| {
                assert_eq!(redactor.redact(text) != text.as_str(), redacts, "{name}");
                b.iter(|| redactor.redact(black_box(text)));
            });
        }
    }
}

criterion_group!(benches, commands, redact);
criterion_main!(benches);
