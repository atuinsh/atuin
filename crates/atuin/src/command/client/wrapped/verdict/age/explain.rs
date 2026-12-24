//! How the user's tools and slang make up the terminal age, for checking the age on real data.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::fmt::{self, Display};

use itertools::Itertools as _;

use super::{
    AGE_REACH, CENTER, HABIT_USES, MIDDLE_AGE, MIN_USES, OLD_SLANG_LIMIT, OLDEST, Pull, Reckoning,
    SCALE, STEEPNESS, TooFewUses, UsedTool, Uses, YOUNG_SLANG_LIMIT, YOUNGEST, YOUTH_YEARS_LIMIT,
    curve, enough_uses, jitter, pulls, usage_hash, used_tools,
};
use crate::command::client::wrapped::content::tool_years::{TOOL_YEARS, ToolKind, ToolYear};
use crate::command::client::wrapped::facts::history::ToolUsage;
use crate::command::client::wrapped::facts::manners::{PhraseCount, SlangTally};

/// The most tools that the explanation lists by how far they move the average year.
const MEAN_MOVERS: usize = 10;
/// The most first words outside `TOOL_YEARS` that the explanation lists.
const UNKNOWN_WORDS: usize = 10;

/// How the user's tools and slang make up the terminal age.
///
/// Its `Display` shows the formula with the user's numbers, and then each driver of the age. It
/// names the slang phrases that matched, and never shows any prompt text.
pub struct AgeExplanation<'a> {
    tools: &'a ToolUsage,
    /// The counted uses of known tools.
    uses: u64,
    reckoning: Reckoning,
    without: [AgeWithout; 6],
    /// The young tools that the user ran, from the strongest pull to the weakest.
    habits: Vec<Pull>,
    slang: Option<&'a SlangTally>,
    /// The phrases that matched, from the most prompts to the fewest.
    phrases: Vec<&'a PhraseCount>,
    known_tools: usize,
    /// The tools that move the average year the furthest, from the furthest.
    mean_movers: Vec<MeanMover>,
    /// The user's most-typed first words that aren't in `TOOL_YEARS`, from the most typed.
    unknown_words: Vec<WordCount<'a>>,
}

/// The age with one driver left out, and the jitter held.
struct AgeWithout {
    driver: &'static str,
    /// `None` if none of the remaining tools has any uses.
    age: Option<u8>,
}

/// How far one tool moves the average year.
struct MeanMover {
    tool: ToolYear,
    typed: Cell,
    agents: Cell,
    shell: u64,
    threads: u64,
    weight: f64,
    /// The years by which the tool makes the average year newer, where negative means older.
    years: f64,
}

/// A count in the table of the tools that move the average year.
#[derive(Clone, Copy)]
enum Cell {
    /// A count that counts toward the age.
    Counted(u64),
    /// The times that a shell was started by name, which don't count toward the age.
    Ignored(u64),
}

/// A shell that the user or the agents started by name.
struct ShellStarts {
    shell: &'static str,
    typed: u64,
    agents: u64,
}

/// A first word, and the number of times that the user typed it.
struct WordCount<'a> {
    word: &'a str,
    count: u64,
}

