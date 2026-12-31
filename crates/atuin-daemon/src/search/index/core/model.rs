//! Checks [`SearchIndex`] against a [`Model`] that holds the same history.

use std::cmp::Reverse;
use std::collections::HashMap;

use atuin_client::history::{History, HistoryId, ShellSession};
use atuin_common::path::DisplayRichExt as _;
use atuin_common::string::StrExt as _;
use atuin_domain::record::CmdOrigin;
use easy_cast::Conv;
use jiff::{SignedDuration, Timestamp};
use lasso::Rodeo;
use proptest::prelude::*;
use rstest::rstest;
use uuid::Uuid;

use crate::search::index::core::session_preload::LoadedSearch;
use crate::search::index::core::tests::make_history;
use crate::search::index::core::{CommandData, IndexFilterMode, RemainingRuns, SearchIndex};
use crate::search::index::{FrecencyMultipliers, SearchIndexSettings};

/// What the index is supposed to do, in its simplest form.
///
/// It keeps every run. A search checks every run of every command, and sorts every match.
#[derive(Default)]
struct Model {
    commands: HashMap<String, ModelCommand>,
    /// How many commands were ever added.
    added: usize,
    multipliers: FrecencyMultipliers,
}

struct ModelCommand {
    /// The commands that were added before this one. It breaks ties between equal scores.
    position: usize,
    runs: Vec<History>,
    frecency: u32,
}

impl ModelCommand {
    /// The time in Unix seconds and the id of the most recent run.
    fn most_recent(&self) -> (i64, HistoryId) {
        self.runs.iter().map(|run| (run.timestamp.as_second(), run.id)).max().unwrap()
    }

    fn rescore(&mut self, now: Timestamp, multipliers: FrecencyMultipliers) {
        let mut data = CommandData::new(&self.runs[0], &mut Rodeo::default()).unwrap();
        data.count = u32::conv(self.runs.len());
        data.most_recent_timestamp = self.most_recent().0;
        self.frecency = data.compute_frecency(now.as_second(), multipliers);
    }

    fn matches(&self, filter: &IndexFilterMode) -> bool {
        let directory = |run: &History| run.cwd.display_rich().trailing_slash(true).to_string();
        let ran_in = |session: &str| {
            Uuid::parse_str(session).is_ok_and(|session| {
                self.runs.iter().any(|run| Uuid::parse_str(&run.session) == Ok(session))
            })
        };
        match filter {
            IndexFilterMode::Global => true,
            IndexFilterMode::Directory(dir) => self.runs.iter().any(|run| directory(run) == *dir),
            IndexFilterMode::Workspace(prefix) => {
                self.runs.iter().any(|run| directory(run).starts_with(prefix))
            }
            IndexFilterMode::Host(host) => {
                self.runs.iter().any(|run| run.cmd_origin.as_str() == host)
            }
            IndexFilterMode::Session(session) => ran_in(session),
            IndexFilterMode::SessionPreload(session) => {
                ran_in(session)
                    || ShellSession::parse(session).is_some_and(|session| {
                        self.runs.iter().any(|run| run.timestamp < session.start)
                    })
            }
        }
    }
}

impl Model {
    fn add(&mut self, run: &History, now: Timestamp) {
        if Uuid::parse_str(&run.session).is_err() {
            return;
        }
        let command = self.commands.entry(run.command.clone()).or_insert_with(|| {
            self.added += 1;
            ModelCommand {
                position: self.added,
                runs: Vec::new(),
                frecency: 0,
            }
        });
        command.runs.push(run.clone());
        command.rescore(now, self.multipliers);
    }

    /// Delete the runs of `command` that `delete` returns true for.
    fn delete(&mut self, command: &str, delete: impl Fn(&History) -> bool, now: Timestamp) {
        let Some(found) = self.commands.get_mut(command) else {
            return;
        };
        found.runs.retain(|run| !delete(run));
        if found.runs.is_empty() {
            self.commands.remove(command);
        } else {
            found.rescore(now, self.multipliers);
        }
    }

