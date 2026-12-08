//! How many commands the user and the agents ran, with the commands archetype.

use std::fmt;

use atuin_common::num::Grouped;
use itertools::Itertools;

use super::archetype::{Archetype, Badge};
use crate::command::client::wrapped::facts::Facts;
use crate::command::client::wrapped::facts::history::AuthorStats;
use crate::command::client::wrapped::period::WrappedYear;
use crate::command::client::wrapped::player::palette::Floods;
use crate::command::client::wrapped::player::prose::{Prose, prose};
use crate::command::client::wrapped::player::script::{
    Choice, ChoiceOption, Ending, Scene, Step, Wrap,
};
use crate::command::client::wrapped::verdict::{
    CommandsArchetype, Comparison, Difference, Guess, Verdicts,
};
use crate::command::client::wrapped::wording::{Noun, PerDay};

/// The scene that tells how many commands the user and the agents ran, and that reveals the
/// commands archetype, or `None` if nobody ran any commands.
///
/// The scene asks the viewer to guess how many commands the agents ran, unless only one side ran
/// any. The archetype, if the verdicts have one, has a screen of its own.
pub fn scene(facts: &Facts, verdicts: &Verdicts) -> Option<Scene> {
    let comparison = verdicts.comparison?;
    let history = &facts.history;
    let (user, agent) = (&history.user, &history.agent);
    let year = &facts.year;
    let telling = Telling::of(agent, verdicts.difference);
    let mut steps = match telling {
        Telling::Guess(difference) => vec![
            Step::Line(user_line(user, year)),
            Step::Blank,
            Step::Line(prose!("||How many do you think your *agents* ran?")),
            Step::Blank,
            Step::Choice(guess(comparison)),
            Step::Blank,
            Step::Line(answer(difference)),
            Step::Blank,
            Step::Boxed {
                prose: tally([Side::new("You:    ", user), Side::new("Agents: ", agent)], year),
                wrap: Wrap::Words,
            },
        ],
        Telling::WithoutAgents => {
            vec![Step::Line(user_line(user, year)), Step::Blank, Step::Reveal {
                lead: None,
                prose: without_agents(facts),
                flood: None,
            }]
        }
        Telling::AgentsOnly => vec![
            Step::Line(agents_line(agent, year)),
            Step::Reveal {
                lead: None,
                prose: prose!("||You didn't run *any* yourself."),
                flood: None,
            },
            Step::Blank,
            Step::Boxed {
                prose: tally([Side::new("Agents: ", agent)], year),
                wrap: Wrap::Words,
            },
        ],
    };
    if let Some(archetype) = verdicts.commands {
        steps.extend(telling.archetype(archetype).steps());
    }
    Some(Scene {
        name: "totals",
        steps,
        ending: Ending::WaitForKey,
    })
}

/// How the scene tells the year, which depends on which sides ran commands.
#[derive(Debug, Clone, Copy)]
enum Telling {
    /// The viewer guesses how many commands the agents ran, and the scene reveals the difference.
    Guess(Difference),
    /// Atuin didn't record any commands of the agents, so the user typed every recorded one.
    WithoutAgents,
    /// The user didn't run any commands, so the agents ran every one of them.
    AgentsOnly,
}

impl Telling {
    /// The telling for a year with the `agent`'s commands and the `difference` between the sides,
    /// which the verdicts have only if both sides ran commands.
    const fn of(agent: &AuthorStats, difference: Option<Difference>) -> Self {
        match difference {
            Some(difference) => Self::Guess(difference),
            None if agent.commands == 0 => Self::WithoutAgents,
            None => Self::AgentsOnly,
        }
    }

    /// The reveal of `archetype` at the end of this telling.
    fn archetype(self, archetype: CommandsArchetype) -> Archetype {
        match self {
            Self::WithoutAgents => artisan_without_agents(),
            Self::Guess(_) | Self::AgentsOnly => reveal(archetype),
        }
    }
}