impl<'a> AgeExplanation<'a> {
    /// Explains how `tools` and `slang` make up the terminal age in `year`.
    ///
    /// Returns `TooFewUses` if the user, their agents and their threads used tools with a known
    /// release year fewer than `MIN_USES` times.
    pub fn of(
        tools: &'a ToolUsage,
        slang: Option<&'a SlangTally>,
        year: i16,
    ) -> Result<Self, TooFewUses> {
        let uses = enough_uses(tools)?;
        let jitter = jitter(usage_hash(tools));
        let reckoning = Reckoning::of(used_tools(tools), slang, year, jitter)
            .expect("a tool with counted uses has a weight");
        let without = [
            AgeWithout::of(
                "tools only, without young habits or slang",
                Some(Reckoning {
                    youth_years: 0.0,
                    slang_years: 0.0,
                    ..reckoning
                }),
            ),
            AgeWithout::of(
                "without young habits",
                Some(Reckoning {
                    youth_years: 0.0,
                    ..reckoning
                }),
            ),
            AgeWithout::of(
                "without slang",
                Some(Reckoning {
                    slang_years: 0.0,
                    ..reckoning
                }),
            ),
            AgeWithout::of(
                "without agent-run commands",
                Reckoning::of(used_tools(tools).map(without_agents), slang, year, jitter),
            ),
            AgeWithout::of(
                "without the shell",
                Reckoning::of(used_tools(tools).map(without_shell), slang, year, jitter),
            ),
            AgeWithout::of(
                "without agent threads",
                Reckoning::of(used_tools(tools).map(without_threads), slang, year, jitter),
            ),
        ];
        let mut habits: Vec<Pull> = pulls(used_tools(tools)).collect();
        habits.sort_by(|a, b| b.years.total_cmp(&a.years));
        let mut phrases: Vec<&PhraseCount> =
            slang.into_iter().flat_map(|slang| &slang.phrases).collect();
        phrases.sort_by_key(|count| Reverse(count.prompts));

        Ok(Self {
            tools,
            uses,
            reckoning,
            without,
            habits,
            slang,
            phrases,
            known_tools: used_tools(tools).count(),
            mean_movers: mean_movers(tools, reckoning.average_year),
            unknown_words: unknown_words(tools),
        })
    }
}

impl AgeWithout {
    fn of(driver: &'static str, reckoning: Option<Reckoning>) -> Self {
        Self {
            driver,
            age: reckoning.as_ref().map(Reckoning::age),
        }
    }
}

fn without_agents(used: UsedTool) -> UsedTool {
    UsedTool {
        uses: Uses {
            agent: 0,
            ..used.uses
        },
        ..used
    }
}

fn without_shell(used: UsedTool) -> UsedTool {
    UsedTool {
        uses: Uses {
            shell: 0,
            ..used.uses
        },
        ..used
    }
}

fn without_threads(used: UsedTool) -> UsedTool {
    UsedTool {
        uses: Uses {
            thread: 0,
            ..used.uses
        },
        ..used
    }
}

/// The tools that move `average_year` the furthest.
fn mean_movers(tools: &ToolUsage, average_year: f64) -> Vec<MeanMover> {
    let total: f64 = used_tools(tools).map(|used| used.uses.weight()).sum();
    let mut movers: Vec<MeanMover> = used_tools(tools)
        .map(|UsedTool { tool, uses }| {
            let weight = uses.weight();
            let rest = total - weight;
            // `average_year` mixes the tool's year with the mean year of the rest of the weight,
            // so the two means differ by the tool's gap from `average_year`, scaled by its
            // weight over the rest of the weight.
            let years = if rest > 0.0 {
                weight * (f64::from(tool.year) - average_year) / rest
            } else {
                0.0
            };
            let cell = |counts: &HashMap<String, u64>, counted: u64| match tool.kind {
                ToolKind::Program => Cell::Counted(counted),
                ToolKind::Shell => Cell::Ignored(count(counts, tool)),
            };
            MeanMover {
                tool,
                typed: cell(&tools.user, uses.user),
                agents: cell(&tools.agent, uses.agent),
                shell: uses.shell,
                threads: uses.thread,
                weight,
                years,
            }
        })
        .collect();
    movers.sort_by(|a, b| b.years.abs().total_cmp(&a.years.abs()));
    movers.truncate(MEAN_MOVERS);
    movers
}

/// The shells that the user or the agents started by name, in the order of `TOOL_YEARS`.
fn shell_starts(tools: &ToolUsage) -> impl Iterator<Item = ShellStarts> {
    TOOL_YEARS.iter().filter(|tool| tool.kind == ToolKind::Shell).filter_map(|&tool| {
        let starts = ShellStarts {
            shell: tool.tool,
            typed: count(&tools.user, tool),
            agents: count(&tools.agent, tool),
        };
        (starts.typed > 0 || starts.agents > 0).then_some(starts)
    })
}