    /// The runs of `command`, as a sync of the index gets them.
    fn remaining(&self, command: &str) -> RemainingRuns {
        let mut remaining = RemainingRuns::new(command.to_owned());
        for run in self.commands.get(command).map_or(&[][..], |found| &found.runs) {
            remaining.add(run, &SearchIndexSettings::default());
        }
        remaining
    }

    fn rescore(&mut self, multipliers: FrecencyMultipliers) {
        self.multipliers = multipliers;
        for command in self.commands.values_mut() {
            command.rescore(Timestamp::now(), multipliers);
        }
    }

    fn search(&self, query: &str, filter: &IndexFilterMode, limit: usize) -> Vec<HistoryId> {
        let mut patterns = frizbee::Pattern::parse_query(crate::search::truncate_query(query));
        for pattern in &mut patterns {
            pattern.needle = pattern.needle.normalize_diacritics().into_owned();
        }
        let mut matcher = frizbee::Matcher::from_patterns(
            &patterns,
            &frizbee::Config::default().casing(frizbee::CaseMatching::Smart),
        );
        let mut found: Vec<_> = self
            .commands
            .iter()
            .filter(|(_, command)| command.matches(filter))
            .filter_map(|(text, command)| {
                let score = matcher.match_one(text.normalize_diacritics(), 0)?.score;
                Some((
                    Reverse((score, command.frecency)),
                    command.position,
                    command.most_recent().1,
                ))
            })
            .collect();
        found.sort_unstable();
        found.into_iter().map(|(_, _, id)| id).take(limit).collect()
    }

    /// The commands that a pending search's database query would find for `session`.
    fn rerun(&self, session: &ShellSession) -> Vec<String> {
        self.commands
            .iter()
            .filter(|(_, command)| {
                command.runs.iter().any(|run| run.timestamp < session.start)
                    && command
                        .runs
                        .iter()
                        .any(|run| run.timestamp.as_second() >= session.start.as_second())
            })
            .map(|(text, _)| text.clone())
            .collect()
    }
}

/// An index and the model of what it is supposed to hold.
#[derive(Default)]
struct Pair {
    index: SearchIndex,
    model: Model,
}

impl Pair {
    /// A pair with 12,000 commands, which is enough for a search to use several threads. Their scores
    /// tie often. Some commands were deleted, and some of those were run again.
    fn large() -> Self {
        const LEN: usize = 12_000;

        let run = |i: usize| {
            let command = format!("{} run-{i}", COMMANDS[i % COMMANDS.len()]);
            let age = SignedDuration::from_hours(i64::conv(i % 5) * 20);
            let mut run = make_history(&command, DIRECTORIES[i % DIRECTORIES.len()], START - age);
            // All but one of the runs in ten are from the first host.
            run.cmd_origin = HOSTS[usize::from(i.is_multiple_of(10))].parse().unwrap();
            run.session = SESSIONS[i % 4].to_owned();
            run
        };
        let mut pair = Self::default();
        for i in 0..LEN {
            pair.add(&run(i), START);
        }
        let deleted = [0, 1, 2_047, 2_048, 5_000, 9_999, LEN - 1].map(run);
        for run in &deleted {
            pair.delete(&run.command, |_| true, START);
        }
        for run in &deleted[2..5] {
            pair.add(run, START);
        }
        pair
    }

    fn add(&mut self, run: &History, now: Timestamp) {
        self.index.add_history_at([run], now);
        self.model.add(run, now);
    }

    fn delete(&mut self, command: &str, delete: impl Fn(&History) -> bool, now: Timestamp) {
        self.model.delete(command, delete, now);
        self.index.sync_commands([self.model.remaining(command)], now);
    }

    fn rescore(&mut self, multipliers: FrecencyMultipliers) {
        self.index.rebuild_frecency(multipliers);
        self.model.rescore(multipliers);
    }

