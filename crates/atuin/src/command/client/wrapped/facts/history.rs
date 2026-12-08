//! Facts about the commands in the shell history.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use atuin_client::history::History;
use atuin_client::settings::Settings;
use atuin_common::path::DisplayRichExt as _;
use atuin_common::secrets;
use atuin_common::secrets::Redactor;
use atuin_history::stats::{compute, is_ignored};
use jiff::ZonedDateTime;
use unicode_segmentation::UnicodeSegmentation as _;
use xxhash_rust::xxh3::xxh3_64;

use crate::command::client::wrapped::facts::activity::Activity;
use crate::command::client::wrapped::facts::sample::{CommandSample, Ran, SampledCommand};
use crate::command::client::wrapped::facts::typo::{Typo, find_typo};
use crate::command::client::wrapped::facts::{UNKNOWN_EXIT, program, program_with_subcommand};
use crate::command::client::wrapped::period::WrappedYear;

/// The most graphemes that a command can have to be the longest command.
pub const LONGEST_COMMAND_MAX: usize = 280;
/// The fewest graphemes that the longest command needs to be worth showing.
const LONGEST_COMMAND_MIN: usize = 25;

/// The most entries in [`AuthorStats::top`].
const TOP_COMMANDS: usize = 5;
/// The fewest runs that make a command an entry of [`AuthorStats::top`].
const TOP_MIN_RUNS: u64 = 3;
/// The fewest entries that [`AuthorStats::top`] has, unless it's empty.
const TOP_MIN_ENTRIES: usize = 3;
/// The words that open compound commands in POSIX shells, Bash, Zsh and fish, which the top
/// commands leave out because they aren't commands of their own.
const SHELL_KEYWORDS: [&str; 16] = [
    "!", "((", "[[", "{", "begin", "case", "coproc", "for", "foreach", "function", "if", "repeat",
    "select", "switch", "until", "while",
];

/// The fewest failures that make a command the [`AuthorStats::top_failing`] command.
const TOP_FAILING_MIN_FAILURES: u64 = 3;

#[derive(Debug, Clone)]
pub struct HistoryFacts {
    pub first_command: Option<FirstCommand>,
    pub user: AuthorStats,
    pub agent: AuthorStats,
    pub typo: Option<Typo>,
    /// The longest single-line command of the user, with secrets removed. `None` if it has fewer
    /// than [`LONGEST_COMMAND_MIN`] graphemes, or if it's the first command.
    pub longest_command: Option<String>,
    pub tools: ToolUsage,
    /// When in the day the user ran commands.
    pub user_activity: Activity,
    /// A sample of the user's commands that are safe to show, in a shuffled order.
    pub sampled_commands: Vec<SampledCommand>,
}

/// How often each program and shell was used.
///
/// The program keys are the first words of commands, past any `stats.common_prefix`.
#[derive(Debug, Clone, Default)]
pub struct ToolUsage {
    pub user: HashMap<String, u64>,
    pub agent: HashMap<String, u64>,
    /// The user's commands by the shell that ran them.
    pub shells: HashMap<String, u64>,
    /// The agent threads that the user started in the year, by the `TOOL_YEARS` entry of the
    /// agent that ran them.
    ///
    /// The history doesn't hold threads, so the threads database fills this.
    pub threads: HashMap<&'static str, u64>,
}

/// The earliest command that a human ran in the year.
#[derive(Debug, Clone)]
pub struct FirstCommand {
    pub command: String,
    pub at: ZonedDateTime,
    pub duration: Option<Duration>,
    pub exit: Option<i64>,
    /// The directory that the command ran in, with secrets removed.
    pub cwd: String,
}

/// Command statistics for either the human or the agents.
#[derive(Debug, Clone, Default)]
pub struct AuthorStats {
    pub commands: u64,
    /// The commands that ran the most, the most-run first. Empty if fewer than
    /// [`TOP_MIN_ENTRIES`] commands ran at least [`TOP_MIN_RUNS`] times.
    pub top: Vec<CommandCount>,
    pub failures: u64,
    /// The number of commands whose exit code is known.
    pub with_exit: u64,
    /// The command that failed most often, if it failed at least [`TOP_FAILING_MIN_FAILURES`]
    /// times.
    pub top_failing: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CommandCount {
    pub command: String,
    pub count: u64,
}

impl AuthorStats {
    fn new<'a>(
        settings: &Settings,
        redactor: &Redactor,
        history: impl Iterator<Item = &'a History> + Clone,
    ) -> Self {
        let top = top_commands(settings, redactor, history.clone());

        let mut commands = 0;
        let mut with_exit = 0;
        let mut failures = 0;
        let mut failing = HashMap::<&str, u64>::new();
        for entry in history {
            commands += 1;
            if entry.exit == UNKNOWN_EXIT {
                continue;
            }
            with_exit += 1;
            if entry.exit != 0 {
                failures += 1;
                if !is_ignored(settings, &entry.command) {
                    *failing
                        .entry(program_with_subcommand(settings, &entry.command))
                        .or_default() += 1;
                }
            }
        }
        let top_failing = failing
            .into_iter()
            .max_by_key(|&(command, count)| (count, std::cmp::Reverse(command)))
            .filter(|&(_, count)| count >= TOP_FAILING_MIN_FAILURES)
            .map(|(command, _)| redactor.redact(command).into_owned());

        Self {
            commands,
            top,
            failures,
            with_exit,
            top_failing,
        }
    }

