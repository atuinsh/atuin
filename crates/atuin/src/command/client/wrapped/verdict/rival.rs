//! The rival whose failure rate the failures scene compares with the user's.

use xxhash_rust::xxh3::Xxh3;

use super::FailuresArchetype;
use crate::command::client::wrapped::facts::history::{AuthorStats, HistoryFacts};

/// How often each outcome against a frontier model comes up, and how much the user's failure rate
/// differs from the model's.
///
/// The difference is relative to the model's rate: the user fails `1 + difference` times as often
/// as the model. The weights add up to 100.
const ODDS: [Odds; 3] = [
    Odds {
        outcome: FailuresArchetype::Agentmogged,
        weight: 55,
        difference: Spread {
            least: 0.15,
            most: 0.90,
        },
    },
    Odds {
        outcome: FailuresArchetype::TrainingData,
        weight: 30,
        difference: Spread {
            least: -0.60,
            most: -0.15,
        },
    },
    Odds {
        outcome: FailuresArchetype::HumanLlm,
        weight: 15,
        difference: Spread {
            least: -0.05,
            most: 0.05,
        },
    },
];

/// How often an outcome comes up, out of the sum of the weights, and the differences that it
/// spans.
struct Odds {
    outcome: FailuresArchetype,
    weight: u32,
    difference: Spread,
}

/// A range of differences between failure rates, relative to the frontier model's rate.
struct Spread {
    least: f64,
    most: f64,
}

impl Spread {
    /// The difference at `fraction` of the way from the least to the most.
    fn at(&self, fraction: f64) -> f64 {
        fraction.mul_add(self.most - self.least, self.least)
    }
}

/// The fewest of the user's commands with exit codes that support a comparison of failure rates.
const MIN_USER_EXITS: u64 = 50;
/// The fewest of the agents' commands with exit codes that make the agents the rival.
const MIN_AGENT_EXITS: u64 = 20;

/// The rival whose failure rate the user's failure rate is compared with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Rival {
    /// The user's agents, with their failure rate.
    Agents {
        rate: f64,
    },
    /// A frontier model, for a user whose agents ran too few commands with exit codes. The model's
    /// failure rate and the user's archetype against the model are drawn from the user's numbers.
    FrontierModel {
        rate: f64,
        archetype: FailuresArchetype,
    },
}

impl Rival {
    /// The user's rival: the agents if they ran at least [`MIN_AGENT_EXITS`] commands with exit
    /// codes, and a frontier model otherwise.
    ///
    /// `None` if the user ran fewer than [`MIN_USER_EXITS`] commands with exit codes.
    #[must_use]
    pub fn of(history: &HistoryFacts, year: i16) -> Option<Self> {
        if history.user.with_exit < MIN_USER_EXITS {
            return None;
        }
        if history.agent.with_exit < MIN_AGENT_EXITS {
            let model = FrontierModel::of(&history.user, year)?;
            return Some(Self::FrontierModel {
                rate: model.rate,
                archetype: model.outcome,
            });
        }
        Some(Self::Agents {
            rate: history.agent.failure_rate()?,
        })
    }

    /// The failures archetype of a user whose failure rate is `user_rate` against the rival.
    #[must_use]
    pub fn archetype(self, user_rate: f64) -> FailuresArchetype {
        match self {
            Self::Agents { rate } => FailuresArchetype::of(user_rate, rate),
            Self::FrontierModel { archetype, .. } => archetype,
        }
    }
}

/// The outcome that the user draws against a frontier model, with the model's failure rate that
/// goes with the outcome.
#[derive(Debug, Clone, Copy, PartialEq)]
struct FrontierModel {
    outcome: FailuresArchetype,
    rate: f64,
}

impl FrontierModel {
    /// The frontier model that the user's year draws, or `None` if the user's failure rate is
    /// unknown.
    ///
    /// The same year, command count and failure count always draw the same model. A user who never
    /// failed always beats the model, which failed one of the user's commands. A draw that would
    /// put the model's rate above 100% keeps the rate at 100%. If no difference in the outcome's
    /// range keeps the rate at or below 100%, the draw becomes Agentmogged.
    fn of(user: &AuthorStats, year: i16) -> Option<Self> {
        let user_rate = user.failure_rate()?;
        if user.failures == 0 {
            return Some(Self {
                outcome: FailuresArchetype::TrainingData,
                rate: one_failure_in(user),
            });
        }
        let seed = seed(user, year);
        // The lowest difference that keeps the model's rate at most 100%.
        let lowest = user_rate - 1.0;
        let drawn = drawn(seed);
        let odds = if drawn.difference.most >= lowest {
            drawn
        } else {
            odds(FailuresArchetype::Agentmogged)
        };
        let difference = odds.difference.at(fraction(seed)).max(lowest);
        Some(Self {
            outcome: odds.outcome,
            rate: (user_rate / (1.0 + difference)).min(1.0),
        })
    }
}

