//! How often the user's commands failed against the agents' or a frontier model's, with the
//! failures archetype.

use std::fmt::{self, Display};

use atuin_common::string::ellipsis::{Indicator, Pos};
use atuin_common::string::{EllipsizeExt as _, Measure};

use super::archetype::{Archetype, Badge};
use crate::command::client::wrapped::facts::Facts;
use crate::command::client::wrapped::facts::history::AuthorStats;
use crate::command::client::wrapped::player::compose::LINE_ROOM;
use crate::command::client::wrapped::player::palette::Floods;
use crate::command::client::wrapped::player::prose::{Prose, prose};
use crate::command::client::wrapped::player::script::{Ending, Scene, Step};
use crate::command::client::wrapped::verdict::{FailuresArchetype, Rival, Verdicts};

/// The columns that the top failing command can take up, which keep "Top failing command:
/// COMMAND" on one line. The words before the command take up 21 columns.
const FAILING_ROOM: u16 = LINE_ROOM - 21;

/// The scene that compares how often the user's commands failed with how often the rival's
/// commands failed, or `None` if the user has no rival.
///
/// The rival is the user's agents, or a frontier model for a user whose agents ran too few
/// commands with exit codes. The rates share the first screen, and the archetype has the second.
pub fn scene(facts: &Facts, verdicts: &Verdicts) -> Option<Scene> {
    let history = &facts.history;
    let user = &history.user;
    let user_rate = user.failure_rate()?;
    let rival = Rival::of(history, facts.year.year)?;
    let archetype = verdicts.failures?;
    let mut steps = vec![Step::Line(prose!(
        "Your commands failed **{rate}** of the time.",
        rate = Rate(user_rate),
    ))];
    steps.extend(top_failing(user));
    steps.push(Step::Blank);
    let revealed = match rival {
        Rival::Agents { rate: agent_rate } => {
            steps.push(Step::Line(prose!(
                "||Your agents' commands failed **{rate}** of the time.",
                rate = Rate(agent_rate),
            )));
            steps.extend(top_failing(&history.agent));
            against_agents(archetype)
        }
        Rival::FrontierModel {
            rate: model_rate, ..
        } => {
            steps.push(Step::Line(frontier_line(user_rate, model_rate, archetype)));
            against_frontier_model(archetype)
        }
    };
    steps.extend(revealed.steps());
    Some(Scene {
        name: "failures",
        steps,
        ending: Ending::WaitForKey,
    })
}

/// The subtitle that names the command that failed the most, or `None` if no command failed.
fn top_failing(stats: &AuthorStats) -> Option<Step> {
    let command = stats.top_failing.as_ref()?;
    let room = Measure::Columns(usize::from(FAILING_ROOM));
    Some(Step::Subtitle(prose!(
        "Top failing command: `{failing}`",
        failing = command.ellipsize(room, Pos::End, Indicator::UNICODE),
    )))
}

/// The name and the flood of the failures archetype, which are the same against agents and
/// against a frontier model.
pub fn badge(archetype: FailuresArchetype) -> Badge {
    let floods = Floods::full_color();
    match archetype {
        FailuresArchetype::Agentmogged => Badge {
            name: "Agentmogged",
            flood: floods.agentmogged,
        },
        FailuresArchetype::TrainingData => Badge {
            name: "Training Data",
            flood: floods.training_data,
        },
        FailuresArchetype::HumanLlm => Badge {
            name: "Human LLM",
            flood: floods.human_llm,
        },
    }
}

/// The archetype against the user's agents.
fn against_agents(archetype: FailuresArchetype) -> Archetype {
    let Badge { name, flood } = badge(archetype);
    match archetype {
        FailuresArchetype::Agentmogged => Archetype {
            name,
            flood,
            setup: prose!("||Your agents were better at running commands than you."),
            punchline: prose!("|Just ask them from now on."),
        },
        FailuresArchetype::TrainingData => Archetype {
            name,
            flood,
            setup: prose!("||Your commands were more successful than your agents'."),
            punchline: prose!("|You'd make good training data."),
        },
        FailuresArchetype::HumanLlm => Archetype {
            name,
            flood,
            setup: prose!("||You were just as good at running commands as your agents."),
            punchline: prose!("|A suitable backup when you run out of tokens."),
        },
    }
}

