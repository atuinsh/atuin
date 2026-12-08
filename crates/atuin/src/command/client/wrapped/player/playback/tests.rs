use std::cmp::Ordering;
use std::fmt::Write as _;
use std::time::Duration;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use rstest::{fixture, rstest};

use super::{Input, InputMode, Outcome, Player, PromptPlace, Transition, View, Waiting};
use crate::command::client::wrapped::player::compose::{Composition, Playhead, TimedCell};
use crate::command::client::wrapped::player::draw::{
    PROMPT_CHOOSE, PROMPT_CONTINUE, PROMPT_FINAL, PROMPT_REVEAL_AGE, PROMPT_REVEAL_ARCHETYPE,
    PROMPT_REVEAL_SLEEP, PROMPT_SKIP, PROMPT_START, draw_composition,
};
use crate::command::client::wrapped::player::game::{GamePhase, Stroke, TypingGame};
use crate::command::client::wrapped::player::palette::{ColorDepth, Floods, Palette};
use crate::command::client::wrapped::player::prose::{Prose, prose};
use crate::command::client::wrapped::player::script::{
    Action, Choice, ChoiceOption, Ending, Engulf, Flood, Reveals, Scene, Step, Wrap,
};
use crate::command::client::wrapped::player::timing::{
    CHOICE_ARM, FINALE_GAP, FINALE_LEAVE, FLOOD, GAME_AFTER, GAME_COUNT, GAME_COUNT_FROM,
    GAME_ENDING, GAME_GET_READY, GAME_GO, LEAVE, PROMPT_FADE, SCENE_GAP, SCENE_LEAVE,
};

/// Longer than any screen in these tests takes to play.
const LONG: Duration = Duration::from_secs(60);

const START: Playhead = Playhead {
    segment: 0,
    elapsed: Duration::ZERO,
};

/// A playhead past every segment, which shows a composition complete.
const COMPLETE: Playhead = Playhead {
    segment: usize::MAX,
    elapsed: Duration::MAX,
};

#[fixture]
fn area() -> Rect {
    Rect::new(0, 0, 80, 24)
}

fn line(text: &str) -> Step {
    Step::Line(Prose::parse(text, &[]))
}

fn scene(name: &'static str, steps: Vec<Step>) -> Scene {
    Scene {
        name,
        steps,
        ending: Ending::WaitForKey,
    }
}

fn auto_scene(name: &'static str, steps: Vec<Step>, delay: Duration) -> Scene {
    Scene {
        name,
        steps,
        ending: Ending::AutoAdvance(delay),
    }
}

fn option(label: &str, then: Vec<Step>) -> ChoiceOption {
    ChoiceOption {
        label: label.to_owned(),
        then,
        action: None,
    }
}

fn choice(options: Vec<ChoiceOption>) -> Step {
    Step::Choice(Choice { options })
}

/// The rows of text that `composition` shows as of `playhead`, trimmed and without blank rows.
fn text(composition: &Composition, playhead: Playhead) -> String {
    let mut buf = Buffer::empty(Rect::new(0, 0, 120, 40));
    let palette = Palette::new(ColorDepth::TrueColor);
    draw_composition(composition, &playhead, &palette, &mut buf);
    let mut text = String::new();
    for y in 0..buf.area.height {
        let mut row = String::new();
        for x in 0..buf.area.width {
            row.push_str(buf[(x, y)].symbol());
        }
        let row = row.trim();
        if !row.is_empty() {
            writeln!(text, "{row}").expect("writing to a String can't fail");
        }
    }
    text
}

fn shown(view: &View<'_>) -> String {
    text(view.composition, view.playhead)
}