    #[track_caller]
    fn check(&self, query: &str, filter: &IndexFilterMode, limit: usize) {
        let found: Vec<_> = match self.index.search(query, filter, limit) {
            Ok(found) => found.collect(),
            Err(pending) => {
                let IndexFilterMode::SessionPreload(session) = filter else {
                    panic!("{filter:?} must not need the database");
                };
                let rerun = self.model.rerun(&ShellSession::parse(session).unwrap());
                self.index.finish_search(LoadedSearch::with_rerun(pending, rerun)).collect()
            }
        };
        assert_eq!(
            found,
            self.model.search(query, filter, limit),
            "query {query:?}, {filter:?}, limit {limit}"
        );
        assert_eq!(self.index.command_count(), self.model.commands.len());
    }
}

/// When the first session of [`SESSIONS`] started. It is half a second after a whole second.
const START: Timestamp = Timestamp::constant(1_704_110_400, 500_000_000);

/// Sessions as the history has them. The first two are the same session. It started at [`START`].
/// The third started an hour later. The fourth has no start time, and the last isn't a UUID.
const SESSIONS: [&str; 5] = [
    "018cc4e523f470008000000000000001",
    "018cc4e5-23f4-7000-8000-000000000001",
    "018cc51c127470008000000000000002",
    "5f8b1c1e6f5d4c3b9a2e1d0c9b8a7f6e",
    "not-a-session",
];

#[rstest]
#[case::first(SESSIONS[0], Some(START))]
#[case::hyphenated(SESSIONS[1], Some(START))]
#[case::later(SESSIONS[2], Some(START + SignedDuration::from_hours(1)))]
#[case::without_a_start(SESSIONS[3], None)]
#[case::invalid(SESSIONS[4], None)]
fn sessions_start_when_the_model_expects(#[case] session: &str, #[case] start: Option<Timestamp>) {
    assert_eq!(ShellSession::parse(session).map(|session| session.start), start);
}

const DIRECTORIES: [&str; 5] = ["/", "/work", "/work/", "/work/atuin", "/workshop"];

const HOSTS: [&str; 2] = ["laptop:me", "server:me"];

const COMMANDS: [&str; 12] = [
    "git status",
    "git push",
    "git stash",
    "git commit -m 'déjà vu'",
    "git commit -m 'deja vu'",
    "cargo build",
    "cargo build --release",
    "cd /work/git/atuin",
    "écho déjà",
    "digit",
    "Git Status",
    "",
];

const QUERIES: [&str; 12] = [
    "",
    "g",
    "git",
    "git s",
    "Git",
    "deja",
    "déjà",
    "cargo !release",
    "!git",
    "^git",
    "status$",
    "zzznomatchzzz",
];

#[derive(Debug, Clone)]
enum Step {
    Add(History),
    /// Delete the runs of a command that came from a host. With [`None`], delete all of its runs.
    Delete(&'static str, Option<&'static str>),
    Rescore(FrecencyMultipliers),
    Search(&'static str, IndexFilterMode, usize),
}

impl Step {
    /// One filter for each thing that the runs can have. Some match nothing.
    fn filters() -> Vec<IndexFilterMode> {
        let directories = DIRECTORIES
            .iter()
            .chain(&["/missing"])
            .map(|dir| dir.display_rich().trailing_slash(true).to_string());
        std::iter::once(IndexFilterMode::Global)
            .chain(directories.clone().map(IndexFilterMode::Directory))
            .chain(directories.map(IndexFilterMode::Workspace))
            // These have no trailing slash, or are a key of another kind.
            .chain(
                ["/work", HOSTS[0], SESSIONS[0]].map(|dir| IndexFilterMode::Directory(dir.into())),
            )
            .chain(["/work", "/work/a"].map(|prefix| IndexFilterMode::Workspace(prefix.into())))
            .chain(
                HOSTS.iter().chain(&["missing:me"]).map(|&host| IndexFilterMode::Host(host.into())),
            )
            .chain(SESSIONS.map(|session| IndexFilterMode::Session(session.into())))
            .chain(SESSIONS.map(|session| IndexFilterMode::SessionPreload(session.into())))
            .collect()
    }

