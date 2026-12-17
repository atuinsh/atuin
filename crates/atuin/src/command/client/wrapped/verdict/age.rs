//! The terminal age that the vintage of the user's tools implies.

use std::collections::HashMap;

use xxhash_rust::xxh3::Xxh3;

pub use self::explain::AgeExplanation;
use crate::command::client::wrapped::content::same_age::{SAME_AGE, SameAge};
use crate::command::client::wrapped::content::tool_years::{
    TOOL_YEARS, ToolKind, ToolYear, YOUNG_TOOLS,
};
use crate::command::client::wrapped::facts::history::ToolUsage;
use crate::command::client::wrapped::facts::manners::SlangTally;

mod explain;

/// How much a tool's year counts toward the average year when the user ran the tool.
const USER_WEIGHT: f64 = 1.0;
/// How much a tool's year counts toward the average year when an agent ran the tool.
const AGENT_WEIGHT: f64 = 0.25;
/// How much a shell's year counts toward the average year when the user's commands ran in it.
const SHELL_WEIGHT: f64 = 3.0;
/// How much an agent's year counts toward the average year when the user started threads with
/// the agent.
///
/// A thread is the user's own use of the agent, but it weighs less than a typed command, so that
/// the many users who start threads keep the spread of ages that their other tools give.
const THREAD_WEIGHT: f64 = 0.75;
/// The fewest counted uses of known tools that give a terminal age.
const MIN_USES: u64 = 50;
/// The most years that young slang can take off the raw age.
const YOUNG_SLANG_LIMIT: f64 = 20.0;
/// The most years that old slang can add to the raw age.
const OLD_SLANG_LIMIT: f64 = 12.0;
/// The most years that the user's habits of young tools can take off the raw age.
const YOUTH_YEARS_LIMIT: f64 = 28.0;
/// The uses of a young tool in a year that make a habit of it, which takes off all of the tool's
/// years. Fewer uses take off a proportional share.
const HABIT_USES: f64 = 50.0;
/// The raw age that lands in the middle of the age curve.
const CENTER: f64 = 25.0;
/// How many raw years make up one unit along the age curve.
const SCALE: f64 = 7.0;
/// The terminal age in the middle of the age curve.
const MIDDLE_AGE: f64 = 54.0;
/// How far the age curve reaches above and below `MIDDLE_AGE`. The curve's lower limit is
/// `YOUNGEST`.
const AGE_REACH: f64 = 42.0;
const STEEPNESS: f64 = 0.9;
/// The most years that the jitter adds or removes.
const JITTER_YEARS: u8 = 3;
const YOUNGEST: u8 = 12;
const OLDEST: u8 = 97;
/// The most tools that one list of habits names.
const HABITS: usize = 3;

/// The user and their agents used known tools too few times for a terminal age.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{uses} counted uses of known tools, and the terminal age needs at least {MIN_USES}")]
pub struct TooFewUses {
    pub uses: u64,
}

/// How old the user's terminal activity makes them look.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalAge {
    pub age: u8,
    /// Something from computing history that is as old as `age`, phrased to read after "That's
    /// the same age as".
    pub same_age_as: &'static str,
    /// Up to 2 lists of the tools that explain `age`, in the order that they're shown. Each list
    /// names at least 1 tool, and no tool is in both lists.
    pub habits: Vec<Habits>,
    pub range: AgeRange,
}

/// A list of the user's oldest or youngest tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Habits {
    pub direction: HabitDirection,
    /// Up to 3 tools, starting with the oldest or the youngest one, as `direction` says.
    pub tools: Vec<ToolYear>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HabitDirection {
    Oldest,
    Youngest,
}

/// The age ranges that the viewer guesses from, from youngest to oldest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgeRange {
    Under25,
    From25To44,
    From45To64,
    Over65,
}

/// How close a guessed age range was to the actual one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuessResult {
    SpotOn,
    Almost,
    NotQuite,
}

impl AgeRange {
    pub const ALL: [Self; 4] = [Self::Under25, Self::From25To44, Self::From45To64, Self::Over65];

    #[must_use]
    pub const fn of(age: u8) -> Self {
        match age {
            ..25 => Self::Under25,
            25..45 => Self::From25To44,
            45..65 => Self::From45To64,
            65.. => Self::Over65,
        }
    }

    /// Judges `guess` against this range: a neighboring range is almost right.
    #[must_use]
    pub const fn judge(self, guess: Self) -> GuessResult {
        match (self as u8).abs_diff(guess as u8) {
            0 => GuessResult::SpotOn,
            1 => GuessResult::Almost,
            _ => GuessResult::NotQuite,
        }
    }
}

/// Estimates how old the user's tools make them look in `year`.
///
/// Returns `None` if the user, their agents and their threads used tools with a known release year
/// fewer than `MIN_USES` times.
#[must_use]
pub fn terminal_age(
    tools: &ToolUsage,
    slang: Option<&SlangTally>,
    year: i16,
) -> Option<TerminalAge> {
    enough_uses(tools).ok()?;
    let hash = usage_hash(tools);
    let age = Reckoning::of(used_tools(tools), slang, year, jitter(hash))?.age();

    Some(TerminalAge {
        age,
        same_age_as: same_age(year.saturating_sub(i16::from(age)), hash)?,
        habits: habits(tools, age),
        range: AgeRange::of(age),
    })
}

/// The parts that make up a terminal age.
#[derive(Debug, Clone, Copy)]
struct Reckoning {
    year: i16,
    /// The release year of the used tools, averaged by how much each one was used.
    average_year: f64,
    /// The years that the user's slang adds to the raw age.
    slang_years: f64,
    /// The years that the user's habits of young tools take off the raw age.
    youth_years: f64,
    jitter: f64,
}

impl Reckoning {
    /// Reckons the age in `year` of a user who used `tools` and wrote `slang`.
    ///
    /// Returns `None` if none of `tools` has any uses.
    fn of(
        tools: impl Iterator<Item = UsedTool> + Clone,
        slang: Option<&SlangTally>,
        year: i16,
        jitter: f64,
    ) -> Option<Self> {
        Some(Self {
            year,
            average_year: average_year(tools.clone())?,
            slang_years: slang.map_or(0.0, slang_years),
            youth_years: youth_years(tools),
            jitter,
        })
    }

    /// The age before the age curve.
    fn raw_age(&self) -> f64 {
        f64::from(self.year) - self.average_year + self.slang_years - self.youth_years
    }

    fn age(&self) -> u8 {
        curved_age(self.raw_age(), self.jitter)
    }
}

/// How many times each source used one tool, counting only the uses that say something about the
/// user.
#[derive(Clone, Copy)]
struct Uses {
    user: u64,
    agent: u64,
    shell: u64,
    /// The threads that the user started with the tool, which is an agent.
    thread: u64,
}

impl Uses {
    /// The uses of `tool` in `tools`.
    ///
    /// A shell counts only through the commands that ran in it, because starting a shell by name,
    /// such as to test it, doesn't make it a habit.
    fn of(tools: &ToolUsage, tool: ToolYear) -> Self {
        let count =
            |counts: &HashMap<String, u64>| counts.get(tool.tool).copied().unwrap_or_default();
        let shell = count(&tools.shells);
        match tool.kind {
            ToolKind::Program => Self {
                user: count(&tools.user),
                agent: count(&tools.agent),
                shell,
                thread: tools.threads.get(tool.tool).copied().unwrap_or_default(),
            },
            ToolKind::Shell => Self {
                user: 0,
                agent: 0,
                shell,
                thread: 0,
            },
        }
    }

    const fn any(&self) -> bool {
        self.by_user() || self.agent > 0
    }

    /// Whether the user used the tool: typed it, ran commands in it or started threads with it.
    const fn by_user(&self) -> bool {
        self.user > 0 || self.shell > 0 || self.thread > 0
    }

    /// The times that the user used the tool: typed it, ran commands in it or started threads
    /// with it.
    const fn by_user_count(&self) -> u64 {
        self.user.saturating_add(self.shell).saturating_add(self.thread)
    }

    /// The uses from every source.
    const fn total(&self) -> u64 {
        self.by_user_count().saturating_add(self.agent)
    }

    /// How much the tool's year counts toward the average year.
    fn weight(&self) -> f64 {
        #[allow(
            clippy::cast_precision_loss,
            reason = "the logarithm doesn't need every digit of the count"
        )]
        let damped = |count: u64| (count as f64).ln_1p();
        THREAD_WEIGHT.mul_add(
            damped(self.thread),
            SHELL_WEIGHT.mul_add(
                damped(self.shell),
                AGENT_WEIGHT.mul_add(damped(self.agent), USER_WEIGHT * damped(self.user)),
            ),
        )
    }
}

