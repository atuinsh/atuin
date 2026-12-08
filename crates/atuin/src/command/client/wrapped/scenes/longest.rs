//! The longest command that the user ran in the year, and a dare to type it again.

use atuin_common::secrets;

use crate::command::client::wrapped::facts::Facts;
use crate::command::client::wrapped::player::game::TypingGame;
use crate::command::client::wrapped::player::prose::prose;
use crate::command::client::wrapped::player::script::{
    Choice, ChoiceOption, Ending, Scene, Step, Wrap,
};
use crate::command::client::wrapped::player::timing::GAME_AFTER;
use crate::command::client::wrapped::verdict::Verdicts;

/// The scene that shows the longest command and dares the viewer to type it again, or `None` if
/// the user doesn't have a longest command.
///
/// Every answer to the dare leads to the typing game, and the scene advances by itself once the
/// game is over.
pub fn scene(facts: &Facts, _verdicts: &Verdicts) -> Option<Scene> {
    let longest = facts.history.longest_command.as_deref()?;
    // The demo path's facts aren't redacted on load, so the scene redacts the built-in secrets.
    let game = TypingGame::new(secrets::redact(longest).into_owned());
    let steps = vec![
        Step::Line(prose!("The *longest* command you ran in {year} was|", year = facts.year.year)),
        Step::Boxed {
            prose: prose!("`{command}`", command = game.target),
            wrap: Wrap::Graphemes,
        },
        Step::Blank,
        Step::Line(prose!("||That's a lot of typing.|")),
        Step::Line(prose!("Think you can do it again?")),
        Step::Blank,
        Step::Choice(dare(game)),
    ];
    Some(Scene {
        name: "longest command",
        steps,
        ending: Ending::AutoAdvance(GAME_AFTER),
    })
}

