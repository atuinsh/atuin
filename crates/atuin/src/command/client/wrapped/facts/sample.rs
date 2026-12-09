//! A sample of the user's commands, each with the time of day when it ran.

use std::collections::BTreeMap;

use atuin_client::history::History;
use atuin_common::secrets;
use atuin_common::secrets::Redactor;
use jiff::civil::Time;
use xxhash_rust::xxh3::xxh3_64_with_seed;

/// The most commands that a sample holds.
pub const SAMPLE_SIZE: usize = 48;
/// The commands that a sample draws. The check for secrets is slow, so it runs only on the drawn
/// commands, and the extra draws make up for the drawn commands that hold a secret.
const DRAWN: usize = SAMPLE_SIZE + 16;
/// The most characters that a sampled command can have.
const LONGEST: usize = 120;

/// A command that ran at a time of day.
#[derive(Debug, Clone, Copy)]
pub struct Ran<'a> {
    pub entry: &'a History,
    pub time: Time,
}

/// A command of a sample, with its secrets redacted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SampledCommand {
    pub command: String,
    /// The time of day when the command ran.
    pub time: Time,
}

/// A uniform sample of at most [`SAMPLE_SIZE`] of the commands that are offered to it, in a
/// shuffled order.
///
/// The seed decides the sample and its order. The same commands with the same seed always give
/// the same sample, in any order that the commands are offered in. A command that spans lines,
/// holds another control character, is blank, starts with whitespace, is longer than [`LONGEST`]
/// characters or holds a secret is left out.
#[derive(Debug)]
pub struct CommandSample<'a> {
    seed: u64,
    /// The drawn commands by their keys, which are random for each command and seed. The sample
    /// keeps the commands with the smallest keys, in the order of their keys.
    drawn: BTreeMap<u64, Ran<'a>>,
}

impl<'a> CommandSample<'a> {
    pub const fn new(seed: u64) -> Self {
        Self {
            seed,
            drawn: BTreeMap::new(),
        }
    }

    /// Considers a command that ran for the sample.
    pub fn offer(&mut self, ran: Ran<'a>) {
        if !fits_one_line(&ran.entry.command) {
            return;
        }
        let key = xxh3_64_with_seed(&ran.entry.id.into_bytes(), self.seed);
        let is_full = self.drawn.len() >= DRAWN;
        if is_full && self.drawn.last_key_value().is_some_and(|(&last, _)| key >= last) {
            return;
        }
        self.drawn.insert(key, ran);
        if self.drawn.len() > DRAWN {
            self.drawn.pop_last();
        }
    }

    /// The sampled commands, with what `redactor` finds redacted.
    pub fn finish(self, redactor: &Redactor) -> Vec<SampledCommand> {
        self.drawn
            .into_values()
            .filter(|ran| !secrets::contains_secret(&ran.entry.command))
            .take(SAMPLE_SIZE)
            .map(|ran| SampledCommand {
                command: redactor.redact(ran.entry.command.trim_end()).into_owned(),
                time: ran.time,
            })
            .collect()
    }
}

