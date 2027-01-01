//! Benchmarks of reading the transcripts of AI agents, a line at a time.

#![allow(
    clippy::disallowed_methods,
    clippy::significant_drop_tightening,
    reason = "criterion_group! expands to both"
)]

use std::hint::black_box;

use atuin_common::harnesstools::ccode::session::CcodeMessage;
use atuin_common::harnesstools::codex::session::CodexMessage;
use atuin_common::harnesstools::session::synthetic::content_hash;
use atuin_common::harnesstools::session::{Message, SessionId};
use atuin_common::json::js;
use criterion::{Criterion, criterion_group, criterion_main};
use serde::de::DeserializeOwned;

const CCODE: &str = include_str!("../tests/fixtures/ccode/session1.jsonl");
const CODEX: &str = include_str!("../tests/fixtures/codex/session1.jsonl");

fn read<M: Message + DeserializeOwned>(c: &mut Criterion, harness: &str, transcript: &str) {
    let session = SessionId::from("bench-session".to_owned());
    let lines: Vec<_> = transcript.lines().collect();
    let parse = |line: &str| -> M { js::from_slice(line.as_bytes()).expect("the line is valid") };

    c.bench_function(&format!("common_transcript_parse/{}_lines/{harness}", lines.len()), |b| {
        b.iter(|| {
            for line in &lines {
                black_box(parse(black_box(line)));
            }
        });
    });
    // Capture gives a line without an id of its own an id that comes from its content.
    c.bench_function(&format!("common_transcript_hash/{}_lines/{harness}", lines.len()), |b| {
        let messages: Vec<_> = lines.iter().map(|line| parse(line)).collect();
        b.iter(|| {
            for message in &messages {
                black_box(content_hash(&session, black_box(message)));
            }
        });
    });
}

fn transcripts(c: &mut Criterion) {
    read::<CcodeMessage>(c, "claude_code", CCODE);
    read::<CodexMessage>(c, "codex", CODEX);
}

criterion_group!(benches, transcripts);
criterion_main!(benches);
