//! The most common mistyped command of the user.

use std::collections::{HashMap, HashSet};

use atuin_client::history::History;
use atuin_client::settings::Settings;
use atuin_common::secrets::Redactor;

use crate::command::client::wrapped::facts::{UNKNOWN_EXIT, program};

/// A command that the user often mistyped and then retyped correctly.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_field_names, reason = "the scenes name the mistyped command `typo`")]
pub struct Typo {
    pub typo: String,
    pub fix: String,
    pub count: u32,
    /// The shell in which the user mistyped the command most often.
    pub shell: Option<String>,
}

/// The longest time between a failed command and its correction.
const RETRY_WINDOW_NANOS: i128 = 120_000_000_000;

/// The number of commands after a failed command that can be its correction.
const RETRY_LOOKAHEAD: usize = 3;

/// The edit distances between a typo and its correction that count as a typo.
const TYPO_DISTANCES: std::ops::RangeInclusive<usize> = 1..=2;

/// The fewest characters that a typo has.
const MIN_TYPO_CHARS: usize = 2;

/// The fewest occurrences of a typo that make it worth reporting.
const MIN_OCCURRENCES: u32 = 2;

/// A command and the command that corrected it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Pair<'a> {
    typo: &'a str,
    fix: &'a str,
}

/// The occurrences of one mistyped and corrected pair of commands.
#[derive(Default)]
struct Occurrences<'a> {
    count: u32,
    shells: HashMap<&'a str, u32>,
}

impl Occurrences<'_> {
    /// The shell that has the most occurrences, preferring the first alphabetically on ties.
    fn top_shell(&self) -> Option<&str> {
        self.shells
            .iter()
            .max_by_key(|&(shell, count)| (count, std::cmp::Reverse(shell)))
            .map(|(&shell, _)| shell)
    }
}

/// Find the typo that the user made most often, from at least two occurrences.
pub fn find_typo<'a>(
    settings: &Settings,
    redactor: &Redactor,
    user_history: impl IntoIterator<Item = &'a History>,
) -> Option<Typo> {
    // Sorting by session first makes every session's commands contiguous and in time order.
    let mut history: Vec<&History> = user_history.into_iter().collect();
    history.sort_by_key(|entry| (&entry.session, entry.timestamp));

    // A command that ever succeeded is a real command, however close it is to another one.
    let succeeded: HashSet<&str> = history
        .iter()
        .filter(|entry| entry.exit == 0)
        .map(|entry| program(settings, &entry.command))
        .collect();

    let mut pairs = HashMap::<Pair, Occurrences>::new();
    for (index, failed) in history.iter().enumerate() {
        if failed.exit == 0 || failed.exit == UNKNOWN_EXIT {
            continue;
        }
        let typo = program(settings, &failed.command);
        let correction = history[index + 1..]
            .iter()
            .take(RETRY_LOOKAHEAD)
            .take_while(|next| {
                next.session == failed.session
                    && next.timestamp.as_nanosecond() - failed.timestamp.as_nanosecond()
                        <= RETRY_WINDOW_NANOS
            })
            .find(|next| next.exit == 0);
        let Some(correction) = correction else {
            continue;
        };
        let fix = program(settings, &correction.command);

        if !succeeded.contains(typo)
            && !fix.is_empty()
            && typo.chars().count() >= MIN_TYPO_CHARS
            && TYPO_DISTANCES.contains(&strsim::damerau_levenshtein(typo, fix))
        {
            let occurrences = pairs.entry(Pair { typo, fix }).or_default();
            occurrences.count += 1;
            if let Some(shell) = &failed.shell {
                *occurrences.shells.entry(shell).or_default() += 1;
            }
        }
    }

    pairs
        .into_iter()
        .filter(|(_, occurrences)| occurrences.count >= MIN_OCCURRENCES)
        .min_by_key(|&(pair, ref occurrences)| (std::cmp::Reverse(occurrences.count), pair))
        .map(|(pair, occurrences)| Typo {
            typo: redactor.redact(pair.typo).into_owned(),
            fix: redactor.redact(pair.fix).into_owned(),
            count: occurrences.count,
            shell: occurrences.top_shell().map(str::to_owned),
        })
}

