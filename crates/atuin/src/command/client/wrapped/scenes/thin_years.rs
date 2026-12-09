//! The film for years with little data, from the cases of the missing-data survey.
//!
//! Each case writes its history and its threads to fresh databases, and reads the facts back with
//! `load_facts`. The tests then check which scenes the film plays, and what its key scenes say.

use std::ffi::OsString;
use std::ops::{Range, RangeInclusive};
use std::path::PathBuf;
use std::sync::Arc;

use atuin_client::ai_session::{
    AiSessionDatabase, HarnessKind, HarnessSession, Message, NativeSessionId, SourceId,
};
use atuin_client::database::Sqlite;
use atuin_client::history::{AuthorKind, History};
use atuin_client::settings::Settings;
use atuin_common::harnesstools::session::{Content, Role, Usage};
use atuin_common::path::AbsPathBuf;
use atuin_domain::record::RecordId;
use jiff::civil::{Date, date};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use tempfile::TempDir;

use super::{SceneEnv, all};
use crate::command::client::wrapped::alias::ShellKind;
use crate::command::client::wrapped::facts::Facts;
use crate::command::client::wrapped::facts::load::{load_facts, read_history};
use crate::command::client::wrapped::period::WrappedYear;
use crate::command::client::wrapped::player::script::{Scene, Step};
use crate::command::client::wrapped::summary::SummaryCard;
use crate::command::client::wrapped::verdict::Verdicts;

const USER_COMMANDS: &[&str] = &[
    "git status",
    "git commit -m 'wip'",
    "git push",
    "cargo build",
    "cargo test",
    "ls -la",
    "cd ~/code/atuin",
    "vim src/main.rs",
    "rg TODO",
    "docker ps",
    "ssh dev1",
    "make",
    "kubectl get pods -A",
    "git log --oneline -5",
    "cargo clippy --tests -- -D warnings",
];

const AGENT_COMMANDS: &[&str] = &[
    "cargo test -p atuin",
    "rg -n 'fn main'",
    "git diff",
    "ls",
    "cat Cargo.toml",
    "sed -n 1,80p src/lib.rs",
    "cargo clippy",
    "git status",
];

/// Prompts that are neither rude nor kind.
const NEUTRAL: &[&str] = &[
    "now run the tests in crates/atuin",
    "look at the failing test in sync.rs",
    "add a case for an empty history",
    "rename the field to started_at",
    "what does this function return when the list is empty",
    "commit that",
];

const RUDE: &str = "you're wrong, the test still fails";
const KIND: &str = "thanks, that works";

/// Commands in office hours, over most of the year.
const YEAR_ROUND: Spread = Spread {
    days: 5..=335,
    hours: 9..18,
    failures_per_hundred: 8,
};

/// A year of history and threads, and what the film shows for it.
struct Case {
    history: Vec<History>,
    threads: Vec<Thread>,
    film: Film,
    /// What the key scenes show.
    shows: Vec<Shows>,
}

/// The scenes that the film plays after the intro.
enum Film {
    /// These scenes, in order.
    Only(&'static [&'static str]),
    /// Every scene except these, in the order of [`EVERY_SCENE`].
    Without(&'static [&'static str]),
}

/// Every scene that can follow the intro, in the order of the film.
const EVERY_SCENE: [&str; 13] = [
    "highlights",
    "first command",
    "totals",
    "top commands",
    "failures",
    "mistakes",
    "longest command",
    "threads",
    "longest and shortest threads",
    "sleep schedule",
    "manners",
    "terminal age",
    "outro",
];

impl Film {
    fn scenes(&self) -> Vec<&'static str> {
        match self {
            Self::Only(scenes) => scenes.to_vec(),
            Self::Without(missing) => {
                EVERY_SCENE.into_iter().filter(|scene| !missing.contains(scene)).collect()
            }
        }
    }
}

/// The texts that a scene shows, as [`texts`] writes them.
struct Shows {
    scene: &'static str,
    texts: &'static [&'static str],
    /// Whether `texts` are all of the scene's texts, rather than some of them.
    exactly: bool,
}