    fn arbitrary() -> impl Strategy<Value = Self> {
        // Few times and ids, so that runs often tie.
        let time = prop::sample::select(vec![-7_200_000, -1_000, -100, 0, 100, 1_000, 7_200_000]);
        let run = (
            prop::sample::select(&COMMANDS[..]),
            prop::sample::select(&DIRECTORIES[..]),
            prop::sample::select(&HOSTS[..]),
            prop::sample::select(&SESSIONS[..]),
            time.prop_map(|ms| START + SignedDuration::from_millis(ms)),
            any::<u8>(),
        )
            .prop_map(|(command, cwd, host, session, timestamp, id)| {
                let mut run = make_history(command, cwd, timestamp);
                run.id = HistoryId::new(Uuid::from_u128(id.into()));
                run.session = session.to_owned();
                run.cmd_origin = host.parse::<CmdOrigin>().unwrap();
                run
            });
        let multipliers = (0..3_u8, 0..3_u8).prop_map(|(recency, frequency)| FrecencyMultipliers {
            recency: recency.into(),
            frequency: frequency.into(),
            frecency: 1.0,
        });
        prop_oneof![
            6 => run.prop_map(Self::Add),
            1 => (
                prop::sample::select(&COMMANDS[..]),
                prop::option::of(prop::sample::select(&HOSTS[..])),
            )
                .prop_map(|(command, host)| Self::Delete(command, host)),
            1 => multipliers.prop_map(Self::Rescore),
            6 => (
                prop::sample::select(&QUERIES[..]),
                prop::sample::select(Self::filters()),
                prop::sample::select(vec![0, 1, 3, 200]),
            )
                .prop_map(|(query, filter, limit)| Self::Search(query, filter, limit)),
        ]
    }
}

proptest! {
    /// A search finds the same commands as the model, in the same order, after any sequence of adds,
    /// deletes and changes to the multipliers.
    #[test]
    fn agrees_with_the_model_after_any_steps(
        steps in prop::collection::vec(Step::arbitrary(), 1..80),
    ) {
        let mut pair = Pair::default();
        for step in steps {
            match step {
                Step::Add(run) => pair.add(&run, START),
                Step::Delete(command, host) => pair.delete(
                    command,
                    |run| host.is_none_or(|host| run.cmd_origin.as_str() == host),
                    START,
                ),
                Step::Rescore(multipliers) => pair.rescore(multipliers),
                Step::Search(query, filter, limit) => pair.check(query, &filter, limit),
            }
        }
        for command in COMMANDS {
            prop_assert_eq!(
                pair.index.invocations(command),
                pair.model.commands.get(command).map_or(0, |found| u32::conv(found.runs.len()))
            );
        }
    }
}

/// The size of the index doesn't change which commands a search returns, or their order.
#[rstest]
#[case::global(IndexFilterMode::Global)]
#[case::directory(IndexFilterMode::Directory(
    DIRECTORIES[1].display_rich().trailing_slash(true).to_string()
))]
#[case::workspace(IndexFilterMode::Workspace("/work".to_owned()))]
#[case::most_of_the_index(IndexFilterMode::Host(HOSTS[0].to_owned()))]
#[case::session(IndexFilterMode::Session(SESSIONS[2].to_owned()))]
#[case::session_preload(IndexFilterMode::SessionPreload(SESSIONS[0].to_owned()))]
#[case::nothing(IndexFilterMode::Host("missing:me".to_owned()))]
fn a_large_index_agrees_with_the_model(#[case] filter: IndexFilterMode) {
    let pair = Pair::large();
    for query in QUERIES.into_iter().chain(["run-2047", "run-2048$"]) {
        for limit in [0, 1, 200, 5_000, usize::MAX] {
            pair.check(query, &filter, limit);
        }
    }
}
