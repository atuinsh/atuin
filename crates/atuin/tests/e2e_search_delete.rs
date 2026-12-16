//! `atuin search --delete` with a `--limit` or `--offset` window, run against a fresh home.

#![cfg(unix)]

mod common;

use std::collections::BTreeSet;
use std::process::Command;

use common::{FreshEnv, Process, SESSION, output};
use rstest::{fixture, rstest};

/// The history that every test starts from, oldest first. `foo a` runs twice, so a window over
/// history entries holds different entries than a window over commands.
const HISTORY: [&str; 6] = ["foo old", "foo b", "foo a", "foo a", "bar", "baz"];

/// A fresh home whose history holds [`HISTORY`].
struct Seeded(FreshEnv);

impl Seeded {
    /// `atuin search` with `args`, in the shell session that recorded the history.
    fn search(&self, args: &[&str]) -> Command {
        let mut command = self.0.atuin(&[&["search"], args].concat());
        command.env("ATUIN_SESSION", SESSION);
        command
    }

    /// The value of `format` for every history entry.
    fn entries(&self, format: &str) -> Vec<String> {
        let mut command = self.0.atuin(&["history", "list", "--format", format]);
        command.env("ATUIN_SESSION", SESSION);
        output(command).lines().map(str::to_owned).collect()
    }

    /// The commands in history, sorted.
    fn commands(&self) -> Vec<String> {
        let mut commands = self.entries("{command}");
        commands.sort_unstable();
        commands
    }
}

#[fixture]
fn seeded() -> Seeded {
    let env = FreshEnv::new();
    for command in HISTORY {
        env.record(command, SESSION, env.home());
    }
    Seeded(env)
}

/// `--delete` removes exactly the entries that the same search lists without `--delete`.
#[rstest]
#[case::limit(&["--limit", "2"])]
#[case::limit_and_offset(&["--limit", "2", "--offset", "1"])]
#[case::reversed(&["--limit", "2", "--reverse"])]
#[case::offset_past_a_repeated_command(&["--offset", "1", "foo"])]
fn delete_removes_the_entries_that_the_search_lists(seeded: Seeded, #[case] window: &[&str]) {
    let listed: BTreeSet<_> =
        output(seeded.search(&[&["--include-duplicates", "--format", "{uuid}"], window].concat()))
            .lines()
            .map(str::to_owned)
            .collect();
    assert!(!listed.is_empty(), "the search lists no entries to delete");

    let before: BTreeSet<_> = seeded.entries("{uuid}").into_iter().collect();
    output(seeded.search(&[&["--delete", "--include-duplicates"], window].concat()));
    let after: BTreeSet<_> = seeded.entries("{uuid}").into_iter().collect();

    assert_eq!(before.difference(&after).cloned().collect::<BTreeSet<_>>(), listed);
}

/// The shell hook saves a command before it runs, so `atuin search --delete --limit 1` is the
/// newest entry while it runs. The window leaves that entry out and deletes `baz`.
#[rstest]
fn a_window_leaves_out_the_running_command(seeded: Seeded) {
    let delete = ["--delete", "--limit", "1", "--include-duplicates"];
    let line = format!("atuin search {}", delete.join(" "));
    let mut start = seeded.0.atuin(&["history", "start", "--", &line]);
    start.env("ATUIN_SESSION", SESSION);
    let id = output(start);

    let mut search = seeded.search(&delete);
    search.env("ATUIN_HISTORY_ID", id.trim());
    output(search);

    let mut expected: Vec<_> = HISTORY[..5].iter().copied().chain([line.as_str()]).collect();
    expected.sort_unstable();
    assert_eq!(seeded.commands(), expected);
}

#[rstest]
#[case::no_query(&["--delete"])]
#[case::offset_without_a_query(&["--delete", "--include-duplicates", "--offset", "1"])]
#[case::delete_it_all_with_a_query(&["--delete-it-all", "foo"])]
#[case::negative_limit(&["--delete", "--include-duplicates", "--limit=-1"])]
#[case::zero_limit(&["--delete", "--include-duplicates", "--limit", "0"])]
#[case::limit_without_duplicates(&["--delete", "--limit", "1", "foo"])]
#[case::offset_without_duplicates(&["--delete", "--offset", "1", "foo"])]
#[case::delete_it_all_with_limit(&["--delete-it-all", "--include-duplicates", "--limit", "1"])]
#[case::delete_it_all_with_offset(&["--delete-it-all", "--include-duplicates", "--offset", "1"])]
fn delete_refuses_arguments_it_cannot_honour(seeded: Seeded, #[case] args: &[&str]) {
    let out = Process::spawn(seeded.search(args)).wait();

    assert!(!out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let mut history = HISTORY.to_vec();
    history.sort_unstable();
    assert_eq!(seeded.commands(), history);
}