/// All of the texts of `scene`, in order.
const fn exactly(scene: &'static str, texts: &'static [&'static str]) -> Shows {
    Shows {
        scene,
        texts,
        exactly: true,
    }
}

/// Some of the texts of `scene`.
const fn including(scene: &'static str, texts: &'static [&'static str]) -> Shows {
    Shows {
        scene,
        texts,
        exactly: false,
    }
}

/// The days, the hours and the failure rate of commands that a case spreads at random.
struct Spread {
    /// The days of the year, from 1.
    days: RangeInclusive<i16>,
    hours: Range<i8>,
    failures_per_hundred: u64,
}

/// A deterministic stream of numbers, so that a case has the same history on every run.
struct Draw(u64);

impl Draw {
    /// The next number of the stream, below `bound`.
    fn below<T: TryFrom<u64>>(&mut self, bound: u64) -> T {
        self.0 =
            self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        T::try_from((self.0 >> 33) % bound).ok().expect("the number fits")
    }
}

/// A command that the user or an agent ran.
struct Run {
    at: Timestamp,
    command: &'static str,
    exit: i64,
    /// The time that the command took, in nanoseconds.
    duration: i64,
    cwd: &'static str,
    session: String,
    kind: AuthorKind,
}

impl Run {
    /// A command that the user ran from the home directory, and that took 40ms.
    fn user(at: Timestamp, command: &'static str, exit: i64) -> Self {
        Self {
            at,
            command,
            exit,
            duration: 40_000_000,
            cwd: "/home/viewer",
            session: "s1".to_owned(),
            kind: AuthorKind::User,
        }
    }

    fn history(self) -> History {
        History::import()
            .timestamp(self.at)
            .command(self.command)
            .exit(self.exit)
            .duration(self.duration)
            .cwd(self.cwd)
            .session(self.session)
            .shell("zsh")
            .author_kind(Some(self.kind))
            .build()
            .into()
    }
}

/// A thread whose prompts each get a reply a minute later.
struct Thread {
    id: String,
    title: Option<String>,
    start: Timestamp,
    prompts: Vec<String>,
    /// The tokens that the thread used, if the harness recorded them.
    tokens: Option<u64>,
}

/// How many prompts the threads of a chat have.
#[derive(Debug, Clone, Copy)]
enum Lengths {
    /// Up to six more prompts than the chat's count, so that the threads differ in length.
    Varied,
    /// The chat's count in every thread, so that the threads tie.
    Fixed,
}

/// The `day`-th day of 2026, from 1.
fn day(day: i16) -> Date {
    date(2026, 1, 1).with().day_of_year(day).build().expect("a day of 2026")
}

fn at(day: Date, hour: i8, minute: i8, second: i8) -> Timestamp {
    day.at(hour, minute, second, 0).to_zoned_datetime(TimeZone::UTC).expect("a time").timestamp()
}

/// `count` commands of `kind` from `commands`, spread at random over `spread` with the stream that
/// `seed` starts.
fn spread(
    count: usize,
    kind: AuthorKind,
    commands: &'static [&'static str],
    spread: &Spread,
    seed: u64,
) -> Vec<History> {
    let mut draw = Draw(seed);
    let days = u64::try_from(spread.days.end() - spread.days.start() + 1).expect("days");
    let hours = u64::try_from(spread.hours.end - spread.hours.start).expect("hours");
    let choices = u64::try_from(commands.len()).expect("commands");
    let runs = (0..count).map(|_| {
        let day_of_year = spread.days.start() + draw.below::<i16>(days);
        let hour = spread.hours.start + draw.below::<i8>(hours);
        let ran = at(day(day_of_year), hour, draw.below(60), draw.below(60));
        let failed = draw.below::<u64>(100) < spread.failures_per_hundred;
        let command = commands[draw.below::<usize>(choices)];
        Run {
            at: ran,
            command,
            exit: i64::from(failed),
            duration: 150_000_000 + draw.below::<i64>(2_000) * 1_000_000,
            cwd: "/home/viewer/code/atuin",
            session: format!("{kind:?}-{day_of_year}"),
            kind,
        }
    });
    runs.map(Run::history).collect()
}

/// `count` typos of `git status`, each fixed 12 seconds later in the same session.
fn typos(count: i16) -> Vec<History> {
    let runs = (0..count).flat_map(|index| {
        let on = day(20 + index * 9);
        let session = format!("typo-{index}");
        [
            Run {
                duration: 3_000_000,
                cwd: "/home/viewer/code/atuin",
                session: session.clone(),
                ..Run::user(at(on, 11, 0, 0), "gti status", 127)
            },
            Run {
                duration: 30_000_000,
                cwd: "/home/viewer/code/atuin",
                session,
                ..Run::user(at(on, 11, 0, 12), "git status", 0)
            },
        ]
    });
    runs.map(Run::history).collect()
}

/// 2,000 commands of the user over the year, and 5 typos that the user fixed.
fn user_year() -> Vec<History> {
    let mut history = spread(2_000, AuthorKind::User, USER_COMMANDS, &YEAR_ROUND, 1);
    history.extend(typos(5));
    history
}

/// [`user_year`], and 1,000 commands of the agents over the year.
fn shared_year() -> Vec<History> {
    let agents = Spread {
        hours: 10..23,
        failures_per_hundred: 5,
        ..YEAR_ROUND
    };
    let mut history = user_year();
    history.extend(spread(1_000, AuthorKind::Agent, AGENT_COMMANDS, &agents, 2));
    history
}

fn neutral(prompt: usize) -> String {
    NEUTRAL[prompt % NEUTRAL.len()].to_owned()
}

/// Prompts of which one in ten is kind and one in ten is rude.
fn mixed(prompt: usize) -> String {
    match prompt % 10 {
        0 => KIND.to_owned(),
        3 => RUDE.to_owned(),
        _ => neutral(prompt),
    }
}

/// Neutral prompts, except for the eighth, which is rude.
fn one_rude(prompt: usize) -> String {
    if prompt == 7 {
        RUDE.to_owned()
    } else {
        neutral(prompt)
    }
}

/// `threads` threads with `prompts` prompts or more, whose texts `text` writes from each prompt's
/// position in the chat.
///
/// The threads start a week apart from the `first_day`-th day of the year, and every other
/// thread has a title.
fn chat(
    threads: usize,
    prompts: usize,
    lengths: Lengths,
    text: impl Fn(usize) -> String,
    tokens: Option<u64>,
    first_day: i16,
) -> Vec<Thread> {
    let mut written = 0;
    let threads = (0..threads).map(|thread| {
        let offset = i16::try_from(thread * 7).expect("days") % (340 - first_day).max(1);
        let hour = match lengths {
            Lengths::Varied => 9 + i8::try_from(thread * 5 % 10).expect("hours"),
            Lengths::Fixed => 14,
        };
        let count = match lengths {
            Lengths::Varied => prompts + thread % 4 * 2,
            Lengths::Fixed => prompts,
        };
        let texts = (written..written + count).map(&text).collect();
        written += count;
        Thread {
            id: format!("thread-{thread}"),
            title: (thread % 2 == 0).then(|| format!("Fix the sync bug, part {thread}")),
            start: at(day((first_day + offset).min(340)), hour, 0, 0),
            prompts: texts,
            tokens,
        }
    });
    threads.collect()
}

/// Usage that adds up to `total` tokens.
const fn usage(total: u64) -> Usage {
    Usage {
        input: Some(total / 10),
        output: Some(total / 10),
        cache_read: Some(total / 2),
        cache_write: Some(total - total / 10 * 2 - total / 2),
        reasoning: None,
    }
}

/// A message of a thread.
struct Said<'a> {
    role: Role,
    text: &'a str,
    at: Timestamp,
}

