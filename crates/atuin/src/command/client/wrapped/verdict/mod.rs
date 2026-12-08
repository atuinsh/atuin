//! Verdicts that the scenes reveal, derived from facts.

pub mod age;
mod rival;
mod sleep;

use std::cmp::Ordering;

pub use rival::Rival;
pub use sleep::{SleepSchedule, Window};

use self::age::{TerminalAge, terminal_age};
use super::facts::Facts;
use super::facts::manners::MannersTally;
use super::wording::{Factor, Share};

/// The failure rates that differ by less than this fraction are considered alike.
const SIMILAR_RATE: f64 = 0.02;
/// The fewest prompts that support a manners verdict.
const MIN_PROMPTS: u32 = 50;
/// The fewest berated prompts that make the berated count notable.
///
/// The film doesn't show what share of the prompts a count is, so a count is notable by how big it
/// feels. Berating is rarer than kindness in real threads, so a smaller count stands out.
const MIN_STANDOUT_BERATED: u32 = 5;
/// The fewest kind prompts that make the kind count notable.
const MIN_STANDOUT_KIND: u32 = 10;
/// The fewest commands, of the user and the agents together, that support a commands archetype.
const MIN_COMMANDS: u64 = 50;
/// The fewest commands on the smaller side that support a factor between the sides.
const FACTOR_MIN_COMMANDS: u64 = 10;

/// The punchlines of the scenes, each `None` when the facts that it needs are missing.
#[derive(Debug, Clone, PartialEq)]
pub struct Verdicts {
    pub comparison: Option<Comparison>,
    pub difference: Option<Difference>,
    pub commands: Option<CommandsArchetype>,
    pub failures: Option<FailuresArchetype>,
    pub sleep: Option<SleepSchedule>,
    pub manners: Option<MannersArchetype>,
    pub age: Option<TerminalAge>,
}

impl Verdicts {
    #[must_use]
    pub fn of(facts: &Facts) -> Self {
        let history = &facts.history;
        let (user, agent) = (history.user.commands, history.agent.commands);
        let any_commands = user + agent > 0;
        Self {
            comparison: any_commands.then(|| Comparison::of(user, agent)),
            difference: Difference::of(user, agent),
            commands: CommandsArchetype::of(user, agent),
            failures: history.user.failure_rate().and_then(|user_rate| {
                let rival = Rival::of(history, facts.year.year)?;
                Some(rival.archetype(user_rate))
            }),
            sleep: SleepSchedule::of(&facts.activity),
            manners: facts.manners.as_ref().and_then(MannersArchetype::of),
            age: terminal_age(&history.tools, facts.slang.as_ref(), facts.year.year),
        }
    }
}

/// How the number of commands of the agents compares with the number of commands of the user.
///
/// Only equal counts are the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    AgentsMore,
    AgentsFewer,
    Same,
}

/// How far the commands of the agents are from the commands of the user, as the scenes and the
/// card word it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Difference {
    Same,
    /// The agents ran more commands than the user, by a factor that shows as `1.0`.
    SlightlyMore,
    /// The agents ran fewer commands than the user, by a factor that shows as `1.0`.
    SlightlyFewer,
    /// The agents ran the factor times as many commands as the user.
    TimesMore(Factor),
    /// The user ran the factor times as many commands as the agents.
    TimesFewer(Factor),
    /// The agents' share of all of the commands, for a user who ran fewer than
    /// [`FACTOR_MIN_COMMANDS`] commands, which is too few to divide by.
    AgentsShare(Share),
    /// The user's share of all of the commands, for agents that ran fewer than
    /// [`FACTOR_MIN_COMMANDS`] commands, which is too few to divide by.
    UserShare(Share),
}