/// The line that counts the user's commands in `period`, with the average per day.
fn user_line(user: &AuthorStats, period: &WrappedYear) -> Prose {
    let (ran, noun) = (Grouped(user.commands), Noun::new(user.commands, "command"));
    PerDay::of(user.per_day(period)).map_or_else(
        || {
            prose!(
                "In total, you ran **{commands}** {command} in {year}.",
                commands = ran,
                command = noun,
                year = period.year,
            )
        },
        |average| {
            prose!(
                "In total, you ran **{commands}** {command} in {year}, or **{per_day}** a day.",
                commands = ran,
                command = noun,
                year = period.year,
                per_day = average,
            )
        },
    )
}

/// The line that counts the agents' commands in `period`, for a user who didn't run any.
fn agents_line(agent: &AuthorStats, period: &WrappedYear) -> Prose {
    prose!(
        "Your agents ran **{commands}** {command} in {year}.",
        commands = Grouped(agent.commands),
        command = Noun::new(agent.commands, "command"),
        year = period.year,
    )
}

/// The line that says that the agents ran none of the commands. For a user with threads, the
/// agents ran commands that Atuin didn't record, so the line says so.
fn without_agents(facts: &Facts) -> Prose {
    if facts.threads.is_some() {
        prose!("||Atuin didn't record *any* commands from your agents.")
    } else {
        prose!("||*None* of your commands were run by agents.")
    }
}

/// The guesses in [`Guess`] order, each followed by whether it was right.
fn guess(comparison: Comparison) -> Choice {
    let option = |guess: Guess| ChoiceOption {
        label: label(guess).to_owned(),
        then: vec![Step::Blank, Step::Reveal {
            lead: None,
            prose: reaction(comparison, guess),
            flood: None,
        }],
        action: None,
    };
    Choice {
        options: Guess::ALL.map(option).into(),
    }
}

const fn label(guess: Guess) -> &'static str {
    match guess {
        Guess::More => "More",
        Guess::Fewer => "Fewer",
        Guess::Same => "Exactly the same",
    }
}

fn reaction(comparison: Comparison, guess: Guess) -> Prose {
    if comparison.matches(guess) {
        prose!("**You got it!**")
    } else {
        prose!("*Not quite.*")
    }
}

/// The line that says how far ahead one side is: how many times more commands it ran, or its
/// share of the commands if the other side ran too few to divide by.
///
/// When the factor would read as `1.0x`, the line says that the agents ran slightly more or fewer
/// commands instead.
fn answer(difference: Difference) -> Prose {
    match difference {
        Difference::Same => prose!("||Your agents ran *exactly* as many commands as you.|"),
        Difference::SlightlyMore => prose!("||Your agents ran *slightly* more commands than you.|"),
        Difference::SlightlyFewer => {
            prose!("||Your agents ran *slightly* fewer commands than you.|")
        }
        Difference::TimesMore(times) => {
            prose!("||Your agents ran **{factor}x** more commands than you.|", factor = times)
        }
        Difference::TimesFewer(times) => {
            prose!("||You ran **{factor}x** more commands than your agents.|", factor = times)
        }
        Difference::AgentsShare(part) => {
            prose!("||Your agents ran **{share}** of your commands.|", share = part)
        }
        Difference::UserShare(part) => {
            prose!("||You ran **{share}** of your commands.|", share = part)
        }
    }
}

/// A row of the tally: a side's label and its commands.
#[derive(Clone, Copy)]
struct Side<'a> {
    label: &'static str,
    stats: &'a AuthorStats,
}

impl<'a> Side<'a> {
    const fn new(label: &'static str, stats: &'a AuthorStats) -> Self {
        Self { label, stats }
    }
}

/// The commands of each side and their averages per day of `year`, one side to a line, with the
/// counts lined up on the right.
fn tally<'a>(
    sides: impl IntoIterator<Item = Side<'a>, IntoIter: Clone>,
    year: &WrappedYear,
) -> Prose {
    let sides = sides.into_iter();
    let width = sides.clone().map(|side| Grouped(side.stats.commands).width()).max().unwrap_or(0);
    let row = move |side: Side<'_>| {
        let ran = side.stats.commands;
        let count = prose!(
            "{label}**{commands}** {command}",
            label = side.label,
            commands = fmt::from_fn(|f| write!(f, "{:>width$}", Grouped(ran))),
            command = Noun::new(ran, "command"),
        );
        let rate = PerDay::of(side.stats.per_day(year))
            .map(|average| prose!(" (**{per_day}**/day)", per_day = average));
        [Some(count), rate].into_iter().flatten().collect::<Prose>()
    };
    Itertools::intersperse_with(sides.map(row), || prose!("\n")).collect()
}