/// Writes `threads` to the threads database of `settings`, with a reply to each prompt.
async fn seed_threads(settings: &Settings, threads: &[Thread]) {
    if threads.is_empty() {
        return;
    }
    let db = AiSessionDatabase::open(settings.threads_db_path()).await.unwrap();
    for thread in threads {
        let handle = HarnessSession {
            harness: HarnessKind::ClaudeCode,
            session: NativeSessionId::from(thread.id.clone()),
        };
        let said = (0..).zip(&thread.prompts).flat_map(|(index, prompt): (i64, &String)| {
            let asked = thread.start + SignedDuration::from_mins(index * 3);
            [
                Said {
                    role: Role::User,
                    text: prompt,
                    at: asked,
                },
                Said {
                    role: Role::Assistant,
                    text: "Done. The tests pass now.",
                    at: asked + SignedDuration::from_mins(1),
                },
            ]
        });
        for (index, said) in said.enumerate() {
            let mut message = Message::builder()
                .id(RecordId(atuin_common::utils::uuid_v7()))
                .session(handle.clone())
                .source_id(SourceId::from(format!("{}-{index}", thread.id)))
                .timestamp(said.at)
                .role(said.role)
                .content(vec![Content::Text(said.text.to_owned())])
                .build();
            message.session_title.clone_from(&thread.title);
            message.model = Some("claude-opus-4-5-20251101".to_owned());
            if index == 0 {
                message.usage = thread.tokens.map(usage);
                message.turn_id = Some(format!("turn-{}", thread.id));
            }
            db.append(&message).await.unwrap();
        }
    }
}