impl Difference {
    /// How the `agent`'s commands differ from the `user`'s, or `None` unless both sides ran
    /// commands.
    #[must_use]
    #[allow(clippy::cast_precision_loss, reason = "counts are far below 2^53")]
    pub fn of(user: u64, agent: u64) -> Option<Self> {
        let (larger, smaller) = (user.max(agent), user.min(agent));
        if smaller == 0 {
            return None;
        }
        let comparison = Comparison::of(user, agent);
        if smaller < FACTOR_MIN_COMMANDS {
            let share = Share::of(larger, larger + smaller);
            return Some(match comparison {
                Comparison::Same => Self::Same,
                Comparison::AgentsMore => Self::AgentsShare(share),
                Comparison::AgentsFewer => Self::UserShare(share),
            });
        }
        let factor = Factor::new(larger as f64 / smaller as f64);
        Some(match comparison {
            Comparison::Same => Self::Same,
            Comparison::AgentsMore if factor.reads_as_one() => Self::SlightlyMore,
            Comparison::AgentsFewer if factor.reads_as_one() => Self::SlightlyFewer,
            Comparison::AgentsMore => Self::TimesMore(factor),
            Comparison::AgentsFewer => Self::TimesFewer(factor),
        })
    }
}

/// The guesses that a scene offers, in the order of its choices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Guess {
    More,
    Fewer,
    Same,
}

impl Guess {
    /// Every guess, in the order of the choices.
    pub const ALL: [Self; 3] = [Self::More, Self::Fewer, Self::Same];
}

impl Comparison {
    #[must_use]
    pub fn of(user: u64, agent: u64) -> Self {
        match agent.cmp(&user) {
            Ordering::Greater => Self::AgentsMore,
            Ordering::Less => Self::AgentsFewer,
            Ordering::Equal => Self::Same,
        }
    }