/// The name and the flood of the commands archetype.
pub fn badge(archetype: CommandsArchetype) -> Badge {
    let floods = Floods::full_color();
    match archetype {
        CommandsArchetype::PromptEngineer => Badge {
            name: "Prompt Engineer",
            flood: floods.prompt_engineer,
        },
        CommandsArchetype::Symbiosis => Badge {
            name: "Human-AI Symbiosis",
            flood: floods.symbiosis,
        },
        CommandsArchetype::Artisan => Badge {
            name: "Artisan",
            flood: floods.artisan,
        },
    }
}

fn reveal(archetype: CommandsArchetype) -> Archetype {
    let Badge { name, flood } = badge(archetype);
    match archetype {
        CommandsArchetype::PromptEngineer => Archetype {
            name,
            flood,
            setup: prose!(
                "||Agents ran most of your commands.\nYou don't need to touch your shell anymore."
            ),
            punchline: prose!("|`ls` is just one API call away."),
        },
        CommandsArchetype::Symbiosis => Archetype {
            name,
            flood,
            setup: prose!("||You and your agents ran a similar number of commands."),
            punchline: prose!("|A beautiful symbiotic partnership."),
        },
        CommandsArchetype::Artisan => Archetype {
            name,
            flood,
            setup: prose!("||You typed most of your commands."),
            punchline: prose!(
                "|Only the highest quality, artisanal,\nhand-crafted commands for your shells."
            ),
        },
    }
}