    /// The share of commands with a known exit code that failed.
    #[must_use]
    #[allow(clippy::cast_precision_loss, reason = "counts are far below 2^52")]
    pub fn failure_rate(&self) -> Option<f64> {
        (self.with_exit > 0).then(|| self.failures as f64 / self.with_exit as f64)
    }

    /// The average number of commands per day of the year.
    #[must_use]
    #[allow(clippy::cast_precision_loss, reason = "counts are far below 2^52")]
    pub fn per_day(&self, year: &WrappedYear) -> f64 {
        self.commands as f64 / f64::from(year.days_counted.max(1))
    }
}

/// The [`TOP_COMMANDS`] commands that ran the most, each with at least [`TOP_MIN_RUNS`] runs,
/// or none if fewer than [`TOP_MIN_ENTRIES`] commands ran that often.
///
/// Shell keywords are left out, commands that redact to the same text share one row, and ties
/// rank by name.
fn top_commands<'a>(
    settings: &Settings,
    redactor: &Redactor,
    history: impl Iterator<Item = &'a History>,
) -> Vec<CommandCount> {
    // Every command counts before the list is cut, because commands that redact to the same
    // text merge into one row, which can outrank the commands that each ran more often.
    let ranked = compute(settings, history, usize::MAX, 1).into_iter().flat_map(|stats| stats.top);
    let mut merged = HashMap::<String, u64>::new();
    for (words, count) in ranked {
        *merged.entry(redactor.redact_owned(join_words(words))).or_default() += count as u64;
    }
    let mut top: Vec<CommandCount> = merged
        .into_iter()
        .filter(|(command, count)| *count >= TOP_MIN_RUNS && !is_shell_keyword(command))
        .map(|(command, count)| CommandCount { command, count })
        .collect();
    top.sort_unstable_by(|a, b| b.count.cmp(&a.count).then_with(|| a.command.cmp(&b.command)));
    top.truncate(TOP_COMMANDS);
    if top.len() < TOP_MIN_ENTRIES {
        top.clear();
    }
    top
}

/// Whether the first word of `command` opens a compound command, such as `if` or `for`.
fn is_shell_keyword(command: &str) -> bool {
    command.split_whitespace().next().is_some_and(|word| SHELL_KEYWORDS.contains(&word))
}

fn join_words(mut words: Vec<String>) -> String {
    match words.len() {
        1 => words.swap_remove(0),
        _ => words.join(" "),
    }
}

/// Compute the facts from the `history` of the `year`, every row of which counts and which is in
/// the order of the rows' timestamps.
///
/// Directories under `home` are shortened to start with `~`. The facts redact every text that
/// they keep with `redactor`.
#[must_use]
pub fn history_facts(
    settings: &Settings,
    redactor: &Redactor,
    year: &WrappedYear,
    history: &[History],
    home: Option<&Path>,
) -> HistoryFacts {
    let user = || history.iter().filter(|entry| !entry.is_agent());
    let agent = || history.iter().filter(|entry| entry.is_agent());
    let day = user_day(year, redactor, user());

    let first_command = first_command(year, redactor, user(), home);
    let longest_command = longest_command(redactor, user()).filter(|longest| {
        first_command.as_ref().is_none_or(|first| first.command.trim() != longest)
    });

    HistoryFacts {
        first_command,
        user: AuthorStats::new(settings, redactor, user()),
        agent: AuthorStats::new(settings, redactor, agent()),
        typo: find_typo(settings, redactor, user()),
        longest_command,
        tools: ToolUsage::new(settings, redactor, user(), agent()),
        user_activity: day.activity,
        sampled_commands: day.sampled_commands,
    }
}

impl ToolUsage {
    fn new<'a>(
        settings: &Settings,
        redactor: &Redactor,
        user: impl Iterator<Item = &'a History>,
        agent: impl Iterator<Item = &'a History>,
    ) -> Self {
        let mut shells = HashMap::<&str, u64>::new();
        let user = count_programs(
            settings,
            user.inspect(|entry| {
                if let Some(shell) = &entry.shell {
                    *shells.entry(shell).or_default() += 1;
                }
            }),
        );
        let agent = count_programs(settings, agent);
        let owned = |counts: HashMap<&str, u64>| {
            let mut redacted = HashMap::<String, u64>::with_capacity(counts.len());
            for (key, count) in counts {
                *redacted.entry(redactor.redact(key).into_owned()).or_default() += count;
            }
            redacted
        };

        Self {
            user: owned(user),
            agent: owned(agent),
            shells: owned(shells),
            threads: HashMap::new(),
        }
    }
}