/// The times that `counts` holds for `tool`.
fn count(counts: &HashMap<String, u64>, tool: ToolYear) -> u64 {
    counts.get(tool.tool).copied().unwrap_or_default()
}

/// The user's most-typed first words that aren't in `TOOL_YEARS`.
///
/// The words are the keys of `ToolUsage`, which are already redacted. When the
/// explanation shows the words, it masks only the value of a `NAME=value` word.
fn unknown_words(tools: &ToolUsage) -> Vec<WordCount<'_>> {
    let mut words: Vec<WordCount<'_>> = tools
        .user
        .iter()
        .filter(|&(word, &count)| count > 0 && TOOL_YEARS.iter().all(|tool| tool.tool != word))
        .map(|(word, &count)| WordCount { word, count })
        .collect();
    words.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.word.cmp(b.word)));
    words.truncate(UNKNOWN_WORDS);
    words
}

impl Display for AgeExplanation<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.fmt_formula(f)?;
        self.fmt_without(f)?;
        self.fmt_habits(f)?;
        self.fmt_slang(f)?;
        self.fmt_mean_movers(f)?;
        self.fmt_unknown_words(f)
    }
}

impl AgeExplanation<'_> {
    fn fmt_formula(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Reckoning {
            year,
            average_year,
            slang_years,
            youth_years,
            jitter,
        } = self.reckoning;
        let raw_age = self.reckoning.raw_age();
        let age = self.reckoning.age();
        writeln!(f, "Terminal age in {year}: {age} (raw age {raw_age:.1}, jitter {jitter:+})")?;
        writeln!(
            f,
            "Counted uses of known tools: {} (the age needs at least {MIN_USES})",
            self.uses
        )?;
        writeln!(f)?;
        writeln!(f, "  raw age  = year - average tool year + slang - young habits")?;
        writeln!(
            f,
            "           = {year} - {average_year:.1} {} - {:.1} = {raw_age:.1}",
            term(slang_years),
            // The habits take off 0 years or more, so `abs` only turns `-0.0` into `0.0`.
            youth_years.abs()
        )?;
        writeln!(
            f,
            "  curve(r) = {MIDDLE_AGE} + {AGE_REACH} tanh({STEEPNESS} (r - {CENTER}) / {SCALE})"
        )?;
        writeln!(
            f,
            "  age      = curve(raw age) + jitter, rounded and kept within {YOUNGEST} to {OLDEST}"
        )?;
        writeln!(f, "           = {:.1} {} = {age}", curve(raw_age), term(jitter))
    }

    fn fmt_without(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f)?;
        writeln!(
            f,
            "The age without each driver, with the jitter held at {:+}:",
            self.reckoning.jitter
        )?;
        for without in &self.without {
            match without.age {
                Some(age) => writeln!(f, "  {:<44} {age:>3}", without.driver)?,
                None => writeln!(f, "  {:<44} no known tools", without.driver)?,
            }
        }
        Ok(())
    }

    fn fmt_habits(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f)?;
        writeln!(
            f,
            "Young habits that the user typed, used as the shell or started threads with, in raw \
             years (a full pull at {HABIT_USES} uses):"
        )?;
        if self.habits.is_empty() {
            return writeln!(f, "  none");
        }
        for pull in &self.habits {
            writeln!(f, "  {:<10} {:>7} uses  pull {:.1}", pull.tool.tool, pull.uses, pull.years)?;
        }
        writeln!(f, "  total {:.1}, at most {YOUTH_YEARS_LIMIT}", self.reckoning.youth_years)
    }

    fn fmt_slang(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f)?;
        let Some(slang) = self.slang else {
            return writeln!(f, "Slang: Atuin didn't read any prompts.");
        };
        let all_prompts = slang.all_prompts.max(slang.prompts);
        writeln!(f, "Slang, in {} of {all_prompts} prompts:", slang.prompts)?;
        for count in &self.phrases {
            let noun = if count.prompts == 1 {
                "prompt"
            } else {
                "prompts"
            };
            writeln!(
                f,
                "  {:<26} {:>5} {noun:<7}  {:+} each",
                count.phrase.phrase, count.prompts, count.phrase.skew_years
            )?;
        }
        writeln!(
            f,
            "  skew {} / sqrt({all_prompts} + 1), kept within -{YOUNG_SLANG_LIMIT} to \
             +{OLD_SLANG_LIMIT} = {} raw years",
            signed(slang.skew_years),
            signed(self.reckoning.slang_years)
        )
    }

    fn fmt_mean_movers(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f)?;
        writeln!(
            f,
            "The tools that move the average year ({:.1}) the furthest, {} of {} known tools:",
            self.reckoning.average_year,
            self.mean_movers.len(),
            self.known_tools
        )?;
        writeln!(
            f,
            "  (\"moves\" is how many years newer the average year is with the tool than without \
             it.)"
        )?;
        writeln!(
            f,
            "  {:<10} {:>4} {:>7} {:>7} {:>7} {:>7} {:>7} {:>6}",
            "tool", "year", "typed", "agents", "shell", "threads", "weight", "moves"
        )?;
        for mover in &self.mean_movers {
            writeln!(
                f,
                "  {:<10} {:>4} {:>7} {:>7} {:>7} {:>7} {:>7.2} {:>+6.2}",
                mover.tool.tool,
                mover.tool.year,
                mover.typed,
                mover.agents,
                mover.shell,
                mover.threads,
                mover.weight,
                mover.years
            )?;
        }
        writeln!(f, "  A shell counts only through the commands that ran in it.")?;
        writeln!(
            f,
            "  The counts in parentheses are the times that a shell was started by name, which \
             don't count."
        )?;
        let mut starts = shell_starts(self.tools).peekable();
        if starts.peek().is_some() {
            writeln!(f, "  Shells started by name: {}", starts.format(", "))?;
        }
        Ok(())
    }

    fn fmt_unknown_words(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f)?;
        writeln!(f, "The most-typed first words that aren't in the tool table:")?;
        if self.unknown_words.is_empty() {
            return writeln!(f, "  none");
        }
        for word in &self.unknown_words {
            writeln!(f, "  {:>7}  {}", word.count, shown_word(word.word))?;
        }
        Ok(())
    }
}