/// Whether `command` shows as one plain line of at most [`LONGEST`] characters, without a
/// control character such as a newline, a tab or an escape.
///
/// Many shells keep a command that starts with a space out of the history on purpose, so such a
/// command doesn't count.
fn fits_one_line(command: &str) -> bool {
    let command = command.trim_end();
    !command.is_empty()
        && !command.starts_with(char::is_whitespace)
        && !command.contains(char::is_control)
        && command.chars().count() <= LONGEST
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use atuin_client::history::{AuthorKind, HistoryId};
    use atuin_common::secrets::Redactor;
    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use proptest::prelude::*;
    use rstest::rstest;
    use uuid::Uuid;

    use super::*;

    const SEED: u64 = 2026;

    /// The user's `command`, with the id `id`, which ran on the 2nd of March 2026 at `hour` UTC,
    /// `minute` minutes past the hour.
    fn entry(id: u128, command: &str, hour: i8, minute: i8) -> History {
        let at = date(2026, 3, 2).at(hour, minute, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        let mut entry: History = History::import()
            .timestamp(at.timestamp())
            .command(command)
            .author_kind(Some(AuthorKind::User))
            .build()
            .into();
        entry.id = HistoryId::new(Uuid::from_u128(id));
        entry
    }

    /// The sample of the entries, which ran at their times of day in UTC, with the built-in
    /// redaction.
    fn sample<'a>(
        entries: impl IntoIterator<Item = &'a History>,
        seed: u64,
    ) -> Vec<SampledCommand> {
        let mut sample = CommandSample::new(seed);
        for entry in entries {
            let time = entry.timestamp.to_zoned_datetime(TimeZone::UTC).time();
            sample.offer(Ran { entry, time });
        }
        sample.finish(&Redactor::default())
    }

    fn commands(sample: &[SampledCommand]) -> HashSet<&str> {
        sample.iter().map(|sampled| sampled.command.as_str()).collect()
    }

    /// A sample of a few commands holds every command that is safe to show. A command that holds
    /// a token is left out, and a command with a password in a URL shows the password redacted.
    /// Multi-line, overlong, blank and leading-space commands are left out, and so are commands
    /// with a control character such as an escape or a tab.
    #[rstest]
    fn ticker_never_shows_secrets() {
        let at_limit = format!("echo {}", "x".repeat(115));
        let overlong = format!("echo {}", "x".repeat(116));
        let rows = [
            "git status",
            "export GITHUB_TOKEN=ghp_a1B2c3D4e5a1B2c3D4e5a1B2c3D4e5a1B2c3",
            "psql postgres://app:s3cr3t-pw@db.internal/app",
            "echo a\necho b",
            &at_limit,
            &overlong,
            "",
            "   ",
            " ls -la ~/secret-project",
            "\tls",
            "printf '\x1b[31mred\x1b[0m'",
            "echo a\tb",
        ];
        let entries: Vec<History> = (0..)
            .zip(rows)
            .map(|(n, command)| entry(n, command, 9, i8::try_from(n).unwrap()))
            .collect();

        let sampled = sample(&entries, SEED);
        assert_eq!(
            commands(&sampled),
            HashSet::from(["git status", "psql postgres://app:****@db.internal/app", &at_limit])
        );
    }

    /// 300 entries of the user's, with the ids 0 to 299, spread over the hours of the day.
    fn spread() -> Vec<History> {
        (0..300)
            .map(|n| {
                let hour = i8::try_from(n % 24).unwrap();
                let minute = i8::try_from(n % 60).unwrap();
                entry(n, &format!("make target-{n}"), hour, minute)
            })
            .collect()
    }

    /// The same commands give the same sample in the same order, in any order that the commands
    /// come in. The sample is full, and its times don't run in order of the day.
    #[rstest]
    fn ticker_sample_is_stable() {
        let entries = spread();

        let sampled = sample(&entries, SEED);
        assert_eq!(sampled.len(), SAMPLE_SIZE);
        assert_eq!(sample(&entries, SEED), sampled);
        assert_eq!(sample(entries.iter().rev(), SEED), sampled);
        assert!(!sampled.is_sorted_by_key(|command| command.time), "{sampled:#?}");
        assert_ne!(sample(&entries, SEED + 1), sampled);
    }

    /// Each command is as likely as any other to be in the sample, so the times in the sample
    /// lean toward the hours in which the user ran the most commands.
    #[rstest]
    fn sample_leans_toward_busy_hours() {
        let entries: Vec<History> = (0..900)
            .map(|n| {
                let hour = if n % 3 == 0 {
                    12
                } else {
                    23
                };
                entry(n, &format!("cargo test -p crate-{n}"), hour, 0)
            })
            .collect();

        let sampled = sample(&entries, SEED);
        let late = sampled.iter().filter(|command| command.time.hour() == 23).count();
        assert!(late > SAMPLE_SIZE / 2 && late < SAMPLE_SIZE, "{late} of {}", sampled.len());
    }

    /// A row of the user's history for a proptest.
    #[derive(Debug, Clone)]
    struct Row {
        id: u128,
        command: String,
        hour: i8,
    }

    impl Row {
        fn entry(&self) -> History {
            entry(self.id, &self.command, self.hour, 0)
        }
    }

    /// Rows of `commands`, each at a random hour, with the ids 0, 1 and so on.
    fn rows(commands: impl Strategy<Value = String>) -> impl Strategy<Value = Vec<Row>> {
        prop::collection::vec((commands, 0..24i8), 0..150).prop_map(|rows| {
            (0..).zip(rows).map(|(id, (command, hour))| Row { id, command, hour }).collect()
        })
    }

    /// Commands that are safe to show, which never hold the word `UNSAFE`.
    fn safe_command() -> impl Strategy<Value = String> {
        "[a-z]{1,8}( [a-z0-9./-]{1,12}){0,4}"
    }

    /// Commands that the sample leaves out, each with the word `UNSAFE` in it: multi-line,
    /// leading whitespace, overlong, a token, and a control character.
    fn unsafe_command() -> impl Strategy<Value = String> {
        prop_oneof![
            r"echo UNSAFE[\n\r][a-z]{1,10}",
            r"[ \t]UNSAFE [a-z]{0,10}",
            r"echo UNSAFE [a-z]{114,140}",
            r"echo UNSAFE ghp_[a-zA-Z0-9]{36}",
            r"echo UNSAFE [a-z]{0,5}[\x00-\x1f\x7f][a-z]{1,5}",
        ]
    }

    proptest! {
        /// The sample is the same in any order of the rows.
        #[test]
        fn sample_ignores_the_order_of_the_rows(
            (rows, shuffled) in rows(safe_command())
                .prop_flat_map(|rows| (Just(rows.clone()), Just(rows).prop_shuffle())),
        ) {
            let entries = |rows: &[Row]| rows.iter().map(Row::entry).collect::<Vec<_>>();
            prop_assert_eq!(sample(&entries(&rows), SEED), sample(&entries(&shuffled), SEED));
        }

        /// Nothing multi-line, with leading whitespace, overlong, with a secret or with a control
        /// character is ever sampled, and every sampled command shows as one plain line.
        #[test]
        fn sample_leaves_out_what_is_unsafe(
            rows in rows(prop_oneof![safe_command(), unsafe_command()]),
        ) {
            let entries: Vec<History> = rows.iter().map(Row::entry).collect();
            for sampled in sample(&entries, SEED) {
                let command = sampled.command.as_str();
                prop_assert!(!command.contains("UNSAFE"), "{:?}", command);
                prop_assert!(!command.is_empty() && !command.starts_with(char::is_whitespace));
                prop_assert!(!command.contains(char::is_control), "{:?}", command);
                prop_assert!(command.chars().count() <= LONGEST, "{:?}", command);
            }
        }
    }
}
