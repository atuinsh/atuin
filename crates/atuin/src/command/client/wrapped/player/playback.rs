//! Playing scenes: advancing through their screens over time, and reacting to the viewer's keys.

mod key_gap;
mod reel;
mod screen;

#[cfg(test)]
mod tests;

use std::mem;
use std::time::Duration;

use ratatui::layout::Rect;

use self::key_gap::{KeyGap, Press};
use self::reel::{Reel, Round, ScreenId};
use self::screen::{Hold, Reveal, ScreenPlay};
use super::compose::{Composition, Playhead};
use super::draw::{PROMPT_CHOOSE, PROMPT_CONTINUE, PROMPT_FINAL, PROMPT_SKIP, PROMPT_START};
use super::game::{GamePhase, GameState, TypingGame};
use super::prose::Prose;
use super::script::{Action, Ending, Flood, Scene};
use super::timing::{FINALE_GAP, FINALE_LEAVE, FLOOD, LEAVE, PROMPT_FADE, SCENE_GAP, SCENE_LEAVE};

/// A key that the viewer pressed, as the player understands it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// Skips the typing or moves on.
    Next,
    /// Does what [`Input::Next`] does, and also picks the selected option at a choice.
    Confirm,
    /// Goes back a screen, or selects the option on the left at a choice.
    Left,
    /// Goes back a screen, from a choice too, whichever option is selected.
    Back,
    /// Skips the typing, moves on, or selects the option on the right.
    Right,
    /// Picks an option by its 1-based number.
    Number(u8),
    Quit,
    Interrupt,
    /// Hands the terminal back to the shell until the process continues.
    Suspend,
    Char(char),
    /// Deletes the last key that the viewer typed into the typing game.
    Backspace,
    Escape,
    /// Copies the final card.
    Copy,
}

/// How the film reads keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    /// Keys move through the film.
    Playback,
    /// Keys type into the typing game.
    Typing,
}

/// Whether the film goes on after an input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Continue,
    Quit,
    /// The film gives the terminal back and stops until the process continues.
    Suspend,
}

/// Whether more scenes are coming.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waiting {
    /// More scenes will come once the facts are ready.
    ForFacts,
    No,
}

/// What the player is showing at a moment.
pub struct View<'a> {
    /// The current screen, which is empty once the viewer has gone past the last scene.
    pub composition: &'a Composition,
    /// How far the current screen has played.
    ///
    /// `elapsed` keeps growing at a blocker, so that looping effects such as the shine can
    /// follow it.
    pub playhead: Playhead,
    /// The option that the viewer has selected, if a choice is waiting for an answer.
    pub selection: Option<usize>,
    /// The prompt that asks for a key, if the player is waiting for one.
    pub prompt: Option<Prompt>,
    /// The screen that is leaving, complete.
    ///
    /// The current screen starts once the leave has finished, so a frame during a leave should
    /// show only the leaving screen.
    pub leaving: Option<LeaveProgress<'a>>,
    /// Whether the viewer has gone past the last scene and more scenes are coming.
    pub waiting: bool,
    /// The game that has taken the current screen over, if one has. The screen shows the game
    /// in place of its composition.
    pub game: Option<GameView<'a>>,
    /// Whether the film is showing its final card, which it does on the last screen of a scene
    /// with [`Ending::Final`] once no screen is leaving.
    pub final_card: bool,
}

/// A typing game and how it's going.
#[derive(Debug, Clone, Copy)]
pub struct GameView<'a> {
    pub game: &'a TypingGame,
    pub state: &'a GameState,
}

/// The prompt that asks for a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prompt {
    pub text: &'static str,
    pub place: PromptPlace,
    /// The time since the prompt started to fade in.
    ///
    /// A prompt that shows at once has finished its fade as it appears, so `shown` starts at
    /// [`PROMPT_FADE`] for it.
    pub shown: Duration,
    pub shine: Shine,
}

/// Where a prompt sits, which decides how the prompt looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptPlace {
    /// Centered on the bottom row of the screen, muted.
    Bottom,
    /// At `rect`, after the screen's content, in a color of `flood`. `flood` is the flood of the
    /// engulf that the prompt leads to, in full color. The prompt leaves along with the content.
    Content {
        rect: Rect,
        flood: Flood,
    },
}

