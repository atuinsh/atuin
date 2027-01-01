//! Benchmarks of how long the interactive search takes to open, as the user of a terminal sees it.
//!
//! Each run starts `atuin search -i` in a PTY and stops the clock when the text that it waits for
//! is on the screen. The clock includes the start of the process, and 1 to 2 ms that the PTY and
//! the screen parser add.
//!
//! The results are wall time, so compare runs from the same idle machine. CodSpeed simulates the
//! CPU and leaves out system calls, so these benchmarks aren't in CI's Benchmarks step.
//!
//! `cargo bench` optimizes Atuin differently from a release. Add `--profile dist` to measure the
//! binary that users get.

#![allow(
    clippy::disallowed_methods,
    clippy::significant_drop_tightening,
    reason = "criterion_group! expands to both"
)]

#[cfg(unix)]
#[path = "../tests/common/mod.rs"]
mod common;
#[cfg(unix)]
#[allow(dead_code, reason = "shared with the e2e tests")]
#[path = "../tests/common/pty.rs"]
mod pty;
#[cfg(unix)]
#[allow(dead_code, reason = "shared with the e2e tests")]
#[path = "../tests/common/shell.rs"]
mod shell;

#[cfg(unix)]
mod unix {
    use std::collections::BTreeMap;
    use std::fmt::Write as _;
    use std::num::NonZeroU64;
    use std::path::Path;
    use std::time::{Duration, Instant};

    use atuin_common::test_utils::corpus::Corpus;
    use criterion::Criterion;

    use crate::common::{FreshEnv, SESSION, output};
    use crate::pty::PtyShell;

    const HISTORY_LINES: usize = 100_000;

    /// A different seed gives results that can't be compared to earlier ones.
    const SEED: NonZeroU64 = NonZeroU64::new(42).unwrap();

    /// The Unix time of the oldest command.
    const OLDEST: usize = 1_700_000_000;

    /// The newest command, which is the first result of an empty query.
    const NEWEST: &str = "echo the newest command";

    /// A part of the key hints that the search draws in its first frame.
    ///
    /// The search reads keys from that frame on.
    const KEY_HINT: &str = ": exit";

    const CTRL_C: &[u8] = b"\x03";

    /// A home with [`HISTORY_LINES`] commands in its history.
    fn home() -> FreshEnv {
        const INTERVAL_SECS: usize = 37;

        let env = FreshEnv::new();
        let commands = Corpus::new(SEED).take(HISTORY_LINES - 1).chain([NEWEST.to_owned()]);
        let mut histfile = String::new();
        for (i, command) in commands.enumerate() {
            writeln!(histfile, "#{}\n{command}", OLDEST + i * INTERVAL_SECS)
                .expect("a String is writable");
        }
        let path = env.home().join(".bash_history");
        std::fs::write(&path, histfile).expect("the home is writable");

        let mut import = env.atuin(&["import", "bash"]);
        import.env("HISTFILE", path);
        output(import);
        env
    }

    /// Open the search, and measure how long it takes until `text` is on the screen.
    fn time_until(text: &str, env: &FreshEnv) -> Duration {
        let atuin = Path::new(env!("CARGO_BIN_EXE_atuin"));
        let args = ["search".to_owned(), "-i".to_owned()];
        let vars = BTreeMap::from([("ATUIN_SESSION".to_owned(), SESSION.to_owned())]);

        let start = Instant::now();
        let mut search = PtyShell::spawn(atuin, &args, env, &vars);
        search.wait_for(text);
        let elapsed = start.elapsed();

        // Killing the search would leave SQLite's write-ahead log for the next run to recover.
        search.send(CTRL_C);
        search.wait_for_exit();
        elapsed
    }

    pub fn startup(c: &mut Criterion) {
        // Built before Criterion's warm-up, which would otherwise count the import as a slow run.
        let env = home();
        for (name, text) in [("first_frame", KEY_HINT), ("first_result", NEWEST)] {
            c.bench_function(&format!("atuin_search_startup/{HISTORY_LINES}_lines/{name}"), |b| {
                b.iter_custom(|runs| (0..runs).map(|_| time_until(text, &env)).sum());
            });
        }
    }
}

#[cfg(unix)]
criterion::criterion_group!(benches, unix::startup);
#[cfg(unix)]
criterion::criterion_main!(benches);

#[cfg(not(unix))]
fn main() {}
