//! Benchmarks of what the PTY proxy does with the output of commands.

#![allow(
    clippy::disallowed_methods,
    clippy::significant_drop_tightening,
    reason = "criterion_group! expands to both"
)]

#[cfg(unix)]
mod unix {
    use std::hint::black_box;
    use std::num::{NonZeroU16, NonZeroU64};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use atuin_client::history::HistoryId;
    use atuin_common::test_utils::corpus::OutputLines;
    use atuin_pty_proxy::CaptureConfig;
    use atuin_pty_proxy::bench::Pipeline;
    use criterion::{BatchSize, Criterion};
    use uuid::Uuid;

    const ROWS: NonZeroU16 = NonZeroU16::new(50).unwrap();
    const COLS: NonZeroU16 = NonZeroU16::new(160).unwrap();

    /// The size of the proxy's read buffer.
    const READ_BYTES: usize = 8192;

    const OUTPUT_BYTES: usize = 64 * 1024;

    /// The default of the `output.max_output_size` setting.
    const MAX_CAPTURE_BYTES: usize = 1_000_000;

    /// A different seed gives results that can't be compared to earlier ones.
    const SEED: NonZeroU64 = NonZeroU64::new(42).unwrap();

    /// A command's output between the markers that the shell integration prints around it.
    fn marked(output: &str) -> Vec<u8> {
        let id = HistoryId::new(Uuid::from_u128(1));
        format!("\x1b]18188735;C;{id}\x07{output}\x1b]18188735;D;{id}\x07").into_bytes()
    }

    pub fn output(c: &mut Criterion) {
        let output = marked(&OutputLines::new(SEED).text(OUTPUT_BYTES, "\r\n"));
        let captures = Arc::new(AtomicUsize::new(0));
        let pipeline = |captured: bool| {
            let captures = Arc::clone(&captures);
            let config = CaptureConfig {
                sink: Box::new(move |_, capture| {
                    captures.fetch_add(1, Ordering::Relaxed);
                    black_box(capture);
                }),
                max_output_bytes: MAX_CAPTURE_BYTES,
            };
            Pipeline::new(ROWS, COLS, captured.then_some(config))
        };
        let read_all = |mut pipeline: Pipeline| {
            for read in output.chunks(READ_BYTES) {
                pipeline.read(black_box(read));
            }
            pipeline
        };

        for (name, captured) in [("screen_only", false), ("capture", true)] {
            c.bench_function(&format!("pty_proxy_output/{OUTPUT_BYTES}_bytes/{name}"), |b| {
                // A marker that the proxy doesn't recognize would otherwise look like a fast
                // capture.
                captures.store(0, Ordering::Relaxed);
                read_all(pipeline(captured));
                assert_eq!(captures.load(Ordering::Relaxed), usize::from(captured), "{name}");

                b.iter_batched(|| pipeline(captured), read_all, BatchSize::SmallInput);
            });
        }
    }

    /// The shell redraws the line that is being edited at each keystroke, in a read of its own.
    pub fn keystrokes(c: &mut Criterion) {
        const LINE: &str = "cargo test --workspace --all-features";

        let redraws: Vec<_> = (1..=LINE.len())
            .map(|end| format!("\r\x1b[32m~/src/atuin\x1b[m $ {}\x1b[K", &LINE[..end]))
            .collect();
        let mut pipeline = Pipeline::new(ROWS, COLS, None);

        c.bench_function(&format!("pty_proxy_keystrokes/{}_redraws", redraws.len()), |b| {
            b.iter(|| {
                for redraw in &redraws {
                    pipeline.read(black_box(redraw.as_bytes()));
                }
            });
        });
    }

    /// Opening the search UI asks the proxy for the screen, to restore it afterwards.
    pub fn encoded_screen(c: &mut Criterion) {
        c.bench_function(&format!("pty_proxy_encoded_screen/{ROWS}x{COLS}"), |b| {
            let mut pipeline = Pipeline::new(ROWS, COLS, None);
            pipeline.read(OutputLines::new(SEED).text(OUTPUT_BYTES, "\r\n").as_bytes());
            b.iter(|| black_box(&pipeline).encoded_screen());
        });
    }
}

#[cfg(unix)]
criterion::criterion_group!(benches, unix::output, unix::keystrokes, unix::encoded_screen);
#[cfg(unix)]
criterion::criterion_main!(benches);

#[cfg(not(unix))]
fn main() {}