/// The archetype against a frontier model, which keeps the name, the flood and the punchline of
/// the archetype against agents.
fn against_frontier_model(archetype: FailuresArchetype) -> Archetype {
    let setup = match archetype {
        FailuresArchetype::Agentmogged => {
            prose!("||Agents are better at running commands than you.")
        }
        FailuresArchetype::TrainingData => {
            prose!("||Your commands were more successful than a frontier model's.")
        }
        FailuresArchetype::HumanLlm => {
            prose!("||You were just as good at running commands as a frontier model.")
        }
    };
    Archetype {
        setup,
        ..against_agents(archetype)
    }
}

/// How the user's failure rate compares with a frontier model's, as a difference relative to the
/// model's rate.
fn frontier_line(user_rate: f64, model_rate: f64, archetype: FailuresArchetype) -> Prose {
    match archetype {
        FailuresArchetype::TrainingData if user_rate <= 0.0 => {
            prose!("||You never failed. Not even a frontier model can say that.")
        }
        FailuresArchetype::Agentmogged => prose!(
            "||That's **{difference}** more than a frontier model.",
            difference = Difference(user_rate / model_rate - 1.0),
        ),
        FailuresArchetype::TrainingData => prose!(
            "||That's **{difference}** less than a frontier model.",
            difference = Difference(1.0 - user_rate / model_rate),
        ),
        FailuresArchetype::HumanLlm => prose!("||That's about the same as a frontier model."),
    }
}

/// A relative difference as a whole percentage, such as `40%`.
struct Difference(f64);

impl Display for Difference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.0}%", self.0 * 100.0)
    }
}

/// A failure rate as a percentage with one decimal place, such as `12.5%`.
struct Rate(f64);