#[cfg(test)]
mod tests {
    use atuin_client::history::AuthorKind;
    use jiff::Timestamp;
    use rstest::{fixture, rstest};

    use super::*;

    #[fixture]
    fn settings() -> Settings {
        Settings::utc()
    }

    fn step(session: &str, secs: i64, command: &str, exit: i64) -> History {
        History::import()
            .timestamp(Timestamp::from_second(1_767_312_000 + secs).unwrap())
            .command(command)
            .exit(exit)
            .session(session)
            .shell("zsh")
            .author_kind(Some(AuthorKind::User))
            .build()
            .into()
    }

    /// A mistyped command, then its correction, starting at `secs`.
    fn retype(session: &str, secs: i64, typo: &str, fix: &str) -> [History; 2] {
        [step(session, secs, typo, 127), step(session, secs + 5, fix, 0)]
    }

    fn twice(typo: &str, fix: &str) -> Vec<History> {
        let mut history = Vec::new();
        history.extend(retype("s1", 0, typo, fix));
        history.extend(retype("s1", 1000, typo, fix));
        history
    }

    #[rstest]
    fn typo_detects_retyped_command(settings: Settings) {
        let history = [
            step("s1", 0, "gti status", 127),
            step("s1", 5, "git status", 0),
            step("s1", 100, "gti status", 127),
            step("s1", 105, "git status", 0),
        ];
        assert_eq!(
            find_typo(&settings, &Redactor::default(), &history),
            Some(Typo {
                typo: "gti".into(),
                fix: "git".into(),
                count: 2,
                shell: Some("zsh".into())
            })
        );
    }

    #[rstest]
    fn typo_strips_prefixes(settings: Settings) {
        let history = [
            step("s1", 0, "sudo gti status", 127),
            step("s1", 5, "sudo git status", 0),
            step("s1", 100, "gti", 127),
            step("s1", 105, "git", 0),
        ];
        assert_eq!(find_typo(&settings, &Redactor::default(), &history).unwrap().typo, "gti");
    }

