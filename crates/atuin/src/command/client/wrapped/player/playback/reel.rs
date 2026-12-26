//! The scenes of the film, split into screens, with the answers that the viewer gave on them.

use std::slice;
use std::time::Duration;

use ratatui::layout::Rect;

use super::GameView;
use crate::command::client::wrapped::player::compose::{Composition, compose_before};
use crate::command::client::wrapped::player::game::{GameState, TypingGame};
use crate::command::client::wrapped::player::prose::Prose;
use crate::command::client::wrapped::player::script::{
    Choice, ChoiceOption, Ending, Engulf, Scene, Step,
};

/// The scenes of the film, split into screens, with the answers that the viewer gave on them.
pub struct Reel {
    scenes: Vec<ReelScene>,
}

/// One screen of the film.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenId {
    pub scene: usize,
    pub screen: usize,
}

/// A scene and its screens.
struct ReelScene {
    scene: Scene,
    /// The scene's screens, in the order of [`Scene::screens`].
    screens: Vec<ScreenScript>,
}

/// The steps of a screen, and the answers that the viewer gave on it.
struct ScreenScript {
    /// Where the screen's steps start in the scene's steps.
    start: usize,
    /// Where the screen's steps end in the scene's steps.
    end: usize,
    /// The option that the viewer picked at each answered choice, in the order in which
    /// `compose` meets the choices.
    picks: Vec<usize>,
    /// The number of `picks` that a rewind keeps: the picks up to the last one whose action has
    /// run.
    kept: usize,
    /// Whether a rewind has cleared picks that the viewer hasn't made again.
    rewound: bool,
    /// A copy of the screen's steps that has each action's report in front of its option's
    /// steps, once an action has reported.
    reported: Option<Vec<Step>>,
    /// The latest game on the screen, once the viewer has started it.
    game: Option<GameState>,
    /// Whether the viewer has played a game on the screen before the latest one.
    round: Round,
}

/// Whether the viewer has played a screen's game before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Round {
    First,
    /// The viewer played the game, went back past it and is playing it again.
    Replay,
}

impl ScreenId {
    /// The first screen of the film.
    pub const FIRST: Self = Self {
        scene: 0,
        screen: 0,
    };
}

impl Reel {
    pub fn new(scenes: impl IntoIterator<Item = Scene>) -> Self {
        let mut reel = Self { scenes: Vec::new() };
        reel.push(scenes);
        reel
    }

    /// Adds scenes after the last scene, and returns the first screen of the first one.
    pub fn push(&mut self, scenes: impl IntoIterator<Item = Scene>) -> Option<ScreenId> {
        let first = self.scenes.len();
        self.scenes.extend(scenes.into_iter().map(ReelScene::new));
        (first < self.scenes.len()).then_some(ScreenId {
            scene: first,
            screen: 0,
        })
    }

    pub fn first(&self) -> Option<ScreenId> {
        (!self.scenes.is_empty()).then_some(ScreenId::FIRST)
    }

    /// The last screen of the last scene.
    pub fn last(&self) -> Option<ScreenId> {
        let scene = self.scenes.len().checked_sub(1)?;
        Some(self.last_screen_of(scene))
    }

    /// The screen after `at`, which is in the next scene if `at` is the last screen of its scene.
    pub fn next(&self, at: ScreenId) -> Option<ScreenId> {
        if at.screen + 1 < self.scenes[at.scene].screens.len() {
            return Some(ScreenId {
                screen: at.screen + 1,
                ..at
            });
        }
        (at.scene + 1 < self.scenes.len()).then_some(ScreenId {
            scene: at.scene + 1,
            screen: 0,
        })
    }

    /// The screen before `at`, which is in the previous scene if `at` is the first screen of
    /// its scene.
    pub fn previous(&self, at: ScreenId) -> Option<ScreenId> {
        if let Some(screen) = at.screen.checked_sub(1) {
            return Some(ScreenId { screen, ..at });
        }
        let scene = at.scene.checked_sub(1)?;
        Some(self.last_screen_of(scene))
    }