/// The text of the prompt in `view`, if there's one.
fn prompt(view: &View<'_>) -> Option<&'static str> {
    view.prompt.map(|prompt| prompt.text)
}

/// The cells that have appeared in the view.
fn revealed(view: &View<'_>) -> usize {
    let playhead = view.playhead;
    let has_appeared = |cell: &&TimedCell| match cell.segment.cmp(&playhead.segment) {
        Ordering::Less => true,
        Ordering::Equal => cell.at <= playhead.elapsed,
        Ordering::Greater => false,
    };
    view.composition.cells.iter().filter(has_appeared).count()
}

/// Finishes any leave, and plays the current segment to its end.
fn play_out(player: &mut Player) {
    player.tick(LEAVE + LONG);
}

/// Presses `input` after a pause that is long enough for any choice to take the press as
/// deliberate.
fn press(player: &mut Player, input: Input) -> Outcome {
    player.tick(CHOICE_ARM);
    player.input(input)
}

/// The row of `text` that contains `needle`.
fn row_of(text: &str, needle: &str) -> usize {
    text.lines()
        .position(|row| row.contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} isn't in {text:?}"))
}

#[rstest]
fn next_skips_typing_then_advances(area: Rect, #[values(Input::Next, Input::Right)] key: Input) {
    let mut player = Player::new(
        vec![
            scene("first", vec![line("Typed words"), Step::WaitForKey, line("More words")]),
            scene("second", vec![line("Next scene")]),
        ],
        area,
    );
    player.tick(Duration::from_millis(50));
    assert!(!shown(&player.view()).contains("Typed words"));

    player.input(key);
    let view = player.view();
    let end = view.composition.segments[0].duration;
    assert_eq!(view.playhead, Playhead {
        segment: 0,
        elapsed: end
    });
    assert!(shown(&view).contains("Typed words"));

    player.input(key);
    assert_eq!(player.view().playhead, Playhead {
        segment: 1,
        elapsed: Duration::ZERO
    });
    player.input(key);
    assert!(shown(&player.view()).contains("More words"));

    player.input(key);
    let view = player.view();
    let leaving = view.leaving.expect("the first scene leaves");
    assert_eq!(leaving.elapsed, Duration::ZERO);
    assert!(text(leaving.composition, COMPLETE).contains("More words"));
    assert_eq!(view.playhead, START);
    assert!(text(view.composition, COMPLETE).contains("Next scene"));
}

#[rstest]
fn left_goes_back_complete(area: Rect) {
    let mut player = Player::new(
        vec![
            scene("question", vec![
                line("Opening words"),
                Step::NewScreen,
                line("Pick one"),
                choice(vec![
                    option("Yes", vec![line("You said yes")]),
                    option("No", vec![line("You said no")]),
                ]),
            ]),
            scene("after", vec![line("Next scene")]),
        ],
        area,
    );
    player.tick(Duration::from_millis(50));
    player.input(Input::Left);
    assert_eq!(player.view().playhead, Playhead {
        segment: 0,
        elapsed: Duration::from_millis(50)
    });

    play_out(&mut player);
    player.input(Input::Next);
    play_out(&mut player);
    player.input(Input::Number(2));
    play_out(&mut player);
    player.input(Input::Next);
    player.tick(LEAVE + Duration::from_millis(50));
    assert!(!shown(&player.view()).contains("Next scene"));

    player.input(Input::Left);
    let view = player.view();
    assert!(view.leaving.is_none());
    let last = view.composition.segments.len() - 1;
    assert_eq!(view.playhead, Playhead {
        segment: last,
        elapsed: view.composition.segments[last].duration
    });
    let back = shown(&view);
    assert!(back.contains("Pick one") && back.contains("You said no"), "{back}");
    assert!(!back.contains("You said yes") && !back.contains("Opening words"), "{back}");
    assert_eq!(view.selection, None);
    assert_eq!(prompt(&view), Some(PROMPT_CONTINUE));

    player.input(Input::Next);
    player.tick(LEAVE);
    let view = player.view();
    assert_eq!(view.playhead, START);
    assert!(text(view.composition, COMPLETE).contains("Next scene"));
}

#[rstest]
fn left_goes_to_the_previous_screen(area: Rect) {
    let mut player = Player::new(
        vec![
            scene("before", vec![line("Before")]),
            scene("two screens", vec![
                line("First half"),
                Step::WaitForKey,
                line("More"),
                Step::NewScreen,
                line("Second half"),
            ]),
        ],
        area,
    );
    play_out(&mut player);
    player.input(Input::Next);
    play_out(&mut player);
    player.input(Input::Next);
    play_out(&mut player);
    player.input(Input::Next);
    player.tick(LEAVE + Duration::from_millis(50));

    player.input(Input::Left);
    let view = player.view();
    let last = view.composition.segments.len() - 1;
    assert_eq!(view.playhead, Playhead {
        segment: last,
        elapsed: view.composition.segments[last].duration
    });
    assert_eq!(shown(&view), "First half\nMore\n");
    assert_eq!(prompt(&view), Some(PROMPT_CONTINUE));

    player.input(Input::Left);
    assert_eq!(shown(&player.view()), "Before\n");

    player.input(Input::Next);
    player.tick(LEAVE);
    let view = player.view();
    assert_eq!(view.playhead, START);
    assert!(text(view.composition, COMPLETE).contains("First half"));
}

/// The arrows move the highlight within a choice and stop at its ends. Left at the first option
/// keeps the choice on the screen.
#[rstest]
fn left_moves_choice_selection(area: Rect) {
    let mut player = Player::new(
        vec![
            scene("before", vec![line("Before")]),
            scene("guess", vec![
                line("Guess"),
                choice(vec![option("A", vec![]), option("B", vec![]), option("C", vec![])]),
            ]),
        ],
        area,
    );
    play_out(&mut player);
    player.input(Input::Next);
    play_out(&mut player);
    assert_eq!(player.view().selection, Some(0));
    assert_eq!(prompt(&player.view()), Some(PROMPT_CHOOSE));

    let keys = [Input::Right, Input::Right, Input::Right, Input::Left, Input::Left];
    let mut selections = Vec::new();
    for key in keys {
        player.input(key);
        selections.push(player.view().selection);
    }
    assert_eq!(selections, [Some(1), Some(2), Some(2), Some(1), Some(0)]);
    assert!(shown(&player.view()).contains("Guess"));

    player.input(Input::Left);
    let view = player.view();
    assert_eq!(view.selection, Some(0));
    assert!(shown(&view).contains("Guess") && !shown(&view).contains("Before"), "{}", shown(&view));
}

#[rstest]
#[case::first(1, Some("Picked A"))]
#[case::last(3, Some("Picked C"))]
#[case::zero(0, None)]
#[case::past_the_options(4, None)]
fn number_selects_option(area: Rect, #[case] number: u8, #[case] picked: Option<&str>) {
    let mut player = Player::new(
        vec![scene("guess", vec![
            line("Guess"),
            choice(vec![
                option("A", vec![line("Picked A")]),
                option("B", vec![line("Picked B")]),
                option("C", vec![line("Picked C")]),
            ]),
        ])],
        area,
    );
    play_out(&mut player);
    player.input(Input::Number(number));
    play_out(&mut player);
    let view = player.view();
    let shown = shown(&view);
    if let Some(picked) = picked {
        assert!(shown.contains(picked), "{shown}");
        assert_eq!(view.selection, None);
    } else {
        assert!(!shown.contains("Picked"), "{shown}");
        assert_eq!(view.selection, Some(0));
    }
}

#[rstest]
fn choice_inlines_selected_then(
    area: Rect,
    #[values(Input::Confirm, Input::Number(2))] key: Input,
) {
    let mut player = Player::new(
        vec![scene("guess", vec![
            line("Guess"),
            choice(vec![
                option("More", vec![line("You got it")]),
                option("Fewer", vec![line("Not quite")]),
            ]),
            line("Afterwards"),
        ])],
        area,
    );
    play_out(&mut player);
    player.input(Input::Right);
    press(&mut player, key);
    let view = player.view();
    assert_eq!(view.playhead, Playhead {
        segment: 1,
        elapsed: Duration::ZERO
    });
    assert_eq!(view.selection, None);

    play_out(&mut player);
    let shown = shown(&player.view());
    assert!(shown.contains("Not quite") && shown.contains("Afterwards"), "{shown}");
    assert!(!shown.contains("You got it"), "{shown}");
}

#[rstest]
fn auto_advance_after_duration(area: Rect) {
    let delay = Duration::from_millis(1500);
    let mut player = Player::new(
        vec![
            auto_scene("highlights", vec![line("Highlights")], delay),
            scene("next", vec![line("Next scene")]),
        ],
        area,
    );
    player.input(Input::Next);
    assert_eq!(prompt(&player.view()), None);
    player.tick(Duration::from_millis(1499));
    assert!(player.view().leaving.is_none());

    player.tick(Duration::from_millis(1));
    let view = player.view();
    assert!(view.leaving.is_some());
    assert!(text(view.composition, COMPLETE).contains("Next scene"));
}

#[rstest]
fn revisited_auto_advance_waits_for_key(area: Rect) {
    let mut player = Player::new(
        vec![
            auto_scene("highlights", vec![line("Highlights")], Duration::from_secs(1)),
            scene("next", vec![line("Next scene")]),
        ],
        area,
    );
    play_out(&mut player);
    play_out(&mut player);
    assert!(shown(&player.view()).contains("Next scene"));

    player.input(Input::Left);
    play_out(&mut player);
    let view = player.view();
    assert!(shown(&view).contains("Highlights"));
    assert_eq!(prompt(&view), Some(PROMPT_CONTINUE));
}

#[rstest]
fn next_ends_auto_advance_early(area: Rect) {
    let mut player = Player::new(
        vec![
            auto_scene("highlights", vec![line("Highlights")], Duration::from_secs(5)),
            scene("next", vec![line("Next scene")]),
        ],
        area,
    );
    player.input(Input::Next);
    player.input(Input::Next);
    let view = player.view();
    assert!(view.leaving.is_some());
    assert!(text(view.composition, COMPLETE).contains("Next scene"));
}

#[rstest]
#[case::quit(Input::Quit, Outcome::Quit)]
#[case::interrupt(Input::Interrupt, Outcome::Quit)]
#[case::suspend(Input::Suspend, Outcome::Suspend)]
#[case::next(Input::Next, Outcome::Continue)]
#[case::char(Input::Char('q'), Outcome::Continue)]
fn quit_and_interrupt(area: Rect, #[case] input: Input, #[case] outcome: Outcome) {
    let mut player = Player::new(vec![scene("one", vec![line("Words")])], area);
    player.tick(Duration::from_millis(50));
    assert_eq!(player.input(input), outcome);
}

#[rstest]
fn waiting_until_scenes_pushed(area: Rect) {
    let mut player = Player::new(vec![scene("intro", vec![line("Intro")])], area);
    player.set_waiting(Waiting::ForFacts);
    play_out(&mut player);
    assert_eq!(prompt(&player.view()), Some(PROMPT_START));
    assert!(!player.view().waiting);

    player.input(Input::Next);
    play_out(&mut player);
    let view = player.view();
    assert!(view.waiting);
    assert!(view.composition.cells.is_empty());
    assert_eq!(prompt(&view), None);

    player.push_scenes([scene("facts", vec![line("Your facts")])]);
    player.set_waiting(Waiting::No);
    assert!(!player.view().waiting);
    play_out(&mut player);
    assert!(shown(&player.view()).contains("Your facts"));
}

#[rstest]
fn push_scenes_mid_scene_keeps_playing(area: Rect) {
    let mut player = Player::new(vec![scene("intro", vec![line("Intro")])], area);
    player.set_waiting(Waiting::ForFacts);
    player.tick(Duration::from_millis(50));
    let playhead = player.view().playhead;

    player.push_scenes([scene("facts", vec![line("Your facts")])]);
    let view = player.view();
    assert_eq!(view.playhead, playhead);
    assert!(view.leaving.is_none());
    assert_eq!(text(view.composition, COMPLETE), "Intro\n");

    play_out(&mut player);
    player.input(Input::Next);
    play_out(&mut player);
    assert_eq!(shown(&player.view()), "Your facts\n");
}

#[rstest]
#[case::waits_for_a_key(scene("end", vec![line("The end")]))]
#[case::advances_by_itself(auto_scene("end", vec![line("The end")], Duration::from_secs(1)))]
fn last_screen_shows_prompt_and_space_ends_film(
    area: Rect,
    #[case] last: Scene,
    #[values(Input::Next, Input::Right)] key: Input,
) {
    let mut player = Player::new(vec![scene("first", vec![line("First")]), last], area);
    play_out(&mut player);
    assert_eq!(player.input(key), Outcome::Continue);
    // Long enough for a scene that advances by itself to have advanced twice.
    play_out(&mut player);
    play_out(&mut player);
    let view = player.view();
    assert!(view.leaving.is_none());
    assert!(!view.waiting);
    assert!(shown(&view).contains("The end"));
    assert_eq!(prompt(&view), Some(PROMPT_CONTINUE));

    assert_eq!(player.input(key), Outcome::Quit);
}

/// A scene without steps that ends the film, as the summary card does.
fn final_scene() -> Scene {
    Scene {
        name: "card",
        steps: vec![],
        ending: Ending::Final,
    }
}

/// The final scene holds for every key that moves on, asks to copy or quit, and shows its card.
#[rstest]
fn final_scene_never_advances(
    area: Rect,
    #[values(Input::Next, Input::Confirm, Input::Right, Input::Copy)] key: Input,
) {
    let mut player = Player::new(
        vec![auto_scene("outro", vec![line("Bye")], Duration::from_secs(1)), final_scene()],
        area,
    );
    play_out(&mut player);
    play_out(&mut player);
    play_out(&mut player);
    let view = player.view();
    assert!(view.leaving.is_none());
    assert!(view.final_card);
    assert_eq!(prompt(&view), Some(PROMPT_FINAL));

    for _ in 0..3 {
        assert_eq!(press(&mut player, key), Outcome::Continue);
        play_out(&mut player);
    }
    let view = player.view();
    assert!(view.leaving.is_none());
    assert!(view.final_card);
    assert_eq!(prompt(&view), Some(PROMPT_FINAL));
}

/// The final card shows only once the screen before it has left.
#[rstest]
fn final_card_waits_for_the_leave(area: Rect) {
    let mut player = Player::new(vec![scene("outro", vec![line("Bye")]), final_scene()], area);
    play_out(&mut player);
    assert!(!player.view().final_card);
    player.input(Input::Next);
    let view = player.view();
    assert!(view.leaving.is_some());
    assert!(!view.final_card);

    play_out(&mut player);
    assert!(player.view().final_card);
}

/// Back, Left, quitting and interrupting work on the final card as on any screen.
#[rstest]
#[case::back(Input::Back, Outcome::Continue)]
#[case::left(Input::Left, Outcome::Continue)]
#[case::quit(Input::Quit, Outcome::Quit)]
#[case::interrupt(Input::Interrupt, Outcome::Quit)]
fn final_card_keys(area: Rect, #[case] key: Input, #[case] outcome: Outcome) {
    let mut player = Player::new(vec![scene("outro", vec![line("Bye")]), final_scene()], area);
    play_out(&mut player);
    player.input(Input::Next);
    play_out(&mut player);
    assert!(player.view().final_card);

    assert_eq!(press(&mut player, key), outcome);
    if outcome == Outcome::Continue {
        let view = player.view();
        assert!(!view.final_card);
        assert_eq!(shown(&view), "Bye\n");
        // The outro moves on to the card again.
        player.input(Input::Next);
        play_out(&mut player);
        assert!(player.view().final_card);
    }
}

#[rstest]
fn other_screens_have_no_final_card(area: Rect) {
    let mut player = Player::new(vec![scene("end", vec![line("The end")])], area);
    play_out(&mut player);
    assert!(!player.view().final_card);
}

#[rstest]
fn space_waits_for_facts_after_the_last_screen(area: Rect) {
    let mut player = Player::new(vec![scene("intro", vec![line("Intro")])], area);
    player.set_waiting(Waiting::ForFacts);
    play_out(&mut player);
    assert_eq!(prompt(&player.view()), Some(PROMPT_START));
    assert_eq!(player.input(Input::Next), Outcome::Continue);
    play_out(&mut player);
    assert!(player.view().waiting);
    assert_eq!(player.input(Input::Next), Outcome::Continue);
}

/// An option that copies `text`, and then shows `then`.
fn copy_option(label: &str, text: &str, then: Vec<Step>) -> ChoiceOption {
    ChoiceOption {
        label: label.to_owned(),
        then,
        action: Some(Action::Copy(text.to_owned())),
    }
}

/// The kind of option at a place in a choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    WithAction,
    Plain,
}