/// The answers to the dare, which all spring the game on the viewer at once.
fn dare(game: TypingGame) -> Choice {
    let option = |label: &str, game: TypingGame| ChoiceOption {
        label: label.to_owned(),
        then: vec![Step::Game(game)],
        action: None,
    };
    Choice {
        options: vec![
            option("Yes", game.clone()),
            option("No", game.clone()),
            option("What?", game),
        ],
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::time::Duration;

    use clap::ValueEnum as _;
    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use ratatui::buffer::{Buffer, Cell};
    use ratatui::layout::Rect;
    use rstest::{fixture, rstest};
    use unicode_segmentation::UnicodeSegmentation as _;
    use unicode_width::UnicodeWidthStr as _;

    use super::*;
    use crate::command::client::wrapped::demo::DemoProfile;
    use crate::command::client::wrapped::facts::history::LONGEST_COMMAND_MAX;
    use crate::command::client::wrapped::period::WrappedYear;
    use crate::command::client::wrapped::player::compose::{BOX_ROOM, compose, tallest};
    use crate::command::client::wrapped::player::draw::{draw_stage, prompt_line};
    use crate::command::client::wrapped::player::game::{GameState, draw_game, time_allowed};
    use crate::command::client::wrapped::player::palette::{ColorDepth, Palette};
    use crate::command::client::wrapped::player::playback::{Input, InputMode, Player, Transition};
    use crate::command::client::wrapped::player::timing::GAME_AFTER;

    #[fixture]
    fn year() -> WrappedYear {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        WrappedYear::resolve(Some(2026), &now).unwrap()
    }

    /// The scene for `command`, with the rest of the facts from a demo profile.
    fn scene_of(command: Option<&str>, year: WrappedYear) -> Option<Scene> {
        let mut facts = DemoProfile::Typical.facts(year);
        facts.history.longest_command = command.map(str::to_owned);
        scene(&facts, &Verdicts::of(&facts))
    }

    /// The text of the scene's lines and boxes, with the text of a box in brackets.
    fn texts(steps: &[Step]) -> Vec<String> {
        let text = |step: &Step| match step {
            Step::Line(prose) => Some(prose.to_string()),
            Step::Boxed { prose, .. } => Some(format!("[{prose}]")),
            _ => None,
        };
        steps.iter().filter_map(text).collect()
    }

    fn dare(scene: &Scene) -> &Choice {
        let mut choices = scene.steps.iter().filter_map(|step| match step {
            Step::Choice(choice) => Some(choice),
            _ => None,
        });
        choices.next_back().expect("the scene asks for a dare")
    }

    #[rstest]
    fn scene_shows_the_command_in_full(year: WrappedYear) {
        let command = "kubectl get pods -A --field-selector=status.phase!=Running -o wide";
        let scene = scene_of(Some(command), year).expect("the user has a longest command");

        assert_eq!(texts(&scene.steps), [
            "The longest command you ran in 2026 was",
            &format!("[{command}]"),
            "That's a lot of typing.",
            "Think you can do it again?",
        ]);
        let labels: Vec<&str> =
            dare(&scene).options.iter().map(|option| option.label.as_str()).collect();
        assert_eq!(labels, ["Yes", "No", "What?"]);
        assert_eq!(scene.ending, Ending::AutoAdvance(GAME_AFTER));
    }

    #[rstest]
    fn every_choice_leads_to_the_game(year: WrappedYear) {
        let command = "cargo test --workspace";
        let scene = scene_of(Some(command), year).expect("the user has a longest command");

        for option in &dare(&scene).options {
            let label = &option.label;
            let [Step::Game(game)] = option.then.as_slice() else {
                panic!("{label} doesn't lead straight to the game: {:#?}", option.then);
            };
            assert_eq!(game.target, command);
            assert_eq!(game.allowed, time_allowed(command));
        }
    }

    /// The game springs on the viewer as soon as the viewer answers the dare, with any answer.
    #[rstest]
    fn dare_leads_straight_to_the_game(year: WrappedYear, #[values(1, 2, 3)] number: u8) {
        let scene = scene_of(Some("ls -la"), year).expect("the user has a longest command");
        let mut player = Player::new(vec![scene], Rect::new(0, 0, 80, 24));
        player.tick(Duration::from_secs(60));
        assert_eq!(player.input_mode(), InputMode::Playback, "the dare waits for an answer");
        assert!(player.view().leaving.is_none());

        player.input(Input::Number(number));
        player.tick(Duration::ZERO);
        assert_eq!(player.input_mode(), InputMode::Typing, "the game holds the screen");
        let view = player.view();
        let leaving = view.leaving.as_ref().expect("the dare dissolves into the game");
        assert_eq!(leaving.transition, Transition::Dissolve);
    }

    #[rstest]
    fn without_a_longest_command_there_is_no_scene(year: WrappedYear) {
        assert!(scene_of(None, year).is_none());
    }

    #[rstest]
    fn command_is_redacted(year: WrappedYear) {
        let token = "ghp_a1B2c3D4e5a1B2c3D4e5a1B2c3D4e5a1B2c3";
        let command = format!("curl -H 'Authorization: Bearer {token}' https://api.github.com");
        let scene = scene_of(Some(&command), year).expect("the user has a longest command");

        let shown = texts(&scene.steps).join("\n");
        assert!(!shown.contains(token), "{shown}");
        for option in &dare(&scene).options {
            let Some(Step::Game(game)) = option.then.last() else {
                panic!("{} doesn't lead to the game", option.label);
            };
            assert!(!game.target.contains(token), "{}", game.target);
        }
    }

    /// The game fits on the smallest screen for every demo profile: the whole command shows in
    /// its box, and nothing reaches the prompt line.
    #[rstest]
    fn game_fits_for_every_demo_profile(year: WrappedYear) {
        let area = Rect::new(0, 0, 80, 24);
        let palette = Palette::new(ColorDepth::TrueColor);
        for &profile in DemoProfile::value_variants() {
            let facts = profile.facts(year.clone());
            let Some(scene) = scene(&facts, &Verdicts::of(&facts)) else {
                continue;
            };
            let Some(Step::Game(game)) = dare(&scene).options[0].then.last() else {
                panic!("{profile:?} has no game");
            };
            let mut state = GameState::new(game);
            state.tick(game.allowed);
            let mut buf = Buffer::empty(area);
            draw_stage(&palette, area, &mut buf);
            draw_game(&state, game, &palette, area, &mut buf);

            // The command breaks between graphemes, so its rows join once the frame's edges and
            // the spaces are gone.
            let shown: String = buf
                .content
                .iter()
                .map(Cell::symbol)
                .filter(|symbol| !symbol.trim().is_empty() && !"│╭╮╰╯─".contains(symbol))
                .collect();
            let command: String = game.target.split_whitespace().collect();
            assert!(shown.contains(&command), "{profile:?} cuts {command:?}");
            let prompt = prompt_line(area);
            let blank = (0..area.width).all(|x| buf[(x, prompt.y)].symbol() == " ");
            assert!(blank, "{profile:?} reaches the prompt line");
        }
    }

    #[rstest]
    fn longest_command_fits(year: WrappedYear) {
        let area = Rect::new(0, 0, 80, 24);
        let command = "x".repeat(LONGEST_COMMAND_MAX);
        let scene = scene_of(Some(&command), year).expect("the user has a longest command");

        let composition = compose(&scene.steps, &[], area);
        let [frame] = composition.frames.as_slice() else {
            panic!("expected one frame: {:#?}", composition.frames);
        };
        assert!(frame.rect.height > 3, "the command wraps: {:?}", frame.rect);
        let prompt = prompt_line(area);
        assert!(tallest(&scene.steps, area) < prompt.y, "{:?}", frame.rect);
        assert!(composition.cells.iter().all(|cell| cell.y < prompt.y));
    }

    #[rstest]
    fn ancient_command_wraps_over_several_rows(year: WrappedYear) {
        let facts = DemoProfile::Ancient.facts(year);
        let command = facts.history.longest_command.expect("the profile has a longest command");
        assert!(command.width() > 2 * usize::from(BOX_ROOM), "{command:?}");
    }

    /// Each demo profile's command is one that the facts could pick, and that redacting leaves as
    /// it is.
    #[rstest]
    fn demo_commands_could_be_longest_commands(year: WrappedYear) {
        for &profile in DemoProfile::value_variants() {
            let command = profile.facts(year.clone()).history.longest_command;
            let command = command.unwrap_or_else(|| panic!("{profile:?} has no longest command"));
            assert!(!command.contains('\n'), "{profile:?}: {command:?}");
            assert!(command.graphemes(true).count() <= LONGEST_COMMAND_MAX, "{profile:?}");
            assert!(!secrets::contains_secret(&command), "{profile:?}: {command:?}");
            assert!(matches!(secrets::redact(&command), Cow::Borrowed(_)), "{profile:?}");
        }
    }
}