fn count_programs<'a>(
    settings: &Settings,
    history: impl Iterator<Item = &'a History>,
) -> HashMap<&'a str, u64> {
    let mut counts = HashMap::new();
    for entry in history {
        let program = program(settings, &entry.command);
        if !program.is_empty() {
            *counts.entry(program).or_default() += 1;
        }
    }
    counts
}

/// A command and how long it is.
struct Candidate<'a> {
    graphemes: usize,
    command: Cow<'a, str>,
}

impl Candidate<'_> {
    /// Whether `self` is a better longest command than `other`: longer, or the smaller text if
    /// equally long.
    fn beats(&self, other: &Self) -> bool {
        self.graphemes > other.graphemes
            || (self.graphemes == other.graphemes && self.command < other.command)
    }
}

/// The number of graphemes of `text`.
fn grapheme_count(text: &str) -> usize {
    if text.is_ascii() {
        text.len()
    } else {
        text.graphemes(true).count()
    }
}

/// The single-line command with the most graphemes that fits in [`LONGEST_COMMAND_MAX`],
/// measured on the redacted text, if it has at least [`LONGEST_COMMAND_MIN`] graphemes.
///
/// Visits the commands from the longest down and stops at the first one that qualifies, so
/// that the secret scan and the redaction run on few commands.
fn longest_command<'a>(
    redactor: &Redactor,
    user_history: impl Iterator<Item = &'a History>,
) -> Option<String> {
    let mut ranked: Vec<Candidate<'a>> = user_history
        .map(|entry| entry.command.trim())
        .filter(|command| !command.is_empty() && !command.contains('\n'))
        .map(|command| Candidate {
            graphemes: grapheme_count(command),
            command: Cow::Borrowed(command),
        })
        .collect();
    ranked.sort_unstable_by(|a, b| {
        b.graphemes.cmp(&a.graphemes).then_with(|| a.command.cmp(&b.command))
    });

    let mut best: Option<Candidate<'_>> = None;
    let mut previous: Option<&str> = None;
    for raw in &ranked {
        let floor = best.as_ref().map_or(LONGEST_COMMAND_MIN, |best| best.graphemes);
        if raw.graphemes < floor {
            break;
        }
        // Equal commands sort next to each other and redact alike.
        if previous == Some(&raw.command) {
            continue;
        }
        previous = Some(&raw.command);
        if secrets::contains_secret(&raw.command) {
            continue;
        }
        let command = redactor.redact(&raw.command);
        let candidate = Candidate {
            graphemes: grapheme_count(&command),
            command,
        };
        if (LONGEST_COMMAND_MIN..=LONGEST_COMMAND_MAX).contains(&candidate.graphemes)
            && best.as_ref().is_none_or(|best| candidate.beats(best))
        {
            best = Some(candidate);
        }
    }
    best.map(|best| best.command.into_owned())
}

/// When in the day the user ran commands, and a sample of those commands.
struct UserDay {
    activity: Activity,
    sampled_commands: Vec<SampledCommand>,
}

/// Reads the time of day of each of the user's commands once, for both the activity and the
/// sample, whose commands `redactor` redacts.
fn user_day<'a>(
    year: &WrappedYear,
    redactor: &Redactor,
    user_history: impl Iterator<Item = &'a History>,
) -> UserDay {
    let mut activity = Activity::default();
    let mut sample = CommandSample::new(xxh3_64(&year.year.to_le_bytes()));
    for entry in user_history {
        let at = entry.timestamp.to_zoned_datetime(year.tz.clone());
        activity.record(&at);
        sample.offer(Ran {
            entry,
            time: at.time(),
        });
    }
    UserDay {
        activity,
        sampled_commands: sample.finish(redactor),
    }
}