/// The highlight starts on the first option without an action, so that a key that lands on the
/// choice can't set off an action. A choice without actions starts on its first option, as before.
#[rstest]
#[case::action_first(&[Kind::WithAction, Kind::Plain], Some(1))]
#[case::action_last(&[Kind::Plain, Kind::WithAction], Some(0))]
#[case::two_actions_first(&[Kind::WithAction, Kind::WithAction, Kind::Plain], Some(2))]
#[case::only_actions(&[Kind::WithAction, Kind::WithAction], Some(0))]
#[case::without_actions(&[Kind::Plain, Kind::Plain, Kind::Plain], Some(0))]
fn highlight_starts_on_the_first_option_without_an_action(
    area: Rect,
    #[case] kinds: &[Kind],
    #[case] start: Option<usize>,
) {
    let options = kinds
        .iter()
        .map(|kind| match kind {
            Kind::WithAction => copy_option("Copy", "text", vec![]),
            Kind::Plain => option("Skip", vec![]),
        })
        .collect();
    let mut player = Player::new(vec![scene("choice", vec![line("Pick"), choice(options)])], area);
    play_out(&mut player);
    assert_eq!(player.view().selection, start);
}

/// Enter and the option's number pick an option that has an action, and space leaves it alone.
#[rstest]
#[case::space(Input::Next, None)]
#[case::enter(Input::Confirm, Some(Action::Copy("text".to_owned())))]
#[case::number(Input::Number(1), Some(Action::Copy("text".to_owned())))]
fn only_enter_or_a_number_picks_an_action(
    area: Rect,
    #[case] key: Input,
    #[case] performed: Option<Action>,
) {
    let mut player = Player::new(
        vec![scene("alias", vec![
            line("Add the alias?"),
            choice(vec![
                copy_option("Copy", "text", vec![line("Copied")]),
                option("Skip", vec![line("Fine")]),
            ]),
        ])],
        area,
    );
    play_out(&mut player);
    player.input(Input::Left);
    assert_eq!(player.view().selection, Some(0));

    press(&mut player, key);
    play_out(&mut player);
    let picked = performed.is_some();
    assert_eq!(player.take_action(), performed);
    let view = player.view();
    assert_eq!(view.selection, (!picked).then_some(0));
    assert!(!shown(&view).contains("Fine"), "{}", shown(&view));
}

/// A choice of the tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    /// A guess, whose options don't have actions.
    Guess,
    /// The alias choice, whose first option copies the alias.
    Alias,
}

impl Asked {
    /// A scene that asks the choice, and then says "Afterwards".
    fn scene(self) -> Scene {
        let options = match self {
            Self::Guess => vec![
                option("More", vec![line("You got it")]),
                option("Fewer", vec![line("Not quite")]),
                option("Same", vec![line("Exactly")]),
            ],
            Self::Alias => vec![
                copy_option("Copy", "text", vec![line("Copied")]),
                option("Skip", vec![line("Fine")]),
            ],
        };
        scene("asking", vec![line("Pick one"), choice(options), line("Afterwards")])
    }

    const fn options(self) -> usize {
        match self {
            Self::Guess => 3,
            Self::Alias => 2,
        }
    }
}

/// Every unanswered choice asks for enter from the moment that it can be answered, whichever
/// option is highlighted.
#[rstest]
fn every_unanswered_choice_shows_the_choose_prompt(
    area: Rect,
    #[values(Asked::Guess, Asked::Alias)] asked: Asked,
) {
    let mut player = Player::new(vec![asked.scene()], area);
    let typed = player.view().composition.segments[0].duration;
    let almost = typed.checked_sub(Duration::from_millis(1));
    player.tick(almost.expect("the options take time to appear"));
    assert_eq!(prompt(&player.view()), None, "the options are still appearing");
    player.tick(Duration::from_millis(1));
    let at_start = player.view().prompt.expect("the choice can be answered");
    assert_eq!(at_start.text, PROMPT_CHOOSE);
    assert_eq!(at_start.shown, Duration::ZERO, "the prompt fades in from here");

    for _ in 0..asked.options() {
        player.input(Input::Left);
    }
    for option in 0..asked.options() {
        let view = player.view();
        assert_eq!(view.selection, Some(option));
        assert_eq!(prompt(&view), Some(PROMPT_CHOOSE), "with option {option} highlighted");
        player.input(Input::Right);
    }
}

/// Enter picks the highlighted option, and a number key picks its option, at every choice.
#[rstest]
#[case::guess_enter(Asked::Guess, &[Input::Right, Input::Confirm], "Not quite", None)]
#[case::guess_number(Asked::Guess, &[Input::Number(3)], "Exactly", None)]
#[case::alias_enter(Asked::Alias, &[Input::Confirm], "Fine", None)]
#[case::alias_enter_on_the_action(
    Asked::Alias,
    &[Input::Left, Input::Confirm],
    "Copied",
    Some(Action::Copy("text".to_owned()))
)]
#[case::alias_number(
    Asked::Alias,
    &[Input::Number(1)],
    "Copied",
    Some(Action::Copy("text".to_owned()))
)]
fn enter_and_number_keys_pick(
    area: Rect,
    #[case] asked: Asked,
    #[case] keys: &[Input],
    #[case] reaction: &str,
    #[case] performed: Option<Action>,
) {
    let mut player = Player::new(vec![asked.scene()], area);
    play_out(&mut player);
    for &key in keys {
        press(&mut player, key);
    }
    let acted = performed.is_some();
    assert_eq!(player.take_action(), performed);
    if acted {
        player.action_done(prose!("Done"));
    }
    play_out(&mut player);
    let view = player.view();
    assert_eq!(view.selection, None);
    let shown = shown(&view);
    assert!(shown.contains(reaction) && shown.contains("Afterwards"), "{shown}");
}

/// Space leaves every choice unanswered, however often the viewer presses it.
#[rstest]
fn space_never_picks_an_option(
    area: Rect,
    #[values(Asked::Guess, Asked::Alias)] asked: Asked,
    #[values(Duration::from_millis(30), LONG)] gap: Duration,
) {
    let mut player = Player::new(vec![asked.scene()], area);
    play_out(&mut player);
    let start = player.view().selection;
    let before = shown(&player.view());
    for _ in 0..100 {
        assert_eq!(player.input(Input::Next), Outcome::Continue);
        player.tick(gap);
    }
    assert_eq!(player.take_action(), None);
    let view = player.view();
    assert_eq!(view.selection, start);
    assert_eq!(prompt(&view), Some(PROMPT_CHOOSE));
    assert_eq!(shown(&view), before);
}

/// Once the viewer answers, the reaction plays without a prompt, and then the screen asks for
/// space again.
#[rstest]
#[case::guess(Asked::Guess, &[Input::Confirm])]
#[case::alias(Asked::Alias, &[Input::Confirm])]
#[case::alias_action(Asked::Alias, &[Input::Left, Input::Confirm])]
fn answered_choice_returns_to_the_continue_prompt(
    area: Rect,
    #[case] asked: Asked,
    #[case] keys: &[Input],
) {
    let mut player = Player::new(vec![scene("before", vec![line("Before")]), asked.scene()], area);
    play_out(&mut player);
    player.input(Input::Next);
    play_out(&mut player);
    assert_eq!(prompt(&player.view()), Some(PROMPT_CHOOSE));

    for &key in keys {
        press(&mut player, key);
    }
    if player.take_action().is_some() {
        assert_eq!(prompt(&player.view()), None, "the action is still running");
        player.action_done(prose!("Done"));
    }
    player.tick(Duration::from_millis(1));
    assert_eq!(prompt(&player.view()), None, "the reaction is still playing");
    play_out(&mut player);
    assert_eq!(prompt(&player.view()), Some(PROMPT_CONTINUE));
}