    /// The engulf that the screen `at` starts with, if the screen starts with one.
    pub fn engulf(&self, at: ScreenId) -> Option<Engulf> {
        match self.steps(at).first() {
            Some(&Step::Engulf(engulf)) => Some(engulf),
            _ => None,
        }
    }

    /// The engulf that the screen `at` leaves by when the viewer moves on, if there's one.
    fn engulf_after(&self, at: ScreenId) -> Option<Engulf> {
        let next = self.next(at).filter(|next| next.scene == at.scene)?;
        self.engulf(next)
    }

    /// The ending of the scene of `at`, if `at` is the scene's last screen.
    pub fn ending(&self, at: ScreenId) -> Option<Ending> {
        let scene = &self.scenes[at.scene];
        (at.screen + 1 == scene.screens.len()).then_some(scene.scene.ending)
    }

    /// How long the screen of `at` holds once the viewer has answered its choice, if its scene lets
    /// answered screens move on by itself.
    ///
    /// The scene's last screen never moves on by itself.
    pub fn answer_hold(&self, at: ScreenId) -> Option<Duration> {
        let scene = &self.scenes[at.scene];
        let Ending::AdvanceAfterAnswer(hold) = scene.scene.ending else {
            return None;
        };
        let is_last = at.screen + 1 == scene.screens.len();
        let has_choice = self.steps(at).iter().any(|step| matches!(step, Step::Choice(_)));
        (!is_last && has_choice).then_some(hold)
    }

    /// Composes the screen with the viewer's answers, and with the prompt of the engulf that
    /// follows the screen, if one does.
    pub fn compose(&self, at: ScreenId, area: Rect) -> Composition {
        compose_before(self.steps(at), &self.script(at).picks, self.engulf_after(at), area)
    }

    /// The first choice on the screen that the viewer hasn't answered.
    pub fn unanswered_choice(&self, at: ScreenId) -> Option<&Choice> {
        unanswered_choice(self.steps(at), &mut self.script(at).picks.iter())
    }

    /// Records the viewer's answer to the first unanswered choice on the screen.
    pub fn answer(&mut self, at: ScreenId, pick: usize) {
        let script = &mut self.scenes[at.scene].screens[at.screen];
        script.picks.push(pick);
        script.rewound = false;
    }

    /// Clears the viewer's answers on every screen after `to`, so that the viewer answers their
    /// choices again and plays their games again. The answers on `to` itself stay.
    ///
    /// An answer whose action has run stays, along with the answers that lead to it, because the
    /// action can't be undone.
    pub fn rewind_after(&mut self, to: ScreenId) {
        let screens = self.scenes[to.scene..].iter_mut().flat_map(|scene| &mut scene.screens);
        for script in screens.skip(to.screen + 1) {
            script.rewind();
        }
    }

    /// Whether a rewind has cleared answers on the screen that the viewer hasn't given again.
    pub fn is_rewound(&self, at: ScreenId) -> bool {
        self.script(at).rewound
    }

    /// Puts the report of the last answer's action in front of the steps of the picked option,
    /// a blank row below the choice.
    pub fn report(&mut self, at: ScreenId, report: Prose) {
        let ReelScene { scene, screens } = &mut self.scenes[at.scene];
        let script = &mut screens[at.screen];
        let steps =
            script.reported.get_or_insert_with(|| scene.steps[script.start..script.end].to_vec());
        if let Some(option) = last_picked_option(steps, &mut script.picks.iter()) {
            option.then.splice(0..0, [Step::Blank, Step::Line(report)]);
        }
        script.kept = script.picks.len();
    }