/// December 7 of 2026, when the film plays.
fn year() -> WrappedYear {
    let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
    WrappedYear::resolve(Some(2026), &now).unwrap()
}

/// The facts that a run of Wrapped reads for `case`.
async fn facts_of(case: &Case) -> Facts {
    let dir = TempDir::new().unwrap();
    let mut settings = Settings::utc();
    settings.data_dir = AbsPathBuf::new(dir.path()).unwrap();
    seed_threads(&settings, &case.threads).await;
    let settings = Arc::new(settings);
    let db = Sqlite::in_memory(settings.local_timeout).await.unwrap();
    if !case.history.is_empty() {
        db.save_bulk(&case.history).await.unwrap();
    }
    let history = read_history(&db, &year()).await.unwrap();
    load_facts(&settings, &db, history, year()).await.unwrap()
}

/// A Zsh user, on whose search path no command is found.
fn env() -> SceneEnv {
    SceneEnv {
        home: Some(PathBuf::from("/home/viewer")),
        zdotdir: None,
        config_home: None,
        shell: ShellKind::Zsh,
        search_path: OsString::new(),
    }
}

/// The texts of the scene: a heading after `#`, a subtitle in parentheses, a box's text in
/// brackets, a choice's labels in angle brackets, each list's title after `list:`, and a new
/// screen that a flood engulfs as `~~~`.
fn texts(scene: &Scene) -> Vec<String> {
    let text = |step: &Step| match step {
        Step::Heading(prose) => vec![format!("# {prose}")],
        Step::Subtitle(prose) => vec![format!("({prose})")],
        Step::Line(prose) | Step::Reveal { prose, .. } => vec![prose.to_string()],
        Step::Boxed { prose, .. } => vec![format!("[{prose}]")],
        Step::Choice(choice) => {
            let labels: Vec<&str> =
                choice.options.iter().map(|option| option.label.as_str()).collect();
            vec![format!("<{}>", labels.join(" | "))]
        }
        Step::Columns(columns) => {
            columns.lists.iter().map(|list| format!("list: {}", list.title)).collect()
        }
        Step::Quote(quotation) => {
            vec![quotation.words.to_string(), quotation.attribution.to_string()]
        }
        Step::Engulf(_) => vec!["~~~".to_owned()],
        _ => Vec::new(),
    };
    scene.steps.iter().flat_map(text).collect()
}

/// Case 2a: one `ls` on January 5.
fn one_command() -> Case {
    let ls = Run::user(at(day(5), 10, 12, 0), "ls", 0);
    Case {
        history: vec![ls.history()],
        threads: Vec::new(),
        film: Film::Only(&["highlights", "first command", "totals", "outro"]),
        shows: vec![exactly("totals", &[
            "In total, you ran 1 command in 2026.",
            "None of your commands were run by agents.",
        ])],
    }
}