#[rstest]
fn action_round_trip(area: Rect) {
    let action = Action::Copy("alias gti=git".to_owned());
    let add = ChoiceOption {
        label: "Add".to_owned(),
        then: vec![line("New shells pick it up")],
        action: Some(action.clone()),
    };
    let mut player = Player::new(
        vec![
            scene("alias", vec![
                line("Add the alias?"),
                choice(vec![add, option("Skip", vec![line("Fine")])]),
            ]),
            scene("next", vec![line("Next scene")]),
        ],
        area,
    );
    play_out(&mut player);
    assert_eq!(player.take_action(), None);
    player.input(Input::Number(1));
    player.action_done(prose!("Too early"));
    assert_eq!(player.take_action(), Some(action));
    assert_eq!(player.take_action(), None);

    for key in [Input::Next, Input::Left, Input::Right, Input::Number(2)] {
        player.input(key);
        play_out(&mut player);
    }
    let view = player.view();
    let held = shown(&view);
    assert!(held.contains("Add the alias?"), "{held}");
    assert!(!held.contains("New shells"), "{held}");
    assert_eq!(view.selection, None);
    assert_eq!(prompt(&view), None);

    player.action_done(prose!("Copied the alias"));
    play_out(&mut player);
    let done = shown(&player.view());
    assert!(row_of(&done, "Copied the alias") < row_of(&done, "New shells pick it up"), "{done}");
    assert!(!done.contains("Too early"), "{done}");
    assert_eq!(player.take_action(), None);
}

/// The alias scene, whose first option copies `action`, between two other scenes.
fn alias_scenes(action: &Action) -> Vec<Scene> {
    let add = ChoiceOption {
        label: "Add".to_owned(),
        then: vec![line("New shells pick it up")],
        action: Some(action.clone()),
    };
    vec![
        scene("first", vec![line("First")]),
        scene("alias", vec![
            line("Add the alias?"),
            choice(vec![add, option("Skip", vec![line("Fine")])]),
        ]),
        scene("last", vec![line("Last")]),
    ]
}

#[rstest]
fn resize_keeps_a_pending_action(area: Rect) {
    let action = Action::Copy("alias gti=git".to_owned());
    let mut player = Player::new(alias_scenes(&action), area);
    play_out(&mut player);
    player.input(Input::Next);
    play_out(&mut player);
    player.input(Input::Number(1));

    let bigger = Rect::new(0, 0, 100, 30);
    player.resize(bigger);
    assert_eq!(player.take_action(), Some(action));
    player.resize(area);
    play_out(&mut player);
    let view = player.view();
    assert!(!shown(&view).contains("New shells"));
    assert_eq!(view.selection, None);
    assert_eq!(prompt(&view), None);

    player.resize(bigger);
    player.action_done(prose!("Copied the alias"));
    play_out(&mut player);
    let done = shown(&player.view());
    assert!(row_of(&done, "Copied the alias") < row_of(&done, "New shells pick it up"), "{done}");
}

#[rstest]
fn replayed_action_choice_keeps_its_report(area: Rect) {
    let action = Action::Copy("alias gti=git".to_owned());
    let mut player = Player::new(alias_scenes(&action), area);
    play_out(&mut player);
    player.input(Input::Next);
    play_out(&mut player);
    player.input(Input::Number(1));
    assert_eq!(player.take_action(), Some(action));
    player.action_done(prose!("Copied the alias"));
    play_out(&mut player);
    player.input(Input::Next);
    play_out(&mut player);

    player.input(Input::Left);
    player.input(Input::Left);
    player.input(Input::Next);
    play_out(&mut player);
    assert_eq!(player.take_action(), None);
    let view = player.view();
    assert_eq!(view.selection, None);
    let replayed = shown(&view);
    assert!(
        row_of(&replayed, "Copied the alias") < row_of(&replayed, "New shells pick it up"),
        "{replayed}"
    );
}

#[rstest]
fn report_goes_before_a_nested_option(area: Rect) {
    let action = Action::Copy("nested".to_owned());
    let copy = ChoiceOption {
        label: "Copy".to_owned(),
        then: vec![line("Nested then")],
        action: Some(action.clone()),
    };
    let mut player = Player::new(
        vec![scene("nested", vec![
            line("Outer"),
            choice(vec![
                option("Go", vec![line("Inner"), choice(vec![copy, option("Skip", vec![])])]),
                option("Stop", vec![]),
            ]),
        ])],
        area,
    );
    play_out(&mut player);
    player.input(Input::Confirm);
    play_out(&mut player);
    player.input(Input::Number(1));
    assert_eq!(player.take_action(), Some(action));

    player.action_done(prose!("Reported"));
    play_out(&mut player);
    let shown = shown(&player.view());
    let rows = ["Outer", "Inner", "Reported", "Nested then"].map(|needle| row_of(&shown, needle));
    assert!(rows.is_sorted(), "{shown}");
}

#[rstest]
fn resize_keeps_reveal_position() {
    let steps = vec![
        line("Words that take a while to type, so that the reveal stops halfway through them"),
        Step::Boxed {
            prose: prose!("`git status`"),
            wrap: Wrap::Words,
        },
        line("More words below the box"),
    ];
    let mut player = Player::new(vec![scene("long", steps)], Rect::new(0, 0, 100, 30));
    let duration = player.view().composition.segments[0].duration;
    player.tick(duration / 2);
    let view = player.view();
    let playhead = view.playhead;
    let first_x = view.composition.cells[0].x;
    let before = revealed(&view);
    assert!(0 < before && before < view.composition.cells.len(), "{before}");

    let smaller = Rect::new(0, 0, 90, 28);
    player.resize(smaller);
    let view = player.view();
    assert_eq!(view.playhead, playhead);
    assert_eq!(revealed(&view), before);
    assert_ne!(view.composition.cells[0].x, first_x);
    assert!(
        view.composition
            .cells
            .iter()
            .all(|cell| { cell.x < smaller.right() && cell.y < smaller.bottom() })
    );
}

#[rstest]
fn resize_during_a_leave_keeps_the_leave(area: Rect) {
    let mut player = Player::new(
        vec![scene("first", vec![line("First")]), scene("second", vec![line("Second")])],
        area,
    );
    play_out(&mut player);
    player.input(Input::Next);
    player.tick(Duration::from_millis(100));
    let view = player.view();
    let leaving = view.leaving.expect("the first scene is leaving").composition.clone();
    let before = view.composition.clone();

    player.resize(Rect::new(0, 0, 100, 30));
    let view = player.view();
    let progress = view.leaving.expect("the leave goes on");
    assert_eq!(progress.elapsed, Duration::from_millis(100));
    assert_eq!(progress.composition, &leaving);
    assert_ne!(view.composition, &before);
    assert_eq!(view.playhead, START);

    player.tick(Transition::Sweep.duration());
    assert!(player.view().leaving.is_none());
}

#[rstest]
fn leave_runs_before_next_screen_starts(area: Rect) {
    let mut player = Player::new(
        vec![scene("two screens", vec![
            line("First"),
            Step::NewScreen,
            line("Second"),
            Step::NewScreen,
            line("Third"),
        ])],
        area,
    );
    play_out(&mut player);
    assert_eq!(prompt(&player.view()), Some(PROMPT_START));

    player.input(Input::Next);
    let almost = LEAVE.saturating_sub(Duration::from_millis(1));
    player.tick(almost);
    let view = player.view();
    let elapsed = view.leaving.map(|leaving| leaving.elapsed);
    assert_eq!(elapsed, Some(almost));
    assert_eq!(view.playhead, START);

    player.tick(Duration::from_millis(41));
    let view = player.view();
    assert!(view.leaving.is_none());
    assert_eq!(view.playhead, Playhead {
        segment: 0,
        elapsed: Duration::from_millis(40)
    });

    play_out(&mut player);
    player.input(Input::Next);
    player.input(Input::Next);
    let view = player.view();
    assert!(view.leaving.is_none());
    assert_eq!(view.playhead, START);
}

#[rstest]
fn screen_change_within_scene_dissolves(area: Rect) {
    let mut player = Player::new(
        vec![
            scene("two screens", vec![line("First"), Step::NewScreen, line("Second")]),
            scene("next", vec![line("Next scene")]),
        ],
        area,
    );
    play_out(&mut player);
    player.input(Input::Next);
    let transition = player.view().leaving.map(|leaving| leaving.transition);
    assert_eq!(transition, Some(Transition::Dissolve));
    player.tick(LEAVE.saturating_sub(Duration::from_millis(1)));
    assert!(player.view().leaving.is_some());
    player.tick(Duration::from_millis(1));
    let view = player.view();
    assert!(view.leaving.is_none());
    assert_eq!(view.playhead, START);
    assert!(text(view.composition, COMPLETE).contains("Second"));

    // The next scene comes in with the other transition.
    play_out(&mut player);
    player.input(Input::Next);
    let transition = player.view().leaving.map(|leaving| leaving.transition);
    assert_eq!(transition, Some(Transition::Sweep));
    player.tick((SCENE_LEAVE + SCENE_GAP).saturating_sub(Duration::from_millis(1)));
    assert_eq!(player.view().playhead, START);
    assert!(player.view().leaving.is_some());
    player.tick(Duration::from_millis(1));
    assert!(player.view().leaving.is_none());
}

