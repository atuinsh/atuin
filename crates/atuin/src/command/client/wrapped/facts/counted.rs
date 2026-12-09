//! The history rows that the facts count.

use atuin_client::history::History;
use jiff::SignedDuration;

/// The largest gap between two rows with the import defaults at which their times count as made up.
///
/// The Bash, Zsh, nu and PowerShell importers make up times 1 ms apart when the history file
/// doesn't record them. nu also steps 1 ms for each line that it skips, so the largest made-up gap
/// is 2 ms, and 5 ms leaves a margin over it. Most history files record whole seconds, so rows with
/// recorded times are at the same time or at least a second apart.
///
/// replxx records milliseconds, so commands that were pasted into a replxx REPL within 5 ms of each
/// other are dropped too. A Bash history's first timestamped command after lines without timestamps
/// is also dropped, because the importer puts it 1 ms after the made-up time of the last line.
const MADE_UP_STEP: SignedDuration = SignedDuration::from_millis(5);

/// Keeps the rows of `history` that the facts count.
///
/// The facts leave out deleted rows, which older versions of Atuin kept as tombstones of random
/// characters. The facts also leave out the rows whose time an importer made up because the
/// shell's history file didn't record when the command ran. `history` must be in the order of the
/// rows' timestamps.
pub fn retain_counted(history: &mut Vec<History>) {
    debug_assert!(history.is_sorted_by_key(|row| row.timestamp));
    #[expect(
        clippy::needless_collect,
        reason = "`retain` borrows `history` mutably, so the made-up rows are found before it runs"
    )]
    let made_up: Vec<usize> =
        (0..history.len()).filter(|&index| has_made_up_time(history, index)).collect();
    let mut made_up = made_up.into_iter().peekable();
    let mut index = 0;
    history.retain(|row| {
        let counted = made_up.next_if_eq(&index).is_none() && row.deleted_at.is_none();
        index += 1;
        counted
    });
}

/// Whether an importer made up the time of the row at `index` of `history`.
///
/// The row has the import defaults, and another row with the import defaults lies within a few
/// milliseconds of it at a different time.
fn has_made_up_time(history: &[History], index: usize) -> bool {
    let at = history[index].timestamp;
    if !history[index].has_import_defaults() {
        return false;
    }
    let gap = |row: &History| row.timestamp.duration_since(at);
    let start = history.partition_point(|row| gap(row) < -MADE_UP_STEP);
    let same_start = history.partition_point(|row| gap(row) < SignedDuration::ZERO);
    let same_end = history.partition_point(|row| gap(row) <= SignedDuration::ZERO);
    let end = history.partition_point(|row| gap(row) <= MADE_UP_STEP);
    history[start..same_start]
        .iter()
        .chain(&history[same_end..end])
        .any(History::has_import_defaults)
}

#[cfg(test)]
mod tests {
    use jiff::{SignedDuration, Timestamp};
    use rstest::rstest;

    use super::*;

    /// The time at which the import ran.
    fn import_time() -> Timestamp {
        "2026-11-28T21:14:00.437Z".parse().unwrap()
    }

    /// The time `millis` milliseconds after the import ran.
    fn ms(millis: i64) -> Timestamp {
        import_time() + SignedDuration::from_millis(millis)
    }

    /// The time `seconds` seconds after a command that a shell recorded with its time.
    fn secs(seconds: i64) -> Timestamp {
        Timestamp::from_second(1_780_000_000 + seconds).unwrap()
    }

    /// A row that an importer read from `shell`'s history file, which records neither the exit
    /// code nor the directory.
    fn imported(shell: &str, at: Timestamp, command: &str) -> History {
        History::import().shell(shell).timestamp(at).command(command).build().into()
    }

    /// A row that Zsh's extended history recorded with its time and duration.
    fn extended(at: Timestamp, command: &str) -> History {
        History::import()
            .shell("zsh")
            .timestamp(at)
            .duration(2_000_000_000)
            .command(command)
            .build()
            .into()
    }

    /// A row that Atuin recorded as the command ran.
    fn captured(at: Timestamp, command: &str) -> History {
        History::import().timestamp(at).command(command).cwd("/home/u").exit(0).build().into()
    }

    fn deleted(mut row: History) -> History {
        row.deleted_at = Some(row.timestamp);
        row
    }

    #[rstest]
    #[case::bash_without_timestamps(
        vec![
            imported("bash", ms(0), "make"),
            imported("bash", ms(1), "ls"),
            imported("bash", ms(2), "cd .."),
        ],
        &[]
    )]
    #[case::bash_with_timestamps(
        vec![
            imported("bash", secs(0), "make"),
            imported("bash", secs(0), "ls"),
            imported("bash", secs(7), "cd .."),
        ],
        &["make", "ls", "cd .."]
    )]
    #[case::bash_lines_after_one_timestamp(
        vec![
            imported("bash", secs(0), "cat <<EOF"),
            imported("bash", secs(0) + SignedDuration::from_millis(1), "hello"),
            imported("bash", secs(0) + SignedDuration::from_millis(2), "EOF"),
            imported("bash", secs(9), "ls"),
        ],
        &["ls"]
    )]
    #[case::zsh_without_extended_history(
        vec![imported("zsh", ms(0), "make"), imported("zsh", ms(1), "ls")],
        &[]
    )]
    #[case::zsh_extended_history(
        vec![extended(secs(0), "make"), extended(secs(0), "ls"), extended(secs(3), "cd ..")],
        &["make", "ls", "cd .."]
    )]
    #[case::zsh_lines_before_the_first_timestamp(
        vec![
            imported("zsh", secs(5) - SignedDuration::from_millis(2), "make"),
            imported("zsh", secs(5) - SignedDuration::from_millis(1), "ls"),
            extended(secs(5), "cd .."),
            extended(secs(8), "vim"),
        ],
        &["cd ..", "vim"]
    )]
    #[case::nu_with_a_skipped_line(
        vec![
            imported("nu", ms(0), "make"),
            imported("nu", ms(1), "ls"),
            imported("nu", ms(3), "cd .."),
        ],
        &[]
    )]
    #[case::powershell(
        vec![imported("powershell", ms(0), "make"), imported("powershell", ms(1), "ls")],
        &[]
    )]
    #[case::fish(
        vec![
            imported("fish", secs(0), "make"),
            imported("fish", secs(0), "ls"),
            imported("fish", secs(4), "cd .."),
        ],
        &["make", "ls", "cd .."]
    )]
    #[case::captured_rows_during_an_import(
        vec![
            imported("bash", ms(0), "make"),
            imported("bash", ms(1), "ls"),
            captured(ms(1), "git status"),
            captured(ms(60_000), "vim"),
        ],
        &["git status", "vim"]
    )]
    #[case::one_imported_row(vec![imported("bash", ms(0), "make")], &["make"])]
    #[case::a_few_ms_apart(vec![imported("nu", ms(0), "make"), imported("nu", ms(5), "ls")], &[])]
    #[case::further_apart(
        vec![imported("nu", ms(0), "make"), imported("nu", ms(6), "ls")],
        &["make", "ls"]
    )]
    #[case::deleted_rows(
        vec![deleted(captured(secs(0), "rm -rf /")), captured(secs(1), "ls")],
        &["ls"]
    )]
    fn counted_rows_by_importer(#[case] mut history: Vec<History>, #[case] expected: &[&str]) {
        retain_counted(&mut history);
        let kept: Vec<&str> = history.iter().map(|row| row.command.as_str()).collect();
        assert_eq!(kept, expected);
    }
}