impl Display for Cell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Counted(count) => count.fmt(f),
            Self::Ignored(count) => {
                let digits = count.checked_ilog10().map_or(1, |log| log + 1);
                let width = f.width().unwrap_or_default();
                let padding = width.saturating_sub(usize::try_from(digits).unwrap_or(width) + 2);
                write!(f, "{:padding$}({count})", "")
            }
        }
    }
}

impl Display for ShellStarts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            shell,
            typed,
            agents,
        } = *self;
        match (typed, agents) {
            (_, 0) => write!(f, "{shell} {typed} typed"),
            (0, _) => write!(f, "{shell} {agents} by agents"),
            _ => write!(f, "{shell} {typed} typed and {agents} by agents"),
        }
    }
}

/// `value` as a term of a sum, such as "+ 1.5" or "- 2.0".
fn term(value: f64) -> impl Display {
    fmt::from_fn(move |f| write!(f, "{} {:.1}", sign(value), value.abs()))
}

/// `value` with its sign, such as "+1.5" or "-2.0".
fn signed(value: f64) -> impl Display {
    fmt::from_fn(move |f| write!(f, "{}{:.1}", sign(value), value.abs()))
}

/// The sign of `value`, which is "+" for both zeros, because empty sums give `-0.0`.
const fn sign(value: f64) -> char {
    if value < 0.0 {
        '-'
    } else {
        '+'
    }
}