#[rstest]
fn keys_during_a_leave_only_end_it(
    area: Rect,
    #[values(Input::Next, Input::Right, Input::Number(2))] key: Input,
) {
    let mut player = Player::new(
        vec![
            scene("before", vec![line("Before")]),
            scene("guess", vec![choice(vec![
                option("A", vec![line("Picked A")]),
                option("B", vec![line("Picked B")]),
            ])]),
        ],
        area,
    );
    play_out(&mut player);
    player.input(Input::Next);
    player.input(key);
    let view = player.view();
    assert!(view.leaving.is_none());
    assert_eq!(view.selection, Some(0));
    assert!(!text(view.composition, COMPLETE).contains("Picked"));
}

#[rstest]
fn left_during_a_leave_goes_back(area: Rect) {
    let mut player = Player::new(
        vec![scene("first", vec![line("First")]), scene("second", vec![line("Second")])],
        area,
    );
    play_out(&mut player);
    player.input(Input::Next);
    player.tick(Duration::from_millis(100));
    player.input(Input::Left);
    let view = player.view();
    assert!(view.leaving.is_none());
    assert_eq!(shown(&view), "First\n");
    assert_eq!(prompt(&view), Some(PROMPT_CONTINUE));
}

#[rstest]
#[case::between(vec![line("One"), Step::NewScreen, line("Two")])]
#[case::doubled(vec![line("One"), Step::NewScreen, Step::NewScreen, line("Two")])]
#[case::around(vec![Step::NewScreen, line("One"), Step::NewScreen, line("Two"), Step::NewScreen])]
fn new_screen_splits_scene(area: Rect, #[case] steps: Vec<Step>) {
    let mut player =
        Player::new(vec![scene("two screens", steps), scene("next", vec![line("Next")])], area);
    let mut screens = Vec::new();
    for _ in 0..3 {
        play_out(&mut player);
        screens.push(shown(&player.view()));
        player.input(Input::Next);
    }
    assert_eq!(screens, ["One\n", "Two\n", "Next\n"]);
}

/// The flood of the archetype in these tests.
fn owl() -> Flood {
    Floods::full_color().sleep
}

/// An engulf in the owl's flood that reveals `reveals`.
fn owl_engulf(reveals: Reveals) -> Step {
    Step::Engulf(Engulf {
        flood: owl(),
        reveals,
    })
}

/// Only the screen change into an archetype engulfs the screen, and only the screen before the
/// archetype names the reveal. The other screen changes of the scene dissolve, including the
/// change away from the archetype, and the next scene sweeps in.
#[rstest]
fn other_screen_changes_still_dissolve(area: Rect) {
    let mut player = Player::new(
        vec![
            scene("before", vec![line("Before")]),
            scene("reveal", vec![
                line("Opening"),
                Step::NewScreen,
                line("Stats"),
                owl_engulf(Reveals::Archetype),
                line("NIGHT OWL"),
                Step::NewScreen,
                line("After the archetype"),
            ]),
            scene("next", vec![line("Next scene")]),
        ],
        area,
    );
    play_out(&mut player);
    player.input(Input::Next);
    let mut screens = Vec::new();
    for _ in 0..4 {
        play_out(&mut player);
        let view = player.view();
        let text = shown(&view);
        let prompt = prompt(&view);
        player.input(Input::Next);
        let transition = player.view().leaving.map(|leaving| leaving.transition);
        screens.push(Played {
            text,
            prompt,
            transition,
        });
    }
    let screen = |text: &str, prompt, transition| Played {
        text: text.to_owned(),
        prompt: Some(prompt),
        transition: Some(transition),
    };
    assert_eq!(screens, [
        screen("Opening\n", PROMPT_CONTINUE, Transition::Dissolve),
        screen("Stats\n", PROMPT_REVEAL_ARCHETYPE, Transition::Engulf(owl())),
        screen("NIGHT OWL\n", PROMPT_CONTINUE, Transition::Dissolve),
        screen("After the archetype\n", PROMPT_CONTINUE, Transition::Sweep),
    ]);
}

/// A screen that has played: its text, the prompt at its end, and how it left.
#[derive(Debug, PartialEq, Eq)]
struct Played {
    text: String,
    prompt: Option<&'static str>,
    transition: Option<Transition>,
}

/// The archetype starts as soon as the flood has swept over the stats, so the stage never shows
/// between them.
#[rstest]
fn engulf_hands_over_to_the_archetype_at_once(area: Rect) {
    let mut player = Player::new(
        vec![scene("reveal", vec![
            line("Stats"),
            owl_engulf(Reveals::Archetype),
            line("NIGHT OWL"),
        ])],
        area,
    );
    play_out(&mut player);
    player.input(Input::Next);
    let almost = FLOOD.saturating_sub(Duration::from_millis(1));
    player.tick(almost);
    let view = player.view();
    let leaving = view.leaving.expect("the flood is still sweeping over the stats");
    assert_eq!(leaving.transition, Transition::Engulf(owl()));
    assert_eq!(leaving.elapsed, almost);

    player.tick(Duration::from_millis(41));
    let view = player.view();
    assert!(view.leaving.is_none());
    assert_eq!(view.playhead, Playhead {
        segment: 0,
        elapsed: Duration::from_millis(40)
    });
}

/// A scene that ends its stats screen with a `NewScreen` right before the archetype's steps still
/// has the two screens, and the archetype still engulfs the stats.
#[rstest]
fn new_screen_before_an_engulf_changes_nothing(area: Rect) {
    let mut player = Player::new(
        vec![
            scene("before", vec![line("Before")]),
            scene("reveal", vec![
                line("Stats"),
                Step::NewScreen,
                owl_engulf(Reveals::Archetype),
                line("NIGHT OWL"),
            ]),
        ],
        area,
    );
    play_out(&mut player);
    player.input(Input::Next);
    play_out(&mut player);
    let view = player.view();
    assert_eq!(shown(&view), "Stats\n");
    assert_eq!(prompt(&view), Some(PROMPT_REVEAL_ARCHETYPE));

    player.input(Input::Next);
    let transition = player.view().leaving.map(|leaving| leaving.transition);
    assert_eq!(transition, Some(Transition::Engulf(owl())));
    play_out(&mut player);
    assert_eq!(shown(&player.view()), "NIGHT OWL\n");
}

/// The screen before an engulf ends on the prompt that names what the engulf reveals, when it
/// plays and when the viewer comes back to it.
#[rstest]
#[case::archetype(Reveals::Archetype, PROMPT_REVEAL_ARCHETYPE)]
#[case::sleep_schedule(Reveals::SleepSchedule, PROMPT_REVEAL_SLEEP)]
#[case::terminal_age(Reveals::TerminalAge, PROMPT_REVEAL_AGE)]
fn engulf_prompt_names_what_it_reveals(
    area: Rect,
    #[case] reveals: Reveals,
    #[case] named: &'static str,
) {
    let mut player = Player::new(
        vec![
            scene("before", vec![line("Before")]),
            scene("reveal", vec![line("Stats"), owl_engulf(reveals), line("Revealed")]),
        ],
        area,
    );
    play_out(&mut player);
    player.input(Input::Next);
    play_out(&mut player);
    assert_eq!(shown(&player.view()), "Stats\n");
    assert_eq!(prompt(&player.view()), Some(named));

    player.input(Input::Next);
    play_out(&mut player);
    player.input(Input::Left);
    assert_eq!(shown(&player.view()), "Stats\n");
    assert_eq!(prompt(&player.view()), Some(named));
}

/// A screen whose content leaves no room for the prompt that names the reveal shows the prompt
/// on the bottom row instead.
#[rstest]
fn reveal_prompt_without_room_falls_back_to_the_bottom_row(area: Rect) {
    let mut stats: Vec<Step> = (0..area.height).map(|_| line("Stats")).collect();
    stats.extend([owl_engulf(Reveals::Archetype), line("NIGHT OWL")]);
    let mut player =
        Player::new(vec![scene("before", vec![line("Before")]), scene("reveal", stats)], area);
    play_out(&mut player);
    player.input(Input::Next);
    play_out(&mut player);
    let named = player.view().prompt.expect("the stats wait for the viewer");
    assert_eq!((named.text, named.place), (PROMPT_REVEAL_ARCHETYPE, PromptPlace::Bottom));
}

/// ← from the archetype shows the stats complete, with the prompt that names the reveal at once,
/// and → plays the engulf again.
#[rstest]
fn back_from_the_archetype_shows_the_reveal_prompt(area: Rect) {
    let mut player = Player::new(
        vec![
            scene("before", vec![line("Before")]),
            scene("reveal", vec![line("Stats"), owl_engulf(Reveals::Archetype), line("NIGHT OWL")]),
        ],
        area,
    );
    play_out(&mut player);
    player.input(Input::Next);
    play_out(&mut player);
    player.input(Input::Next);
    play_out(&mut player);
    assert_eq!(shown(&player.view()), "NIGHT OWL\n");

    player.input(Input::Left);
    let view = player.view();
    assert!(view.leaving.is_none());
    assert_eq!(shown(&view), "Stats\n");
    let named = view.prompt.expect("the stats wait for the viewer");
    assert_eq!(named.text, PROMPT_REVEAL_ARCHETYPE);
    assert!(named.shown >= PROMPT_FADE, "the prompt fades in: {named:?}");

    player.input(Input::Right);
    let view = player.view();
    let transition = view.leaving.map(|leaving| leaving.transition);
    assert_eq!(transition, Some(Transition::Engulf(owl())));
    assert_eq!(view.playhead, START);
    assert_eq!(text(view.composition, COMPLETE), "NIGHT OWL\n");
}