/// The failure rate of one failure among the user's commands that have exit codes.
#[allow(clippy::cast_precision_loss, reason = "counts are far below 2^52")]
fn one_failure_in(user: &AuthorStats) -> f64 {
    1.0 / user.with_exit as f64
}

/// The seed of the user's draw, from the year and the user's counts.
fn seed(user: &AuthorStats, year: i16) -> u64 {
    let mut hasher = Xxh3::new();
    hasher.update(&year.to_le_bytes());
    hasher.update(&user.commands.to_le_bytes());
    hasher.update(&user.failures.to_le_bytes());
    hasher.digest()
}

/// The odds that `seed` draws, each with a chance in proportion to its weight.
fn drawn(seed: u64) -> &'static Odds {
    let total: u64 = ODDS.iter().map(|odds| u64::from(odds.weight)).sum();
    let mut ticket = seed % total;
    for odds in &ODDS {
        match ticket.checked_sub(u64::from(odds.weight)) {
            Some(rest) => ticket = rest,
            None => return odds,
        }
    }
    unreachable!("the ticket is less than the sum of the weights")
}

/// The odds of `outcome`.
fn odds(outcome: FailuresArchetype) -> &'static Odds {
    ODDS.iter().find(|odds| odds.outcome == outcome).expect("every outcome has odds")
}