    #[must_use]
    pub const fn matches(self, guess: Guess) -> bool {
        matches!(
            (self, guess),
            (Self::AgentsMore, Guess::More)
                | (Self::AgentsFewer, Guess::Fewer)
                | (Self::Same, Guess::Same)
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandsArchetype {
    PromptEngineer,
    Symbiosis,
    Artisan,
}

impl CommandsArchetype {
    /// The archetype for the commands of the user and the agents, or `None` if they ran too few
    /// commands together to support one.
    #[must_use]
    pub fn of(user: u64, agent: u64) -> Option<Self> {
        if user.saturating_add(agent) < MIN_COMMANDS {
            return None;
        }
        let (user, agent) = (u128::from(user), u128::from(agent));
        Some(if agent * 2 >= user * 3 {
            Self::PromptEngineer
        } else if agent * 3 <= user * 2 {
            Self::Artisan
        } else {
            Self::Symbiosis
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailuresArchetype {
    Agentmogged,
    TrainingData,
    HumanLlm,
}

impl FailuresArchetype {
    /// Takes failure rates as fractions in 0..=1.
    #[must_use]
    pub fn of(user_rate: f64, agent_rate: f64) -> Self {
        if (user_rate - agent_rate).abs() < SIMILAR_RATE {
            Self::HumanLlm
        } else if user_rate > agent_rate {
            Self::Agentmogged
        } else {
            Self::TrainingData
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MannersArchetype {
    TortureChamber,
    Grandmother,
    ToxicEx,
    Politician,
}

impl MannersArchetype {
    /// The archetype for the tally, or `None` if the tally has fewer than [`MIN_PROMPTS`] prompts.
    ///
    /// The berated count is notable if it's at least [`MIN_STANDOUT_BERATED`], and the kind count
    /// if it's at least [`MIN_STANDOUT_KIND`]. The user is a Politician if neither count is
    /// notable. A side that gets its archetype has the larger count and a notable count. If the
    /// other count is also notable, the larger count must be more than twice the other. Every
    /// other year with a notable count is a Toxic Ex.
    #[must_use]
    pub fn of(tally: &MannersTally) -> Option<Self> {
        let MannersTally {
            prompts,
            berated,
            kind,
            ..
        } = *tally;
        let (berated_notable, kind_notable) =
            (berated >= MIN_STANDOUT_BERATED, kind >= MIN_STANDOUT_KIND);
        if prompts < MIN_PROMPTS {
            None
        } else if !berated_notable && !kind_notable {
            Some(Self::Politician)
        } else if berated_notable
            && berated > kind
            && (!kind_notable || berated > kind.saturating_mul(2))
        {
            Some(Self::TortureChamber)
        } else if kind_notable
            && kind > berated
            && (!berated_notable || kind > berated.saturating_mul(2))
        {
            Some(Self::Grandmother)
        } else {
            Some(Self::ToxicEx)
        }
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;
    use crate::command::client::wrapped::demo::DemoProfile;
    use crate::command::client::wrapped::period::WrappedYear;

    #[rstest]
    #[case::more(100, 150, Comparison::AgentsMore)]
    #[case::fewer(150, 100, Comparison::AgentsFewer)]
    #[case::same(100, 100, Comparison::Same)]
    #[case::near_tie_agents_more(100, 104, Comparison::AgentsMore)]
    #[case::near_tie_agents_fewer(104, 100, Comparison::AgentsFewer)]
    #[case::one_against_none(0, 1, Comparison::AgentsMore)]
    #[case::both_zero(0, 0, Comparison::Same)]
    #[case::agents_only(0, 100, Comparison::AgentsMore)]
    #[case::user_only(100, 0, Comparison::AgentsFewer)]
    fn comparison_cases(#[case] user: u64, #[case] agent: u64, #[case] expected: Comparison) {
        assert_eq!(Comparison::of(user, agent), expected);
    }

    /// The difference is a factor if each side ran at least [`FACTOR_MIN_COMMANDS`] commands, and
    /// the larger side's share, rounded down, otherwise. A factor that shows as `1.0` reads as
    /// "slightly".
    #[rstest]
    #[case::same(100, 100, Some("same"))]
    #[case::slightly_more(100, 104, Some("slightly more"))]
    #[case::slightly_fewer(104, 100, Some("slightly fewer"))]
    #[case::times_more(100, 520, Some("5.2x more"))]
    #[case::times_fewer(520, 100, Some("5.2x fewer"))]
    #[case::smaller_side_at_the_minimum(10, 25, Some("2.5x more"))]
    #[case::smaller_user_side(9, 25, Some("agents ran 73.5%"))]
    #[case::smaller_agent_side(30, 3, Some("you ran 90.9%"))]
    #[case::rounds_down_below_all(3, 3_000, Some("agents ran 99.9%"))]
    #[case::far_below_all(1, 1_000_000, Some("agents ran 99.9%"))]
    #[case::small_tie(5, 5, Some("same"))]
    #[case::user_ran_none(0, 25, None)]
    #[case::agents_ran_none(25, 0, None)]
    #[case::nobody(0, 0, None)]
    fn difference_cases(#[case] user: u64, #[case] agent: u64, #[case] expected: Option<&str>) {
        let read = Difference::of(user, agent).map(|difference| match difference {
            Difference::Same => "same".to_owned(),
            Difference::SlightlyMore => "slightly more".to_owned(),
            Difference::SlightlyFewer => "slightly fewer".to_owned(),
            Difference::TimesMore(factor) => format!("{factor}x more"),
            Difference::TimesFewer(factor) => format!("{factor}x fewer"),
            Difference::AgentsShare(share) => format!("agents ran {share}"),
            Difference::UserShare(share) => format!("you ran {share}"),
        });
        assert_eq!(read.as_deref(), expected);
    }

    proptest! {
        /// Only years in which both sides ran commands have a difference.
        #[rstest]
        fn difference_needs_both_sides(user in 0..1_000_u64, agent in 0..1_000_u64) {
            prop_assert_eq!(Difference::of(user, agent).is_some(), user > 0 && agent > 0);
        }
    }

    #[rstest]
    #[case(Comparison::AgentsMore, Guess::More, true)]
    #[case(Comparison::AgentsMore, Guess::Fewer, false)]
    #[case(Comparison::AgentsMore, Guess::Same, false)]
    #[case(Comparison::AgentsFewer, Guess::Fewer, true)]
    #[case(Comparison::AgentsFewer, Guess::More, false)]
    #[case(Comparison::Same, Guess::Same, true)]
    #[case(Comparison::Same, Guess::More, false)]
    fn comparison_matches_guess(
        #[case] comparison: Comparison,
        #[case] guess: Guess,
        #[case] expected: bool,
    ) {
        assert_eq!(comparison.matches(guess), expected);
    }

    /// A user whose agents ran no commands still gets a failures archetype, against a frontier
    /// model.
    #[rstest]
    fn failures_without_agents_has_an_archetype() {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        let facts = DemoProfile::Solo.facts(WrappedYear::resolve(Some(2026), &now).unwrap());
        assert!(Verdicts::of(&facts).failures.is_some());
    }

    /// A user whose agents ran no commands typed every command, which makes the user an Artisan.
    #[rstest]
    fn commands_archetype_without_agents_is_artisan(#[values(50, 1_000, 1_000_000)] user: u64) {
        assert_eq!(CommandsArchetype::of(user, 0), Some(CommandsArchetype::Artisan));
    }

    #[rstest]
    #[case::ratio_1_5(100, 150, Some(CommandsArchetype::PromptEngineer))]
    #[case::ratio_1_49(100, 149, Some(CommandsArchetype::Symbiosis))]
    #[case::equal(100, 100, Some(CommandsArchetype::Symbiosis))]
    #[case::ratio_0_67(100, 67, Some(CommandsArchetype::Symbiosis))]
    #[case::ratio_0_66(100, 66, Some(CommandsArchetype::Artisan))]
    #[case::no_agent(100, 0, Some(CommandsArchetype::Artisan))]
    #[case::no_user(0, 100, Some(CommandsArchetype::PromptEngineer))]
    #[case::nothing(0, 0, None)]
    #[case::one_each(1, 1, None)]
    #[case::just_under_fifty(30, 19, None)]
    #[case::fifty(30, 20, Some(CommandsArchetype::Artisan))]
    #[case::fifty_agents_alone(0, 50, Some(CommandsArchetype::PromptEngineer))]
    fn commands_archetype_cases(
        #[case] user: u64,
        #[case] agent: u64,
        #[case] expected: Option<CommandsArchetype>,
    ) {
        assert_eq!(CommandsArchetype::of(user, agent), expected);
    }

    /// The verdicts have a comparison whenever anybody ran commands, and a commands archetype only
    /// from [`MIN_COMMANDS`] commands.
    #[rstest]
    #[case::nothing(0, 0, None, None)]
    #[case::one_command(1, 0, Some(Comparison::AgentsFewer), None)]
    #[case::fifty_commands(50, 0, Some(Comparison::AgentsFewer), Some(CommandsArchetype::Artisan))]
    fn verdicts_need_fifty_commands_for_an_archetype(
        #[case] user: u64,
        #[case] agent: u64,
        #[case] comparison: Option<Comparison>,
        #[case] archetype: Option<CommandsArchetype>,
    ) {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        let mut facts = DemoProfile::Typical.facts(WrappedYear::resolve(Some(2026), &now).unwrap());
        facts.history.user.commands = user;
        facts.history.agent.commands = agent;

        let verdicts = Verdicts::of(&facts);
        assert_eq!(verdicts.comparison, comparison);
        assert_eq!(verdicts.commands, archetype);
    }

    #[rstest]
    #[case::user_higher(0.30, 0.10, FailuresArchetype::Agentmogged)]
    #[case::agent_higher(0.10, 0.30, FailuresArchetype::TrainingData)]
    #[case::equal(0.10, 0.10, FailuresArchetype::HumanLlm)]
    #[case::just_inside(0.10, 0.119, FailuresArchetype::HumanLlm)]
    #[case::just_inside_user_higher(0.119, 0.10, FailuresArchetype::HumanLlm)]
    #[case::just_outside(0.10, 0.121, FailuresArchetype::TrainingData)]
    #[case::just_outside_user_higher(0.121, 0.10, FailuresArchetype::Agentmogged)]
    fn failures_archetype_cases(
        #[case] user: f64,
        #[case] agent: f64,
        #[case] expected: FailuresArchetype,
    ) {
        assert_eq!(FailuresArchetype::of(user, agent), expected);
    }

    fn tally(prompts: u32, berated: u32, kind: u32) -> MannersTally {
        MannersTally {
            prompts,
            berated,
            kind,
            ..MannersTally::default()
        }
    }

    /// Each count is notable at its own minimum, regardless of the share of the prompts.
    #[rstest]
    #[case::too_few_prompts(tally(49, 49, 0), None)]
    #[case::minimum_prompts(tally(50, 0, 0), Some(MannersArchetype::Politician))]
    #[case::three_and_five(tally(500, 3, 5), Some(MannersArchetype::Politician))]
    #[case::just_under(tally(500, 4, 9), Some(MannersArchetype::Politician))]
    #[case::thirteen_and_nine(tally(500, 13, 9), Some(MannersArchetype::TortureChamber))]
    #[case::twelve_and_seventeen(tally(500, 12, 17), Some(MannersArchetype::ToxicEx))]
    #[case::four_and_twelve(tally(500, 4, 12), Some(MannersArchetype::Grandmother))]
    #[case::five_and_twenty_five(tally(500, 5, 25), Some(MannersArchetype::Grandmother))]
    #[case::twenty_and_nine(tally(500, 20, 9), Some(MannersArchetype::TortureChamber))]
    #[case::five_and_ten(tally(500, 5, 10), Some(MannersArchetype::ToxicEx))]
    #[case::berated_at_five(tally(5_000, 5, 0), Some(MannersArchetype::TortureChamber))]
    #[case::kind_at_ten(tally(5_000, 0, 10), Some(MannersArchetype::Grandmother))]
    #[case::berated_over_double(tally(500, 21, 10), Some(MannersArchetype::TortureChamber))]
    #[case::kind_over_double(tally(500, 10, 21), Some(MannersArchetype::Grandmother))]
    #[case::berated_exactly_double(tally(500, 20, 10), Some(MannersArchetype::ToxicEx))]
    #[case::kind_exactly_double(tally(500, 10, 20), Some(MannersArchetype::ToxicEx))]
    #[case::five_and_nine(tally(500, 5, 9), Some(MannersArchetype::ToxicEx))]
    #[case::seven_and_seven(tally(500, 7, 7), Some(MannersArchetype::ToxicEx))]
    #[case::twenty_five_and_ten(tally(500, 25, 10), Some(MannersArchetype::TortureChamber))]
    #[case::twenty_and_ten(tally(500, 20, 10), Some(MannersArchetype::ToxicEx))]
    #[case::five_and_twelve(tally(500, 5, 12), Some(MannersArchetype::Grandmother))]
    #[case::six_and_twelve(tally(500, 6, 12), Some(MannersArchetype::ToxicEx))]
    fn manners_cases(#[case] tally: MannersTally, #[case] expected: Option<MannersArchetype>) {
        assert_eq!(MannersArchetype::of(&tally), expected);
    }

    proptest! {
        /// The setup line of each archetype is true of the counts.
        #[rstest]
        fn manners_archetype_matches_counts(berated in 0..60_u32, kind in 0..60_u32) {
            match MannersArchetype::of(&tally(500, berated, kind)) {
                Some(MannersArchetype::TortureChamber) => prop_assert!(berated > kind),
                Some(MannersArchetype::Grandmother) => prop_assert!(kind > berated),
                Some(MannersArchetype::Politician) => prop_assert!(
                    berated < MIN_STANDOUT_BERATED && kind < MIN_STANDOUT_KIND
                ),
                Some(MannersArchetype::ToxicEx) => prop_assert!(
                    berated >= MIN_STANDOUT_BERATED || kind >= MIN_STANDOUT_KIND
                ),
                None => prop_assert!(false),
            }
        }
    }
}