fn first_command<'a>(
    year: &WrappedYear,
    redactor: &Redactor,
    mut user_history: impl Iterator<Item = &'a History>,
    home: Option<&Path>,
) -> Option<FirstCommand> {
    let entry = user_history.find(|entry| !secrets::contains_secret(&entry.command))?;

    let cwd = Path::new(&entry.cwd);
    let cwd =
        home.map_or_else(|| entry.cwd.clone(), |home| cwd.display_rich().tilde(home).to_string());

    Some(FirstCommand {
        command: redactor.redact(&entry.command).into_owned(),
        at: entry.timestamp.to_zoned_datetime(year.tz.clone()),
        duration: u64::try_from(entry.duration).ok().map(Duration::from_nanos),
        exit: (entry.exit != UNKNOWN_EXIT).then_some(entry.exit),
        cwd: redactor.redact_owned(cwd),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use atuin_client::history::AuthorKind;
    use atuin_common::secrets::BuiltinSecrets;
    use jiff::Timestamp;
    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use regex::Regex;
    use rstest::{fixture, rstest};

    use super::*;
    use crate::command::client::wrapped::unix_separators;

    #[fixture]
    fn year() -> WrappedYear {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        WrappedYear::resolve(None, &now).unwrap()
    }

    #[fixture]
    fn settings() -> Settings {
        Settings::utc()
    }

    /// The facts, redacted as a run of Wrapped redacts them.
    fn facts_of(
        settings: &Settings,
        year: &WrappedYear,
        history: &[History],
        home: Option<&Path>,
    ) -> HistoryFacts {
        let redactor = settings.security.redactor(BuiltinSecrets::On);
        history_facts(settings, &redactor, year, history, home)
    }

    fn at(minute: i8) -> Timestamp {
        date(2026, 1, 2).at(0, minute, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap().timestamp()
    }

    fn row(minute: i8, command: &str, exit: i64, kind: AuthorKind) -> History {
        History::import()
            .timestamp(at(minute))
            .command(command)
            .exit(exit)
            .author_kind(Some(kind))
            .build()
            .into()
    }

    fn user(command: &str, exit: i64) -> History {
        row(1, command, exit, AuthorKind::User)
    }

    #[rstest]
    fn first_command_is_earliest_user_command(settings: Settings, year: WrappedYear) {
        let agent: History = row(1, "agent-cmd", 0, AuthorKind::Agent);
        let first: History = History::import()
            .timestamp(at(2))
            .command("ls")
            .exit(0)
            .duration(1_500_000_000)
            .cwd("/tmp")
            .author_kind(Some(AuthorKind::User))
            .build()
            .into();
        let later = row(3, "pwd", 0, AuthorKind::User);

        let facts = facts_of(&settings, &year, &[agent, first, later], None);
        let found = facts.first_command.unwrap();
        assert_eq!(found.command, "ls");
        assert_eq!(found.duration, Some(Duration::from_millis(1500)));
        assert_eq!(found.exit, Some(0));
        assert_eq!(found.cwd, "/tmp");
    }

    #[rstest]
    #[case::unknown_exit(-1, 5, None, Some(Duration::from_nanos(5)))]
    #[case::running_duration(0, -1, Some(0), None)]
    fn first_command_hides_unknown_values(
        settings: Settings,
        year: WrappedYear,
        #[case] exit: i64,
        #[case] duration: i64,
        #[case] expected_exit: Option<i64>,
        #[case] expected_duration: Option<Duration>,
    ) {
        let entry: History = History::import()
            .timestamp(at(1))
            .command("ls")
            .exit(exit)
            .duration(duration)
            .author_kind(Some(AuthorKind::User))
            .build()
            .into();

        let found = facts_of(&settings, &year, &[entry], None).first_command.unwrap();
        assert_eq!((found.exit, found.duration), (expected_exit, expected_duration));
    }

    #[rstest]
    fn first_command_skips_secrets(settings: Settings, year: WrappedYear) {
        let secret =
            format!("export GITHUB_TOKEN=ghp_{}", "a1B2c3D4e5".repeat(4).get(..36).unwrap());
        let early = row(1, &secret, 0, AuthorKind::User);
        let next = row(2, "ls", 0, AuthorKind::User);

        let facts = facts_of(&settings, &year, &[early, next], None);
        assert_eq!(facts.first_command.unwrap().command, "ls");
    }

    /// The first command checks secrets only until the first clean row, so a secret after it never
    /// matters.
    #[rstest]
    fn first_command_stops_at_the_first_clean_row(settings: Settings, year: WrappedYear) {
        let secret =
            format!("export GITHUB_TOKEN=ghp_{}", "a1B2c3D4e5".repeat(4).get(..36).unwrap());
        let history = [
            row(1, &secret, 0, AuthorKind::User),
            row(2, &secret, 0, AuthorKind::User),
            row(3, "ls", 0, AuthorKind::User),
            row(4, &secret, 0, AuthorKind::User),
        ];

        let facts = facts_of(&settings, &year, &history, None);
        assert_eq!(facts.first_command.unwrap().command, "ls");
    }

    #[rstest]
    fn first_command_cwd_uses_tilde(settings: Settings, year: WrappedYear) {
        let entry: History = History::import()
            .timestamp(at(1))
            .command("ls")
            .cwd("/home/u/code")
            .author_kind(Some(AuthorKind::User))
            .build()
            .into();

        let facts = facts_of(&settings, &year, &[entry], Some(Path::new("/home/u")));
        assert_eq!(unix_separators(&facts.first_command.unwrap().cwd), "~/code");
    }

    #[rstest]
    fn first_command_cwd_is_redacted(settings: Settings, year: WrappedYear) {
        let token = "ghp_a1B2c3D4e5a1B2c3D4e5a1B2c3D4e5a1B2c3";
        let entry: History = History::import()
            .timestamp(at(1))
            .command("ls")
            .cwd(format!("/tmp/{token}"))
            .author_kind(Some(AuthorKind::User))
            .build()
            .into();

        let cwd = facts_of(&settings, &year, &[entry], None).first_command.unwrap().cwd;
        assert!(!cwd.contains(token), "{cwd}");
    }

    #[rstest]
    fn counts_split_by_author(settings: Settings, year: WrappedYear) {
        let mut history = vec![user("ls", 0), user("ls", 0), user("ls", 0)];
        history.extend((0..2).map(|_| row(1, "ls", 0, AuthorKind::Agent)));

        let facts = facts_of(&settings, &year, &history, None);
        assert_eq!(facts.user.commands, 3);
        assert_eq!(facts.agent.commands, 2);
    }

    #[rstest]
    fn failure_rate_ignores_unknown_exits(settings: Settings, year: WrappedYear) {
        let history = [0, 1, -1, 127].map(|exit| user("ls", exit));

        let facts = facts_of(&settings, &year, &history, None);
        assert_eq!(facts.user.failures, 2);
        assert_eq!(facts.user.with_exit, 3);
        assert!((facts.user.failure_rate().unwrap() - 2.0 / 3.0).abs() < 1e-12);
    }

    /// A command is the top failing command only from [`TOP_FAILING_MIN_FAILURES`] failures.
    #[rstest]
    #[case::two_failures(2, None)]
    #[case::three_failures(3, Some("cargo"))]
    fn top_failing_needs_three_failures(
        settings: Settings,
        year: WrappedYear,
        #[case] failures: usize,
        #[case] expected: Option<&str>,
    ) {
        let history: Vec<History> = (0..failures).map(|_| user("cargo", 1)).collect();

        let facts = facts_of(&settings, &year, &history, None);
        assert_eq!(facts.user.top_failing.as_deref(), expected);
    }

    #[rstest]
    fn top_failing_skips_leading_assignments(settings: Settings, year: WrappedYear) {
        let history: Vec<History> =
            (0..3).map(|_| user("RUST_BACKTRACE=1 cargo test", 1)).collect();

        let facts = facts_of(&settings, &year, &history, None);
        assert_eq!(facts.user.top_failing.as_deref(), Some("cargo test"));
    }

    #[rstest]
    fn tools_skip_leading_assignments(settings: Settings, year: WrappedYear) {
        let history = [
            tagged("RUST_LOG=debug cargo run", AuthorKind::User, "zsh"),
            tagged("A=1 B='x y' cargo build", AuthorKind::Agent, "zsh"),
        ];

        let tools = facts_of(&settings, &year, &history, None).tools;
        assert_eq!(tools.user, HashMap::from([("cargo".to_owned(), 1)]));
        assert_eq!(tools.agent, HashMap::from([("cargo".to_owned(), 1)]));
    }

    #[rstest]
    fn top_failing_is_most_failures(settings: Settings, year: WrappedYear) {
        let mut history = vec![user("ls", 1)];
        history.extend((0..3).map(|_| user("cargo", 1)));

        let facts = facts_of(&settings, &year, &history, None);
        assert_eq!(facts.user.top_failing.as_deref(), Some("cargo"));
    }

    #[rstest]
    fn top_lists_five_in_order(settings: Settings, year: WrappedYear) {
        let history: Vec<History> =
            (1..=7).flat_map(|n| (0..n).map(move |_| user(&format!("cmd{n}"), 0))).collect();

        let facts = facts_of(&settings, &year, &history, None);
        let top: Vec<_> = facts.user.top.iter().map(|c| (c.command.as_str(), c.count)).collect();
        assert_eq!(top, [("cmd7", 7), ("cmd6", 6), ("cmd5", 5), ("cmd4", 4), ("cmd3", 3)]);
    }

    /// `count` runs of `command` by the user.
    fn ran(command: &str, count: usize) -> Vec<History> {
        (0..count).map(|_| user(command, 0)).collect()
    }

    fn top_rows(stats: &AuthorStats) -> Vec<(&str, u64)> {
        stats.top.iter().map(|row| (row.command.as_str(), row.count)).collect()
    }

    /// A command enters the top commands from [`TOP_MIN_RUNS`] runs, and a side has top commands
    /// only if [`TOP_MIN_ENTRIES`] commands enter them.
    #[rstest]
    #[case::leaves_out_commands_under_three_runs(
        [ran("git", 5), ran("cargo", 4), ran("ls", 3), ran("cd", 2), ran("vim", 1)].concat(),
        &[("git", 5), ("cargo", 4), ("ls", 3)]
    )]
    #[case::needs_three_commands(
        [ran("git", 5), ran("cargo", 4), ran("ls", 2), ran("cd", 2)].concat(),
        &[]
    )]
    #[case::one_command(ran("ls", 1), &[])]
    fn top_needs_three_commands_of_three_runs(
        settings: Settings,
        year: WrappedYear,
        #[case] history: Vec<History>,
        #[case] expected: &[(&str, u64)],
    ) {
        let facts = facts_of(&settings, &year, &history, None);
        assert_eq!(top_rows(&facts.user), expected);
    }

    /// Shell keywords such as `if` and `for` start compound commands, so they never enter the top
    /// commands, even if they outrank five commands.
    #[rstest]
    fn top_skips_shell_keywords(settings: Settings, year: WrappedYear) {
        let history = [
            ran("if", 30),
            ran("for", 29),
            ran("while", 28),
            ran("case", 27),
            ran("until", 26),
            ran("cat", 10),
            ran("ls", 9),
            ran("cd", 8),
            ran("git", 7),
            ran("vim", 6),
        ]
        .concat();

        let facts = facts_of(&settings, &year, &history, None);
        assert_eq!(top_rows(&facts.user), [
            ("cat", 10),
            ("ls", 9),
            ("cd", 8),
            ("git", 7),
            ("vim", 6)
        ]);
    }

    #[rstest]
    fn per_day_divides_by_days_counted(year: WrappedYear) {
        let stats = AuthorStats {
            commands: 682,
            ..AuthorStats::default()
        };
        assert!((stats.per_day(&year) - 2.0).abs() < f64::EPSILON);
    }

    fn tagged(command: &str, kind: AuthorKind, shell: &str) -> History {
        History::import()
            .timestamp(at(1))
            .command(command)
            .exit(0)
            .shell(shell)
            .author_kind(Some(kind))
            .build()
            .into()
    }

    #[rstest]
    fn tools_count_first_words_by_author(settings: Settings, year: WrappedYear) {
        let history = [
            tagged("git status", AuthorKind::User, "zsh"),
            tagged("sudo git push", AuthorKind::User, "zsh"),
            tagged("cargo build", AuthorKind::User, "fish"),
            tagged("rg foo", AuthorKind::Agent, "bash"),
            tagged("git diff", AuthorKind::Agent, "bash"),
        ];

        let tools = facts_of(&settings, &year, &history, None).tools;
        assert_eq!(tools.user, HashMap::from([("git".to_owned(), 2), ("cargo".to_owned(), 1)]));
        assert_eq!(tools.agent, HashMap::from([("rg".to_owned(), 1), ("git".to_owned(), 1)]));
        assert_eq!(tools.shells, HashMap::from([("zsh".to_owned(), 2), ("fish".to_owned(), 1)]));
    }

    #[rstest]
    fn typos_ignore_agent_rows(settings: Settings, year: WrappedYear) {
        let history: Vec<History> = [0, 10]
            .into_iter()
            .flat_map(|start| {
                [
                    History::import().timestamp(at(start)).command("gti").exit(127),
                    History::import().timestamp(at(start + 1)).command("git").exit(0),
                ]
            })
            .map(|builder| builder.session("s").author_kind(Some(AuthorKind::Agent)).build().into())
            .collect();

        assert_eq!(facts_of(&settings, &year, &history, None).typo, None);
    }

    #[rstest]
    fn typos_find_user_rows(settings: Settings, year: WrappedYear) {
        let history: Vec<History> = [0, 10]
            .into_iter()
            .flat_map(|start| {
                [
                    History::import().timestamp(at(start)).command("gti").exit(127),
                    History::import().timestamp(at(start + 1)).command("git").exit(0),
                ]
            })
            .map(|builder| builder.session("s").author_kind(Some(AuthorKind::User)).build().into())
            .collect();

        assert_eq!(facts_of(&settings, &year, &history, None).typo.unwrap().typo, "gti");
    }

    #[rstest]
    fn user_activity_records_only_user_rows(settings: Settings, year: WrappedYear) {
        let mut agent = tagged("ls", AuthorKind::Agent, "zsh");
        agent.timestamp += jiff::SignedDuration::from_hours(24);
        let history = [tagged("ls", AuthorKind::User, "zsh"), agent];
        assert_eq!(facts_of(&settings, &year, &history, None).user_activity.active_days(), 1);
    }

    /// The sample holds the user's commands and leaves out the agents' commands. Each command
    /// has the time of day in the year's time zone.
    #[rstest]
    fn sampled_commands_are_the_users(settings: Settings) {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        let mut year = WrappedYear::resolve(Some(2026), &now).unwrap();
        year.tz = TimeZone::fixed(jiff::tz::offset(-5));
        let history = [user("git push", 0), row(2, "cargo test", 0, AuthorKind::Agent)];

        let sampled = facts_of(&settings, &year, &history, None).sampled_commands;
        assert_eq!(sampled, [SampledCommand {
            command: "git push".to_owned(),
            time: jiff::civil::time(19, 1, 0, 0),
        }]);
    }

    /// A command of 31 graphemes.
    const LONG: &str = "git log --oneline --graph --all";

    /// The longest command is the longest single-line command without secrets, if it has at least
    /// [`LONGEST_COMMAND_MIN`] graphemes. The first of each case's commands is the first command.
    #[rstest]
    #[case::multi_line(&["ls", LONG, "echo a\necho b && echo c && echo d"], Some(LONG))]
    #[case::secret(
        &["ls", LONG, "export GITHUB_TOKEN=ghp_a1B2c3D4e5a1B2c3D4e5a1B2c3D4e5a1B2c3"],
        Some(LONG)
    )]
    #[case::longest_wins(&["ls", LONG, "pwd"], Some(LONG))]
    #[case::at_the_minimum(&["ls", "cargo build --release -vv"], Some("cargo build --release -vv"))]
    #[case::too_short(&["ls", "cargo build --release -v"], None)]
    #[case::the_first_command(&[LONG, "ls"], None)]
    #[case::the_only_command(&[LONG], None)]
    #[case::longer_than_the_first_command(
        &["cargo build --release -vv", LONG],
        Some(LONG)
    )]
    #[case::blank(&["  ", "\t"], None)]
    #[case::none(&[], None)]
    fn longest_command_cases(
        settings: Settings,
        year: WrappedYear,
        #[case] commands: &[&str],
        #[case] expected: Option<&str>,
    ) {
        let history: Vec<History> = commands.iter().map(|command| user(command, 0)).collect();
        let found = facts_of(&settings, &year, &history, None).longest_command;
        assert_eq!(found.as_deref(), expected);
    }

    /// A longer command that a secret or the cap rules out falls back to the next longest, and
    /// equal lengths pick the smaller text, however many times each one ran.
    #[rstest]
    fn longest_command_falls_back_past_rejected_candidates(settings: Settings, year: WrappedYear) {
        let secret = format!(
            "export GITHUB_TOKEN=ghp_{} && echo done",
            "a1B2c3D4e5".repeat(4).get(..36).unwrap()
        );
        let over_limit = format!("echo {}", "x".repeat(LONGEST_COMMAND_MAX));
        let mut history = vec![user("ls", 0), user(&over_limit, 0)];
        history.extend((0..5).map(|_| user(&secret, 0)));
        history.extend((0..3).map(|_| user("git log --oneline --graph --all", 0)));
        history.push(user("git log --oneline --graph --al1", 0));
        history.push(user("short", 0));

        let found = facts_of(&settings, &year, &history, None).longest_command;
        assert_eq!(found.as_deref(), Some("git log --oneline --graph --al1"));
    }

    #[rstest]
    fn longest_command_counts_graphemes_and_caps(settings: Settings, year: WrappedYear) {
        let at_limit = format!("echo {}", "e\u{301}".repeat(LONGEST_COMMAND_MAX - 5));
        let over_limit = format!("echo {}", "x".repeat(LONGEST_COMMAND_MAX - 4));
        let history = [user("ls", 0), user(&over_limit, 0), user(&at_limit, 0)];

        let found = facts_of(&settings, &year, &history, None).longest_command;
        assert_eq!(found, Some(at_limit));
    }

    /// The user's own `[security] redact_patterns` redact the sampled commands, along with the
    /// built-in secrets.
    #[rstest]
    fn user_redact_patterns_apply_to_the_ticker(mut settings: Settings, year: WrappedYear) {
        settings.security.redact_patterns = vec![Regex::new("ACME-[0-9]{6}").unwrap()];
        let history = [
            user("deploy --ticket ACME-123456", 0),
            user("psql postgres://app:s3cr3t-pw@db.internal/app", 0),
        ];

        let facts = facts_of(&settings, &year, &history, None);
        let sampled: HashSet<&str> =
            facts.sampled_commands.iter().map(|sampled| sampled.command.as_str()).collect();
        assert_eq!(
            sampled,
            HashSet::from(["deploy --ticket ****", "psql postgres://app:****@db.internal/app"])
        );
    }

    /// Settings whose `[security] redact_patterns` match ticket numbers.
    #[fixture]
    fn acme(mut settings: Settings) -> Settings {
        settings.security.redact_patterns = vec![Regex::new(r"ACME-\d+").unwrap()];
        settings
    }

    #[rstest]
    fn user_redact_patterns_apply_to_the_first_command(acme: Settings, year: WrappedYear) {
        let mut entry = user("deploy ACME-123", 0);
        entry.cwd = "/work/ACME-123".to_owned();

        let first = facts_of(&acme, &year, &[entry], None).first_command.unwrap();
        assert_eq!(first.command, "deploy ****");
        assert_eq!(first.cwd, "/work/****");
    }

    #[rstest]
    fn user_redact_patterns_apply_to_the_longest_command(acme: Settings, year: WrappedYear) {
        let history = [user("ls", 0), user("deploy ACME-123 --now --verbose --force", 0)];

        let longest = facts_of(&acme, &year, &history, None).longest_command;
        assert_eq!(longest.as_deref(), Some("deploy **** --now --verbose --force"));
    }

    #[rstest]
    fn user_redact_patterns_apply_to_the_typo(acme: Settings, year: WrappedYear) {
        let history: Vec<History> = [0, 10]
            .into_iter()
            .flat_map(|start| {
                [
                    History::import().timestamp(at(start)).command("ACME-12").exit(127),
                    History::import().timestamp(at(start + 1)).command("ACME-13").exit(0),
                ]
            })
            .map(|builder| builder.session("s").author_kind(Some(AuthorKind::User)).build().into())
            .collect();

        let typo = facts_of(&acme, &year, &history, None).typo.unwrap();
        assert_eq!((typo.typo.as_str(), typo.fix.as_str()), ("****", "****"));
    }

    #[rstest]
    fn user_redact_patterns_apply_to_the_top_commands(acme: Settings, year: WrappedYear) {
        let agent = |command: &str, count: usize| -> Vec<History> {
            (0..count).map(|_| tagged(command, AuthorKind::Agent, "zsh")).collect()
        };
        let history = [
            ran("cd", 5),
            ran("ls", 4),
            ran("ACME-123 go", 3),
            agent("cat", 5),
            agent("git", 4),
            agent("ACME-456 go", 3),
        ]
        .concat();

        let facts = facts_of(&acme, &year, &history, None);
        assert_eq!(top_rows(&facts.user), [("cd", 5), ("ls", 4), ("****", 3)]);
        assert_eq!(top_rows(&facts.agent), [("cat", 5), ("git", 4), ("****", 3)]);
    }

    #[rstest]
    fn user_redact_patterns_apply_to_the_top_failing_command(acme: Settings, year: WrappedYear) {
        let history = [0; 3].map(|_| user("ACME-123 go", 1));

        let facts = facts_of(&acme, &year, &history, None);
        assert_eq!(facts.user.top_failing.as_deref(), Some("****"));
    }

    #[rstest]
    fn user_redact_patterns_apply_to_the_tool_usage(acme: Settings, year: WrappedYear) {
        let history = [
            tagged("ACME-123 go", AuthorKind::User, "zsh"),
            tagged("ACME-456 go", AuthorKind::Agent, "bash"),
        ];

        let tools = facts_of(&acme, &year, &history, None).tools;
        assert_eq!(tools.user, HashMap::from([("****".to_owned(), 1)]));
        assert_eq!(tools.agent, HashMap::from([("****".to_owned(), 1)]));
    }

    #[rstest]
    fn colliding_redacted_commands_merge_into_one_top_row(acme: Settings, year: WrappedYear) {
        let history =
            [ran("ACME-1 go", 3), ran("ACME-2 go", 2), ran("ls", 4), ran("cd", 3)].concat();

        let facts = facts_of(&acme, &year, &history, None);
        assert_eq!(top_rows(&facts.user), [("****", 5), ("ls", 4), ("cd", 3)]);
    }

    /// Commands that redact to the same text merge before the list is cut, so that the merged row
    /// can outrank commands that each ran more often than any of its commands.
    #[rstest]
    fn redacted_rows_merge_before_the_top_is_cut(acme: Settings, year: WrappedYear) {
        let mut history: Vec<History> =
            (1..=6).map(|ticket| user(&format!("ACME-{ticket} go"), 0)).collect();
        for command in ["vim", "make", "ls", "git", "cd"] {
            history.extend([user(command, 0), user(command, 0), user(command, 0)]);
        }

        let top = facts_of(&acme, &year, &history, None).user.top;
        let rows: Vec<(&str, u64)> =
            top.iter().map(|row| (row.command.as_str(), row.count)).collect();
        assert_eq!(rows, [("****", 6), ("cd", 3), ("git", 3), ("ls", 3), ("make", 3)]);
    }

    /// Commands with equal counts rank by name, so that every run lists them in the same order.
    #[rstest]
    fn top_ties_rank_by_name(settings: Settings, year: WrappedYear) {
        let commands = ["vim", "rg", "ls", "cd", "make", "ls", "awk", "vim", "cd", "ls", "git"];
        let history: Vec<History> = commands
            .iter()
            .cycle()
            .take(commands.len() * 3)
            .map(|command| user(command, 0))
            .collect();

        let top = facts_of(&settings, &year, &history, None).user.top;
        let rows: Vec<(&str, u64)> =
            top.iter().map(|row| (row.command.as_str(), row.count)).collect();
        assert_eq!(rows, [("ls", 9), ("cd", 6), ("vim", 6), ("awk", 3), ("git", 3)]);
    }

    #[rstest]
    fn colliding_redacted_tools_sum_their_counts(acme: Settings, year: WrappedYear) {
        let history = [user("ACME-1 go", 0), user("ACME-2 go", 0), user("ls", 0)];

        let tools = facts_of(&acme, &year, &history, None).tools;
        assert_eq!(tools.user, HashMap::from([("****".to_owned(), 2), ("ls".to_owned(), 1)]));
    }

    /// A pattern can make the redacted text longer than the command, so the cap applies to the
    /// redacted text.
    #[rstest]
    fn the_longest_command_stays_within_the_cap_after_redaction(
        mut settings: Settings,
        year: WrappedYear,
    ) {
        settings.security.redact_patterns = vec![Regex::new(r"\d").unwrap()];
        let digits = format!("echo {}", "1".repeat(100));
        let history = [user(&digits, 0), user(LONG, 0)];

        let found = facts_of(&settings, &year, &history, None).longest_command.unwrap();
        assert_eq!(found, LONG);
        let graphemes = found.graphemes(true).count();
        assert!(graphemes <= LONGEST_COMMAND_MAX, "{graphemes}");
    }
}
