//! The terminal age: the viewer guesses its range, and then the age lands with the habits that
//! explain it.

use super::archetype::reveal_name;
use crate::command::client::wrapped::facts::Facts;
use crate::command::client::wrapped::player::palette::Floods;
use crate::command::client::wrapped::player::prose::{Prose, prose};
use crate::command::client::wrapped::player::script::{
    Choice, ChoiceOption, Ending, Reveals, Scene, Step,
};
use crate::command::client::wrapped::player::timing::AUTO_ADVANCE;
use crate::command::client::wrapped::verdict::Verdicts;
use crate::command::client::wrapped::verdict::age::{
    AgeRange, GuessResult, HabitDirection, Habits,
};

/// The scene that asks the viewer to guess the range of the terminal age and then reveals the
/// age, or `None` if the user's tools don't give an age.
///
/// The age's flood engulfs the guess once the viewer has answered and the reaction has held, and the age lands on a screen of its own, with something as
/// old as the age. The user's own habits that explain the age follow, if the user has any, with
/// a paragraph for each list of habits.
pub fn scene(_facts: &Facts, verdicts: &Verdicts) -> Option<Scene> {
    let age = verdicts.age.as_ref()?;
    let mut steps = vec![
        Step::Heading(prose!("Terminal age")),
        Step::Blank,
        Step::Line(prose!("||It's time to reveal your *terminal age*.")),
        Step::Line(prose!("|How old do you think your terminal activity makes you look?")),
        Step::Blank,
        Step::Choice(guess(age.range)),
    ];
    steps.extend(reveal_name(age.age, Floods::full_color().age, Reveals::TerminalAge));
    steps.extend([
        Step::Blank,
        Step::Line(prose!("||That's the same age as {thing}.", thing = age.same_age_as)),
    ]);
    for habits in age.habits.iter().filter_map(habits_line) {
        steps.extend([Step::Blank, Step::Line(habits)]);
    }
    Some(Scene {
        name: "terminal age",
        steps,
        ending: Ending::AdvanceAfterAnswer(AUTO_ADVANCE),
    })
}

/// The age ranges in [`AgeRange`] order, each followed by how close it was to `actual`.
fn guess(actual: AgeRange) -> Choice {
    let option = |guess: AgeRange| ChoiceOption {
        label: label(guess).to_owned(),
        then: vec![Step::Blank, Step::Reveal {
            lead: None,
            prose: reaction(actual.judge(guess)),
            flood: None,
        }],
        action: None,
    };
    Choice {
        options: AgeRange::ALL.map(option).into(),
    }
}

const fn label(range: AgeRange) -> &'static str {
    match range {
        AgeRange::Under25 => "Under 25",
        AgeRange::From25To44 => "25–44",
        AgeRange::From45To64 => "45–64",
        AgeRange::Over65 => "65+",
    }
}

fn reaction(result: GuessResult) -> Prose {
    match result {
        GuessResult::SpotOn => prose!("**Spot on!**"),
        GuessResult::Almost => prose!("*Almost.*"),
        GuessResult::NotQuite => prose!("*Not quite.*"),
    }
}