#[derive(Clone, Copy)]
struct UsedTool {
    tool: ToolYear,
    uses: Uses,
}

/// The counted uses of known tools in `tools`, or `TooFewUses` if there are fewer than
/// `MIN_USES`.
fn enough_uses(tools: &ToolUsage) -> Result<u64, TooFewUses> {
    let uses = used_tools(tools).map(|used| used.uses.total()).fold(0, u64::saturating_add);
    if uses >= MIN_USES {
        Ok(uses)
    } else {
        Err(TooFewUses { uses })
    }
}

/// The tools from `TOOL_YEARS` that were used, in the order of `TOOL_YEARS`.
fn used_tools(tools: &ToolUsage) -> impl DoubleEndedIterator<Item = UsedTool> + Clone {
    TOOL_YEARS.iter().filter_map(|&tool| {
        let uses = Uses::of(tools, tool);
        uses.any().then_some(UsedTool { tool, uses })
    })
}

/// A running weighted mean.
#[derive(Default)]
struct WeightedMean {
    sum: f64,
    weight: f64,
}

impl WeightedMean {
    fn add(self, value: f64, weight: f64) -> Self {
        Self {
            sum: weight.mul_add(value, self.sum),
            weight: self.weight + weight,
        }
    }

    fn mean(&self) -> Option<f64> {
        (self.weight > 0.0).then(|| self.sum / self.weight)
    }
}

/// The release year of the used tools, averaged by how much each one was used.
fn average_year(tools: impl IntoIterator<Item = UsedTool>) -> Option<f64> {
    tools
        .into_iter()
        .fold(WeightedMean::default(), |mean, used| {
            mean.add(f64::from(used.tool.year), used.uses.weight())
        })
        .mean()
}

/// The years that the user's slang adds to the raw age.
///
/// The skew is spread over all of the user's prompts, so that slang in a few prompts among
/// thousands barely counts, and slang in many of them reaches the limits.
fn slang_years(slang: &SlangTally) -> f64 {
    if !slang.skew_years.is_finite() {
        return 0.0;
    }
    let prompts = slang.all_prompts.max(slang.prompts);
    let years = slang.skew_years / (f64::from(prompts) + 1.0).sqrt();
    years.clamp(-YOUNG_SLANG_LIMIT, OLD_SLANG_LIMIT)
}

/// A young tool that the user used, and the years that it takes off the raw age.
struct Pull {
    tool: ToolYear,
    /// The times that the user typed the tool, ran commands in it or started threads with it.
    uses: u64,
    years: f64,
}

/// The young tools among `tools` that the user used, in the order of `tools`.
fn pulls(tools: impl IntoIterator<Item = UsedTool>) -> impl Iterator<Item = Pull> {
    tools.into_iter().filter_map(|used| {
        let young = YOUNG_TOOLS.iter().find(|young| young.tool == used.tool.tool)?;
        let uses = used.uses.by_user_count();
        let years = young.years * habit_strength(uses);
        (years > 0.0).then_some(Pull {
            tool: used.tool,
            uses,
            years,
        })
    })
}

/// The years that the user's habits of young tools take off the raw age.
///
/// Each young tool takes off years of its own, so that a single strong habit makes the user young,
/// however old their other tools are.
fn youth_years(tools: impl IntoIterator<Item = UsedTool>) -> f64 {
    pulls(tools).map(|pull| pull.years).sum::<f64>().min(YOUTH_YEARS_LIMIT)
}

/// How much of a habit `uses` make, from 0 for no uses to 1 for `HABIT_USES` uses or more.
///
/// The strength grows in proportion to the uses, so that a tool that the user only tried pulls
/// little.
fn habit_strength(uses: u64) -> f64 {
    #[allow(clippy::cast_precision_loss, reason = "counts beyond 2^52 are a full habit either way")]
    let uses = uses as f64;
    (uses / HABIT_USES).min(1.0)
}

/// A hash of the used tools and their counts.
///
/// A tool's thread count joins the hash only when the user started threads with the tool, so that
/// users without threads keep the jitter that their commands alone give.
fn usage_hash(tools: &ToolUsage) -> u64 {
    let mut hasher = Xxh3::new();
    for UsedTool { tool, uses } in used_tools(tools) {
        hasher.update(tool.tool.as_bytes());
        hasher.update(&[0]);
        for count in [uses.user, uses.agent, uses.shell] {
            hasher.update(&count.to_le_bytes());
        }
        if uses.thread > 0 {
            hasher.update(&uses.thread.to_le_bytes());
        }
    }
    hasher.digest()
}

/// A whole number of years from `-JITTER_YEARS` to `JITTER_YEARS`, chosen by `hash`.
fn jitter(hash: u64) -> f64 {
    let choices = 2 * u64::from(JITTER_YEARS) + 1;
    let choice = u8::try_from(hash % choices).unwrap_or(JITTER_YEARS);
    f64::from(choice) - f64::from(JITTER_YEARS)
}

/// Bends `raw_age` onto a curve that spreads typical ages widely and flattens toward the extremes.
fn curve(raw_age: f64) -> f64 {
    let position = (raw_age - CENTER) / SCALE;
    AGE_REACH.mul_add((STEEPNESS * position).tanh(), MIDDLE_AGE)
}

/// The age on the curve at `raw_age`, moved by `jitter` and rounded.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the age is clamped to YOUNGEST..=OLDEST"
)]
fn curved_age(raw_age: f64, jitter: f64) -> u8 {
    (curve(raw_age) + jitter).round().clamp(f64::from(YOUNGEST), f64::from(OLDEST)) as u8
}

/// The lists of habits that explain `age`, in the order that they're shown.
///
/// A list that comes second leaves out the tools that the first list names. A list without any
/// tools is left out. The habits are the tools that the user typed, ran commands in or started
/// threads with, so there aren't any lists if agents ran every known tool.
fn habits(tools: &ToolUsage, age: u8) -> Vec<Habits> {
    let mut lists: Vec<Habits> = Vec::with_capacity(2);
    for &direction in habit_directions(age) {
        let list = match direction {
            HabitDirection::Oldest => unshown(user_tools(tools), &lists),
            HabitDirection::Youngest => unshown(youngest_tools(tools), &lists),
        };
        if !list.is_empty() {
            lists.push(Habits {
                direction,
                tools: list,
            });
        }
    }
    lists
}

/// The first `HABITS` of `candidates` that none of `lists` names.
fn unshown(candidates: impl IntoIterator<Item = ToolYear>, lists: &[Habits]) -> Vec<ToolYear> {
    let shown = |tool: &ToolYear| lists.iter().any(|list| list.tools.contains(tool));
    candidates.into_iter().filter(|tool| !shown(tool)).take(HABITS).collect()
}

/// The directions of the lists of habits for `age`, in the order that they're shown.
///
/// A middle-aged user sees both lists, led by the list that is nearer to the user's age.
const fn habit_directions(age: u8) -> &'static [HabitDirection] {
    match age {
        ..30 => &[HabitDirection::Youngest],
        30..40 => &[HabitDirection::Youngest, HabitDirection::Oldest],
        40..50 => &[HabitDirection::Oldest, HabitDirection::Youngest],
        50.. => &[HabitDirection::Oldest],
    }
}

/// The tools that the user used, oldest first.
fn user_tools(tools: &ToolUsage) -> impl DoubleEndedIterator<Item = ToolYear> {
    // `TOOL_YEARS` is ordered by year.
    used_tools(tools).filter(|used| used.uses.by_user()).map(|used| used.tool)
}

/// The tools that the user used, starting with the young tools that pulled the age the furthest
/// and going on with the newest tools.
fn youngest_tools(tools: &ToolUsage) -> Vec<ToolYear> {
    let mut pulls: Vec<Pull> = pulls(used_tools(tools)).collect();
    pulls.sort_by(|a, b| b.years.total_cmp(&a.years));
    let pulled = pulls.iter().map(|pull| pull.tool);
    let newest = user_tools(tools).rev().filter(|tool| pulls.iter().all(|pull| pull.tool != *tool));
    pulled.chain(newest).collect()
}