/// Case 2b: five commands on March 2, of which one failed.
fn five_commands_on_one_day() -> Case {
    let on = day(61);
    let runs = [
        Run::user(at(on, 20, 1, 0), "git clone https://github.com/atuinsh/atuin", 0),
        Run::user(at(on, 20, 2, 0), "cd atuin", 0),
        Run::user(at(on, 20, 3, 0), "cargo build", 101),
        Run::user(at(on, 20, 9, 0), "cargo build", 0),
        Run::user(at(on, 20, 10, 0), "ls", 0),
    ];
    Case {
        history: runs.into_iter().map(Run::history).collect(),
        threads: Vec::new(),
        film: Film::Only(&["highlights", "first command", "totals", "outro"]),
        shows: vec![exactly("totals", &[
            "In total, you ran 5 commands in 2026.",
            "None of your commands were run by agents.",
        ])],
    }
}

/// Case 2c: 30 commands of the user and 3 of the agents, over the first week of March.
fn a_week_in_march() -> Case {
    let week = Spread {
        days: 60..=66,
        hours: 9..18,
        failures_per_hundred: 10,
    };
    let mut history = spread(30, AuthorKind::User, USER_COMMANDS, &week, 3);
    history.extend(spread(3, AuthorKind::Agent, AGENT_COMMANDS, &week, 4));
    Case {
        history,
        threads: Vec::new(),
        film: Film::Only(&[
            "highlights",
            "first command",
            "totals",
            "top commands",
            "longest command",
            "terminal age",
            "outro",
        ]),
        shows: vec![
            exactly("totals", &[
                "In total, you ran 30 commands in 2026, or 0.1 a day.",
                "How many do you think your agents ran?",
                "<More | Fewer | Exactly the same>",
                "You ran 90.9% of your commands.",
                "[You:    30 commands (0.1/day)\nAgents:  3 commands]",
            ]),
            exactly("top commands", &[
                "# Top commands",
                "(Your most-run commands of 2026)",
                "list: You",
            ]),
        ],
    }
}

/// Case 2d: one command of the user and one of the agents, on April 1.
fn one_command_each() -> Case {
    let on = day(91);
    let agent = Run {
        kind: AuthorKind::Agent,
        ..Run::user(at(on, 10, 5, 0), "cargo test", 0)
    };
    let runs = [Run::user(at(on, 10, 0, 0), "cargo new demo", 0), agent];
    Case {
        history: runs.into_iter().map(Run::history).collect(),
        threads: Vec::new(),
        film: Film::Only(&["highlights", "first command", "totals", "outro"]),
        shows: vec![exactly("totals", &[
            "In total, you ran 1 command in 2026.",
            "How many do you think your agents ran?",
            "<More | Fewer | Exactly the same>",
            "Your agents ran exactly as many commands as you.",
            "[You:    1 command\nAgents: 1 command]",
        ])],
    }
}

/// Case 4a: 3,000 commands of the agents and 40 threads, without any commands of the user.
fn agents_only() -> Case {
    Case {
        history: spread(3_000, AuthorKind::Agent, AGENT_COMMANDS, &YEAR_ROUND, 5),
        threads: chat(40, 10, Lengths::Varied, mixed, Some(2_000_000), 10),
        film: Film::Only(&[
            "highlights",
            "totals",
            "top commands",
            "threads",
            "longest and shortest threads",
            "sleep schedule",
            "manners",
            "terminal age",
            "outro",
        ]),
        shows: vec![
            exactly("totals", &[
                "Your agents ran 3,000 commands in 2026.",
                "You didn't run any yourself.",
                "[Agents: 3,000 commands (8.8/day)]",
                "~~~",
                "Archetype:",
                "PROMPT ENGINEER",
                "Agents ran most of your commands.\nYou don't need to touch your shell anymore.",
                "ls is just one API call away.",
            ]),
            exactly("top commands", &[
                "# Top commands",
                "(Your agents' most-run commands of 2026)",
                "list: Your agents",
            ]),
        ],
    }
}