#[rstest]
fn auto_advance_waits_for_key_between_screens(area: Rect) {
    let steps = vec![line("One"), Step::NewScreen, line("Two")];
    let mut player = Player::new(
        vec![
            auto_scene("highlights", steps, Duration::from_secs(1)),
            scene("next", vec![line("Next")]),
        ],
        area,
    );
    play_out(&mut player);
    let view = player.view();
    assert_eq!(shown(&view), "One\n");
    assert_eq!(prompt(&view), Some(PROMPT_START));
}

/// A film with a guess between two other scenes.
fn guess_film(area: Rect) -> Player {
    Player::new(
        vec![
            scene("first", vec![line("First")]),
            scene("guess", vec![
                line("Guess"),
                choice(vec![
                    option("A", vec![line("Picked A")]),
                    option("B", vec![line("Picked B")]),
                ]),
            ]),
            scene("last", vec![line("Last")]),
        ],
        area,
    )
}

/// Answers the guess of [`guess_film`] with B, and plays on to the last scene.
fn past_the_guess(player: &mut Player) {
    play_out(player);
    player.input(Input::Next);
    play_out(player);
    press(player, Input::Number(2));
    play_out(player);
    player.input(Input::Next);
    play_out(player);
    assert!(shown(&player.view()).contains("Last"));
}

/// Asserts that `view` shows the guess of [`guess_film`] complete and unanswered.
fn assert_asks_again(view: &View<'_>) {
    let shown = shown(view);
    assert!(shown.contains("Guess") && !shown.contains("Picked"), "{shown}");
    assert_eq!(revealed(view), view.composition.cells.len(), "the screen shows complete");
    assert_eq!(view.selection, Some(0));
    assert_eq!(prompt(view), Some(PROMPT_CHOOSE));
}

/// Going back past an answered guess clears the answer. Coming forward again shows the guess
/// complete and unanswered, and another pick gets its own reaction.
#[rstest]
fn going_back_resets_a_guess(area: Rect) {
    let mut player = guess_film(area);
    past_the_guess(&mut player);
    player.input(Input::Left);
    player.input(Input::Left);
    assert!(shown(&player.view()).contains("First"));

    player.input(Input::Next);
    player.tick(Transition::Sweep.duration());
    assert_asks_again(&player.view());

    press(&mut player, Input::Number(1));
    play_out(&mut player);
    let shown = shown(&player.view());
    assert!(shown.contains("Picked A") && !shown.contains("Picked B"), "{shown}");
}

/// How the viewer came to the guess of [`guess_film`].
#[derive(Debug, Clone, Copy)]
enum Reached {
    /// The guess has just come up for the first time.
    JustArrived,
    /// The viewer answered the guess, went back past it, and came forward to it again.
    AfterGoingBack,
}

/// Left at the first option of a choice leaves the choice asking, however the viewer came to the
/// choice. Backspace is the key that goes back from a choice.
#[rstest]
fn left_at_the_first_option_stays(
    area: Rect,
    #[values(Reached::JustArrived, Reached::AfterGoingBack)] reached: Reached,
) {
    let mut player = guess_film(area);
    match reached {
        Reached::JustArrived => {
            play_out(&mut player);
            player.input(Input::Next);
            play_out(&mut player);
        }
        Reached::AfterGoingBack => {
            past_the_guess(&mut player);
            player.input(Input::Left);
            player.input(Input::Left);
            assert!(shown(&player.view()).contains("First"));
            player.input(Input::Next);
            player.tick(Transition::Sweep.duration());
        }
    }
    assert_eq!(player.view().selection, Some(0));

    for _ in 0..3 {
        player.input(Input::Left);
        player.tick(LONG);
    }
    let view = player.view();
    assert!(view.leaving.is_none());
    assert_eq!(view.selection, Some(0));
    assert_eq!(prompt(&view), Some(PROMPT_CHOOSE));
    let shown = shown(&view);
    assert!(shown.contains("Guess") && !shown.contains("First"), "{shown}");
}

/// Going back onto the screen of an answered guess keeps the answer, and the screen shows
/// complete with its reaction. Going back one more screen and coming forward asks again.
#[rstest]
fn going_back_onto_the_choice_screen_keeps_its_answer(area: Rect) {
    let mut player = guess_film(area);
    past_the_guess(&mut player);
    player.input(Input::Left);
    let view = player.view();
    let shown = shown(&view);
    assert!(shown.contains("Guess") && shown.contains("Picked B"), "{shown}");
    assert_eq!(revealed(&view), view.composition.cells.len(), "the screen shows complete");
    assert_eq!(view.selection, None);
    assert_eq!(prompt(&view), Some(PROMPT_CONTINUE));

    player.input(Input::Left);
    assert!(text(player.view().composition, COMPLETE).contains("First"));
    player.input(Input::Next);
    player.tick(Transition::Sweep.duration());
    assert_asks_again(&player.view());
}

/// A film of one guess, which takes a while to type out.
fn typed_guess(area: Rect) -> Player {
    Player::new(
        vec![scene("guess", vec![
            line("A guess that takes a while to type out"),
            choice(vec![option("A", vec![line("Picked A")]), option("B", vec![line("Picked B")])]),
        ])],
        area,
    )
}

/// The repeats of a held key skip the typing but never answer a choice, and a press after a
/// pause answers it.
#[rstest]
fn held_enter_never_answers_a_choice(
    area: Rect,
    #[values(Input::Confirm, Input::Number(1))] key: Input,
) {
    let mut player = typed_guess(area);
    let repeat = Duration::from_millis(30);
    for _ in 0..200 {
        player.tick(repeat);
        player.input(key);
    }
    let view = player.view();
    assert_eq!(view.selection, Some(0), "the choice is still waiting for an answer");
    assert_eq!(prompt(&view), Some(PROMPT_CHOOSE));
    assert!(!shown(&view).contains("Picked"), "{}", shown(&view));

    player.tick(Duration::from_millis(200));
    player.input(key);
    play_out(&mut player);
    assert!(shown(&player.view()).contains("Picked A"), "{}", shown(&player.view()));
}

/// The first repeat of a held enter comes after the OS's repeat delay, which outlasts the
/// debounce. The choice that the enter brought up ignores that repeat, and a deliberate press
/// after a pause answers the choice.
#[rstest]
fn held_enter_after_the_first_repeat_delay_never_answers(area: Rect) {
    let key = Input::Confirm;
    let mut player = typed_guess(area);
    player.tick(Duration::from_millis(30));
    player.input(Input::Confirm);
    assert_eq!(player.view().selection, Some(0), "the enter shows the choice at once");

    player.tick(Duration::from_millis(500));
    player.input(key);
    let view = player.view();
    assert_eq!(view.selection, Some(0), "the choice is still waiting for an answer");
    assert!(!shown(&view).contains("Picked"), "{}", shown(&view));

    player.tick(Duration::from_millis(300));
    player.input(key);
    play_out(&mut player);
    assert!(shown(&player.view()).contains("Picked A"), "{}", shown(&player.view()));
}

/// A number key answers the choice that enter brought up, because the number key isn't a repeat of
/// the enter.
#[rstest]
fn a_different_key_answers_the_choice_at_once(area: Rect) {
    let mut player = typed_guess(area);
    player.tick(Duration::from_millis(30));
    player.input(Input::Confirm);
    assert_eq!(player.view().selection, Some(0));

    player.tick(Duration::from_millis(50));
    player.input(Input::Number(1));
    play_out(&mut player);
    assert!(shown(&player.view()).contains("Picked A"), "{}", shown(&player.view()));
}

/// Enter, then a selection key, then enter again answers the choice, because the keys between show
/// that the second enter isn't the first enter's repeat.
#[rstest]
fn enter_after_a_selection_key_answers_within_the_arm(area: Rect) {
    let mut player = typed_guess(area);
    player.tick(Duration::from_millis(30));
    player.input(Input::Confirm);
    assert_eq!(player.view().selection, Some(0));

    player.tick(Duration::from_millis(120));
    player.input(Input::Right);
    player.tick(Duration::from_millis(120));
    player.input(Input::Confirm);
    play_out(&mut player);
    assert!(shown(&player.view()).contains("Picked"), "{}", shown(&player.view()));
}

#[rstest]
fn prompt_only_when_waiting_for_a_key(area: Rect) {
    let mut player = Player::new(
        vec![
            scene("intro", vec![line("Intro")]),
            scene("middle", vec![line("Middle"), Step::WaitForKey, line("More")]),
            scene("end", vec![line("End")]),
        ],
        area,
    );
    let mut prompts = vec![prompt(&player.view())];
    play_out(&mut player);
    prompts.push(prompt(&player.view()));
    player.input(Input::Next);
    prompts.push(prompt(&player.view()));
    play_out(&mut player);
    prompts.push(prompt(&player.view()));
    player.input(Input::Next);
    prompts.push(prompt(&player.view()));
    play_out(&mut player);
    prompts.push(prompt(&player.view()));
    assert_eq!(prompts, [
        None,
        Some(PROMPT_START),
        None,
        Some(PROMPT_CONTINUE),
        None,
        Some(PROMPT_CONTINUE),
    ]);
}

/// A dare whose options each lead to a game of typing `ls`, in a scene that advances by itself
/// once the game is over.
fn dare_scene() -> Scene {
    let game = TypingGame {
        target: "ls".to_owned(),
        allowed: Duration::from_secs(3),
    };
    auto_scene(
        "dare",
        vec![
            line("Dare"),
            choice(vec![
                option("Yes", vec![line("Bold"), Step::Game(game.clone())]),
                option("No", vec![line("Too bad"), Step::Game(game)]),
            ]),
        ],
        GAME_AFTER,
    )
}