/// A fraction in 0..1 from the high half of `seed`.
fn fraction(seed: u64) -> f64 {
    let high = u32::try_from(seed >> 32).unwrap_or(u32::MAX);
    f64::from(high) / 4_294_967_296.0
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;
    use crate::command::client::wrapped::facts::activity::Activity;
    use crate::command::client::wrapped::facts::history::ToolUsage;

    /// A user with `failures` failures out of `commands` commands, which all have exit codes.
    fn stats(commands: u64, failures: u64) -> AuthorStats {
        AuthorStats {
            commands,
            failures,
            with_exit: commands,
            ..AuthorStats::default()
        }
    }

    /// The user's failure rate relative to the model's, minus one.
    fn difference(user: &AuthorStats, model: FrontierModel) -> f64 {
        user.failure_rate().expect("the user has exit codes") / model.rate - 1.0
    }

    /// Whether `difference` lies in the range of `outcome`, give or take rounding.
    fn in_range(outcome: FailuresArchetype, difference: f64) -> bool {
        let spread = &odds(outcome).difference;
        (spread.least - 1e-9..=spread.most + 1e-9).contains(&difference)
    }

    proptest! {
        /// The model's failure rate is above 0% and at most 100%.
        #[rstest]
        fn frontier_rate_is_valid(
            (commands, failures) in (1..10_000_000_u64)
                .prop_flat_map(|commands| (Just(commands), 0..=commands)),
            year in 1990..2100_i16,
        ) {
            let model = FrontierModel::of(&stats(commands, failures), year)
                .expect("the user has a failure rate");
            prop_assert!(model.rate > 0.0 && model.rate <= 1.0, "{:?}", model);
        }

        /// The difference between the rates lies in the range of the outcome, which also puts it
        /// on the side of the outcome: "more" for Agentmogged, "less" for Training Data, and
        /// "about the same" for Human LLM.
        #[rstest]
        fn frontier_difference_stays_in_its_range(
            (commands, failures) in (1..10_000_000_u64)
                .prop_flat_map(|commands| (Just(commands), 1..=commands)),
            year in 1990..2100_i16,
        ) {
            let user = stats(commands, failures);
            let model = FrontierModel::of(&user, year).expect("the user has a failure rate");
            prop_assert!(in_range(model.outcome, difference(&user, model)), "{:?}", model);
        }
    }

    /// The rate is valid and the difference stays in its range at the edges: low rates, and high
    /// rates where Training Data would need a model that fails more than every command.
    #[rstest]
    fn frontier_stays_in_range_at_the_edges(
        #[values(1, 10, 30, 500, 800, 849, 850, 851, 900, 999, 1_000)] failures: u64,
        #[values(2024, 2025, 2026, 2027, 2028, 2029, 2030)] year: i16,
    ) {
        let user = stats(1_000, failures);
        let model = FrontierModel::of(&user, year).expect("the user has a failure rate");
        assert!(model.rate > 0.0 && model.rate <= 1.0, "{model:?}");
        assert!(in_range(model.outcome, difference(&user, model)), "{model:?}");
    }

    /// Above 85%, a model that fails 15% more often than the user would fail more than every
    /// command, so the user never draws Training Data.
    #[rstest]
    fn frontier_is_never_training_data_above_85_percent(#[values(860, 900, 1_000)] per_mille: u64) {
        for commands in 1_000..3_000 {
            let user = stats(commands, commands * per_mille / 1_000);
            let model = FrontierModel::of(&user, 2026).expect("the user has a failure rate");
            assert_ne!(model.outcome, FailuresArchetype::TrainingData, "{model:?}");
        }
    }

    /// A user who never failed beats the frontier model.
    #[rstest]
    fn frontier_loses_to_a_user_who_never_failed(
        #[values(1, 10, 1_000, 123_456)] commands: u64,
        #[values(2024, 2026)] year: i16,
    ) {
        let model = FrontierModel::of(&stats(commands, 0), year).expect("a failure rate");
        assert_eq!(model.outcome, FailuresArchetype::TrainingData);
        assert!(model.rate > 0.0 && model.rate <= 1.0, "{model:?}");
    }

    #[rstest]
    fn frontier_is_deterministic(
        #[values(1, 1_000, 6_100)] commands: u64,
        #[values(0, 1, 7)] failures_per_hundred: u64,
    ) {
        let user = stats(commands, commands * failures_per_hundred / 100);
        assert_eq!(FrontierModel::of(&user, 2026), FrontierModel::of(&user, 2026));
    }

    /// Over many users with a mid-range rate, each outcome comes up about as often as its weight
    /// says.
    #[rstest]
    fn frontier_outcomes_all_occur(#[values(5, 12, 50, 80)] percent: u64) {
        let users = 10_000;
        let mut counts = [0_u32; 3];
        for commands in 10_000..10_000 + users {
            let model = FrontierModel::of(&stats(commands, commands * percent / 100), 2026)
                .expect("the user has a failure rate");
            let index = match model.outcome {
                FailuresArchetype::Agentmogged => 0,
                FailuresArchetype::TrainingData => 1,
                FailuresArchetype::HumanLlm => 2,
            };
            counts[index] += 1;
        }
        for (count, expected) in counts.into_iter().zip([55, 30, 15]) {
            let percent = f64::from(count) * 100.0 / f64::from(u32::try_from(users).unwrap());
            assert!((percent - f64::from(expected)).abs() < 3.0, "{counts:?}");
        }
    }

    fn history(user: AuthorStats, agent: AuthorStats) -> HistoryFacts {
        HistoryFacts {
            first_command: None,
            user,
            agent,
            typo: None,
            longest_command: None,
            tools: ToolUsage::default(),
            user_activity: Activity::default(),
            sampled_commands: Vec::new(),
        }
    }

    /// The rival is the agents from [`MIN_AGENT_EXITS`] agent commands with exit codes.
    #[rstest]
    #[case::many(stats(1_000, 120), stats(500, 35), 0.07)]
    #[case::at_the_minimums(stats(50, 5), stats(20, 3), 0.15)]
    fn rival_is_the_agents_with_enough_exit_codes(
        #[case] user: AuthorStats,
        #[case] agent: AuthorStats,
        #[case] rate: f64,
    ) {
        assert_eq!(Rival::of(&history(user, agent), 2026), Some(Rival::Agents { rate }));
    }

    /// The rival is a frontier model for agents that ran fewer than [`MIN_AGENT_EXITS`] commands
    /// with exit codes.
    #[rstest]
    #[case::without_agent_commands(AuthorStats::default())]
    #[case::without_agent_exit_codes(AuthorStats {
        commands: 500,
        ..AuthorStats::default()
    })]
    #[case::below_the_minimum(stats(19, 2))]
    fn rival_is_a_frontier_model_without_enough_agent_exit_codes(#[case] agent: AuthorStats) {
        let history = history(stats(1_000, 120), agent);
        let model = FrontierModel::of(&history.user, 2026).expect("a failure rate");
        assert_eq!(
            Rival::of(&history, 2026),
            Some(Rival::FrontierModel {
                rate: model.rate,
                archetype: model.outcome,
            })
        );
    }

    /// The user needs [`MIN_USER_EXITS`] commands with exit codes for a rival.
    #[rstest]
    #[case::user_unknown(stats(0, 0), stats(500, 35))]
    #[case::user_unknown_without_agents(stats(0, 0), AuthorStats::default())]
    #[case::user_below_the_minimum(stats(49, 5), stats(500, 35))]
    #[case::user_below_the_minimum_without_agents(stats(49, 5), AuthorStats::default())]
    fn rival_needs_fifty_user_exit_codes(#[case] user: AuthorStats, #[case] agent: AuthorStats) {
        assert_eq!(Rival::of(&history(user, agent), 2026), None);
    }
}