/// Case 4b: 3 commands of the user and 3,000 of the agents, without a threads database.
fn three_commands_against_thousands() -> Case {
    let mut history = spread(3_000, AuthorKind::Agent, AGENT_COMMANDS, &YEAR_ROUND, 5);
    let runs = [
        Run::user(at(day(32), 9, 0, 0), "claude", 0),
        Run::user(at(day(152), 9, 0, 0), "claude --resume", 0),
        Run::user(at(day(244), 9, 0, 0), "codex", 0),
    ];
    history.extend(runs.into_iter().map(Run::history));
    Case {
        history,
        threads: Vec::new(),
        film: Film::Only(&[
            "highlights",
            "first command",
            "totals",
            "top commands",
            "terminal age",
            "outro",
        ]),
        shows: vec![
            exactly("totals", &[
                "In total, you ran 3 commands in 2026.",
                "How many do you think your agents ran?",
                "<More | Fewer | Exactly the same>",
                "Your agents ran 99.9% of your commands.",
                "[You:        3 commands\nAgents: 3,000 commands (8.8/day)]",
                "~~~",
                "Archetype:",
                "PROMPT ENGINEER",
                "Agents ran most of your commands.\nYou don't need to touch your shell anymore.",
                "ls is just one API call away.",
            ]),
            exactly("top commands", &[
                "# Top commands",
                "(Your agents' most-run commands of 2026)",
                "list: Your agents",
            ]),
        ],
    }
}

/// Case 7: a first command on November 20, with 400 commands of the user, 150 of the agents, and
/// 3 threads.
fn started_in_november() -> Case {
    let late = Spread {
        days: 324..=340,
        hours: 9..18,
        failures_per_hundred: 8,
    };
    let mut history = spread(400, AuthorKind::User, USER_COMMANDS, &late, 6);
    history.extend(spread(150, AuthorKind::Agent, AGENT_COMMANDS, &late, 7));
    Case {
        history,
        threads: chat(3, 2, Lengths::Varied, mixed, Some(300_000), 325),
        film: Film::Only(&[
            "highlights",
            "first command",
            "totals",
            "top commands",
            "failures",
            "longest command",
            "threads",
            "longest and shortest threads",
            "sleep schedule",
            "terminal age",
            "outro",
        ]),
        shows: vec![exactly("totals", &[
            "In total, you ran 400 commands in 2026, or 1.2 a day.",
            "How many do you think your agents ran?",
            "<More | Fewer | Exactly the same>",
            "You ran 2.7x more commands than your agents.",
            "[You:    400 commands (1.2/day)\nAgents: 150 commands (0.4/day)]",
            "~~~",
            "Archetype:",
            "ARTISAN",
            "You typed most of your commands.",
            "Only the highest quality, artisanal,\nhand-crafted commands for your shells.",
        ])],
    }
}

/// Case 8d: 800 commands of the user, and 300 of the agents without exit codes, so the user's
/// failures compare with a frontier model.
fn agents_without_exit_codes() -> Case {
    let mut history = spread(800, AuthorKind::User, USER_COMMANDS, &YEAR_ROUND, 10);
    let mut agents = spread(300, AuthorKind::Agent, AGENT_COMMANDS, &YEAR_ROUND, 11);
    for run in &mut agents {
        run.exit = -1;
    }
    history.extend(agents);
    Case {
        history,
        threads: Vec::new(),
        film: Film::Only(&[
            "highlights",
            "first command",
            "totals",
            "top commands",
            "failures",
            "sleep schedule",
            "terminal age",
            "outro",
        ]),
        shows: vec![exactly("failures", &[
            "Your commands failed 9.1% of the time.",
            "(Top failing command: make)",
            "That's 56% more than a frontier model.",
            "~~~",
            "Archetype:",
            "AGENTMOGGED",
            "Agents are better at running commands than you.",
            "Just ask them from now on.",
        ])],
    }
}

/// Case 15: 2,010 commands of the user and 12 threads, without any commands of the agents.
fn threads_without_agent_commands() -> Case {
    Case {
        history: user_year(),
        threads: chat(12, 4, Lengths::Varied, mixed, Some(900_000), 10),
        film: Film::Without(&[]),
        shows: vec![exactly("totals", &[
            "In total, you ran 2,010 commands in 2026, or 5.9 a day.",
            "Atuin didn't record any commands from your agents.",
            "~~~",
            "Archetype:",
            "ARTISAN",
            "Atuin only recorded commands typed by you.",
            "Your history remains pristine —\nonly the highest quality, hand-crafted, artisanal \
             commands.",
        ])],
    }
}