/// The thing from `SAME_AGE` whose year is nearest to `year`, with `pick` choosing among ties.
fn same_age(year: i16, pick: u64) -> Option<&'static str> {
    let distance = |entry: &SameAge| entry.year.abs_diff(year);
    let nearest = SAME_AGE.iter().map(distance).min()?;
    let closest = || SAME_AGE.iter().filter(move |&entry| distance(entry) == nearest);
    let index = pick % u64::try_from(closest().count()).ok()?;
    closest().nth(usize::try_from(index).ok()?).map(|entry| entry.thing)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::ops::RangeInclusive;

    use proptest::prelude::*;
    use rand::SeedableRng as _;
    use rand::rngs::StdRng;
    use rstest::rstest;

    use super::*;
    use crate::command::client::wrapped::content::phrases::SLANG;
    use crate::command::client::wrapped::content::same_age::SAME_AGE;
    use crate::command::client::wrapped::content::tool_years::TOOL_YEARS;

    const YEAR: i16 = 2026;
    /// How many times the user ran each tool in the hand-written profiles.
    const USES: u64 = 50;
    /// How many commands the user ran in their shell in the hand-written profiles.
    const COMMANDS: u64 = 1_000;

    /// The usage of a user who ran each of `tools` in `shell`.
    fn usage(tools: &[&str], shell: &str) -> ToolUsage {
        ToolUsage {
            user: tools.iter().map(|&tool| (tool.to_owned(), USES)).collect(),
            agent: HashMap::new(),
            shells: HashMap::from([(shell.to_owned(), COMMANDS)]),
            threads: HashMap::new(),
        }
    }

    /// `usage` in which agents also ran each of `agent_tools`.
    fn with_agents(mut usage: ToolUsage, agent_tools: &[&str]) -> ToolUsage {
        usage.agent = agent_tools.iter().map(|&tool| (tool.to_owned(), USES)).collect();
        usage
    }

    /// The slang of a user whose only prompt has phrases that add `skew_years` in total.
    const fn one_prompt(skew_years: f64) -> SlangTally {
        SlangTally {
            prompts: 1,
            all_prompts: 1,
            skew_years,
            phrases: Vec::new(),
        }
    }

    /// The names of the tools in every list of `habits`.
    fn names(habits: &[Habits]) -> impl Iterator<Item = &'static str> {
        habits.iter().flat_map(|list| list.tools.iter().map(|tool| tool.tool))
    }

    /// A list of habits by the names of its tools.
    #[derive(Debug, PartialEq, Eq)]
    struct Listed {
        direction: HabitDirection,
        tools: Vec<&'static str>,
    }

    fn listed(direction: HabitDirection, tools: &[&'static str]) -> Listed {
        Listed {
            direction,
            tools: tools.to_vec(),
        }
    }

    fn lists(habits: &[Habits]) -> Vec<Listed> {
        let list = |list: &Habits| Listed {
            direction: list.direction,
            tools: list.tools.iter().map(|tool| tool.tool).collect(),
        };
        habits.iter().map(list).collect()
    }

    #[rstest]
    fn ancient_tools_are_old() {
        // "kindly regards" matches "kindly", which adds 15 years.
        let slang = one_prompt(15.0);
        let tools = usage(&["ed", "awk", "sed", "make"], "tcsh");

        let age = terminal_age(&tools, Some(&slang), YEAR).expect("the tools are known");

        assert!(age.age >= 80, "{age:?}");
    }

    #[rstest]
    fn new_tools_are_young() {
        // "skibidi rizz no cap" matches "skibidi", "rizz" and "no cap", which remove 75 years.
        let slang = one_prompt(-75.0);
        let tools = usage(&["uv", "bun", "jj", "claude"], "nu");

        let age = terminal_age(&tools, Some(&slang), YEAR).expect("the tools are known");

        assert!(age.age <= 20, "{age:?}");
    }

    #[rstest]
    fn age_is_deterministic() {
        let tools = ["git", "vim", "cargo", "rg", "docker", "jq", "make", "ssh"];
        let mut reversed = tools;
        reversed.reverse();
        let slang = one_prompt(-12.0);

        let first = terminal_age(&usage(&tools, "zsh"), Some(&slang), YEAR);

        assert!(first.is_some());
        assert_eq!(first, terminal_age(&usage(&tools, "zsh"), Some(&slang), YEAR));
        assert_eq!(first, terminal_age(&usage(&reversed, "zsh"), Some(&slang), YEAR));
    }

    #[rstest]
    #[case::nothing(ToolUsage::default())]
    #[case::universal_tools(usage(&["ls", "cd", "cat", "sudo"], "a-shell-from-the-future"))]
    #[case::unused_tools(ToolUsage {
        user: HashMap::from([("git".to_owned(), 0)]),
        agent: HashMap::from([("awk".to_owned(), 0)]),
        shells: HashMap::from([("zsh".to_owned(), 0)]),
        threads: HashMap::new(),
    })]
    fn unknown_tools_give_no_age(#[case] tools: ToolUsage) {
        assert_eq!(terminal_age(&tools, None, YEAR), None);
    }

    #[rstest]
    #[case::old(
        usage(&["git", "make", "sed", "awk", "ed"], "tcsh"),
        vec![listed(HabitDirection::Oldest, &["ed", "sed", "make"])]
    )]
    #[case::young(
        usage(&["ruff", "claude", "bun", "uv"], "nu"),
        vec![listed(HabitDirection::Youngest, &["bun", "nu", "claude"])]
    )]
    #[case::young_without_young_tools(
        usage(&["ruff", "claude", "gh", "zoxide"], "fish"),
        vec![listed(HabitDirection::Youngest, &["claude", "ruff", "zoxide"])]
    )]
    #[case::few_tools(
        usage(&["claude"], "nu"),
        vec![listed(HabitDirection::Youngest, &["nu", "claude"])]
    )]
    #[case::agent_tools_are_left_out(
        with_agents(usage(&["git", "vim", "make"], "bash"), &["ed", "awk"]),
        vec![listed(HabitDirection::Oldest, &["make", "bash", "vim"])]
    )]
    #[case::middle_aged_young_first(
        usage(&["git", "ssh", "curl", "docker", "rg"], "fish"),
        vec![
            listed(HabitDirection::Youngest, &["rg", "docker", "git"]),
            listed(HabitDirection::Oldest, &["ssh", "curl", "fish"]),
        ]
    )]
    #[case::middle_aged_old_first(
        usage(&["git", "ssh", "curl", "vim", "docker"], "fish"),
        vec![
            listed(HabitDirection::Oldest, &["vim", "ssh", "curl"]),
            listed(HabitDirection::Youngest, &["docker", "git", "fish"]),
        ]
    )]
    #[case::second_list_leaves_out_the_first(
        usage(&["vim", "docker", "kubectl"], "fish"),
        vec![
            listed(HabitDirection::Youngest, &["kubectl", "docker", "fish"]),
            listed(HabitDirection::Oldest, &["vim"]),
        ]
    )]
    #[case::second_list_without_tools(
        usage(&["docker"], "fish"),
        vec![listed(HabitDirection::Youngest, &["docker", "fish"])]
    )]
    #[case::only_agents(with_agents(ToolUsage::default(), &["ed", "awk", "sed", "git"]), vec![])]
    fn habits_follow_age(#[case] tools: ToolUsage, #[case] expected: Vec<Listed>) {
        let age = terminal_age(&tools, None, YEAR).expect("the tools are known");

        assert_eq!(lists(&age.habits), expected, "{age:?}");
    }

    #[rstest]
    #[case::young(12, &[HabitDirection::Youngest])]
    #[case::youngest_of_the_young(29, &[HabitDirection::Youngest])]
    #[case::youngest_both(30, &[HabitDirection::Youngest, HabitDirection::Oldest])]
    #[case::oldest_young_first(39, &[HabitDirection::Youngest, HabitDirection::Oldest])]
    #[case::youngest_old_first(40, &[HabitDirection::Oldest, HabitDirection::Youngest])]
    #[case::oldest_both(49, &[HabitDirection::Oldest, HabitDirection::Youngest])]
    #[case::youngest_of_the_old(50, &[HabitDirection::Oldest])]
    #[case::old(97, &[HabitDirection::Oldest])]
    fn habit_directions_cases(#[case] age: u8, #[case] expected: &[HabitDirection]) {
        assert_eq!(habit_directions(age), expected);
    }

    /// The usage of a user whose tools make them look between 25 and 64.
    fn middle_aged() -> ToolUsage {
        usage(&["git", "ssh", "curl", "vim", "docker"], "fish")
    }

    /// The usage of a user whose tools make them look 65 or older.
    fn old() -> ToolUsage {
        usage(&["git", "ssh", "curl", "vim", "make"], "zsh")
    }

    /// `tools` in which the user also ran `tool` `uses` times.
    fn also_ran(mut tools: ToolUsage, tool: &str, uses: u64) -> ToolUsage {
        tools.user.insert(tool.to_owned(), uses);
        tools
    }

    /// `tools` in which the user made a habit of `tool` with `uses` uses. A program's uses are
    /// commands, and a shell's uses are the commands that ran in it.
    fn with_habit(mut tools: ToolUsage, tool: &str, uses: u64) -> ToolUsage {
        let shell =
            TOOL_YEARS.iter().any(|entry| entry.tool == tool && entry.kind == ToolKind::Shell);
        let counts = if shell {
            &mut tools.shells
        } else {
            &mut tools.user
        };
        counts.insert(tool.to_owned(), uses);
        tools
    }

    fn age_of(tools: &ToolUsage, slang: Option<&SlangTally>) -> u8 {
        terminal_age(tools, slang, YEAR).expect("the tools are known").age
    }

    #[rstest]
    fn middle_aged_and_old_users_look_their_age() {
        let middle = age_of(&middle_aged(), None);
        let old = age_of(&old(), None);

        assert!((25..65).contains(&middle), "{middle}");
        assert!(old >= 65, "{old}");
    }

    #[rstest]
    fn a_young_habit_makes_you_young() {
        for young in YOUNG_TOOLS {
            let age = age_of(&with_habit(middle_aged(), young.tool, USES), None);

            assert!(age < 25, "{}: {age}", young.tool);
        }
    }

    #[rstest]
    fn a_young_habit_takes_decades_off_an_old_user() {
        let before = age_of(&old(), None);
        for young in YOUNG_TOOLS {
            let after = age_of(&with_habit(old(), young.tool, USES), None);

            assert!(after + 20 <= before, "{}: {before} before, {after} after", young.tool);
        }
    }

    /// Mainstream modern tools make the user younger through their release years.
    #[rstest]
    fn a_mainstream_modern_habit_makes_you_younger(#[values("uv", "pnpm")] tool: &str) {
        let before = age_of(&middle_aged(), None);
        let after = age_of(&also_ran(middle_aged(), tool, USES), None);

        assert!(after + 10 <= before, "{tool}: {before} before, {after} after");
    }

    #[rstest]
    fn nu_makes_you_young() {
        let mut tools = middle_aged();
        tools.shells = HashMap::from([("nu".to_owned(), COMMANDS)]);

        let age = age_of(&tools, None);

        assert!(age < 25, "{age}");
    }

    #[rstest]
    fn a_quick_try_pulls_less_than_a_habit() {
        let tried = age_of(&also_ran(middle_aged(), "jj", 1), None);
        let habit = age_of(&also_ran(middle_aged(), "jj", USES), None);

        assert!(habit + 6 < tried, "{tried} after a try, {habit} with the habit");
    }

    /// The agents' commands say how the agents work, so they don't make the user young.
    #[rstest]
    fn the_agents_habits_leave_the_user_their_age() {
        let tools = with_agents(middle_aged(), &["jj", "zellij", "bun", "mise"]);

        let age = age_of(&tools, None);

        assert!(age >= 25, "{age}");
    }

    /// Gen Alpha slang makes even an old user young.
    #[rstest]
    fn young_slang_makes_an_old_user_young() {
        // "skibidi" removes 30 years.
        let slang = one_prompt(-30.0);

        let age = age_of(&old(), Some(&slang));

        assert!(age < 25, "{age}");
    }

    /// A young tool that the user tried once pulls less than a habit of a weaker young tool, so it
    /// comes after it.
    #[rstest]
    fn habits_order_young_tools_by_pull() {
        let tools = also_ran(usage(&["claude", "deno"], "fish"), "jj", 1);

        let age = terminal_age(&tools, None, YEAR).expect("the tools are known");

        assert_eq!(lists(&age.habits), [listed(HabitDirection::Youngest, &[
            "deno", "jj", "claude"
        ])]);
    }

    #[rstest]
    #[case::unused(0, 0.0)]
    #[case::tried(5, 0.1)]
    #[case::half_a_habit(25, 0.5)]
    #[case::habit(50, 1.0)]
    #[case::beyond_a_habit(500, 1.0)]
    fn habit_strength_is_linear(#[case] uses: u64, #[case] expected: f64) {
        let strength = habit_strength(uses);

        assert!((strength - expected).abs() < 1e-9, "{uses} uses: {strength}");
    }

    /// The slang of a user who wrote `all_prompts`, of which `prompts` had slang that added
    /// `skew_each` years.
    fn slang_among(prompts: u32, all_prompts: u32, skew_each: f64) -> SlangTally {
        SlangTally {
            prompts,
            all_prompts,
            skew_years: skew_each * f64::from(prompts),
            ..SlangTally::default()
        }
    }

    /// One slang prompt among thousands says little about the user, whichever phrase it has.
    #[rstest]
    fn stray_slang_barely_moves_the_age() {
        for phrase in SLANG {
            let years = slang_years(&slang_among(1, 3_000, phrase.skew_years));

            assert!(years.abs() <= 2.0, "{}: {years}", phrase.phrase);
        }
    }

    /// Slang in 5% of a heavy agent user's prompts takes off or adds the most that slang can.
    #[rstest]
    #[case::young_in_1_000(50, 1_000, -13.0, -YOUNG_SLANG_LIMIT)]
    #[case::young_in_3_000(150, 3_000, -13.0, -YOUNG_SLANG_LIMIT)]
    #[case::old_in_1_000(50, 1_000, 15.0, OLD_SLANG_LIMIT)]
    #[case::old_in_3_000(150, 3_000, 15.0, OLD_SLANG_LIMIT)]
    fn common_slang_still_reaches_the_limit(
        #[case] prompts: u32,
        #[case] all_prompts: u32,
        #[case] skew_each: f64,
        #[case] expected: f64,
    ) {
        let years = slang_years(&slang_among(prompts, all_prompts, skew_each));

        assert!((years - expected).abs() < 1e-9, "{years}");
    }

    /// The docs of `YoungTool::years` and `SlangPhrase::skew_years` say that the curve multiplies
    /// raw years by up to 5.4.
    #[rstest]
    fn curve_slope_matches_the_docs() {
        let slope = AGE_REACH * STEEPNESS / SCALE;

        assert!((slope - 5.4).abs() < 0.05, "{slope}");
    }

    /// A tool and how many times it was used in a year.
    #[derive(Debug, Clone, Copy)]
    struct Count {
        tool: &'static str,
        uses: u64,
    }

    const fn count(tool: &'static str, uses: u64) -> Count {
        Count { tool, uses }
    }

    /// A person with the year's counts of the tools that matter.
    #[derive(Default)]
    struct Persona<'a> {
        typed: &'a [Count],
        agents: &'a [Count],
        /// The commands that ran in each shell.
        shells: &'a [Count],
        /// The agent threads that the persona started, by the agent's tool.
        threads: &'a [Count],
    }

    impl Persona<'_> {
        /// The usage of the persona, who also typed `also_typed`.
        fn tools(&self, also_typed: Option<Count>) -> ToolUsage {
            let counts = |counts: &[Count]| {
                counts.iter().map(|count| (count.tool.to_owned(), count.uses)).collect()
            };
            let mut tools = ToolUsage {
                user: counts(self.typed),
                agent: counts(self.agents),
                shells: counts(self.shells),
                threads: self.threads.iter().map(|count| (count.tool, count.uses)).collect(),
            };
            if let Some(also) = also_typed {
                tools.user.insert(also.tool.to_owned(), also.uses);
            }
            tools
        }
    }

    /// A Unix user of decades, with C, make and mail in mutt, who doesn't use agents.
    const OLD_SCHOOL: Persona = Persona {
        typed: &[
            count("vim", 2_000),
            count("make", 1_200),
            count("grep", 700),
            count("ssh", 600),
            count("git", 500),
            count("less", 350),
            count("rsync", 180),
            count("tar", 140),
            count("sed", 120),
            count("awk", 100),
            count("gcc", 80),
            count("gdb", 70),
            count("curl", 60),
            count("perl", 50),
            count("systemctl", 40),
            count("python3", 40),
        ],
        agents: &[],
        shells: &[count("bash", 9_000)],
        threads: &[],
    };

    /// A Rust developer of a terminal tool who lives in Bash and Vim, and whose agents run many
    /// commands.
    const BASH_VIM_RUST: Persona = Persona {
        typed: &[
            count("git", 4_000),
            count("cargo", 3_000),
            count("vim", 2_500),
            count("atuin", 1_500),
            count("gh", 500),
            count("claude", 350),
            count("ssh", 300),
            count("grep", 300),
            count("rg", 150),
            count("docker", 150),
            count("sqlite3", 120),
            count("curl", 120),
            count("tmux", 80),
            count("less", 80),
            count("jq", 60),
            count("python3", 50),
            count("sed", 30),
            count("make", 30),
            count("codex", 30),
            count("tar", 20),
            count("hyperfine", 20),
            count("htop", 15),
            count("awk", 15),
            count("top", 10),
            count("ping", 10),
        ],
        agents: &[
            count("cargo", 12_000),
            count("git", 8_000),
            count("grep", 2_500),
            count("sed", 1_500),
            count("rg", 1_500),
            count("atuin", 800),
        ],
        shells: &[count("bash", 12_000)],
        threads: &[],
    };

    /// A fan of the newest command-line tools, who works in fish.
    const MODERN_CLI: Persona = Persona {
        typed: &[
            count("jj", 3_000),
            count("hx", 1_500),
            count("cargo", 1_000),
            count("rg", 800),
            count("fd", 400),
            count("claude", 400),
            count("bat", 400),
            count("uv", 300),
            count("just", 300),
            count("git", 300),
            count("gh", 300),
            count("bun", 300),
            count("mise", 200),
            count("eza", 200),
            count("zellij", 100),
        ],
        agents: &[],
        shells: &[count("fish", 10_000)],
        threads: &[],
    };

    /// A user who works only through Claude Code threads, whose agents run every command.
    const AGENT_ONLY: Persona = Persona {
        typed: &[],
        agents: &[
            count("git", 900),
            count("rg", 600),
            count("cargo", 500),
            count("sed", 300),
            count("grep", 250),
            count("npm", 250),
            count("uv", 200),
        ],
        shells: &[],
        threads: &[count("claude", 200)],
    };

    /// A Bash user who works on Atuin, and who starts other shells by name to test Atuin's
    /// integrations with them.
    const SHELL_TESTER: Persona = Persona {
        typed: &[
            count("cargo", 4_407),
            count("rg", 1_706),
            count("atuin", 1_590),
            count("man", 410),
            count("zsh", 147),
            count("fish", 92),
            count("claude", 42),
            count("nu", 39),
            count("bun", 5),
        ],
        agents: &[count("grep", 2_500), count("sed", 1_500)],
        shells: &[count("bash", 51_161), count("zsh", 81), count("fish", 47), count("nu", 1)],
        threads: &[],
    };

    /// The ranges leave at least `JITTER_YEARS` between each persona's age and the range's ends,
    /// so that the jitter can't move an age out of its range.
    #[rstest]
    #[case::old_school(&OLD_SCHOOL, None, None, 70..=OLDEST)]
    #[case::no_young_signals(&BASH_VIM_RUST, None, None, 45..=70)]
    #[case::one_slang_prompt(&BASH_VIM_RUST, None, Some(slang_among(1, 3_000, -15.0)), 45..=70)]
    #[case::tried_jj(&BASH_VIM_RUST, Some(count("jj", 5)), None, 40..=70)]
    #[case::jj_habit(&BASH_VIM_RUST, Some(count("jj", 200)), None, YOUNGEST..=30)]
    #[case::modern_cli(&MODERN_CLI, None, None, YOUNGEST..=25)]
    #[case::shell_tester(&SHELL_TESTER, None, None, 45..=75)]
    #[case::agent_only(&AGENT_ONLY, None, None, YOUNGEST..=25)]
    fn realistic_personas_land_in_their_ranges(
        #[case] persona: &Persona,
        #[case] also_typed: Option<Count>,
        #[case] slang: Option<SlangTally>,
        #[case] range: RangeInclusive<u8>,
    ) {
        let age = age_of(&persona.tools(also_typed), slang.as_ref());

        assert!(range.contains(&age), "{age} is outside {range:?}");
    }

    /// Slang in 1 of 3,000 prompts, tallied from the prompts as the film tallies them, moves the
    /// raw age by 2 years at most.
    ///
    /// `TerminalAge` holds only the curved age, so the test measures the raw age of the reckoning
    /// that `terminal_age` makes from the same tools and tally.
    #[cfg(feature = "ai")]
    #[rstest]
    fn stray_slang_in_tallied_prompts_barely_moves_the_age() {
        use atuin_client::ai_session::UserPrompt;
        use atuin_common::secrets::Redactor;
        use jiff::Timestamp;

        use crate::command::client::wrapped::facts::manners::tally_prompts;

        fn reckoning(tools: &ToolUsage, slang: Option<&SlangTally>) -> Reckoning {
            Reckoning::of(used_tools(tools), slang, YEAR, jitter(usage_hash(tools)))
                .expect("the persona used tools")
        }

        let texts = std::iter::once("ngl this is clean".to_owned())
            .chain((1..3_000).map(|index| format!("rename the variable {index}")));
        let prompts: Vec<UserPrompt> = (1_000..)
            .zip(texts)
            .map(|(second, text)| UserPrompt {
                timestamp: Timestamp::from_second(second).unwrap(),
                text,
                initial: true,
            })
            .collect();
        let slang = tally_prompts(&prompts, &Redactor::default()).slang;
        let tools = BASH_VIM_RUST.tools(None);
        let with_slang = reckoning(&tools, Some(&slang));

        assert_eq!(slang.prompts, 1);
        let age = terminal_age(&tools, Some(&slang), YEAR).map(|age| age.age);
        assert_eq!(age, Some(with_slang.age()));
        let moved = with_slang.raw_age() - reckoning(&tools, None).raw_age();
        assert!(moved.abs() <= 2.0, "the slang moved the raw age by {moved} years");
    }

    /// The age needs `MIN_USES` counted uses of known tools, which can come from any source.
    #[rstest]
    #[case::typed_below(
        Persona { typed: &[count("vim", 49)], ..Persona::default() },
        Err(TooFewUses { uses: 49 })
    )]
    #[case::typed(Persona { typed: &[count("vim", 50)], ..Persona::default() }, Ok(50))]
    #[case::agents(Persona { agents: &[count("git", 50)], ..Persona::default() }, Ok(50))]
    #[case::threads(Persona { threads: &[count("claude", 50)], ..Persona::default() }, Ok(50))]
    #[case::shell(Persona { shells: &[count("zsh", 50)], ..Persona::default() }, Ok(50))]
    #[case::mixed(
        Persona {
            typed: &[count("vim", 20)],
            agents: &[count("git", 20)],
            threads: &[count("claude", 10)],
            ..Persona::default()
        },
        Ok(50)
    )]
    #[case::shell_starts_dont_count(
        Persona { typed: &[count("vim", 49), count("nu", 100)], ..Persona::default() },
        Err(TooFewUses { uses: 49 })
    )]
    #[case::unknown_words_dont_count(
        Persona { typed: &[count("vim", 49), count("frobnicate", 900)], ..Persona::default() },
        Err(TooFewUses { uses: 49 })
    )]
    fn enough_uses_give_an_age(
        #[case] persona: Persona,
        #[case] expected: Result<u64, TooFewUses>,
    ) {
        let tools = persona.tools(None);

        assert_eq!(enough_uses(&tools), expected);
        assert_eq!(terminal_age(&tools, None, YEAR).is_some(), expected.is_ok());
    }

    /// Each agent thread is a use of the agent that ran it, and weighs as `THREAD_WEIGHT` says.
    #[rstest]
    fn threads_weigh_toward_their_agents_year(#[values(1_u32, 200, 5_000)] threads: u32) {
        let tools = Persona {
            typed: &[count("vim", 100)],
            threads: &[count("claude", u64::from(threads))],
            ..Persona::default()
        }
        .tools(None);

        let claude = used_tools(&tools)
            .find(|used| used.tool.tool == "claude")
            .expect("a thread is a use of its agent");

        let expected = THREAD_WEIGHT * f64::from(threads).ln_1p();
        assert!((claude.uses.weight() - expected).abs() < 1e-9, "{}", claude.uses.weight());
    }

    /// The habits name only the user's own tools, so a user whose agents ran every command has no
    /// habits.
    #[rstest]
    fn agent_run_tools_are_never_habits() {
        let tools = Persona {
            agents: &[count("git", 900), count("sed", 300)],
            ..Persona::default()
        }
        .tools(None);

        let age = terminal_age(&tools, None, YEAR).expect("the agents' uses give an age");

        assert!(age.habits.is_empty(), "{:?}", age.habits);
    }

    /// An agent that the user started threads with is one of the user's habits.
    #[rstest]
    fn thread_agents_are_habits() {
        let tools = Persona {
            agents: &[count("git", 900), count("sed", 300)],
            threads: &[count("claude", 200)],
            ..Persona::default()
        }
        .tools(None);

        let age = terminal_age(&tools, None, YEAR).expect("the uses give an age");

        itertools::assert_equal(names(&age.habits), ["claude"]);
    }

    /// A shell's young pull comes only from the commands that ran in it.
    #[rstest]
    #[case::launched(50, 0, 0.0)]
    #[case::lived_in(0, 50, 6.0)]
    #[case::launched_and_lived_in(50, 25, 3.0)]
    fn launching_a_shell_is_not_a_habit(
        #[case] launches: u64,
        #[case] commands: u64,
        #[case] expected: f64,
    ) {
        let tools = ToolUsage {
            user: HashMap::from([("nu".to_owned(), launches)]),
            agent: HashMap::new(),
            shells: HashMap::from([("nu".to_owned(), commands)]),
            threads: HashMap::new(),
        };

        let years = youth_years(used_tools(&tools));

        assert!((years - expected).abs() < 1e-9, "{years}");
    }

    /// A shell weighs as much as the commands that ran in it, however often it was started.
    #[rstest]
    fn shell_weight_ignores_launches(
        #[values(0, 1, 300)] launches: u64,
        #[values(0, 200)] agent_launches: u64,
    ) {
        let tools = ToolUsage {
            user: HashMap::from([("vim".to_owned(), 100), ("bash".to_owned(), launches)]),
            agent: HashMap::from([("bash".to_owned(), agent_launches)]),
            shells: HashMap::from([("bash".to_owned(), 1_000)]),
            threads: HashMap::new(),
        };

        let bash = used_tools(&tools).find(|used| used.tool.tool == "bash").unwrap();

        let expected = SHELL_WEIGHT * 1_000_f64.ln_1p();
        assert!((bash.uses.weight() - expected).abs() < 1e-9, "{}", bash.uses.weight());
    }

    /// A shell that the user only started by name is neither a used tool nor a habit.
    #[rstest]
    fn launched_shells_are_not_habits() {
        let tools = ToolUsage {
            user: HashMap::from([("hx".to_owned(), 300), ("nu".to_owned(), 300)]),
            agent: HashMap::new(),
            shells: HashMap::from([("bash".to_owned(), 1_000)]),
            threads: HashMap::new(),
        };

        let age = terminal_age(&tools, None, YEAR).unwrap();

        assert!(used_tools(&tools).all(|used| used.tool.tool != "nu"));
        assert!(names(&age.habits).all(|tool| tool != "nu"), "{:?}", age.habits);
    }

    #[rstest]
    fn non_finite_slang_is_ignored(
        #[values(f64::NAN, f64::INFINITY, f64::NEG_INFINITY)] skew_years: f64,
    ) {
        let tools = usage(&["git", "vim", "cargo"], "zsh");
        let slang = SlangTally {
            prompts: 3,
            all_prompts: 3,
            skew_years,
            ..SlangTally::default()
        };

        assert_eq!(terminal_age(&tools, Some(&slang), YEAR), terminal_age(&tools, None, YEAR));
    }

    #[rstest]
    #[case::youngest(12, AgeRange::Under25)]
    #[case::under_25(24, AgeRange::Under25)]
    #[case::at_25(25, AgeRange::From25To44)]
    #[case::at_44(44, AgeRange::From25To44)]
    #[case::at_45(45, AgeRange::From45To64)]
    #[case::at_64(64, AgeRange::From45To64)]
    #[case::at_65(65, AgeRange::Over65)]
    #[case::oldest(97, AgeRange::Over65)]
    fn age_range_of_cases(#[case] age: u8, #[case] expected: AgeRange) {
        assert_eq!(AgeRange::of(age), expected);
    }

    #[rstest]
    #[case::right(AgeRange::From45To64, AgeRange::From45To64, GuessResult::SpotOn)]
    #[case::right_youngest(AgeRange::Under25, AgeRange::Under25, GuessResult::SpotOn)]
    #[case::one_younger(AgeRange::From45To64, AgeRange::From25To44, GuessResult::Almost)]
    #[case::one_older(AgeRange::From25To44, AgeRange::From45To64, GuessResult::Almost)]
    #[case::oldest_neighbor(AgeRange::Over65, AgeRange::From45To64, GuessResult::Almost)]
    #[case::two_younger(AgeRange::From45To64, AgeRange::Under25, GuessResult::NotQuite)]
    #[case::two_older(AgeRange::Under25, AgeRange::From45To64, GuessResult::NotQuite)]
    #[case::opposite_ends(AgeRange::Over65, AgeRange::Under25, GuessResult::NotQuite)]
    fn age_range_judge_cases(
        #[case] actual: AgeRange,
        #[case] guess: AgeRange,
        #[case] expected: GuessResult,
    ) {
        assert_eq!(actual.judge(guess), expected);
    }

    #[rstest]
    fn all_age_ranges_are_in_order() {
        let ages = [12, 30, 50, 80];

        assert_eq!(AgeRange::ALL, ages.map(AgeRange::of));
    }

    #[rstest]
    fn same_age_covers_every_age(#[values(2024, 2025, 2026, 2027)] year: i16) {
        for age in YOUNGEST..=OLDEST {
            let target = year - i16::from(age);
            let nearest = SAME_AGE.iter().map(|entry| entry.year.abs_diff(target)).min();

            assert!(nearest.is_some_and(|years| years <= 2), "{age} in {year}: {nearest:?}");
        }
    }

    #[rstest]
    fn same_age_is_the_nearest_entry(#[values(0, 1, 2, 3, u64::MAX)] pick: u64) {
        for year in 1900..=2050 {
            let thing = same_age(year, pick).expect("the list isn't empty");
            let nearest = SAME_AGE.iter().map(|entry| entry.year.abs_diff(year)).min();
            let chosen = SAME_AGE
                .iter()
                .find(|entry| entry.thing == thing)
                .map(|entry| entry.year.abs_diff(year));

            assert_eq!(chosen, nearest, "{year}: {thing}");
        }
    }

    #[rstest]
    fn same_age_picks_among_entries_of_one_year() {
        let unix_year =
            SAME_AGE.iter().find(|entry| entry.thing == "Unix").expect("Unix is listed").year;
        let things: Vec<_> = (0..16).filter_map(|pick| same_age(unix_year, pick)).collect();

        assert!(things.contains(&"Unix"), "{things:?}");
        assert!(things.iter().any(|&thing| thing != "Unix"), "{things:?}");
    }

    fn thread_counts() -> impl Strategy<Value = HashMap<&'static str, u64>> {
        proptest::collection::hash_map(
            proptest::sample::select(TOOL_YEARS).prop_map(|tool| tool.tool),
            prop_oneof![0..10_u64, any::<u64>()],
            0..5,
        )
    }

    fn tool_counts() -> impl Strategy<Value = HashMap<String, u64>> {
        proptest::collection::hash_map(
            proptest::sample::select(TOOL_YEARS).prop_map(|tool| tool.tool.to_owned()),
            prop_oneof![0..10_u64, any::<u64>()],
            0..30,
        )
    }

    fn slang_tally() -> impl Strategy<Value = Option<SlangTally>> {
        proptest::option::of((any::<u32>(), any::<u32>(), -10_000.0..10_000.0_f64).prop_map(
            |(prompts, all_prompts, skew_years)| SlangTally {
                prompts,
                all_prompts,
                skew_years,
                ..SlangTally::default()
            },
        ))
    }

    /// The uses in `tools` that count toward the age.
    ///
    /// A program counts through all of its uses. A shell counts only through the commands that
    /// ran in it, so typing a shell's name or an agent running a shell doesn't count.
    fn counted_uses(tools: &ToolUsage) -> u64 {
        let uses = |counts: &HashMap<String, u64>, tool: &str| {
            counts.get(tool).copied().unwrap_or_default()
        };
        TOOL_YEARS
            .iter()
            .map(|entry| match entry.kind {
                ToolKind::Program => [
                    uses(&tools.user, entry.tool),
                    uses(&tools.agent, entry.tool),
                    uses(&tools.shells, entry.tool),
                    tools.threads.get(entry.tool).copied().unwrap_or_default(),
                ]
                .into_iter()
                .fold(0, u64::saturating_add),
                ToolKind::Shell => uses(&tools.shells, entry.tool),
            })
            .fold(0, u64::saturating_add)
    }

    /// Whether the user used a known tool themselves: typed it, ran commands in it or started
    /// threads with it.
    fn used_own_tools(tools: &ToolUsage) -> bool {
        TOOL_YEARS.iter().any(|entry| {
            let used = |counts: &HashMap<String, u64>| {
                counts.get(entry.tool).is_some_and(|&count| count > 0)
            };
            match entry.kind {
                ToolKind::Program => {
                    used(&tools.user)
                        || used(&tools.shells)
                        || tools.threads.get(entry.tool).is_some_and(|&count| count > 0)
                }
                ToolKind::Shell => used(&tools.shells),
            }
        })
    }

    /// Checks that the lists of habits follow the directions of the age, that each list names 1 to
    /// `HABITS` tools, and that no tool is in both lists.
    fn check_habit_lists(age: &TerminalAge) -> Result<(), TestCaseError> {
        let directions = habit_directions(age.age);
        let mut expected = directions.iter();
        for list in &age.habits {
            prop_assert!(expected.any(|&direction| direction == list.direction), "{:?}", age);
            prop_assert!((1..=HABITS).contains(&list.tools.len()), "{:?}", age);
        }
        let mut all: Vec<&str> = names(&age.habits).collect();
        let count = all.len();
        all.sort_unstable();
        all.dedup();
        prop_assert_eq!(all.len(), count, "{:?}", age);
        Ok(())
    }

    /// Checks that `tools` has an age exactly when one of its uses counts, and that the age is in
    /// range.
    fn check_age_in_range(
        tools: &ToolUsage,
        slang: Option<&SlangTally>,
        year: i16,
    ) -> Result<(), TestCaseError> {
        let age = terminal_age(tools, slang, year);

        prop_assert_eq!(age.is_some(), counted_uses(tools) >= MIN_USES);
        if let Some(age) = age {
            prop_assert!((YOUNGEST..=OLDEST).contains(&age.age), "{:?}", age);
            prop_assert_eq!(age.habits.is_empty(), !used_own_tools(tools));
            check_habit_lists(&age)?;
            prop_assert_eq!(age.range, AgeRange::of(age.age));
        }
        Ok(())
    }

    proptest! {
        #[test]
        fn age_in_range(
            user in tool_counts(),
            agent in tool_counts(),
            shells in tool_counts(),
            threads in thread_counts(),
            slang in slang_tally(),
            year in 1970_i16..=2100,
        ) {
            let tools = ToolUsage {
                user,
                agent,
                shells,
                threads,
            };
            check_age_in_range(&tools, slang.as_ref(), year)?;
        }
    }

    /// Inputs that `age_in_range` can draw, and that need the kinds of the tools or the minimum
    /// to judge.
    #[rstest]
    #[case::shell_typed(Persona { typed: &[count("nu", 60)], ..Persona::default() }, 0)]
    #[case::shell_run_by_agents(Persona { agents: &[count("bash", 60)], ..Persona::default() }, 0)]
    #[case::shell_used_as_the_shell(Persona { shells: &[count("nu", 60)], ..Persona::default() }, 60)]
    #[case::program_typed(Persona { typed: &[count("vim", 60)], ..Persona::default() }, 60)]
    #[case::program_in_the_shell_column(
        Persona { shells: &[count("vim", 60)], ..Persona::default() },
        60
    )]
    #[case::program_below_the_minimum(Persona { typed: &[count("vim", 49)], ..Persona::default() }, 49)]
    #[case::agents_only(Persona { agents: &[count("grep", 60)], ..Persona::default() }, 60)]
    #[case::threads_only(Persona { threads: &[count("claude", 60)], ..Persona::default() }, 60)]
    fn age_in_range_cases(#[case] persona: Persona, #[case] counted: u64) {
        let tools = persona.tools(None);

        assert_eq!(counted_uses(&tools), counted);
        check_age_in_range(&tools, None, YEAR).unwrap();
    }

    /// The number of profiles that `ages_spread` generates from each of its seeds.
    const PROFILES_PER_SEED: usize = 400;
    /// The seeds of `ages_spread`, which pools the profiles from all of them.
    const SEEDS: [u64; 3] = [2026, 2027, 2028];
    /// The highest 10th percentile of the ages, so that a tenth of people look young.
    const YOUNG_TENTH: u8 = 30;
    /// The lowest 90th percentile of the ages, so that a tenth of people look old.
    const OLD_TENTH: u8 = 70;
    /// The range of the median age, around `MIDDLE_AGE`.
    const MEDIANS: RangeInclusive<u8> = 48..=64;

    /// Generates people whose usage resembles that of real Atuin users.
    mod realistic {
        use std::collections::HashMap;
        use std::f64::consts::TAU;
        use std::ops::Range;

        use rand::Rng as _;
        use rand::rngs::StdRng;
        use rand::seq::SliceRandom as _;

        use crate::command::client::wrapped::content::tool_years::{TOOL_YEARS, ToolYear};
        use crate::command::client::wrapped::facts::history::ToolUsage;
        use crate::command::client::wrapped::facts::manners::SlangTally;

        /// The mean and the standard deviation of the years in which people learned their tools.
        const ERA_MEAN: f64 = 2008.0;
        const ERA_DEVIATION: f64 = 8.0;
        const ERAS: Range<f64> = 1980.0..2025.0;
        /// How many years from their era a person's tools typically are.
        const ERA_SPREAD: f64 = 15.0;
        /// The share of people who use each of `COMMON_TOOLS` when the tool is outside their era.
        const OUT_OF_ERA: f64 = 0.4;
        /// How much more often people use a tool from their own era.
        const IN_ERA_BOOST: f64 = 1.2;
        /// The share of people from a tool's era who use a tool that isn't common.
        const RARE_SHARE: f64 = 0.01;
        const MOST_LIKELY: f64 = 0.97;
        /// The usage counts, as powers of 10.
        const TOOL_USES: Range<f64> = 0.0..3.5;
        const SHELL_USES: Range<f64> = 3.3..4.8;
        const AGENT_USES: Range<f64> = 1.0..3.7;
        const AGENT_SHARE: f64 = 0.5;
        const AGENT_TOOL_COUNTS: Range<usize> = 3..11;
        /// The share of people with agent commands whose threads Atuin also records.
        const THREAD_SHARE: f64 = 0.8;
        /// The threads that a person starts in a year, as powers of 10.
        const THREADS: Range<f64> = 1.0..3.2;
        /// The share of people with threads who split them between two agents.
        const SECOND_AGENT_SHARE: f64 = 0.3;
        const SLANG_SHARE: f64 = 0.3;
        const MEAN_SLANG_PROMPTS: f64 = 2.5;
        const MOST_SLANG_PROMPTS: u32 = 20;
        /// All of the prompts of a person who writes to agents, as powers of 10.
        const ALL_PROMPTS: Range<f64> = 1.5..3.5;
        /// The skews of the mild slang that people use most.
        const YOUNG_SKEWS: Range<f64> = -15.0..-8.0;
        const OLD_SKEWS: Range<f64> = 12.0..25.0;

        /// A tool and the share of people who use it.
        struct Share {
            tool: &'static str,
            share: f64,
        }

        const fn share(tool: &'static str, share: f64) -> Share {
            Share { tool, share }
        }

        /// The tools that most people use, regardless of their era.
        const CORE_TOOLS: &[Share] =
            &[share("git", 0.95), share("ssh", 0.85), share("curl", 0.8), share("grep", 0.8)];

        /// The tools that many people use, with the share of people from the tool's era who use it.
        const COMMON_TOOLS: &[Share] = &[
            share("make", 0.5),
            share("tar", 0.5),
            share("ping", 0.5),
            share("vim", 0.5),
            share("docker", 0.5),
            share("python3", 0.5),
            share("less", 0.4),
            share("brew", 0.4),
            share("htop", 0.35),
            share("npm", 0.35),
            share("jq", 0.35),
            share("sed", 0.35),
            share("claude", 0.35),
            share("top", 0.3),
            share("code", 0.3),
            share("python", 0.3),
            share("pip", 0.3),
            share("node", 0.3),
            share("tmux", 0.3),
            share("wget", 0.3),
            share("atuin", 0.3),
            share("systemctl", 0.3),
            share("nvim", 0.25),
            share("cargo", 0.25),
            share("gh", 0.25),
            share("nano", 0.2),
            share("vi", 0.2),
            share("npx", 0.2),
            share("awk", 0.2),
            share("kubectl", 0.2),
            share("rsync", 0.2),
            share("uv", 0.2),
            share("rg", 0.2),
            share("apt-get", 0.2),
            share("scp", 0.2),
            share("go", 0.15),
            share("fzf", 0.15),
            share("psql", 0.1),
            share("sqlite3", 0.1),
            share("bat", 0.1),
            share("fd", 0.1),
            share("pacman", 0.1),
            share("terraform", 0.1),
            share("ffmpeg", 0.1),
            share("openssl", 0.1),
            share("gpg", 0.1),
            share("yarn", 0.1),
            share("pnpm", 0.1),
            share("codex", 0.1),
            share("gcc", 0.1),
            share("cmake", 0.1),
            share("java", 0.1),
            share("tsc", 0.1),
            share("ruff", 0.1),
            share("emacs", 0.05),
            share("bun", 0.05),
            share("gemini", 0.05),
            share("mise", 0.05),
            share("deno", 0.03),
            share("jj", 0.03),
            share("zellij", 0.03),
            share("ghostty", 0.02),
        ];

        /// The shells that Atuin records, with the share of people who use each.
        const SHELLS: &[Share] = &[
            share("zsh", 0.45),
            share("bash", 0.35),
            share("fish", 0.12),
            share("powershell", 0.04),
            share("nu", 0.03),
            share("xonsh", 0.01),
        ];

        /// The agents that people start threads with, with the share of people who use each.
        const THREAD_AGENTS: &[Share] = &[
            share("claude", 0.6),
            share("codex", 0.2),
            share("opencode", 0.07),
            share("copilot", 0.05),
            share("amp", 0.03),
            share("pi", 0.02),
            share("kiro-cli", 0.01),
            share("vibe", 0.01),
            share("grok", 0.01),
        ];

        /// The tools that agents run most often.
        const AGENT_TOOLS: &[&str] = &[
            "grep", "sed", "awk", "rg", "git", "cargo", "npm", "python3", "uv", "jq", "curl",
            "make", "fd", "node", "npx",
        ];

        /// A generated person.
        pub struct Profile {
            pub tools: ToolUsage,
            pub slang: Option<SlangTally>,
        }

        /// A random person who uses the core tools, a shell, and other tools that lean toward
        /// the era in which they learned.
        pub fn profile(rng: &mut StdRng) -> Profile {
            let era = normal(rng, ERA_MEAN, ERA_DEVIATION).clamp(ERAS.start, ERAS.end);
            let user = TOOL_YEARS
                .iter()
                .filter_map(|tool| {
                    let share = share_of_users(tool, era);
                    rng.gen_bool(share).then(|| (tool.tool.to_owned(), uses(rng, share)))
                })
                .collect();
            let shell =
                SHELLS.choose_weighted(rng, |shell| shell.share).expect("the shares are positive");
            let shells = HashMap::from([(shell.tool.to_owned(), count(rng, SHELL_USES))]);
            let agent_tools = if rng.gen_bool(AGENT_SHARE) {
                rng.gen_range(AGENT_TOOL_COUNTS)
            } else {
                0
            };
            let agent = AGENT_TOOLS
                .choose_multiple(rng, agent_tools)
                .map(|&tool| (tool.to_owned(), count(rng, AGENT_USES)))
                .collect();
            let slang = rng.gen_bool(SLANG_SHARE).then(|| slang(rng));
            let threads = if agent_tools > 0 && rng.gen_bool(THREAD_SHARE) {
                threads(rng)
            } else {
                HashMap::new()
            };

            Profile {
                tools: ToolUsage {
                    user,
                    agent,
                    shells,
                    threads,
                },
                slang,
            }
        }

        /// A year of threads with one agent, or split between two.
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_precision_loss,
            clippy::cast_sign_loss,
            reason = "the counts are positive and far below u64::MAX"
        )]
        fn threads(rng: &mut StdRng) -> HashMap<&'static str, u64> {
            let mut agent = || {
                THREAD_AGENTS
                    .choose_weighted(rng, |agent| agent.share)
                    .expect("the shares are positive")
                    .tool
            };
            let first = agent();
            let second = agent();
            let total = count(rng, THREADS);
            if first == second || !rng.gen_bool(SECOND_AGENT_SHARE) {
                return HashMap::from([(first, total)]);
            }
            let split = (total as f64 * rng.gen_range(0.5..0.9)) as u64;
            HashMap::from([(first, split), (second, total - split)])
        }

        /// The chance that a person from `era` uses `tool`.
        fn share_of_users(tool: &ToolYear, era: f64) -> f64 {
            let listed = |shares: &[Share]| {
                shares.iter().find(|share| share.tool == tool.tool).map(|share| share.share)
            };
            listed(CORE_TOOLS).unwrap_or_else(|| {
                let closeness = (-(f64::from(tool.year) - era).abs() / ERA_SPREAD).exp();
                let share = listed(COMMON_TOOLS).unwrap_or(RARE_SHARE);
                (share * IN_ERA_BOOST.mul_add(closeness, OUT_OF_ERA)).min(MOST_LIKELY)
            })
        }

        /// How many times a person ran a tool, where more popular tools run more often.
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the count is positive and far below u64::MAX"
        )]
        fn uses(rng: &mut StdRng, share: f64) -> u64 {
            (10_f64.powf(rng.gen_range(TOOL_USES)) * 3.0f64.mul_add(share, 1.0)) as u64
        }

        /// A count whose power of 10 is uniform over `powers`.
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the count is positive and far below u64::MAX"
        )]
        fn count(rng: &mut StdRng, powers: Range<f64>) -> u64 {
            10_f64.powf(rng.gen_range(powers)) as u64
        }

        /// A few prompts of mild slang, as likely to sound young as old, among many more prompts
        /// without slang.
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the prompt counts are positive and capped"
        )]
        fn slang(rng: &mut StdRng) -> SlangTally {
            let exponential = -MEAN_SLANG_PROMPTS * (1.0 - rng.r#gen::<f64>()).ln();
            let prompts = (exponential as u32 + 1).min(MOST_SLANG_PROMPTS);
            let skew_years = (0..prompts)
                .map(|_| {
                    if rng.gen_bool(0.5) {
                        rng.gen_range(YOUNG_SKEWS)
                    } else {
                        rng.gen_range(OLD_SKEWS)
                    }
                })
                .sum();
            let all_prompts = count(rng, ALL_PROMPTS) as u32;
            SlangTally {
                prompts,
                all_prompts: all_prompts.max(prompts),
                skew_years,
                ..SlangTally::default()
            }
        }

        /// A sample from the normal distribution, by the Box-Muller transform.
        fn normal(rng: &mut StdRng, mean: f64, deviation: f64) -> f64 {
            let radius = (-2.0 * (1.0 - rng.r#gen::<f64>()).ln()).sqrt();
            let angle = TAU * rng.r#gen::<f64>();
            deviation.mul_add(radius * angle.cos(), mean)
        }
    }

    /// The ages reach both extremes, and lean old.
    ///
    /// The bounds leave several years between them and the model's quantiles, so that a change to
    /// the model that keeps the ages spread passes without new seeds.
    #[rstest]
    fn ages_spread() {
        let mut ages: Vec<u8> = SEEDS
            .into_iter()
            .flat_map(|seed| {
                let mut rng = StdRng::seed_from_u64(seed);
                std::iter::repeat_with(move || realistic::profile(&mut rng)).take(PROFILES_PER_SEED)
            })
            .map(|profile| {
                terminal_age(&profile.tools, profile.slang.as_ref(), YEAR)
                    .expect("the tools are known")
                    .age
            })
            .collect();
        ages.sort_unstable();
        let percentile = |percent: usize| ages[ages.len() * percent / 100];
        let deciles: [u8; 9] = std::array::from_fn(|index| percentile(10 * (index + 1)));
        let young = ages.iter().filter(|&&age| age < 25).count();
        let old = ages.iter().filter(|&&age| age > 70).count();

        assert!(percentile(10) <= YOUNG_TENTH, "deciles: {deciles:?}");
        assert!(MEDIANS.contains(&percentile(50)), "deciles: {deciles:?}");
        assert!(percentile(90) >= OLD_TENTH, "deciles: {deciles:?}");
        assert!(old > young, "{old} over 70, {young} under 25; deciles: {deciles:?}");
    }
}