/// Whether a shine sweeps over a prompt once the prompt has faded in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shine {
    /// A shine sweeps over the prompt every so often, to draw the eye to the prompt.
    Sweeps,
    /// The prompt keeps its muted color, so that it stays quiet.
    Never,
}

impl Prompt {
    /// The time since the shine started to sweep over the prompt in a loop, or `None` if the
    /// shine hasn't started. The shine starts once the prompt has faded in, and a prompt with
    /// [`Shine::Never`] never shines.
    pub const fn shine_elapsed(&self) -> Option<Duration> {
        match self.shine {
            Shine::Sweeps => self.shown.checked_sub(PROMPT_FADE),
            Shine::Never => None,
        }
    }
}

/// A screen that is leaving.
pub struct LeaveProgress<'a> {
    pub composition: &'a Composition,
    /// The game that had taken the screen over, if one had. The screen leaves with the game in
    /// place of its composition.
    pub game: Option<GameView<'a>>,
    pub transition: Transition,
    /// The time since the leave started, which is less than the transition's
    /// [`Transition::duration`].
    pub elapsed: Duration,
    /// How far the screen had played when the screen started to leave.
    pub left_at: Playhead,
    /// The prompt in the screen's content, if the screen was showing one. The prompt leaves
    /// along with the content.
    pub prompt: Option<Prompt>,
}

/// How a screen leaves, which tells the viewer whether the next screen belongs to the same
/// scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transition {
    /// The text dissolves as the background fades to the stage, and the next screen of the
    /// same scene follows.
    Dissolve,
    /// The screen sweeps out to the stage from the left, and the empty stage holds for a moment
    /// before the next scene starts.
    Sweep,
    /// The last screen of the film dissolves slowly, and the empty stage holds before the summary
    /// card appears.
    Finale,
    /// The flood grows over the screen from its center and washes its text away, and the next
    /// screen of the same scene starts on the bare flood.
    Engulf(Flood),
}

impl Transition {
    /// The time that the leaving screen takes to go.
    pub const fn exit(self) -> Duration {
        match self {
            Self::Dissolve => LEAVE,
            Self::Sweep => SCENE_LEAVE,
            Self::Finale => FINALE_LEAVE,
            Self::Engulf(_) => FLOOD,
        }
    }

    /// The time from the start of the leave to the start of the next screen.
    pub const fn duration(self) -> Duration {
        match self {
            Self::Dissolve => LEAVE,
            Self::Sweep => SCENE_LEAVE.saturating_add(SCENE_GAP),
            Self::Finale => FINALE_LEAVE.saturating_add(FINALE_GAP),
            Self::Engulf(_) => FLOOD,
        }
    }
}

impl LeaveProgress<'_> {
    /// Whether the leaving screen has gone, which leaves the stage empty until the next screen
    /// starts.
    pub fn has_gone(&self) -> bool {
        self.elapsed >= self.transition.exit()
    }

    /// The playhead of the leaving screen as if the screen had kept playing, so that the
    /// screen's looping effects keep moving through the leave.
    pub const fn playhead(&self) -> Playhead {
        Playhead {
            segment: self.left_at.segment,
            elapsed: self.left_at.elapsed.saturating_add(self.elapsed),
        }
    }
}

/// Plays scenes one screen at a time, as time passes and the viewer presses keys.
pub struct Player {
    reel: Reel,
    /// The current screen, or `None` once the viewer has gone past the last scene.
    showing: Option<Showing>,
    leaving: Option<Leaving>,
    waiting: Waiting,
    area: Rect,
    key_gap: KeyGap,
}

/// The screen that the player is showing.
struct Showing {
    at: ScreenId,
    play: ScreenPlay,
    arrival: Arrival,
}

/// How the player came to show a screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arrival {
    /// The player is playing the screen from its start.
    Played,
    /// The player is showing the screen complete, because the viewer went back to it, or came
    /// back to answer its choices again.
    Revisited,
    /// The viewer answered a choice on a revisited screen, so the player is playing the rest of
    /// the screen as on a first play.
    Answered,
}

/// What moves the playback on once a screen has played to its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Exit {
    /// A key moves the playback on, or ends the film after the last screen.
    Key,
    /// The playback moves on by itself after the delay.
    After(Duration),
    /// The playback stays, because the screen ends the film.
    Never,
}