/// Case 16: 20 prompts in threads of the same length, of which one is rude and none is kind.
fn twenty_prompts_one_rude() -> Case {
    Case {
        history: shared_year(),
        threads: chat(5, 4, Lengths::Fixed, one_rude, Some(500_000), 10),
        film: Film::Without(&["longest and shortest threads", "manners"]),
        shows: Vec::new(),
    }
}

/// Case 17: 20 prompts in threads of the same length, of which none is rude or kind.
fn twenty_neutral_prompts() -> Case {
    Case {
        history: shared_year(),
        threads: chat(5, 4, Lengths::Fixed, neutral, Some(500_000), 10),
        film: Film::Without(&["longest and shortest threads", "manners"]),
        shows: Vec::new(),
    }
}

/// Case 18: 10 threads with one prompt and one reply each, the way `claude -p` leaves them.
fn one_shot_threads() -> Case {
    Case {
        history: shared_year(),
        threads: chat(10, 1, Lengths::Fixed, neutral, Some(40_000), 10),
        film: Film::Without(&["longest and shortest threads", "manners"]),
        shows: Vec::new(),
    }
}

/// Case 16 at the manners minimum: 50 prompts, of which one is rude and none is kind.
fn fifty_prompts_one_rude() -> Case {
    Case {
        history: shared_year(),
        threads: chat(10, 5, Lengths::Fixed, one_rude, Some(500_000), 10),
        film: Film::Without(&["longest and shortest threads"]),
        shows: vec![exactly("manners", &[
            "# Manners",
            "We read your threads and scrutinized your manners.",
            "You berated your agents once.",
            "“you're wrong, the test still fails”",
            "— You, January 17",
            "You were never kind to your agents.",
            "~~~",
            "Archetype:",
            "POLITICIAN",
            "You were rarely rude or kind to your agents.",
            "Nothing you said could be used against you.",
        ])],
    }
}

/// Case 17 at the manners minimum: 50 prompts, of which none is rude or kind.
fn fifty_neutral_prompts() -> Case {
    Case {
        history: shared_year(),
        threads: chat(10, 5, Lengths::Fixed, neutral, Some(500_000), 10),
        film: Film::Without(&["longest and shortest threads"]),
        shows: vec![exactly("manners", &[
            "# Manners",
            "We read your threads and scrutinized your manners.",
            "You never berated your agents.",
            "You were never kind to your agents.",
            "~~~",
            "Archetype:",
            "POLITICIAN",
            "You were rarely rude or kind to your agents.",
            "Nothing you said could be used against you.",
        ])],
    }
}

/// Case 5b: 10 threads whose prompts are all pastes of over 2,000 characters.
fn pasted_prompts() -> Case {
    let paste = |prompt: usize| {
        let error = "error[E0308]: mismatched types at src/lib.rs:42 ";
        format!("{}\n", error.repeat(50 + prompt))
    };
    Case {
        history: shared_year(),
        threads: chat(10, 3, Lengths::Varied, paste, Some(500_000), 10),
        film: Film::Without(&["manners"]),
        shows: vec![including("longest and shortest threads", &[
            "Your longest thread was:",
            "[Untitled\nSaturday, January 31 at 2:00pm, in Claude Code]",
            "Your shortest thread was:",
        ])],
    }
}

/// Case 5c: a single thread with 3 prompts.
fn one_thread() -> Case {
    Case {
        history: shared_year(),
        threads: chat(1, 3, Lengths::Varied, mixed, Some(84_000), 120),
        film: Film::Without(&["manners"]),
        shows: vec![including("longest and shortest threads", &[
            "Your longest thread was also your shortest:"
        ])],
    }
}

/// The labels of the card's rows and archetypes, in the order of the card.
const CARD_LABELS: [&str; 10] = [
    "You",
    "Your agents",
    "Top command",
    "Terminal age",
    "Same age as",
    "Commands",
    "Failures",
    "Sleep",
    "Manners",
    "Threads",
];