/// A film with a scene before and after the dare.
fn game_film(area: Rect) -> Player {
    Player::new(
        vec![
            scene("first", vec![line("First")]),
            dare_scene(),
            scene("next", vec![line("Next scene")]),
        ],
        area,
    )
}

/// The time from the start of a game to "GO!".
fn go_at() -> Duration {
    GAME_GET_READY + GAME_COUNT * u32::from(GAME_COUNT_FROM)
}

/// Plays the film of [`game_film`] to the start of its game, once the dare has dissolved.
fn to_the_game(player: &mut Player) {
    play_out(player);
    player.input(Input::Next);
    play_out(player);
    player.input(Input::Number(1));
    play_out(player);
    player.tick(LEAVE);
}

/// Plays the film of [`game_film`] to its game, gives up, and plays on to the next scene.
fn past_the_game(player: &mut Player) {
    to_the_game(player);
    player.tick(go_at());
    player.input(Input::Char('l'));
    player.input(Input::Escape);
    player.tick(GAME_ENDING);
    player.tick(GAME_AFTER);
    play_out(player);
}

#[rstest]
fn game_takes_over_after_the_pick(area: Rect) {
    let mut player = game_film(area);
    play_out(&mut player);
    player.input(Input::Next);
    play_out(&mut player);
    player.input(Input::Number(1));
    assert_eq!(player.input_mode(), InputMode::Playback, "the quip is still typing");

    play_out(&mut player);
    let view = player.view();
    let leaving = view.leaving.as_ref().expect("the dare dissolves into the game");
    assert_eq!(leaving.transition, Transition::Dissolve);
    assert!(leaving.game.is_none());
    assert!(text(leaving.composition, COMPLETE).contains("Bold"));
    assert_eq!(player.input_mode(), InputMode::Typing);

    player.tick(LEAVE);
    let view = player.view();
    assert!(view.leaving.is_none());
    let on_screen = view.game.expect("the game shows");
    assert_eq!(on_screen.game.target, "ls");
    assert_eq!(on_screen.state.phase(), GamePhase::GetReady);
    assert_eq!(prompt(&view), None);
}

#[rstest]
fn keys_type_into_the_game(area: Rect) {
    let mut player = game_film(area);
    to_the_game(&mut player);
    player.tick(go_at());
    let inputs = [
        Input::Char('l'),
        Input::Next,
        Input::Left,
        Input::Right,
        Input::Number(2),
        Input::Char('x'),
    ];
    for input in inputs {
        assert_eq!(player.input(input), Outcome::Continue, "{input:?}");
    }
    let view = player.view();
    assert!(view.leaving.is_none());
    let on_screen = view.game.expect("the game shows");
    assert_eq!(on_screen.state.strokes(), [Stroke::Right, Stroke::Wrong]);
    assert_eq!(player.input(Input::Interrupt), Outcome::Quit);
}

#[rstest]
fn finished_game_advances_by_itself(area: Rect) {
    let mut player = game_film(area);
    to_the_game(&mut player);
    player.input(Input::Escape);
    player.tick(GAME_ENDING);
    let view = player.view();
    let on_screen = view.game.expect("the finished game stays on the screen");
    assert!(on_screen.state.finished());
    assert_eq!(prompt(&view), None);
    assert_eq!(player.input_mode(), InputMode::Playback);

    player.tick(GAME_AFTER);
    let view = player.view();
    let leaving = view.leaving.as_ref().expect("the scene sweeps out");
    assert_eq!(leaving.transition, Transition::Sweep);
    let left = leaving.game.expect("the game leaves");
    assert_eq!(left.state.phase(), GamePhase::OutOfTime);
    assert!(text(view.composition, COMPLETE).contains("Next scene"));
}

/// Going back onto the dare's screen keeps the answer, so the screen shows the finished game's
/// result at once and waits for a key. The game doesn't replay.
#[rstest]
fn back_onto_the_dare_shows_the_finished_game(area: Rect) {
    let mut player = game_film(area);
    past_the_game(&mut player);
    assert!(shown(&player.view()).contains("Next scene"));

    player.input(Input::Left);
    play_out(&mut player);
    let view = player.view();
    assert!(view.leaving.is_none(), "the screen waits for a key");
    let on_screen = view.game.expect("the game shows its result");
    assert!(on_screen.state.finished());
    assert_eq!(on_screen.state.phase(), GamePhase::OutOfTime);
    assert_eq!(on_screen.state.strokes(), [Stroke::Right], "the game doesn't replay");
    assert_eq!(prompt(&view), Some(PROMPT_CONTINUE));
    assert_eq!(player.input_mode(), InputMode::Playback);

    player.input(Input::Next);
    let view = player.view();
    assert!(view.leaving.is_some_and(|leaving| leaving.game.is_some()));
    assert!(text(view.composition, COMPLETE).contains("Next scene"));
}

/// How a test ends the game of [`game_film`].
#[derive(Debug, Clone, Copy)]
enum Finish {
    TimeOut,
    GiveUp,
    Type,
}

/// Ends the game of [`game_film`], which has reached "GO!", in the way of `finish`.
fn finish_game(player: &mut Player, finish: Finish) {
    match finish {
        Finish::TimeOut => player.tick(Duration::from_secs(3)),
        Finish::GiveUp => {
            player.input(Input::Escape);
        }
        Finish::Type => {
            player.input(Input::Char('l'));
            player.input(Input::Char('s'));
        }
    }
    player.tick(GAME_ENDING);
}

/// Going back past the dare and coming forward asks the dare again, and the answer plays the game
/// again from "Get ready". The cases cover each way that the first game can end.
#[rstest]
fn rewatching_replays_the_game(
    area: Rect,
    #[values(Finish::TimeOut, Finish::GiveUp, Finish::Type)] finish: Finish,
) {
    let mut player = game_film(area);
    to_the_game(&mut player);
    player.tick(go_at());
    finish_game(&mut player, finish);
    player.tick(GAME_AFTER);
    play_out(&mut player);
    assert!(shown(&player.view()).contains("Next scene"));
    player.input(Input::Left);
    player.input(Input::Left);
    assert!(shown(&player.view()).contains("First"));

    player.input(Input::Next);
    player.tick(Transition::Sweep.duration());
    let view = player.view();
    assert!(view.game.is_none(), "the dare comes before the game");
    assert!(shown(&view).contains("Dare") && !shown(&view).contains("Bold"));
    assert_eq!(prompt(&view), Some(PROMPT_CHOOSE));

    press(&mut player, Input::Number(2));
    play_out(&mut player);
    player.tick(LEAVE);
    let view = player.view();
    let on_screen = view.game.expect("the game plays again");
    assert_eq!(on_screen.state.phase(), GamePhase::GetReady);
    assert_eq!(on_screen.state.strokes(), []);
}

/// Goes back from the scene after the dare of [`game_film`] to the first scene, and comes forward
/// to the dare, which asks again.
fn back_past_the_dare(player: &mut Player) {
    player.input(Input::Left);
    play_out(player);
    player.input(Input::Left);
    assert!(shown(&player.view()).contains("First"), "{}", shown(&player.view()));
    player.input(Input::Next);
    player.tick(Transition::Sweep.duration());
}

/// A replayed game ends as a first play does: the film moves on [`GAME_AFTER`] after the result,
/// without a key.
#[rstest]
fn replayed_game_moves_on_by_itself(area: Rect) {
    let mut player = game_film(area);
    past_the_game(&mut player);
    assert!(shown(&player.view()).contains("Next scene"));
    back_past_the_dare(&mut player);
    assert_eq!(prompt(&player.view()), Some(PROMPT_CHOOSE));

    press(&mut player, Input::Number(1));
    play_out(&mut player);
    player.tick(LEAVE);
    player.tick(go_at());
    player.input(Input::Escape);
    player.tick(GAME_ENDING);
    let view = player.view();
    assert!(view.leaving.is_none() && !shown(&view).contains("Next scene"));
    assert_eq!(prompt(&view), None);

    player.tick(GAME_AFTER);
    play_out(&mut player);
    assert!(shown(&player.view()).contains("Next scene"), "{}", shown(&player.view()));
}

/// The game that the viewer plays for the first time leaves the prompt row empty.
#[rstest]
fn first_play_shows_no_skip_prompt(area: Rect) {
    let mut player = game_film(area);
    to_the_game(&mut player);
    let tick = Duration::from_millis(100);
    while player.view().game.is_some_and(|on_screen| !on_screen.state.finished()) {
        let view = player.view();
        let phase = view.game.map(|on_screen| on_screen.state.phase());
        assert_eq!(prompt(&view), None, "{phase:?}");
        player.tick(tick);
    }
}