/// The line that lists the habits, such as "Your oldest habits: `sed` (1974), `make` (1976)", or
/// `None` if there aren't any.
fn habits_line(habits: &Habits) -> Option<Prose> {
    let superlative = match habits.direction {
        HabitDirection::Oldest => "oldest",
        HabitDirection::Youngest => "youngest",
    };
    let line = match habits.tools.as_slice() {
        [] => return None,
        [one] => prose!(
            "||Your {which} habit: `{tool}` ({year})",
            which = superlative,
            tool = one.tool,
            year = one.year,
        ),
        [one, two] => prose!(
            "||Your {which} habits: `{first}` ({first_year}), `{second}` ({second_year})",
            which = superlative,
            first = one.tool,
            first_year = one.year,
            second = two.tool,
            second_year = two.year,
        ),
        [one, two, three, ..] => prose!(
            "||Your {which} habits: `{first}` ({first_year}), `{second}` ({second_year}), \
             `{third}` ({third_year})",
            which = superlative,
            first = one.tool,
            first_year = one.year,
            second = two.tool,
            second_year = two.year,
            third = three.tool,
            third_year = three.year,
        ),
    };
    Some(line)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use ratatui::layout::Rect;
    use rstest::{fixture, rstest};

    use super::*;
    use crate::command::client::wrapped::content::tool_years::{ToolKind, ToolYear};
    use crate::command::client::wrapped::demo::DemoProfile;
    use crate::command::client::wrapped::period::WrappedYear;
    use crate::command::client::wrapped::player::compose::{Composition, TimedCell};
    use crate::command::client::wrapped::player::draw::{PROMPT_CHOOSE, PROMPT_REVEAL_AGE};
    use crate::command::client::wrapped::player::playback::{Input, Player, Transition};
    use crate::command::client::wrapped::player::prose::{Piece, Role};
    use crate::command::client::wrapped::player::script::Engulf;
    use crate::command::client::wrapped::verdict::age::TerminalAge;

    const SED: ToolYear = ToolYear {
        tool: "sed",
        year: 1974,
        kind: ToolKind::Program,
    };
    const MAKE: ToolYear = ToolYear {
        tool: "make",
        year: 1976,
        kind: ToolKind::Program,
    };
    const SSH: ToolYear = ToolYear {
        tool: "ssh",
        year: 1995,
        kind: ToolKind::Program,
    };
    const UV: ToolYear = ToolYear {
        tool: "uv",
        year: 2024,
        kind: ToolKind::Program,
    };
    const BUN: ToolYear = ToolYear {
        tool: "bun",
        year: 2021,
        kind: ToolKind::Program,
    };

    #[fixture]
    fn year() -> WrappedYear {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        WrappedYear::resolve(Some(2026), &now).unwrap()
    }

    /// A terminal age of `age` whose only list of habits is `tools`, in the direction that the age
    /// implies.
    fn aged(age: u8, tools: &[ToolYear]) -> TerminalAge {
        let direction = if age >= 50 {
            HabitDirection::Oldest
        } else {
            HabitDirection::Youngest
        };
        let habits = Habits {
            direction,
            tools: tools.to_vec(),
        };
        TerminalAge {
            age,
            same_age_as: "the World Wide Web",
            habits: if tools.is_empty() {
                Vec::new()
            } else {
                vec![habits]
            },
            range: AgeRange::of(age),
        }
    }

    /// The scene for `age`, with the rest of the facts from a demo profile.
    fn scene_of(age: TerminalAge, year: WrappedYear) -> Scene {
        let facts = DemoProfile::Typical.facts(year);
        let mut verdicts = Verdicts::of(&facts);
        verdicts.age = Some(age);
        scene(&facts, &verdicts).expect("the user has a terminal age")
    }

    /// The text of a step: a reveal after its lead, a choice's labels in parentheses, and an
    /// engulf as `~~~`.
    fn text(step: &Step) -> Option<String> {
        match step {
            Step::Heading(prose) | Step::Line(prose) => Some(prose.to_string()),
            Step::Reveal { lead, prose, .. } => {
                Some(lead.iter().chain([prose]).map(ToString::to_string).collect())
            }
            Step::Choice(choice) => {
                let labels: Vec<&str> =
                    choice.options.iter().map(|option| option.label.as_str()).collect();
                Some(format!("({})", labels.join(" | ")))
            }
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

    /// The text of each row of the screen that has text on it, from the top.
    fn rows(composition: &Composition) -> Vec<String> {
        let mut cells: Vec<&TimedCell> = composition.cells.iter().collect();
        cells.sort_by_key(|cell| (cell.y, cell.x));
        let text = |cells: &[&TimedCell]| cells.iter().map(|cell| cell.symbol.as_str()).collect();
        cells.chunk_by(|a, b| a.y == b.y).map(text).collect()
    }

    /// The text on the row of the screen that shows `needle`.
    fn row_showing(composition: &Composition, needle: &str) -> String {
        let rows = rows(composition);
        let row = rows.iter().find(|row| row.contains(needle));
        row.unwrap_or_else(|| panic!("{needle:?} isn't on the screen: {rows:#?}")).clone()
    }

    /// Whether a row of the screen shows `needle`.
    fn shows(player: &Player, needle: &str) -> bool {
        rows(player.view().composition).iter().any(|row| row.contains(needle))
    }

    #[rstest]
    fn age_prose(year: WrappedYear) {
        let scene = scene_of(aged(71, &[SED, MAKE, SSH]), year);

        assert_eq!(texts(&scene.steps), [
            "Terminal age",
            "It's time to reveal your terminal age.",
            "How old do you think your terminal activity makes you look?",
            "(Under 25 | 25–44 | 45–64 | 65+)",
            "~~~",
            "Your terminal age is 71.",
            "That's the same age as the World Wide Web.",
            "Your oldest habits: sed (1974), make (1976), ssh (1995)",
        ]);
        assert_eq!(scene.ending, Ending::AdvanceAfterAnswer(AUTO_ADVANCE));
    }

    #[rstest]
    #[case::spot_on(30, AgeRange::From25To44, "Spot on!")]
    #[case::spot_on_youngest(12, AgeRange::Under25, "Spot on!")]
    #[case::spot_on_oldest(97, AgeRange::Over65, "Spot on!")]
    #[case::one_range_younger(50, AgeRange::From25To44, "Almost.")]
    #[case::one_range_older(30, AgeRange::From45To64, "Almost.")]
    #[case::just_under_a_boundary(24, AgeRange::From25To44, "Almost.")]
    #[case::two_ranges_older(20, AgeRange::From45To64, "Not quite.")]
    #[case::two_ranges_younger(70, AgeRange::From25To44, "Not quite.")]
    #[case::opposite_ends(90, AgeRange::Under25, "Not quite.")]
    fn age_reaction_cases(
        year: WrappedYear,
        #[case] age: u8,
        #[case] guess: AgeRange,
        #[case] expected: &str,
    ) {
        let scene = scene_of(aged(age, &[SED]), year);
        let choice = choice(&scene);
        let index = AgeRange::ALL.iter().position(|&range| range == guess).unwrap();

        assert_eq!(texts(&choice.options[index].then), [expected]);
        assert!(choice.options.iter().all(|option| option.action.is_none()));
    }

    #[rstest]
    #[case::three_oldest(71, &[SED, MAKE, SSH], "Your oldest habits: sed (1974), make (1976), ssh (1995)")]
    #[case::two_youngest(19, &[UV, BUN], "Your youngest habits: uv (2024), bun (2021)")]
    #[case::one_oldest(88, &[SED], "Your oldest habit: sed (1974)")]
    #[case::one_youngest(15, &[UV], "Your youngest habit: uv (2024)")]
    fn habits_line_cases(
        year: WrappedYear,
        #[case] age: u8,
        #[case] tools: &[ToolYear],
        #[case] expected: &str,
    ) {
        let scene = scene_of(aged(age, tools), year);

        let texts = texts(&scene.steps);
        assert_eq!(texts.last().map(String::as_str), Some(expected), "{texts:#?}");
    }

    /// A middle-aged user sees both lists of habits, each in a paragraph of its own, in the order
    /// of the verdict.
    #[rstest]
    #[case::young_first(
        35,
        [HabitDirection::Youngest, HabitDirection::Oldest],
        ["Your youngest habits: uv (2024), bun (2021)", "Your oldest habits: sed (1974), make (1976)"]
    )]
    #[case::old_first(
        45,
        [HabitDirection::Oldest, HabitDirection::Youngest],
        ["Your oldest habits: sed (1974), make (1976)", "Your youngest habits: uv (2024), bun (2021)"]
    )]
    fn both_habit_lines(
        year: WrappedYear,
        #[case] age: u8,
        #[case] directions: [HabitDirection; 2],
        #[case] expected: [&str; 2],
    ) {
        let list = |direction: HabitDirection| Habits {
            direction,
            tools: match direction {
                HabitDirection::Oldest => vec![SED, MAKE],
                HabitDirection::Youngest => vec![UV, BUN],
            },
        };
        let mut age = aged(age, &[]);
        age.habits = directions.map(list).into();

        let scene = scene_of(age, year);

        let texts = texts(&scene.steps);
        assert_eq!(texts[texts.len() - 2..], expected, "{texts:#?}");
        let ends_in_paragraphs = matches!(scene.steps.as_slice(), [
            ..,
            Step::Blank,
            Step::Line(_),
            Step::Blank,
            Step::Line(_)
        ]);
        assert!(ends_in_paragraphs, "{:#?}", scene.steps);
    }

    /// Without any habits of the user's own, the scene ends on the thing that is as old as the
    /// age.
    #[rstest]
    fn an_age_without_habits_ends_on_its_same_age(year: WrappedYear) {
        let scene = scene_of(aged(19, &[]), year);

        let texts = texts(&scene.steps);
        let expected = "That's the same age as the World Wide Web.";
        assert_eq!(texts.last().map(String::as_str), Some(expected), "{texts:#?}");
    }

    /// The tools of the habits show as code, and nothing else on the line stands out.
    #[rstest]
    fn habits_show_tools_as_code(year: WrappedYear) {
        let scene = scene_of(aged(71, &[SED, MAKE, SSH]), year);
        let Some(Step::Line(habits)) = scene.steps.last() else {
            panic!("the scene ends with the habits: {:#?}", scene.steps)
        };

        let styled: Vec<(&str, Role)> = habits
            .pieces()
            .iter()
            .filter_map(|piece| match piece {
                Piece::Text { text, role } if *role != Role::Plain => Some((text.as_str(), *role)),
                _ => None,
            })
            .collect();
        assert_eq!(styled, [("sed", Role::Code), ("make", Role::Code), ("ssh", Role::Code)]);
    }

    /// The age's flood engulfs the guess, and the age is the only value on its line.
    #[rstest]
    fn age_lands_on_its_flood(year: WrappedYear) {
        let scene = scene_of(aged(42, &[UV]), year);
        let mut engulfed = scene.steps.iter().skip_while(|step| !matches!(step, Step::Engulf(_)));
        let Some(Step::Engulf(engulf)) = engulfed.next() else {
            panic!("the age's flood engulfs the guess: {:#?}", scene.steps)
        };
        assert_eq!(*engulf, Engulf {
            flood: Floods::full_color().age,
            reveals: Reveals::TerminalAge,
        });
        let Some(Step::Reveal { prose, flood, .. }) =
            engulfed.find(|step| matches!(step, Step::Reveal { .. }))
        else {
            panic!("the age lands: {:#?}", scene.steps)
        };

        assert_eq!(*flood, None);
        let values: Vec<&str> = prose
            .pieces()
            .iter()
            .filter_map(|piece| match piece {
                Piece::Text {
                    text,
                    role: Role::Value,
                } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(values, ["42"]);
    }

    /// The guess waits for Enter. Once answered, the reaction holds without a prompt, and then the
    /// age's flood engulfs the guess without a key. The age then reads as one line.
    #[rstest]
    fn age_reveal_plays_through(year: WrappedYear) {
        const LONG: Duration = Duration::from_secs(60);
        let scene = scene_of(aged(42, &[UV]), year);
        let mut player = Player::new(vec![scene], Rect::new(0, 0, 80, 24));
        let prompt = |player: &Player| player.view().prompt.map(|prompt| prompt.text);

        player.tick(LONG);
        assert_eq!(prompt(&player), Some(PROMPT_CHOOSE));
        player.input(Input::Next);
        player.tick(LONG);
        assert_eq!(prompt(&player), Some(PROMPT_CHOOSE), "Space doesn't pick a range");
        player.input(Input::Confirm);
        player.tick(AUTO_ADVANCE / 2);
        assert!(shows(&player, "Almost."));
        assert_eq!(prompt(&player), None);
        assert!(player.view().leaving.is_none());

        player.tick(AUTO_ADVANCE);
        let transition = player.view().leaving.map(|leaving| leaving.transition);
        assert!(matches!(transition, Some(Transition::Engulf(_))), "{transition:?}");
        player.tick(LONG);
        let row = row_showing(player.view().composition, "42");
        assert_eq!(row.trim(), "Your terminal age is 42.");
    }

    /// Only the answered guess screen moves on by itself. The screen with the age and the habits
    /// waits for a key.
    #[rstest]
    fn the_age_and_habits_wait_for_a_key(year: WrappedYear) {
        const LONG: Duration = Duration::from_secs(60);
        let scene = scene_of(aged(42, &[UV]), year);
        let mut player = Player::new(vec![scene], Rect::new(0, 0, 80, 24));
        player.tick(LONG);
        player.input(Input::Confirm);
        player.tick(LONG);
        player.tick(LONG);

        assert!(shows(&player, "Your terminal age is 42."));
        assert!(shows(&player, "Your youngest habit"));
        assert!(player.view().leaving.is_none());
        assert!(player.view().prompt.is_some());
    }

    /// Going back past the answered guess clears the answer, so the guess asks again when the
    /// viewer comes back. The reaction then follows the new answer, and the age's flood engulfs
    /// the newly answered guess.
    #[rstest]
    fn rewinding_past_the_age_guess_asks_again(year: WrappedYear) {
        const LONG: Duration = Duration::from_secs(60);
        let before = Scene {
            name: "before",
            steps: vec![Step::Line(prose!("Before the guess"))],
            ending: Ending::WaitForKey,
        };
        let scene = scene_of(aged(42, &[UV]), year);
        let mut player = Player::new(vec![before, scene], Rect::new(0, 0, 80, 24));
        let press = |player: &mut Player, input| {
            player.input(input);
            player.tick(LONG);
        };
        let prompt = |player: &Player| player.view().prompt.map(|prompt| prompt.text);

        player.tick(LONG);
        press(&mut player, Input::Next);
        assert_eq!(prompt(&player), Some(PROMPT_CHOOSE));
        player.input(Input::Confirm);
        player.tick(AUTO_ADVANCE / 2);
        assert!(shows(&player, "Almost."), "Under 25 is one range younger than 42");
        player.tick(LONG);
        assert!(shows(&player, "Your terminal age is 42."));

        // Back from the age onto the guess, which keeps its answer, and back past the guess.
        press(&mut player, Input::Left);
        assert_eq!(prompt(&player), Some(PROMPT_REVEAL_AGE));
        assert!(shows(&player, "Almost."));
        press(&mut player, Input::Left);
        assert!(shows(&player, "Before the guess"));

        press(&mut player, Input::Next);
        assert_eq!(prompt(&player), Some(PROMPT_CHOOSE));
        assert!(!shows(&player, "Almost."));
        press(&mut player, Input::Right);
        player.input(Input::Confirm);
        player.tick(AUTO_ADVANCE / 2);
        assert!(shows(&player, "Spot on!"));
        assert!(!shows(&player, "Almost."));

        player.tick(AUTO_ADVANCE);
        let transition = player.view().leaving.map(|leaving| leaving.transition);
        assert!(matches!(transition, Some(Transition::Engulf(_))), "{transition:?}");
        player.tick(LONG);
        assert!(shows(&player, "Your terminal age is 42."));
    }

    #[rstest]
    fn age_needs_an_age(year: WrappedYear) {
        let facts = DemoProfile::Typical.facts(year);
        let mut verdicts = Verdicts::of(&facts);
        verdicts.age = None;

        assert!(scene(&facts, &verdicts).is_none());
    }
}