/// Whether the `film` shows the value of the card's row with `label`.
fn film_shows(film: &[Scene], label: &str) -> bool {
    let texts_of = |name: &str| film.iter().find(|scene| scene.name == name).map(texts);
    let shows = |name: &str, shown: &dyn Fn(&str) -> bool| {
        texts_of(name).is_some_and(|texts| texts.iter().any(|text| shown(text)))
    };
    match label {
        "You" => shows("totals", &|text| text.starts_with("In total, you ran")),
        "Your agents" => shows("totals", &|text| text.contains("Agents: ")),
        "Top command" => shows("top commands", &|text| text == "list: You"),
        "Terminal age" | "Same age as" => texts_of("terminal age").is_some(),
        "Commands" => shows("totals", &|text| text == "Archetype:"),
        "Failures" => shows("failures", &|text| text == "Archetype:"),
        "Sleep" => shows("sleep schedule", &|text| text == "Your sleep schedule:"),
        "Manners" => shows("manners", &|text| text == "Archetype:"),
        "Threads" => texts_of("threads").is_some(),
        _ => panic!("the card doesn't have a row labeled {label}"),
    }
}

/// 60 Claude Code threads with 3 prompts each, without any commands, which give a terminal age
/// because each thread counts as a use of `claude`.
fn threads_without_commands() -> Case {
    Case {
        history: Vec::new(),
        threads: chat(60, 3, Lengths::Varied, neutral, Some(100_000), 10),
        film: Film::Only(&[
            "highlights",
            "threads",
            "longest and shortest threads",
            "sleep schedule",
            "manners",
            "terminal age",
            "outro",
        ]),
        shows: Vec::new(),
    }
}

/// The film plays the scenes that each thin year has enough data for, its key scenes say what
/// the year's data supports, and the card shows the values that the film shows.
#[rstest]
#[case::one_command(one_command())]
#[case::five_commands_on_one_day(five_commands_on_one_day())]
#[case::a_week_in_march(a_week_in_march())]
#[case::one_command_each(one_command_each())]
#[case::agents_only(agents_only())]
#[case::three_commands_against_thousands(three_commands_against_thousands())]
#[case::started_in_november(started_in_november())]
#[case::agents_without_exit_codes(agents_without_exit_codes())]
#[case::threads_without_agent_commands(threads_without_agent_commands())]
#[case::twenty_prompts_one_rude(twenty_prompts_one_rude())]
#[case::twenty_neutral_prompts(twenty_neutral_prompts())]
#[case::one_shot_threads(one_shot_threads())]
#[case::fifty_prompts_one_rude(fifty_prompts_one_rude())]
#[case::fifty_neutral_prompts(fifty_neutral_prompts())]
#[case::pasted_prompts(pasted_prompts())]
#[case::one_thread(one_thread())]
#[case::threads_without_commands(threads_without_commands())]
#[tokio::test]
async fn thin_years_play_what_their_data_supports(#[case] case: Case) {
    let facts = facts_of(&case).await;
    let verdicts = Verdicts::of(&facts);
    let film = all(&facts, &verdicts, &env());

    let played: Vec<&str> = film.iter().map(|scene| scene.name).collect();
    assert_eq!(played, case.film.scenes());
    for shows in &case.shows {
        let scene = film.iter().find(|scene| scene.name == shows.scene);
        let texts = texts(scene.unwrap_or_else(|| panic!("the film plays {}", shows.scene)));
        if shows.exactly {
            assert_eq!(texts, shows.texts, "{}", shows.scene);
        } else {
            for text in shows.texts {
                assert!(texts.iter().any(|shown| shown == text), "{text:?} in {texts:#?}");
            }
        }
    }
    // The card shows a value only if the film shows it too.
    let on_card: Vec<&str> = SummaryCard::new(&facts, &verdicts).labels().collect();
    let in_film: Vec<&str> =
        CARD_LABELS.into_iter().filter(|label| film_shows(&film, label)).collect();
    assert_eq!(on_card, in_film, "the card's rows");
}