    /// The latest game on the screen, if the viewer has started one.
    pub fn game(&self, at: ScreenId) -> Option<GameView<'_>> {
        let state = self.script(at).game.as_ref()?;
        let game = self.typing_game(at)?;
        Some(GameView { game, state })
    }

    pub fn game_mut(&mut self, at: ScreenId) -> Option<&mut GameState> {
        self.scenes[at.scene].screens[at.screen].game.as_mut()
    }

    /// Whether the viewer has played the screen's game before the latest game.
    pub fn round(&self, at: ScreenId) -> Round {
        self.script(at).round
    }

    /// Starts a new game on the screen, if the viewer's answers lead to one.
    pub fn start_game(&mut self, at: ScreenId) -> Option<&mut GameState> {
        let state = GameState::new(self.typing_game(at)?);
        Some(self.scenes[at.scene].screens[at.screen].game.insert(state))
    }

    /// The game that the viewer's answers lead to on the screen.
    fn typing_game(&self, at: ScreenId) -> Option<&TypingGame> {
        game_in(self.steps(at), &mut self.script(at).picks.iter())
    }

    fn last_screen_of(&self, scene: usize) -> ScreenId {
        ScreenId {
            scene,
            screen: self.scenes[scene].screens.len() - 1,
        }
    }

    fn script(&self, at: ScreenId) -> &ScreenScript {
        &self.scenes[at.scene].screens[at.screen]
    }

    fn steps(&self, at: ScreenId) -> &[Step] {
        let scene = &self.scenes[at.scene];
        let script = &scene.screens[at.screen];
        script.reported.as_deref().unwrap_or_else(|| &scene.scene.steps[script.start..script.end])
    }
}

impl ReelScene {
    /// Splits the scene into its screens.
    ///
    /// A scene without any steps still has one screen.
    fn new(scene: Scene) -> Self {
        let mut screens: Vec<ScreenScript> =
            scene.screens().map(|steps| ScreenScript::new(steps.start, steps.end)).collect();
        if screens.is_empty() {
            screens.push(ScreenScript::new(0, 0));
        }
        Self { scene, screens }
    }
}

impl ScreenScript {
    const fn new(start: usize, end: usize) -> Self {
        Self {
            start,
            end,
            picks: Vec::new(),
            kept: 0,
            rewound: false,
            reported: None,
            game: None,
            round: Round::First,
        }
    }

    /// Clears the picks after the last one whose action has run, and forgets the game. A game
    /// that had started playing makes the next game a replay.
    fn rewind(&mut self) {
        if self.picks.len() > self.kept {
            self.picks.truncate(self.kept);
            self.rewound = true;
        }
        if self.game.take().is_some_and(|game| game.elapsed() > Duration::ZERO) {
            self.round = Round::Replay;
        }
    }
}

/// The first choice in `steps` that `picks` doesn't answer, in the order in which `compose`
/// meets the choices.
fn unanswered_choice<'s>(
    steps: &'s [Step],
    picks: &mut slice::Iter<'_, usize>,
) -> Option<&'s Choice> {
    for step in steps {
        let Step::Choice(choice) = step else {
            continue;
        };
        let Some(option) = picks.next().and_then(|&pick| choice.options.get(pick)) else {
            return Some(choice);
        };
        if let Some(choice) = unanswered_choice(&option.then, picks) {
            return Some(choice);
        }
    }
    None
}

/// The first game in `steps` that `picks` lead to, in the order in which `compose` meets the
/// steps.
fn game_in<'s>(steps: &'s [Step], picks: &mut slice::Iter<'_, usize>) -> Option<&'s TypingGame> {
    for step in steps {
        match step {
            Step::Game(game) => return Some(game),
            Step::Choice(choice) => {
                let option = choice.options.get(*picks.next()?)?;
                if let Some(game) = game_in(&option.then, picks) {
                    return Some(game);
                }
            }
            _ => {}
        }
    }
    None
}

/// The option that the last of `picks` picked, in the order in which `compose` meets the
/// choices.
fn last_picked_option<'s>(
    steps: &'s mut [Step],
    picks: &mut slice::Iter<'_, usize>,
) -> Option<&'s mut ChoiceOption> {
    for step in steps {
        let Step::Choice(choice) = step else {
            continue;
        };
        let option = choice.options.get_mut(*picks.next()?)?;
        if picks.as_slice().is_empty() {
            return Some(option);
        }
        if let Some(option) = last_picked_option(&mut option.then, picks) {
            return Some(option);
        }
    }
    None
}