/// `word` with control characters escaped, and with the value of an environment assignment
/// hidden, because the value can be a secret.
fn shown_word(word: &str) -> impl Display {
    fmt::from_fn(move |f| match word.split_once('=') {
        Some((name, _)) => write!(f, "{}=…", name.escape_debug()),
        None => write!(f, "{}", word.escape_debug()),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use rstest::rstest;

    use super::*;
    use crate::command::client::wrapped::content::phrases::SLANG;
    use crate::command::client::wrapped::verdict::age::{average_year, terminal_age};

    const YEAR: i16 = 2026;

    /// A first word, and the number of times that it was run.
    struct Ran {
        word: &'static str,
        times: u64,
    }

    const fn ran(word: &'static str, times: u64) -> Ran {
        Ran { word, times }
    }

    fn counts(ran: &[Ran]) -> HashMap<String, u64> {
        ran.iter().map(|ran| (ran.word.to_owned(), ran.times)).collect()
    }

    /// The phrase from `SLANG` that is spelled `phrase`, used in `prompts` prompts.
    fn phrase(phrase: &str, prompts: u32) -> PhraseCount {
        PhraseCount {
            phrase: *SLANG.iter().find(|slang| slang.phrase == phrase).unwrap(),
            prompts,
        }
    }

    /// The slang of a user who wrote `all_prompts`, each with at most one of `phrases`.
    fn slang(phrases: Vec<PhraseCount>, all_prompts: u32) -> SlangTally {
        SlangTally {
            prompts: phrases.iter().map(|count| count.prompts).sum(),
            all_prompts,
            skew_years: phrases
                .iter()
                .map(|count| count.phrase.skew_years * f64::from(count.prompts))
                .sum(),
            phrases,
        }
    }

    /// The first line of `output` that contains every one of `parts`.
    fn line_with<'a>(output: &'a str, parts: &[&str]) -> Option<&'a str> {
        output.lines().find(|line| parts.iter().all(|part| line.contains(part)))
    }

    #[rstest]
    fn explain_age_shows_every_driver() {
        let tools = ToolUsage {
            user: counts(&[
                ran("cd", 3_000),
                ran("vim", 2_000),
                ran("git", 900),
                ran("frobnicate", 300),
                ran("RUST_LOG=debug", 50),
                ran("jj", 20),
            ]),
            agent: counts(&[ran("cargo", 4_000), ran("rg", 600)]),
            shells: counts(&[ran("bash", 9_000)]),
            threads: HashMap::new(),
        };
        let slang = slang(vec![phrase("kindly", 1), phrase("fr", 2)], 3_000);
        let age = terminal_age(&tools, Some(&slang), YEAR).unwrap().age;
        let heading = format!("Terminal age in {YEAR}: {age} (");

        let output = AgeExplanation::of(&tools, Some(&slang), YEAR).unwrap().to_string();

        let expected_lines: &[&[&str]] = &[
            &[&heading, "raw age", "jitter"],
            &["= 2026 - ", "- 0.3 - 4.0 = "],
            &["tools only"],
            &["without young habits"],
            &["without slang"],
            &["without agent-run commands"],
            &["without the shell"],
            &["jj", "20 uses", "pull 4.0"],
            &["total 4.0, at most 28"],
            &["Slang, in 3 of 3000 prompts"],
            &["fr", "2 prompts", "-15 each"],
            &["kindly", "1 prompt ", "+15 each"],
            &["skew -15.0 / sqrt(3000 + 1)", "= -0.3 raw years"],
            &["  bash ", "1989", "9000"],
            &["  vim ", "1991", "2000"],
            &["  cargo ", "2014", "4000"],
            &["3000  cd"],
            &["300  frobnicate"],
            &["50  RUST_LOG=…"],
        ];
        for parts in expected_lines {
            assert!(line_with(&output, parts).is_some(), "{parts:?} in:\n{output}");
        }
        assert!(!output.contains("debug"), "{output}");
        assert!(line_with(&output, &["  jj ", "2021"]).is_some(), "{output}");
    }

    /// Each tool moves the average year by as much as the average year changes when the tool is
    /// left out.
    #[rstest]
    fn mean_movers_match_leaving_each_tool_out() {
        let tools = ToolUsage {
            user: counts(&[ran("vim", 2_000), ran("git", 900), ran("cargo", 300), ran("jj", 20)]),
            agent: counts(&[ran("cargo", 4_000), ran("rg", 600)]),
            shells: counts(&[ran("bash", 9_000)]),
            threads: HashMap::new(),
        };
        let average = average_year(used_tools(&tools)).unwrap();

        let movers = mean_movers(&tools, average);

        assert_eq!(movers.len(), used_tools(&tools).count());
        for mover in &movers {
            let rest = used_tools(&tools).filter(|used| used.tool != mover.tool);
            let shift = average - average_year(rest).unwrap();
            assert!(
                (mover.years - shift).abs() < 1e-9,
                "{}: {} vs {shift}",
                mover.tool.tool,
                mover.years
            );
        }
    }

    /// The explanation shows when the user started shells by name, and marks those starts as not
    /// counted.
    #[rstest]
    fn explain_age_marks_shell_starts_as_not_counted() {
        let tools = ToolUsage {
            user: counts(&[ran("vim", 500), ran("zsh", 147), ran("nu", 39)]),
            agent: counts(&[ran("bash", 5)]),
            shells: counts(&[ran("bash", 5_000), ran("zsh", 81), ran("nu", 1)]),
            threads: HashMap::new(),
        };

        let output = AgeExplanation::of(&tools, None, YEAR).unwrap().to_string();

        let expected_lines: &[&[&str]] = &[
            &["  zsh ", "1990", "(147)", "(0)", "81"],
            &["  bash ", "1989", "(0)", "(5)", "5000"],
            &["  vim ", "1991", "500"],
            &["A shell counts only through the commands that ran in it"],
            &["Shells started by name: bash 5 by agents, zsh 147 typed, nu 39 typed"],
            &["  nu ", "1 uses", "pull 0.1"],
        ];
        for parts in expected_lines {
            assert!(line_with(&output, parts).is_some(), "{parts:?} in:\n{output}");
        }
    }

    /// The explanation shows the threads that the user started with each agent, and the age
    /// without them.
    #[rstest]
    fn explain_age_shows_agent_threads() {
        let tools = ToolUsage {
            user: counts(&[ran("vim", 500)]),
            agent: counts(&[ran("git", 300)]),
            shells: counts(&[ran("bash", 5_000)]),
            threads: HashMap::from([("claude", 200)]),
        };

        let output = AgeExplanation::of(&tools, None, YEAR).unwrap().to_string();

        let expected_lines: &[&[&str]] = &[
            &["tool", "typed", "agents", "shell", "threads", "weight", "moves"],
            &["  claude ", "2025", " 200 "],
            &["without agent threads"],
            &["Counted uses of known tools: 6000"],
        ];
        for parts in expected_lines {
            assert!(line_with(&output, parts).is_some(), "{parts:?} in:\n{output}");
        }
    }

    /// Below the minimum, the explanation says how many uses it counted.
    #[rstest]
    fn explain_age_needs_enough_uses() {
        let tools = ToolUsage {
            user: counts(&[ran("vim", 30), ran("nu", 100)]),
            agent: counts(&[ran("git", 10)]),
            ..ToolUsage::default()
        };

        let too_few = AgeExplanation::of(&tools, None, YEAR).err();

        assert_eq!(too_few, Some(TooFewUses { uses: 40 }));
    }

    /// Without the agents' commands, a user who only watched agents work has no known tools. The
    /// user's empty habits and slang read as zeros with plain signs.
    #[rstest]
    fn explain_age_without_agents_can_leave_no_known_tools() {
        let tools = ToolUsage {
            agent: counts(&[ran("cargo", 400)]),
            ..ToolUsage::default()
        };

        let output = AgeExplanation::of(&tools, None, YEAR).unwrap().to_string();

        let without_agents = line_with(&output, &["without agent-run commands"]).unwrap();
        assert!(without_agents.ends_with("no known tools"), "{output}");
        assert!(line_with(&output, &["Slang: Atuin didn't read any prompts."]).is_some());
        assert!(line_with(&output, &["Young habits"]).is_some());
        assert!(line_with(&output, &["+ 0.0 - 0.0 = "]).is_some(), "{output}");
    }
}