    #[rstest]
    #[case::single_occurrence(retype("s1", 0, "gti", "git").to_vec())]
    #[case::retry_after_three_minutes(vec![
        step("s1", 0, "gti", 127), step("s1", 180, "git", 0),
        step("s1", 1000, "gti", 127), step("s1", 1180, "git", 0),
    ])]
    #[case::different_session(vec![
        step("s1", 0, "gti", 127), step("s2", 5, "git", 0),
        step("s1", 1000, "gti", 127), step("s2", 1005, "git", 0),
    ])]
    #[case::same_first_word(vec![
        step("s1", 0, "git stauts", 1), step("s1", 5, "git status", 0),
        step("s1", 1000, "git stauts", 1), step("s1", 1005, "git status", 0),
    ])]
    #[case::distance_three(twice("abcdef", "abcxyz"))]
    #[case::failed_retry(vec![
        step("s1", 0, "gti", 127), step("s1", 5, "git", 1),
        step("s1", 1000, "gti", 127), step("s1", 1005, "git", 1),
    ])]
    #[case::unknown_exit(vec![
        step("s1", 0, "gti", -1), step("s1", 5, "git", 0),
        step("s1", 1000, "gti", -1), step("s1", 1005, "git", 0),
    ])]
    #[case::one_character(twice("g", "l"))]
    #[case::fourth_command_later(vec![
        step("s1", 0, "gti", 127), step("s1", 1, "a", 1), step("s1", 2, "b", 1),
        step("s1", 3, "c", 1), step("s1", 4, "git", 0),
        step("s1", 1000, "gti", 127), step("s1", 1001, "a", 1), step("s1", 1002, "b", 1),
        step("s1", 1003, "c", 1), step("s1", 1004, "git", 0),
    ])]
    fn typo_cases(settings: Settings, #[case] history: Vec<History>) {
        assert_eq!(find_typo(&settings, &Redactor::default(), &history), None);
    }

    #[rstest]
    fn typo_ignores_leading_assignments(settings: Settings) {
        let history = twice("PORT=3000 node", "PORT=3001 node");
        assert_eq!(find_typo(&settings, &Redactor::default(), &history), None);
    }

    #[rstest]
    fn typo_reads_the_program_after_assignments(settings: Settings) {
        let history = twice("FOO=1 gti status", "FOO=1 git status");
        assert_eq!(find_typo(&settings, &Redactor::default(), &history).unwrap().typo, "gti");
    }

    /// A shell operator ends the program, so the correction is the program that ran.
    #[rstest]
    #[case::semicolon("gti status", "git; echo ok", Some("git"))]
    #[case::pipe("gti log", "git|less", Some("git"))]
    #[case::redirect("gti log", "git>log.txt", Some("git"))]
    #[case::subshell("gt", "(cd src && make)", None)]
    fn typo_reads_the_program_before_an_operator(
        settings: Settings,
        #[case] typo: &str,
        #[case] fix: &str,
        #[case] expected: Option<&str>,
    ) {
        let history = twice(typo, fix);
        let found = find_typo(&settings, &Redactor::default(), &history);
        assert_eq!(found.as_ref().map(|typo| typo.fix.as_str()), expected);
    }

    #[rstest]
    fn typo_finds_correction_among_next_three(settings: Settings) {
        let mut history = Vec::new();
        for start in [0, 1000] {
            history.push(step("s1", start, "gti", 127));
            history.push(step("s1", start + 1, "ls", 1));
            history.push(step("s1", start + 5, "git", 0));
        }
        assert_eq!(find_typo(&settings, &Redactor::default(), &history).unwrap().fix, "git");
    }

    #[rstest]
    fn typo_ignores_unsorted_input_order(settings: Settings) {
        let mut history = twice("gti", "git");
        history.reverse();
        assert_eq!(find_typo(&settings, &Redactor::default(), &history).unwrap().count, 2);
    }

    #[rstest]
    fn typo_prefers_most_frequent(settings: Settings) {
        let mut history = twice("gti", "git");
        for start in [2000, 3000, 4000] {
            history.extend(retype("s2", start, "sl", "ls"));
        }
        assert_eq!(find_typo(&settings, &Redactor::default(), &history).unwrap().typo, "sl");
    }

    #[rstest]
    fn typo_breaks_ties_by_typo(settings: Settings) {
        let mut history = twice("sl", "ls");
        for start in [5000, 6000] {
            history.extend(retype("s2", start, "gti", "git"));
        }
        assert_eq!(find_typo(&settings, &Redactor::default(), &history).unwrap().typo, "gti");
    }

    #[rstest]
    fn typo_ignores_commands_that_succeed_elsewhere(settings: Settings) {
        let mut history = twice("cd", "ls");
        history.push(step("s2", 9000, "cd /tmp", 0));
        assert_eq!(find_typo(&settings, &Redactor::default(), &history), None);
    }

    #[rstest]
    fn typo_shell_breaks_ties_alphabetically(settings: Settings) {
        let mut history = Vec::new();
        for (start, shell) in [(0, "zsh"), (1000, "bash")] {
            for mut entry in retype("s1", start, "gti", "git") {
                entry.shell = Some(shell.into());
                history.push(entry);
            }
        }
        assert_eq!(
            find_typo(&settings, &Redactor::default(), &history).unwrap().shell.as_deref(),
            Some("bash")
        );
    }

    #[rstest]
    fn typo_shell_is_most_common(settings: Settings) {
        let mut history = Vec::new();
        for (start, shell) in [(0, "zsh"), (1000, "fish"), (2000, "fish")] {
            for mut entry in retype("s1", start, "gti", "git") {
                entry.shell = Some(shell.into());
                history.push(entry);
            }
        }
        assert_eq!(
            find_typo(&settings, &Redactor::default(), &history).unwrap().shell.as_deref(),
            Some("fish")
        );
    }
}