/// A screen that is leaving, complete.
struct Leaving {
    composition: Composition,
    /// The screen, if a game had taken it over.
    game: Option<ScreenId>,
    transition: Transition,
    elapsed: Duration,
    left_at: Playhead,
    /// The prompt in the screen's content as the leave started, if the screen was showing one.
    prompt: Option<Prompt>,
}

/// The composition after the last scene.
static NOTHING: Composition = Composition {
    cells: Vec::new(),
    frames: Vec::new(),
    effects: Vec::new(),
    segments: Vec::new(),
    logo: None,
    logotype: None,
    reveal_prompt: None,
    tickers: Vec::new(),
    typing_runs: Vec::new(),
};

impl Player {
    /// Starts playing the first scene, with [`Waiting::No`].
    pub fn new(scenes: Vec<Scene>, area: Rect) -> Self {
        let mut player = Self {
            reel: Reel::new(scenes),
            showing: None,
            leaving: None,
            waiting: Waiting::No,
            area,
            key_gap: KeyGap::default(),
        };
        player.forward(player.reel.first());
        player
    }

    /// Adds scenes after the last scene, and plays the first of them if the viewer has gone past
    /// the last scene.
    pub fn push_scenes(&mut self, scenes: impl IntoIterator<Item = Scene>) {
        let first = self.reel.push(scenes);
        if self.showing.is_none() && first.is_some() {
            self.forward(first);
        }
    }

    pub const fn set_waiting(&mut self, waiting: Waiting) {
        self.waiting = waiting;
    }

    pub fn tick(&mut self, dt: Duration) {
        self.key_gap.tick(dt);
        let Some(dt) = self.tick_leave(dt) else {
            return;
        };
        if let Some(showing) = &mut self.showing {
            showing.play.tick(dt);
        }
        self.tick_game(dt);
        // The last screen waits for a key, so an advance by itself never ends the film.
        if self.auto_advance_is_due() {
            self.advance();
        }
    }

    pub fn input(&mut self, input: Input) -> Outcome {
        let press = self.key_gap.press(input);
        match input {
            Input::Quit | Input::Interrupt => return Outcome::Quit,
            // The film copies its final card itself.
            Input::Suspend => return Outcome::Suspend,
            Input::Copy => {}
            Input::Char(_) | Input::Backspace | Input::Escape => {
                if let Some(game) = self.live_game() {
                    game.input(input);
                }
            }
            Input::Next
            | Input::Confirm
            | Input::Left
            | Input::Back
            | Input::Right
            | Input::Number(_) => {
                let outcome = match self.leaving.take() {
                    None => self.navigate(input, press),
                    // Left and Back undo an advance that the viewer made by mistake.
                    Some(_) if matches!(input, Input::Left | Input::Back) => {
                        self.back();
                        Outcome::Continue
                    }
                    // The viewer hasn't seen the new screen yet, so the other keys only end the
                    // leave.
                    Some(_) => Outcome::Continue,
                };
                if self.choice_has_just_come_up() {
                    self.key_gap.choice_came_up();
                }
                return outcome;
            }
        }
        Outcome::Continue
    }

    /// How the film reads keys, which type into a game for as long as the game holds the screen.
    pub fn input_mode(&self) -> InputMode {
        match self.showing.as_ref().map(|showing| showing.play.hold()) {
            Some(Hold::Game) => InputMode::Typing,
            _ => InputMode::Playback,
        }
    }

    /// Lays the current screen out again for `area`, and keeps its playhead. A screen that is
    /// leaving loses its logo image.
    pub fn resize(&mut self, area: Rect) {
        self.area = area;
        // The terminal redraws everything after a resize, and a sixel or iTerm2 image that has
        // lost its first cell can't be drawn again in part, so a leaving image goes at once.
        if let Some(leaving) = &mut self.leaving {
            leaving.composition.logo = None;
        }
        if let Some(showing) = &mut self.showing {
            showing.play.recompose(self.reel.compose(showing.at, area));
        }
    }

    /// Hands out the action of the option that the viewer picked, once.
    pub fn take_action(&mut self) -> Option<Action> {
        self.showing.as_mut()?.play.take_action()
    }