impl Display for Rate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.1}%", self.0 * 100.0)
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use proptest::prelude::*;
    use rstest::{fixture, rstest};
    use unicode_width::UnicodeWidthStr as _;

    use super::*;
    use crate::command::client::wrapped::demo::DemoProfile;
    use crate::command::client::wrapped::facts::Facts;
    use crate::command::client::wrapped::facts::history::AuthorStats;
    use crate::command::client::wrapped::period::WrappedYear;
    use crate::command::client::wrapped::player::script::{Ending, Flood, Reveals, Step};

    #[fixture]
    fn year() -> WrappedYear {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        WrappedYear::resolve(Some(2026), &now).unwrap()
    }

    /// Statistics with `failures` failures out of 1,000 commands.
    fn stats(failures: u64, top_failing: Option<&str>) -> AuthorStats {
        AuthorStats {
            commands: 1_000,
            failures,
            with_exit: 1_000,
            top_failing: top_failing.map(str::to_owned),
            ..AuthorStats::default()
        }
    }

    /// The scene for `user` and `agent`, with the rest of the facts from a demo profile.
    fn scene_of(user: AuthorStats, agent: AuthorStats, year: WrappedYear) -> Option<Scene> {
        let mut facts = DemoProfile::Typical.facts(year);
        facts.history.user = user;
        facts.history.agent = agent;
        scene(&facts, &Verdicts::of(&facts))
    }

    /// The text of the steps, with a subtitle's text in parentheses, a new screen as `---`, and
    /// a new screen that a flood engulfs as `~~~`.
    fn texts(scene: &Scene) -> Vec<String> {
        let text = |step: &Step| match step {
            Step::Line(prose) | Step::Reveal { prose, .. } => Some(prose.to_string()),
            Step::Subtitle(prose) => Some(format!("({prose})")),
            Step::NewScreen => Some("---".to_owned()),
            Step::Engulf(_) => Some("~~~".to_owned()),
            _ => None,
        };
        scene.steps.iter().filter_map(text).collect()
    }

    #[rstest]
    fn failures_prose(year: WrappedYear) {
        let user = stats(120, Some("git push"));
        let agent = stats(70, Some("cargo test"));
        let scene = scene_of(user, agent, year).expect("both rates are known");

        assert_eq!(texts(&scene), [
            "Your commands failed 12.0% of the time.",
            "(Top failing command: git push)",
            "Your agents' commands failed 7.0% of the time.",
            "(Top failing command: cargo test)",
            "~~~",
            "Archetype:",
            "AGENTMOGGED",
            "Your agents were better at running commands than you.",
            "Just ask them from now on.",
        ]);
        assert_eq!(scene.ending, Ending::WaitForKey);
    }

    #[rstest]
    #[case::user_without_failures(None, Some("cargo test"), 1)]
    #[case::agents_without_failures(Some("git push"), None, 1)]
    #[case::neither_without_failures(None, None, 0)]
    fn missing_top_failing_command_drops_its_subtitle(
        year: WrappedYear,
        #[case] user: Option<&str>,
        #[case] agent: Option<&str>,
        #[case] subtitles: usize,
    ) {
        let scene = scene_of(stats(120, user), stats(70, agent), year).expect("rates are known");

        let texts = texts(&scene);
        let shown = texts.iter().filter(|text| text.starts_with("(Top failing")).count();
        assert_eq!(shown, subtitles, "{texts:#?}");
        let named = [user, agent].into_iter().flatten();
        for command in named {
            let subtitle = format!("(Top failing command: {command})");
            assert!(texts.contains(&subtitle), "{texts:#?}");
        }
    }

    /// The scene needs enough of the user's commands with exit codes for a rival.
    #[rstest]
    #[case::user_unknown(0, 1_000)]
    #[case::both_unknown(0, 0)]
    #[case::user_below_the_minimum(49, 1_000)]
    #[case::user_below_the_minimum_without_agents(49, 0)]
    fn failures_need_fifty_user_exit_codes(
        year: WrappedYear,
        #[case] user_with_exit: u64,
        #[case] agent_with_exit: u64,
    ) {
        let mut user = stats(0, None);
        user.with_exit = user_with_exit;
        let mut agent = stats(0, None);
        agent.with_exit = agent_with_exit;

        assert!(scene_of(user, agent, year).is_none());
    }

    /// Against agents with too few commands with exit codes to be the rival, the scene compares
    /// the user's rate with a frontier model's.
    #[rstest]
    #[case::agents_unknown(0)]
    #[case::agents_below_the_minimum(19)]
    fn failures_compare_with_a_frontier_model_without_enough_agent_exit_codes(
        year: WrappedYear,
        #[case] agent_with_exit: u64,
    ) {
        let mut agent = stats(0, None);
        agent.with_exit = agent_with_exit;
        let scene = scene_of(stats(120, Some("git push")), agent, year).expect("the user's rate");

        let texts = texts(&scene);
        assert!(texts.iter().any(|text| text.contains("a frontier model")), "{texts:#?}");
        assert!(!texts.iter().any(|text| text.starts_with("Your agents' commands")), "{texts:#?}");
    }

    #[rstest]
    #[case::agentmogged(220, 70, "AGENTMOGGED", Floods::full_color().agentmogged)]
    #[case::training_data(50, 210, "TRAINING DATA", Floods::full_color().training_data)]
    #[case::human_llm(120, 120, "HUMAN LLM", Floods::full_color().human_llm)]
    fn failures_archetype_cases(
        year: WrappedYear,
        #[case] user: u64,
        #[case] agent: u64,
        #[case] name: &str,
        #[case] flood: Flood,
    ) {
        let scene = scene_of(stats(user, None), stats(agent, None), year).expect("rates are known");

        let mut revealed = scene.steps.iter().skip_while(|step| !matches!(step, Step::Engulf(_)));
        let Some(Step::Engulf(engulfing)) = revealed.next() else {
            panic!("the archetype engulfs the rates: {:#?}", scene.steps);
        };
        assert_eq!(engulfing.flood, flood);
        assert_eq!(engulfing.reveals, Reveals::Archetype);
        let Some(Step::Reveal {
            prose,
            flood: landing,
            ..
        }) = revealed.find(|step| matches!(step, Step::Reveal { .. }))
        else {
            panic!("the archetype's name lands: {:#?}", scene.steps);
        };
        assert_eq!(prose.to_string(), name);
        assert_eq!(*landing, None, "the name sweeps the flood again");
    }

    /// Facts for a user with `failures` failures out of `commands` commands, whose agents ran
    /// none.
    fn without_agents(commands: u64, failures: u64, year: WrappedYear) -> Facts {
        let mut facts = DemoProfile::Typical.facts(year);
        facts.history.user = AuthorStats {
            commands,
            failures,
            with_exit: commands,
            top_failing: (failures > 0).then(|| "git push".to_owned()),
            ..AuthorStats::default()
        };
        facts.history.agent = AuthorStats::default();
        facts
    }

    /// Without agent commands, the scene compares the user's rate with a frontier model's, and the
    /// archetype's text names the frontier model.
    #[rstest]
    #[case::agentmogged(FailuresArchetype::Agentmogged, "% more than a frontier model.", [
        "AGENTMOGGED",
        "Agents are better at running commands than you.",
        "Just ask them from now on.",
    ])]
    #[case::training_data(FailuresArchetype::TrainingData, "% less than a frontier model.", [
        "TRAINING DATA",
        "Your commands were more successful than a frontier model's.",
        "You'd make good training data.",
    ])]
    #[case::human_llm(FailuresArchetype::HumanLlm, "That's about the same as a frontier model.", [
        "HUMAN LLM",
        "You were just as good at running commands as a frontier model.",
        "A suitable backup when you run out of tokens.",
    ])]
    fn failures_without_agents_compares_with_frontier(
        year: WrappedYear,
        #[case] archetype: FailuresArchetype,
        #[case] ending: &str,
        #[case] revealed: [&str; 3],
    ) {
        // The first user, in steps of 25 commands so that the rate stays at exactly 12%, whose
        // year draws `archetype`.
        let facts = (40..400)
            .map(|step| without_agents(step * 25, step * 3, year.clone()))
            .find(|facts| Verdicts::of(facts).failures == Some(archetype))
            .expect("some user draws the archetype");
        let scene = scene(&facts, &Verdicts::of(&facts)).expect("the user has a failure rate");

        let texts = texts(&scene);
        assert_eq!(texts[..2], [
            "Your commands failed 12.0% of the time.",
            "(Top failing command: git push)",
        ]);
        assert!(texts[2].starts_with("That's ") && texts[2].ends_with(ending), "{texts:#?}");
        assert_eq!(texts[3..6], ["~~~", "Archetype:", revealed[0]]);
        assert_eq!(texts[6..], revealed[1..]);
    }

    /// The percentage in a frontier line such as "That's 40% less than a frontier model.".
    fn shown_percent(line: &str) -> Option<u32> {
        let (percent, _) = line.strip_prefix("That's ")?.split_once('%')?;
        percent.parse().ok()
    }

    proptest! {
        /// The frontier line's direction matches the archetype, and its percentage lies in the
        /// archetype's range.
        #[rstest]
        fn frontier_line_matches_the_archetype(
            (commands, failures) in (1..10_000_000_u64)
                .prop_flat_map(|commands| (Just(commands), 0..=commands)),
        ) {
            let facts = without_agents(commands, failures, year());
            let verdicts = Verdicts::of(&facts);
            // Below the minimum of exit codes, the scene hides along with its archetype.
            let Some(scene) = scene(&facts, &verdicts) else {
                prop_assert!(verdicts.failures.is_none());
                return Ok(());
            };
            let texts = texts(&scene);
            let line = texts
                .iter()
                .find(|text| text.contains("frontier model"))
                .expect("the scene compares with a frontier model");
            let percent = shown_percent(line);

            match verdicts.failures.expect("the user has a failures archetype") {
                FailuresArchetype::Agentmogged => {
                    prop_assert!(line.ends_with("% more than a frontier model."), "{}", line);
                    prop_assert!(percent.is_some_and(|x| (15..=90).contains(&x)), "{}", line);
                }
                FailuresArchetype::TrainingData if failures == 0 => {
                    prop_assert_eq!(
                        line,
                        "You never failed. Not even a frontier model can say that."
                    );
                }
                FailuresArchetype::TrainingData => {
                    prop_assert!(line.ends_with("% less than a frontier model."), "{}", line);
                    prop_assert!(percent.is_some_and(|x| (15..=60).contains(&x)), "{}", line);
                }
                FailuresArchetype::HumanLlm => {
                    prop_assert_eq!(line, "That's about the same as a frontier model.");
                }
            }
        }
    }

    /// A user who never failed beats the frontier model, with a line of its own.
    #[rstest]
    fn failures_zero_rate_line(year: WrappedYear) {
        let facts = without_agents(1_000, 0, year);
        let scene = scene(&facts, &Verdicts::of(&facts)).expect("the user has a failure rate");

        assert_eq!(texts(&scene), [
            "Your commands failed 0.0% of the time.",
            "You never failed. Not even a frontier model can say that.",
            "~~~",
            "Archetype:",
            "TRAINING DATA",
            "Your commands were more successful than a frontier model's.",
            "You'd make good training data.",
        ]);
    }

    #[rstest]
    #[case::more(
        0.12,
        0.08,
        FailuresArchetype::Agentmogged,
        "That's 50% more than a frontier model."
    )]
    #[case::most(
        0.19,
        0.1,
        FailuresArchetype::Agentmogged,
        "That's 90% more than a frontier model."
    )]
    #[case::less(
        0.12,
        0.2,
        FailuresArchetype::TrainingData,
        "That's 40% less than a frontier model."
    )]
    #[case::same(
        0.12,
        0.125,
        FailuresArchetype::HumanLlm,
        "That's about the same as a frontier model."
    )]
    #[case::never_failed(
        0.0,
        0.025,
        FailuresArchetype::TrainingData,
        "You never failed. Not even a frontier model can say that."
    )]
    fn frontier_line_cases(
        #[case] user_rate: f64,
        #[case] model_rate: f64,
        #[case] archetype: FailuresArchetype,
        #[case] expected: &str,
    ) {
        assert_eq!(frontier_line(user_rate, model_rate, archetype).to_string(), expected);
    }

    /// Each line of the archetype's text fits in the text column, so that no word is left on a
    /// line of its own.
    #[rstest]
    fn archetype_lines_fit(
        #[values(
            FailuresArchetype::Agentmogged,
            FailuresArchetype::TrainingData,
            FailuresArchetype::HumanLlm
        )]
        archetype: FailuresArchetype,
        #[values(against_agents, against_frontier_model)] rival: fn(FailuresArchetype) -> Archetype,
    ) {
        let Archetype {
            setup, punchline, ..
        } = rival(archetype);
        for text in [setup.to_string(), punchline.to_string()] {
            for line in text.lines() {
                assert!(line.width() <= usize::from(LINE_ROOM), "{line:?}");
            }
        }
    }

    #[rstest]
    fn long_failing_command_fits_on_one_line(year: WrappedYear) {
        let long = "./scripts/run-the-flaky-integration-suite-again-and-hope.sh".repeat(3);
        let scene = scene_of(stats(120, Some(&long)), stats(70, None), year).expect("rates");

        let subtitle = scene.steps.iter().find_map(|step| match step {
            Step::Subtitle(prose) => Some(prose.to_string()),
            _ => None,
        });
        let subtitle = subtitle.expect("the user has a top failing command");
        assert!(subtitle.starts_with("Top failing command: ./scripts/"), "{subtitle:?}");
        assert!(subtitle.ends_with('…'), "{subtitle:?}");
        assert!(subtitle.width() <= usize::from(LINE_ROOM), "{subtitle:?}");
    }

    #[rstest]
    #[case::typical(0.12, "12.0%")]
    #[case::none(0.0, "0.0%")]
    #[case::every_one(1.0, "100.0%")]
    #[case::rounds_down(0.123_4, "12.3%")]
    #[case::rounds_up(0.123_6, "12.4%")]
    #[case::tiny(0.000_4, "0.0%")]
    #[case::nearly_every_one(0.999_96, "100.0%")]
    fn failure_percent_format(#[case] rate: f64, #[case] expected: &str) {
        assert_eq!(Rate(rate).to_string(), expected);
    }
}