/// When the viewer plays the game again, "press esc to skip" fades in as the game starts and
/// stays through the countdown and the typing. Escape gives up, and the prompt goes.
#[rstest]
fn replay_shows_the_skip_prompt(area: Rect) {
    let mut player = game_film(area);
    past_the_game(&mut player);
    back_past_the_dare(&mut player);
    let view = player.view();
    assert!(view.game.is_none(), "coming back past the dare asks it again");
    assert_eq!(prompt(&view), Some(PROMPT_CHOOSE));

    press(&mut player, Input::Number(1));
    play_out(&mut player);
    assert!(player.view().leaving.is_some(), "the dare dissolves into the game");
    assert_eq!(prompt(&player.view()), None);
    player.tick(LEAVE);
    let skip = |player: &Player| player.view().prompt.filter(|prompt| prompt.text == PROMPT_SKIP);
    assert_eq!(skip(&player).map(|prompt| prompt.shown), Some(Duration::ZERO));

    player.tick(GAME_GET_READY);
    assert_eq!(
        player.view().game.map(|on_screen| on_screen.state.phase()),
        Some(GamePhase::Count(GAME_COUNT_FROM))
    );
    assert_eq!(skip(&player).map(|prompt| prompt.shown), Some(GAME_GET_READY));

    player.tick(GAME_COUNT * u32::from(GAME_COUNT_FROM) + GAME_GO);
    assert_eq!(
        player.view().game.map(|on_screen| on_screen.state.phase()),
        Some(GamePhase::Typing)
    );
    assert!(skip(&player).is_some());

    player.input(Input::Escape);
    let view = player.view();
    assert_eq!(view.game.map(|on_screen| on_screen.state.phase()), Some(GamePhase::OutOfTime));
    assert_eq!(prompt(&view), None);
}

/// At the player's level, the only way to leave a game before it's over is to go back as the dare
/// dissolves into the game. Coming forward asks the dare again, and the game starts from its
/// start. The viewer hadn't seen the game, so it doesn't count as a replay.
#[rstest]
fn unfinished_game_starts_fresh(area: Rect) {
    let mut player = game_film(area);
    play_out(&mut player);
    player.input(Input::Next);
    play_out(&mut player);
    player.input(Input::Number(1));
    play_out(&mut player);
    assert!(player.view().leaving.is_some(), "the dare dissolves into the game");
    player.input(Input::Escape);
    player.input(Input::Left);
    assert!(shown(&player.view()).contains("First"));

    player.input(Input::Next);
    player.tick(Transition::Sweep.duration());
    assert_eq!(prompt(&player.view()), Some(PROMPT_CHOOSE));
    press(&mut player, Input::Number(1));
    play_out(&mut player);
    player.tick(LEAVE);
    let view = player.view();
    let on_screen = view.game.expect("the game shows");
    assert_eq!(on_screen.state.phase(), GamePhase::GetReady);
    assert_eq!(on_screen.state.strokes(), []);
    assert_eq!(prompt(&view), None);
}

/// How long the guess screen of [`guess_scene`] holds once answered.
const ANSWER_HOLD: Duration = Duration::from_secs(10);

/// A scene whose first screen asks a question and whose answered screen moves on to the reveal by
/// itself.
fn guess_scene() -> Scene {
    Scene {
        name: "guess",
        steps: vec![
            line("Guess"),
            choice(vec![
                option("Young", vec![line("Spot on")]),
                option("Old", vec![line("Not quite")]),
            ]),
            owl_engulf(Reveals::TerminalAge),
            line("Revealed"),
        ],
        ending: Ending::AdvanceAfterAnswer(ANSWER_HOLD),
    }
}

/// The player at the answered guess screen of [`guess_scene`], after `before` scenes that come
/// first, once the reaction has typed.
fn answered(before: usize, area: Rect) -> Player {
    let mut scenes: Vec<Scene> =
        (0..before).map(|_| scene("before", vec![line("Before")])).collect();
    scenes.push(guess_scene());
    let mut player = Player::new(scenes, area);
    for _ in 0..before {
        play_out(&mut player);
        player.input(Input::Next);
    }
    play_out(&mut player);
    press(&mut player, Input::Number(1));
    player.tick(Duration::from_secs(3));
    player
}

/// An answered guess moves on to the reveal after the hold without a key, and without a prompt.
#[rstest]
fn answered_guess_moves_on_after_the_hold(area: Rect) {
    let mut player = answered(0, area);
    assert!(shown(&player.view()).contains("Spot on"));
    assert_eq!(prompt(&player.view()), None);
    assert!(player.view().leaving.is_none());

    player.tick(ANSWER_HOLD);
    let view = player.view();
    assert!(matches!(view.leaving.map(|leaving| leaving.transition), Some(Transition::Engulf(_))));
    play_out(&mut player);
    assert!(shown(&player.view()).contains("Revealed"));
}

/// An unanswered guess waits for the viewer, however long that takes.
#[rstest]
fn unanswered_guess_waits(area: Rect) {
    let mut player = Player::new(vec![guess_scene()], area);
    player.tick(ANSWER_HOLD * 3);
    let view = player.view();
    assert!(view.leaving.is_none());
    assert_eq!(prompt(&view), Some(PROMPT_CHOOSE));
}

/// Coming back to the guess screen shows it complete, and the screen then waits for a key.
#[rstest]
fn revisited_guess_waits_for_a_key(area: Rect) {
    let mut player = answered(0, area);
    player.tick(ANSWER_HOLD);
    play_out(&mut player);
    assert!(shown(&player.view()).contains("Revealed"));

    player.input(Input::Left);
    player.tick(ANSWER_HOLD * 3);
    let view = player.view();
    assert!(shown(&view).contains("Spot on"));
    assert!(view.leaving.is_none());
    assert!(prompt(&view).is_some());

    player.input(Input::Next);
    assert!(matches!(
        player.view().leaving.map(|leaving| leaving.transition),
        Some(Transition::Engulf(_))
    ));
}

/// A guess that the viewer answers again after coming back to it moves on after the hold, as the
/// first answer does.
#[rstest]
fn answering_a_revisited_guess_again_moves_on_after_the_hold(area: Rect) {
    let mut player = answered(1, area);
    player.tick(ANSWER_HOLD);
    play_out(&mut player);
    for _ in 0..2 {
        player.input(Input::Left);
        play_out(&mut player);
    }
    assert!(shown(&player.view()).contains("Before"));
    player.input(Input::Next);
    play_out(&mut player);
    assert_eq!(prompt(&player.view()), Some(PROMPT_CHOOSE));

    press(&mut player, Input::Number(2));
    player.tick(Duration::from_secs(3));
    assert!(shown(&player.view()).contains("Not quite"));
    assert!(player.view().leaving.is_none());

    player.tick(ANSWER_HOLD);
    assert!(matches!(leaving_by(&player), Some(Transition::Engulf(_))));
}

/// Going back during the hold shows the screen before, which then waits as a revisit.
#[rstest]
fn going_back_during_the_hold_works(area: Rect) {
    let mut player = answered(1, area);
    player.input(Input::Back);
    play_out(&mut player);
    assert!(shown(&player.view()).contains("Before"));
    player.tick(ANSWER_HOLD * 3);
    assert!(shown(&player.view()).contains("Before"));
    assert!(player.view().leaving.is_none());
}

/// The player at the middle scene of a film that ends on the summary card, with an outro and the
/// card's scene after it.
fn film_with_card(area: Rect) -> Player {
    Player::new(
        vec![
            scene("middle", vec![line("Middle")]),
            auto_scene("outro", vec![line("Bye")], Duration::from_secs(1)),
            final_scene(),
        ],
        area,
    )
}

/// The transition of the screen that is leaving, if one is.
fn leaving_by(player: &Player) -> Option<Transition> {
    player.view().leaving.map(|leaving| leaving.transition)
}

/// Plays the film to the start of the outro's finale, with the outro still on screen.
fn to_the_finale(player: &mut Player) {
    play_out(player);
    player.input(Input::Next);
    assert_eq!(leaving_by(player), Some(Transition::Sweep));
    for _ in 0..200 {
        player.tick(Duration::from_millis(50));
        if leaving_by(player) == Some(Transition::Finale) {
            return;
        }
    }
    panic!("the outro never leaves");
}

/// Only the move from the last screen of the film to the card is the finale. The moves inside
/// the film are as before.
#[rstest]
fn only_the_move_to_the_card_is_the_finale(area: Rect) {
    let mut player = film_with_card(area);
    to_the_finale(&mut player);
}

/// The outro leaves slowly, the stage holds, and then the card shows at once.
#[rstest]
fn finale_dissolves_holds_and_shows_the_card(area: Rect) {
    let mut player = film_with_card(area);
    to_the_finale(&mut player);
    assert!(!player.view().leaving.expect("leaving").has_gone());
    assert!(!player.view().final_card);

    player.tick(FINALE_LEAVE);
    assert!(player.view().leaving.expect("the stage holds").has_gone());
    assert!(!player.view().final_card);

    player.tick(FINALE_GAP);
    assert!(player.view().leaving.is_none());
    assert!(player.view().final_card);
}

/// A key during the finale goes straight to the card.
#[rstest]
fn a_key_during_the_finale_shows_the_card(
    area: Rect,
    #[values(Input::Next, Input::Confirm, Input::Right)] key: Input,
) {
    let mut player = film_with_card(area);
    to_the_finale(&mut player);
    player.tick(Duration::from_millis(500));
    player.input(key);
    assert!(player.view().leaving.is_none());
    assert!(player.view().final_card);
}

/// Going back from the card into the outro and forward again plays the finale again.
#[rstest]
fn the_finale_plays_again_after_a_rewind(area: Rect) {
    let mut player = film_with_card(area);
    to_the_finale(&mut player);
    player.tick(FINALE_LEAVE + FINALE_GAP);
    assert!(player.view().final_card);

    player.input(Input::Left);
    play_out(&mut player);
    assert!(!player.view().final_card);
    player.input(Input::Next);
    assert_eq!(leaving_by(&player), Some(Transition::Finale));
}