    /// Shows the report of the picked option's action, followed by the option's steps.
    pub fn action_done(&mut self, report: Prose) {
        let Some(showing) = &mut self.showing else {
            return;
        };
        if !showing.play.awaits_report() {
            return;
        }
        self.reel.report(showing.at, report);
        showing.play.report(self.reel.compose(showing.at, self.area));
    }

    pub fn view(&self) -> View<'_> {
        let play = self.showing.as_ref().map(|showing| &showing.play);
        View {
            composition: play.map_or(&NOTHING, ScreenPlay::composition),
            playhead: play.map_or(
                Playhead {
                    segment: 0,
                    elapsed: Duration::ZERO,
                },
                ScreenPlay::playhead,
            ),
            selection: play.and_then(ScreenPlay::selection),
            prompt: self.prompt(),
            leaving: self.leaving.as_ref().map(|leaving| LeaveProgress {
                composition: &leaving.composition,
                game: leaving.game.and_then(|at| self.reel.game(at)),
                transition: leaving.transition,
                elapsed: leaving.elapsed,
                left_at: leaving.left_at,
                prompt: leaving.prompt.map(|prompt| Prompt {
                    shown: prompt.shown.saturating_add(leaving.elapsed),
                    ..prompt
                }),
            }),
            waiting: self.showing.is_none() && self.waiting == Waiting::ForFacts,
            game: self
                .showing
                .as_ref()
                .filter(|showing| showing.play.has_reached_game())
                .and_then(|showing| self.reel.game(showing.at)),
            final_card: self.leaving.is_none()
                && self.showing.as_ref().is_some_and(|showing| self.exit(showing) == Exit::Never),
        }
    }

    /// Whether the showing screen's choice has come up at this moment, as it does when a key shows
    /// the rest of the screen at once.
    fn choice_has_just_come_up(&self) -> bool {
        let hold = self.showing.as_ref().map(|showing| showing.play.hold());
        hold == Some(Hold::Choice {
            held: Duration::ZERO,
        })
    }

    /// Acts on a key that moves through the film.
    ///
    /// A choice takes an answer only from a deliberate press, so that a held key can't answer it.
    fn navigate(&mut self, input: Input, press: Press) -> Outcome {
        let Some(showing) = &mut self.showing else {
            if matches!(input, Input::Left | Input::Back) {
                self.back();
            }
            return Outcome::Continue;
        };
        match (showing.play.hold(), input) {
            (Hold::Typing, Input::Next | Input::Confirm | Input::Right) => showing.play.skip(),
            (Hold::Key { .. }, Input::Next | Input::Confirm | Input::Right) => {
                showing.play.pass_key();
            }
            (Hold::End { .. }, Input::Next | Input::Confirm | Input::Right) => {
                return self.advance();
            }
            (Hold::Typing | Hold::Key { .. } | Hold::End { .. }, Input::Left | Input::Back)
            | (Hold::Choice { .. }, Input::Back) => self.back(),
            (Hold::Choice { .. }, Input::Left) => showing.play.select_previous(),
            (Hold::Choice { .. }, Input::Right) => showing.play.select_next(),
            (Hold::Choice { .. }, Input::Confirm) if press == Press::Deliberate => {
                if let Some(selection) = showing.play.selection() {
                    self.pick(selection);
                }
            }
            (Hold::Choice { .. }, Input::Number(number)) if press == Press::Deliberate => {
                if let Some(pick) = usize::from(number).checked_sub(1) {
                    self.pick(pick);
                }
            }
            _ => {}
        }
        Outcome::Continue
    }

    /// Answers the choice that is holding the playback with the option at index `pick`, if there's
    /// such an option.
    fn pick(&mut self, pick: usize) {
        let Some(showing) = &mut self.showing else {
            return;
        };
        let choice = self.reel.unanswered_choice(showing.at);
        let Some(option) = choice.and_then(|choice| choice.options.get(pick)) else {
            return;
        };
        let action = option.action.clone();
        if showing.arrival == Arrival::Revisited {
            showing.arrival = Arrival::Answered;
        }
        self.reel.answer(showing.at, pick);
        showing.play.answer(self.reel.compose(showing.at, self.area), action);
    }

    /// Moves on from the end of the current screen, or ends the film after the last screen.
    ///
    /// A screen that ends the film stays.
    fn advance(&mut self) -> Outcome {
        let Some(showing) = &self.showing else {
            return Outcome::Continue;
        };
        if self.exit(showing) == Exit::Never {
            return Outcome::Continue;
        }
        let next = self.reel.next(showing.at);
        if next.is_none() && self.waiting == Waiting::No {
            return Outcome::Quit;
        }
        self.forward(next);
        Outcome::Continue
    }

    /// Moves to the screen `to`, or past the last scene if `to` is `None`.
    ///
    /// The current screen, if there's one, starts leaving by the transition from it to `to`.
    fn forward(&mut self, to: Option<ScreenId>) {
        let prompt = self.prompt().filter(|prompt| prompt.place != PromptPlace::Bottom);
        let showing = to.map(|at| self.arrive(at));
        if let Some(old) = mem::replace(&mut self.showing, showing) {
            self.leaving = Some(Leaving {
                left_at: old.play.playhead(),
                game: old.play.has_reached_game().then_some(old.at),
                transition: self.transition(old.at, to),
                composition: old.play.into_composition(),
                elapsed: Duration::ZERO,
                prompt,
            });
        }
    }

    /// How the screen `from` leaves for the screen `to`, or for whatever comes after the last
    /// scene if `to` is `None`.
    ///
    /// A screen dissolves into the next screen of its scene, or the next screen's flood engulfs
    /// it if the next screen starts with one. The screen before the final card dissolves slowly,
    /// and any other screen sweeps out.
    fn transition(&self, from: ScreenId, to: Option<ScreenId>) -> Transition {
        match to {
            Some(to) if to.scene == from.scene => {
                let engulf = self.reel.engulf(to);
                engulf.map_or(Transition::Dissolve, |engulf| Transition::Engulf(engulf.flood))
            }
            Some(to) if self.reel.ending(to) == Some(Ending::Final) => Transition::Finale,
            _ => Transition::Sweep,
        }
    }

    /// The screen `at`, which plays from its start.
    ///
    /// A screen whose answers a rewind has cleared shows complete instead, because the viewer has
    /// seen the screen.
    fn arrive(&self, at: ScreenId) -> Showing {
        let composition = self.reel.compose(at, self.area);
        if self.reel.is_rewound(at) {
            return Showing {
                at,
                play: ScreenPlay::complete(composition),
                arrival: Arrival::Revisited,
            };
        }
        Showing {
            at,
            play: ScreenPlay::start(composition),
            arrival: Arrival::Played,
        }
    }

    /// Shows the previous screen complete with its answers, and rewinds the answers on the screens
    /// after it.
    fn back(&mut self) {
        let to = match &self.showing {
            Some(showing) => self.reel.previous(showing.at),
            None => self.reel.last(),
        };
        let Some(to) = to else {
            return;
        };
        self.reel.rewind_after(to);
        self.leaving = None;
        self.showing = Some(Showing {
            at: to,
            play: ScreenPlay::complete(self.reel.compose(to, self.area)),
            arrival: Arrival::Revisited,
        });
    }

    /// Plays the game that is holding the current screen, and starts the game once the playback
    /// reaches it. The screen dissolves before the game starts.
    fn tick_game(&mut self, dt: Duration) {
        let Some(showing) = &mut self.showing else {
            return;
        };
        if showing.play.hold() != Hold::Game {
            return;
        }
        if let Some(game) = self.reel.game_mut(showing.at) {
            game.tick(dt);
            if game.finished() {
                showing.play.pass_game();
            }
            return;
        }
        if self.reel.start_game(showing.at).is_none() {
            showing.play.pass_game();
            return;
        }
        self.leaving = Some(Leaving {
            left_at: showing.play.playhead(),
            composition: showing.play.give_way(),
            game: None,
            transition: Transition::Dissolve,
            elapsed: Duration::ZERO,
            prompt: None,
        });
    }

    /// The game that is holding the current screen.
    fn live_game(&mut self) -> Option<&mut GameState> {
        let showing = self.showing.as_ref()?;
        if showing.play.hold() != Hold::Game {
            return None;
        }
        self.reel.game_mut(showing.at)
    }

    /// Advances the leave by `dt`, and returns the time that is left over once the leave has
    /// finished.
    fn tick_leave(&mut self, dt: Duration) -> Option<Duration> {
        let Some(leaving) = &mut self.leaving else {
            return Some(dt);
        };
        leaving.elapsed = leaving.elapsed.saturating_add(dt);
        let rest = leaving.elapsed.checked_sub(leaving.transition.duration())?;
        self.leaving = None;
        Some(rest)
    }

    fn auto_advance_is_due(&self) -> bool {
        let Some(showing) = &self.showing else {
            return false;
        };
        match (showing.play.hold(), self.exit(showing)) {
            (Hold::End { held }, Exit::After(delay)) => held >= delay,
            _ => false,
        }
    }

    /// What moves the playback on once `showing` has played to its end.
    ///
    /// The last screen of the film waits for the key that ends the film, unless the screen's scene
    /// has [`Ending::Final`]. A screen that [`Ending::AdvanceAfterAnswer`] moves on is the
    /// exception, which moves on once its choice is answered. A revisited screen waits for a key
    /// too, unless the viewer answers a choice on it. A replayed game then ends as a first play does.
    fn exit(&self, showing: &Showing) -> Exit {
        if let Some(hold) = self.reel.answer_hold(showing.at)
            && showing.arrival != Arrival::Revisited
        {
            return Exit::After(hold);
        }
        let Some(ending) = self.reel.ending(showing.at) else {
            return Exit::Key;
        };
        if ending == Ending::Final {
            return Exit::Never;
        }
        let is_last = self.reel.next(showing.at).is_none() && self.waiting == Waiting::No;
        match (ending, showing.arrival) {
            (Ending::AutoAdvance(delay), Arrival::Played | Arrival::Answered) if !is_last => {
                Exit::After(delay)
            }
            _ => Exit::Key,
        }
    }

    fn prompt(&self) -> Option<Prompt> {
        let showing = self.showing.as_ref()?;
        let state = showing.play.hold();
        let exit = self.exit(showing);
        let held = match state {
            Hold::Key { held } | Hold::Choice { held } => held,
            Hold::End { held } if matches!(exit, Exit::Key | Exit::Never) => held,
            Hold::Game => return self.skip_prompt(showing),
            Hold::Typing | Hold::Action | Hold::End { .. } => return None,
        };
        let shown = match showing.play.reveal() {
            Reveal::Typed => held,
            Reveal::AtOnce => PROMPT_FADE.saturating_add(held),
        };
        // The screen's own prompt, which it places after its content, asks for the key that ends
        // the screen. A screen whose content leaves no room for the prompt shows it on the bottom
        // row.
        if let Hold::End { .. } = state
            && matches!(exit, Exit::Key | Exit::Never)
            && let Some(reveal) = showing.play.composition().reveal_prompt
        {
            let place = if reveal.rect.is_empty() {
                PromptPlace::Bottom
            } else {
                PromptPlace::Content {
                    rect: reveal.rect,
                    flood: reveal.flood,
                }
            };
            return Some(Prompt {
                text: reveal.text,
                place,
                shown,
                shine: Shine::Sweeps,
            });
        }
        let text = match state {
            Hold::Choice { .. } => PROMPT_CHOOSE,
            Hold::End { .. } if exit == Exit::Never => PROMPT_FINAL,
            _ if showing.at == ScreenId::FIRST && showing.arrival == Arrival::Played => {
                PROMPT_START
            }
            _ => PROMPT_CONTINUE,
        };
        Some(Prompt {
            text,
            place: PromptPlace::Bottom,
            shown,
            shine: Shine::Sweeps,
        })
    }

    /// The prompt that offers escape during the countdown and the typing of a game that the viewer
    /// is playing again. The prompt fades in as the game starts, and doesn't shine.
    fn skip_prompt(&self, showing: &Showing) -> Option<Prompt> {
        if self.leaving.is_some() {
            return None;
        }
        let on_screen = self.reel.game(showing.at)?;
        let running = matches!(
            on_screen.state.phase(),
            GamePhase::GetReady | GamePhase::Count(_) | GamePhase::Go | GamePhase::Typing
        );
        (self.reel.round(showing.at) == Round::Replay && running).then(|| Prompt {
            text: PROMPT_SKIP,
            place: PromptPlace::Bottom,
            shown: on_screen.state.elapsed(),
            shine: Shine::Never,
        })
    }
}