/// Artisan for a user whose agents ran no recorded commands.
fn artisan_without_agents() -> Archetype {
    Archetype {
        setup: prose!("||Atuin only recorded commands typed by you."),
        punchline: prose!(
            "|Your history remains pristine —\nonly the highest quality, hand-crafted, artisanal \
             commands."
        ),
        ..reveal(CommandsArchetype::Artisan)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use proptest::prelude::*;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use rstest::{fixture, rstest};
    use unicode_width::UnicodeWidthStr as _;

    use super::*;
    use crate::command::client::wrapped::demo::DemoProfile;
    use crate::command::client::wrapped::player::compose::LINE_ROOM;
    use crate::command::client::wrapped::player::draw::{
        PROMPT_REVEAL_ARCHETYPE, draw_composition,
    };
    use crate::command::client::wrapped::player::palette::{ColorDepth, Palette};
    use crate::command::client::wrapped::player::playback::{Input, Player, Transition};
    use crate::command::client::wrapped::player::prose::{Piece, Role};
    use crate::command::client::wrapped::player::script::{Choice, Ending, Flood, Reveals, Step};
    use crate::command::client::wrapped::verdict::Guess;

    /// Longer than any screen of the scene takes to play.
    const LONG: Duration = Duration::from_secs(60);

    /// December 7 of 2026, which counts 341 days.
    #[fixture]
    fn year() -> WrappedYear {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        WrappedYear::resolve(Some(2026), &now).unwrap()
    }

    /// The scene for `user` and `agent` commands, with the rest of the facts from a demo profile.
    fn scene_of(user: u64, agent: u64, year: WrappedYear) -> Scene {
        let mut facts = DemoProfile::Typical.facts(year);
        facts.history.user.commands = user;
        facts.history.agent.commands = agent;
        scene(&facts, &Verdicts::of(&facts)).expect("the agents ran commands")
    }

    /// The text of a step: a box's text in brackets, a choice's labels in parentheses, a new
    /// screen as `---`, and a new screen that a flood engulfs as `~~~`.
    fn text(step: &Step) -> Option<String> {
        match step {
            Step::Line(prose) | Step::Reveal { prose, .. } => Some(prose.to_string()),
            Step::Boxed { prose, .. } => Some(format!("[{prose}]")),
            Step::Choice(choice) => {
                let labels: Vec<&str> =
                    choice.options.iter().map(|option| option.label.as_str()).collect();
                Some(format!("({})", labels.join(" | ")))
            }
            Step::NewScreen => Some("---".to_owned()),
            Step::Engulf(_) => Some("~~~".to_owned()),
            _ => None,
        }
    }

    fn texts(steps: &[Step]) -> Vec<String> {
        steps.iter().filter_map(text).collect()
    }

    fn choice(scene: &Scene) -> &Choice {
        let mut choices = scene.steps.iter().filter_map(|step| match step {
            Step::Choice(choice) => Some(choice),
            _ => None,
        });
        choices.next().expect("the scene asks for a guess")
    }

    #[rstest]
    fn totals_line_emphasizes_only_the_numbers(year: WrappedYear) {
        let scene = scene_of(5_200, 3_000, year);
        let Some(Step::Line(line)) = scene.steps.first() else {
            panic!("the scene starts with a line")
        };

        let role_of = |wanted: &str| {
            line.pieces().iter().find_map(|piece| match piece {
                Piece::Text { text, role } if text == wanted => Some(*role),
                _ => None,
            })
        };
        assert_eq!(role_of("5,200"), Some(Role::Value));
        assert_eq!(role_of("15"), Some(Role::Value));
        assert_eq!(role_of("2026"), None, "the year is part of a plain run of text");
        let plain: String = line
            .pieces()
            .iter()
            .filter_map(|piece| match piece {
                Piece::Text {
                    text,
                    role: Role::Plain,
                } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(plain.contains("commands in 2026, or"), "{plain}");
    }

    #[rstest]
    fn totals_prose(year: WrappedYear) {
        let scene = scene_of(1_800, 9_400, year);

        assert_eq!(texts(&scene.steps), [
            "In total, you ran 1,800 commands in 2026, or 5.3 a day.",
            "How many do you think your agents ran?",
            "(More | Fewer | Exactly the same)",
            "Your agents ran 5.2x more commands than you.",
            "[You:    1,800 commands (5.3/day)\nAgents: 9,400 commands (28/day)]",
            "~~~",
            "Archetype:",
            "PROMPT ENGINEER",
            "Agents ran most of your commands.\nYou don't need to touch your shell anymore.",
            "ls is just one API call away.",
        ]);
        assert_eq!(scene.ending, Ending::WaitForKey);
    }

    /// Only the guess that matches the exact counts is right, so "Exactly the same" is right only
    /// on an exact tie.
    #[rstest]
    #[case::agents_more(100, 300, Guess::More)]
    #[case::agents_fewer(300, 100, Guess::Fewer)]
    #[case::exact_tie(100, 100, Guess::Same)]
    #[case::near_tie_agents_more(5_000, 5_200, Guess::More)]
    #[case::near_tie_agents_fewer(5_200, 5_000, Guess::Fewer)]
    #[case::small_sides(3, 2, Guess::Fewer)]
    fn totals_reaction_cases(
        year: WrappedYear,
        #[case] user: u64,
        #[case] agent: u64,
        #[case] right: Guess,
        #[values(Guess::More, Guess::Fewer, Guess::Same)] guess: Guess,
    ) {
        let scene = scene_of(user, agent, year);
        let choice = choice(&scene);
        let index = Guess::ALL.iter().position(|&each| each == guess).unwrap();

        let expected = if guess == right {
            "You got it!"
        } else {
            "Not quite."
        };
        assert_eq!(texts(&choice.options[index].then), [expected]);
        assert!(choice.options.iter().all(|option| option.action.is_none()));
    }

    #[rstest]
    #[case::agents_more(1_800, 9_400, "Your agents ran 5.2x more commands than you.")]
    #[case::agents_fewer(8_800, 420, "You ran 21x more commands than your agents.")]
    #[case::tie(4_200, 4_200, "Your agents ran exactly as many commands as you.")]
    #[case::near_tie_agents_more(5_000, 5_200, "Your agents ran slightly more commands than you.")]
    #[case::near_tie_agents_fewer(
        5_200,
        5_000,
        "Your agents ran slightly fewer commands than you."
    )]
    #[case::just_past_a_tie(1_000, 1_060, "Your agents ran 1.1x more commands than you.")]
    #[case::thousands(10, 12_345, "Your agents ran 1,235x more commands than you.")]
    #[case::few_of_the_user(3, 3_000, "Your agents ran 99.9% of your commands.")]
    #[case::few_of_the_agents(30, 3, "You ran 90.9% of your commands.")]
    #[case::small_tie(3, 3, "Your agents ran exactly as many commands as you.")]
    fn totals_comparison_cases(
        year: WrappedYear,
        #[case] user: u64,
        #[case] agent: u64,
        #[case] expected: &str,
    ) {
        let texts = texts(&scene_of(user, agent, year).steps);
        assert_eq!(texts[3], expected, "{texts:#?}");
    }

    proptest! {
        /// The answer calls the counts the same only when they are equal, and it never shows a
        /// factor of `1.0x`.
        #[rstest]
        fn answer_is_exact_about_ties(
            (user, agent) in (1..1_000_000_u64).prop_flat_map(|user| {
                let spread = user / 10 + 1;
                (Just(user), user.saturating_sub(spread).max(1)..=user + spread)
            }),
        ) {
            let text = answer(Difference::of(user, agent).unwrap()).to_string();
            prop_assert_eq!(text.contains("exactly"), user == agent, "{}", text);
            prop_assert!(!text.contains(" 1.0x"), "{}", text);
        }
    }

    /// The counts line up on the right, so the words after them line up too.
    #[rstest]
    #[case::same_width(
        4_200,
        4_200,
        "[You:    4,200 commands (12/day)\nAgents: 4,200 commands (12/day)]"
    )]
    #[case::user_narrower(
        999,
        12_345,
        "[You:       999 commands (2.9/day)\nAgents: 12,345 commands (36/day)]"
    )]
    #[case::agents_narrower(
        120_000,
        7,
        "[You:    120,000 commands (352/day)\nAgents:       7 commands]"
    )]
    #[case::one_each(1, 1, "[You:    1 command\nAgents: 1 command]")]
    fn tally_cases(
        year: WrappedYear,
        #[case] user: u64,
        #[case] agent: u64,
        #[case] expected: &str,
    ) {
        let texts = texts(&scene_of(user, agent, year).steps);
        assert_eq!(texts[4], expected, "{texts:#?}");
    }

    #[rstest]
    #[case::prompt_engineer(1_800, 9_400, "PROMPT ENGINEER", Floods::full_color().prompt_engineer)]
    #[case::symbiosis(4_200, 4_200, "HUMAN-AI SYMBIOSIS", Floods::full_color().symbiosis)]
    #[case::artisan(8_800, 420, "ARTISAN", Floods::full_color().artisan)]
    fn totals_archetype_cases(
        year: WrappedYear,
        #[case] user: u64,
        #[case] agent: u64,
        #[case] name: &str,
        #[case] flood: Flood,
    ) {
        let scene = scene_of(user, agent, year);
        assert_revealed(&scene, name, flood);
    }

    /// Asserts that `scene` engulfs its stats in `flood`, and that the archetype's `name` lands on
    /// the flood without sweeping it again.
    fn assert_revealed(scene: &Scene, name: &str, flood: Flood) {
        let mut revealed = scene.steps.iter().skip_while(|step| !matches!(step, Step::Engulf(_)));
        let Some(Step::Engulf(engulfing)) = revealed.next() else {
            panic!("the archetype engulfs the stats: {:#?}", scene.steps);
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

    /// Each line of the archetype's text fits in the text column, so that no word is left on a
    /// line of its own.
    #[rstest]
    fn archetype_lines_fit(
        #[values(
            reveal(CommandsArchetype::PromptEngineer),
            reveal(CommandsArchetype::Symbiosis),
            reveal(CommandsArchetype::Artisan),
            artisan_without_agents()
        )]
        archetype: Archetype,
    ) {
        let Archetype {
            setup, punchline, ..
        } = archetype;
        for text in [setup.to_string(), punchline.to_string()] {
            for line in text.lines() {
                assert!(line.width() <= usize::from(LINE_ROOM), "{line:?}");
            }
        }
    }

    /// Without agent commands, the scene skips the guess, says that the agents ran none of the
    /// commands, and reveals Artisan with the tagline for a pristine history. The line about the
    /// agents says that Atuin didn't record their commands if the user has threads.
    #[rstest]
    #[case::without_threads(DemoProfile::Solo, "None of your commands were run by agents.")]
    #[case::with_threads(
        DemoProfile::Typical,
        "Atuin didn't record any commands from your agents."
    )]
    fn totals_without_agents_reveals_artisan(
        year: WrappedYear,
        #[case] profile: DemoProfile,
        #[case] agents: &str,
    ) {
        let mut facts = profile.facts(year);
        facts.history.user.commands = 1_800;
        facts.history.agent = AuthorStats::default();
        let scene = scene(&facts, &Verdicts::of(&facts)).expect("the user ran commands");

        assert!(!scene.steps.iter().any(|step| matches!(step, Step::Choice(_))));
        assert_eq!(texts(&scene.steps), [
            "In total, you ran 1,800 commands in 2026, or 5.3 a day.",
            agents,
            "~~~",
            "Archetype:",
            "ARTISAN",
            "Atuin only recorded commands typed by you.",
            "Your history remains pristine —\nonly the highest quality, hand-crafted, artisanal \
             commands.",
        ]);
        assert_revealed(&scene, "ARTISAN", Floods::full_color().artisan);
        assert_eq!(scene.ending, Ending::WaitForKey);
    }

    /// The usual Artisan, for agents that ran fewer commands than the user, keeps its tagline.
    #[rstest]
    fn totals_with_fewer_agent_commands_keep_the_usual_artisan(year: WrappedYear) {
        let texts = texts(&scene_of(8_800, 420, year).steps);
        assert_eq!(texts[texts.len() - 2..], [
            "You typed most of your commands.",
            "Only the highest quality, artisanal,\nhand-crafted commands for your shells.",
        ]);
    }

    /// The text that `player` shows, row by row.
    fn shown(player: &Player) -> String {
        let view = player.view();
        let area = Rect::new(0, 0, 80, 24);
        let mut buf = Buffer::empty(area);
        let palette = Palette::new(ColorDepth::TrueColor);
        draw_composition(view.composition, &view.playhead, &palette, &mut buf);
        let row = |y| (0..area.width).map(|x| buf[(x, y)].symbol()).collect::<String>();
        (0..area.height).map(row).collect::<Vec<String>>().join("\n")
    }

    /// Without agent commands, the stats hold on the prompt that names the reveal for as long as
    /// the viewer waits, and Artisan engulfs them only after Space.
    #[rstest]
    fn totals_without_agents_waits_for_space_before_artisan(year: WrappedYear) {
        let facts = DemoProfile::Solo.facts(year);
        let scene = scene(&facts, &Verdicts::of(&facts)).expect("the user ran commands");
        let before = Scene {
            name: "before",
            steps: vec![Step::Line(prose!("Before"))],
            ending: Ending::WaitForKey,
        };
        let mut player = Player::new(vec![before, scene], Rect::new(0, 0, 80, 24));
        player.tick(LONG);
        player.input(Input::Next);
        for _ in 0..3 {
            player.tick(LONG);
            let view = player.view();
            assert!(view.leaving.is_none());
            assert_eq!(view.prompt.map(|prompt| prompt.text), Some(PROMPT_REVEAL_ARCHETYPE));
            let text = shown(&player);
            assert!(text.contains("None of your commands were run by agents."), "{text}");
            assert!(!text.contains("ARTISAN"), "{text}");
        }

        player.input(Input::Next);
        let transition = player.view().leaving.map(|leaving| leaving.transition);
        assert_eq!(transition, Some(Transition::Engulf(Floods::full_color().artisan)));
        player.tick(LONG);
        let text = shown(&player);
        assert!(text.contains("ARTISAN"), "{text}");
        assert!(!text.contains("None of your commands"), "{text}");
    }

    /// The facts of a profile without threads, in which the user ran `user` commands and the
    /// agents ran `agent` commands.
    fn thin(user: u64, agent: u64, year: WrappedYear) -> Facts {
        let mut facts = DemoProfile::Tie.facts(year);
        facts.history.user.commands = user;
        facts.history.agent.commands = agent;
        facts
    }

    fn texts_of(facts: &Facts) -> Vec<String> {
        texts(&scene(facts, &Verdicts::of(facts)).expect("somebody ran commands").steps)
    }

    /// The first line counts the user's commands with the right noun, and leaves out a rate that
    /// would read as 0.0 a day. The rate divides by the days of the year so far.
    #[rstest]
    #[case::one(1, "In total, you ran 1 command in 2026.")]
    #[case::few(5, "In total, you ran 5 commands in 2026.")]
    #[case::a_tenth_a_day(30, "In total, you ran 30 commands in 2026, or 0.1 a day.")]
    #[case::hundreds(400, "In total, you ran 400 commands in 2026, or 1.2 a day.")]
    #[case::thousands(2_010, "In total, you ran 2,010 commands in 2026, or 5.9 a day.")]
    fn totals_line_cases(
        year: WrappedYear,
        #[case] user: u64,
        #[values(0, 150)] agent: u64,
        #[case] expected: &str,
    ) {
        let texts = texts_of(&thin(user, agent, year));
        assert_eq!(texts[0], expected, "{texts:#?}");
    }

    /// The box divides each side's commands by the days of the year so far, and leaves out a rate
    /// that would read as 0.0 a day.
    #[rstest]
    fn tally_leaves_out_rates_that_read_as_zero(year: WrappedYear) {
        let texts = texts_of(&thin(30, 3, year));
        assert_eq!(texts[4], "[You:    30 commands (0.1/day)\nAgents:  3 commands]");
    }

    /// Without commands of the user, the scene says what the agents ran instead of asking for a
    /// guess, and the box leaves out the user's row.
    #[rstest]
    fn agents_only_totals(year: WrappedYear) {
        let facts = thin(0, 3_000, year);

        assert!(
            !scene(&facts, &Verdicts::of(&facts))
                .unwrap()
                .steps
                .iter()
                .any(|step| { matches!(step, Step::Choice(_)) })
        );
        assert_eq!(texts_of(&facts), [
            "Your agents ran 3,000 commands in 2026.",
            "You didn't run any yourself.",
            "[Agents: 3,000 commands (8.8/day)]",
            "~~~",
            "Archetype:",
            "PROMPT ENGINEER",
            "Agents ran most of your commands.\nYou don't need to touch your shell anymore.",
            "ls is just one API call away.",
        ]);
    }

    /// The agents' only line counts their commands with the right noun.
    #[rstest]
    #[case::one(1, "Your agents ran 1 command in 2026.")]
    #[case::several(40, "Your agents ran 40 commands in 2026.")]
    fn agents_only_line_cases(year: WrappedYear, #[case] agent: u64, #[case] expected: &str) {
        let texts = texts_of(&thin(0, agent, year));
        assert_eq!(texts[0], expected, "{texts:#?}");
    }

    /// Below the minimum for a commands archetype, the scene tells the totals without revealing
    /// an archetype.
    #[rstest]
    #[case::user_alone(49, 0)]
    #[case::agents_alone(0, 49)]
    #[case::both(30, 19)]
    fn thin_totals_reveal_no_archetype(year: WrappedYear, #[case] user: u64, #[case] agent: u64) {
        let facts = thin(user, agent, year);
        let scene = scene(&facts, &Verdicts::of(&facts)).expect("somebody ran commands");

        assert!(!scene.steps.iter().any(|step| matches!(step, Step::Engulf(_))), "{scene:#?}");
        assert_eq!(scene.ending, Ending::WaitForKey);
    }

    #[rstest]
    fn totals_need_commands(year: WrappedYear) {
        let mut facts = DemoProfile::Artisan.facts(year);
        facts.history.user = AuthorStats::default();
        facts.history.agent = AuthorStats::default();
        assert!(scene(&facts, &Verdicts::of(&facts)).is_none());
    }
}
