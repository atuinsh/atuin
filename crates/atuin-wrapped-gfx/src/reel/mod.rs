//! Taylor's playback rules over a media clock (W/player/playback.rs, playback/, compose/).
//!
//! The reel is her `Player` with her `Reel` of screens and her `ScreenPlay` per screen, driven
//! by a media clock instead of her frame loop: `advance` steps the clock by at most
//! `max_frame_step_ms` and plays her rules forward, `key` applies her key table, and `view`
//! composes the current screen on whatever grid it is asked for. The playback state (screen,
//! segment, time into it) never depends on the grid, so a resize keeps the position.
//!
//! The timeline (segments and their blockers) comes from composing at the film's minimum grid:
//! her times do not depend on the width (W/player/compose/tests.rs:568), except a column title
//! too wide for its list, which her composer cuts and so types faster.

mod choice;
mod clock;
mod columns;
mod compose;
mod game;
mod input;
mod key_gap;
mod layout;
mod ticker;
pub(crate) mod view;

use std::f32::consts::PI;
use std::num::NonZeroU16;
use std::time::{Duration, Instant};

use atuin_wrapped_film::wire::{
    ActionId, Answer, Art, Card, Ending, Facts, FilmScenes, FilmStart, Flood, Palette, Report,
    Reveals, Scene, Step, Strings, Timing, Verdicts,
};
use tracing::warn;
use unicode_width::UnicodeWidthStr as _;

use self::clock::ms;
use self::compose::{
    Blocker, Composition, EngulfAfter, PlacedGlyph, Playhead, RevealPrompt, Segment, Timed, Wash,
    compose, runs,
};
use self::game::GameState;
use self::input::{Input, InputMode};
use self::key_gap::{KeyGap, Press};
use self::layout::Appearance;
use self::view::{
    CardView, Cell, CellRect, ChoiceView, CursorView, FloodView, FrameView, GamePhase, Hold, Item,
    ItemKind, LeaveKind, Leaving, Note, OptionView, PromptPlace, PromptView, ReelView, SceneAt,
    SceneKind, ScreenView, Shine,
};
use crate::film::FilmResult;
use crate::size::Grid;
use crate::term::parse::Key;

/// The film as far as it arrived.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FilmData {
    pub year: i16,
    pub demo: bool,
    pub strings: Strings,
    pub timing: Timing,
    pub palette: Palette,
    /// The intro first, then the scenes of `scenes` once they arrive.
    pub scenes: Vec<Scene>,
    pub facts: Option<Facts>,
    pub verdicts: Option<Verdicts>,
    pub card: Option<Card>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReelAction {
    Moved,
    Quit,
    Interrupt,
    Suspend,
    Act(ActionId),
    Ignored,
}

/// How long the reel waits for an action's report before it plays the option on without one.
const ACTION_REPORT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long ago a sample view's screen began: long enough that nothing moves.
const AT_REST: Duration = Duration::from_secs(10);

pub(crate) struct Reel {
    data: FilmData,
    /// Per scene, its screens.
    scripts: Vec<Vec<ScreenScript>>,
    /// The current screen, or `None` past the last scene.
    showing: Option<Play>,
    leaving: Option<Leave>,
    /// Whether more scenes are coming (her `Waiting::ForFacts`).
    waiting: bool,
    /// The media clock.
    media: Duration,
    /// When `advance` last ran.
    last: Option<Instant>,
    suspended: bool,
    finished: bool,
    acted: Vec<ActionId>,
    /// The action asked for and when, until its report comes.
    pending: Option<(ActionId, Instant)>,
    /// The media time the viewer went past the last scene.
    past_end: Option<Duration>,
    key_gap: KeyGap,
    notice: Option<Notice>,
}

/// Her notice of how copying the card went, in place of its prompt (`W/player/final_card.rs`).
struct Notice {
    text: String,
    /// The media time it came.
    from: Duration,
}

/// One screen of the film.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ScreenId {
    scene: usize,
    screen: usize,
}

impl ScreenId {
    const FIRST: Self = Self {
        scene: 0,
        screen: 0,
    };
}

/// The steps of a screen and the viewer's answers on it (her `ScreenScript`).
struct ScreenScript {
    /// The steps as she hashes them for the jitter: as sent, with reports in place.
    hashed: Vec<Step>,
    /// The steps as composed: headings in uppercase, with reports in place.
    shown: Vec<Step>,
    seed: u64,
    /// The option picked at each answered choice, in the order the composer meets them.
    picks: Vec<usize>,
    /// The `picks` a rewind keeps: up to the last one whose action ran, which can't be undone.
    kept: usize,
    /// Whether a rewind cleared picks that the viewer hasn't made again.
    rewound: bool,
    /// The latest game, once the viewer started it.
    game: Option<GameState>,
    round: Round,
}

/// Whether the viewer played a screen's game before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Round {
    First,
    /// The viewer played the game, went back past it and plays it again.
    Replay,
}

/// The playback of one screen (her `ScreenPlay` and `Showing`).
#[derive(Debug, Clone, PartialEq)]
struct Play {
    at: ScreenId,
    segments: Vec<Segment>,
    playhead: Playhead,
    /// Where the viewer moved the selection at the holding choice; `None` is the start option.
    selection: Option<usize>,
    /// The action asked for, until its report comes.
    action: Option<ActionId>,
    reveal: Reveal,
    arrival: Arrival,
    /// Whether the game took the screen over; its items left with the dissolve.
    gave_way: bool,
    /// Media time on this screen, from when it started (after any leave).
    ticked: Duration,
    /// The scene's media time when this screen started.
    scene_base: Duration,
    /// Per segment reached, the `ticked` at which its time was zero.
    starts: Vec<Duration>,
    /// Segments shown at once: the segment, its time then, and `ticked` then.
    cuts: Vec<(usize, Duration, Duration)>,
    /// Per choice picked on this visit, by ordinal, the `ticked` of the pick.
    picked_at: Vec<(usize, Duration)>,
    /// The choice whose report came, and the `ticked` it came at.
    reported_at: Option<(usize, Duration)>,
}

/// How the current segment came to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reveal {
    Typed,
    /// Skipped or revisited: shown at once.
    AtOnce,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arrival {
    Played,
    /// Shown complete: the viewer went back to it, or came back to answer its choices again.
    Revisited,
    /// A revisited screen whose choice the viewer answered: the rest plays as on a first play.
    Answered,
}

/// What a screen waits on, with how long it has waited (her `Hold`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waits {
    Typing,
    Key {
        held: Duration,
    },
    Choice {
        held: Duration,
    },
    Action,
    Game,
    End {
        held: Duration,
    },
}

/// What moves on from a played screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Exit {
    Key,
    After(Duration),
    /// Nothing: the screen ends the film.
    Never,
}

/// A screen leaving.
#[derive(Debug, Clone, PartialEq)]
struct Leave {
    play: Play,
    /// Whether the game had taken the screen over.
    game: bool,
    kind: LeaveKind,
    elapsed: Duration,
}

impl Reel {
    pub(crate) fn new(start: FilmStart, now: Instant) -> Self {
        let FilmStart {
            year,
            demo,
            intro,
            strings,
            timing,
            palette,
            ..
        } = start;
        let mut reel = Self {
            scripts: Vec::new(),
            data: FilmData {
                year,
                demo,
                strings,
                timing,
                palette,
                scenes: Vec::new(),
                facts: None,
                verdicts: None,
                card: None,
            },
            showing: None,
            leaving: None,
            waiting: true,
            media: Duration::ZERO,
            last: Some(now),
            suspended: false,
            finished: false,
            acted: Vec::new(),
            pending: None,
            past_end: None,
            key_gap: KeyGap::default(),
            notice: None,
        };
        reel.push(vec![intro]);
        reel.forward(Some(ScreenId::FIRST));
        reel
    }

    /// Appends the scenes and plays the first if the viewer is past the last scene.
    pub(crate) fn add_scenes(&mut self, scenes: FilmScenes, _now: Instant) {
        let FilmScenes {
            scenes,
            facts,
            verdicts,
            card,
        } = scenes;
        let first = self.push(scenes);
        self.data.facts = Some(facts);
        self.data.verdicts = Some(verdicts);
        self.data.card = card;
        self.waiting = false;
        if self.showing.is_some() {
            return;
        }
        match first {
            Some(first) => {
                self.past_end = None;
                self.forward(Some(first));
            }
            // The viewer pressed on at the last screen and nothing more came.
            None => self.finished = true,
        }
    }

    /// Shows the report of the action asked for before the picked option's steps.
    pub(crate) fn report(&mut self, report: Report, _now: Instant) {
        let Some((id, _)) = self.pending else {
            warn!(id = report.id.0, "a report for no pending action; ignored");
            return;
        };
        if id != report.id {
            warn!(id = report.id.0, pending = id.0, "a report for another action; ignored");
            return;
        }
        self.pending = None;
        if self.is_copy(id) {
            self.notice = Some(Notice {
                text: report.prose.text(),
                from: self.media,
            });
            return;
        }
        let Some(at) = self.showing.as_ref().map(|play| play.at) else {
            return;
        };
        let Some(script) = self.script_mut(at) else {
            return;
        };
        choice::insert_report(&mut script.hashed, &script.picks, report.prose.clone());
        choice::insert_report(&mut script.shown, &script.picks, report.prose);
        script.seed = clock::seed(&script.hashed);
        let segments = self.timeline(at);
        if let Some(play) = &mut self.showing {
            play.reported(segments);
        }
    }

    pub(crate) fn key(&mut self, key: Key, now: Instant) -> ReelAction {
        self.check_report(now);
        let Some(input) = input::input(self.input_mode(), key) else {
            return ReelAction::Ignored;
        };
        // Her film copies before her player sees the key, so the copy is no press; any other key
        // takes her notice away (W/player/terminal.rs `Film::input`).
        if input == Input::Copy {
            return self.copy(now);
        }
        self.notice = None;
        let press = self.key_gap.press(input, now, ms(self.data.timing.choice_debounce_ms));
        match input {
            Input::Quit => ReelAction::Quit,
            Input::Interrupt => ReelAction::Interrupt,
            Input::Suspend => ReelAction::Suspend,
            // While the parent performs, only the three above act.
            _ if self.frozen() => ReelAction::Ignored,
            Input::Char(typed) => self.type_into_game(|game| game.type_key(typed)),
            Input::Backspace => self.type_into_game(GameState::backspace),
            Input::GiveUp => self.type_into_game(GameState::give_up),
            Input::Copy => self.copy(now),
            Input::Next
            | Input::Confirm
            | Input::Left
            | Input::Back
            | Input::Right
            | Input::Number(_) => {
                let action = match self.leaving.take() {
                    None => self.navigate(input, press, now),
                    // Left and Back undo an advance made by mistake.
                    Some(_) if matches!(input, Input::Left | Input::Back) => {
                        self.back();
                        ReelAction::Moved
                    }
                    // The viewer hasn't seen the new screen yet, so the rest only end the leave.
                    Some(_) => ReelAction::Moved,
                };
                if self.choice_has_just_come_up() {
                    self.key_gap.choice_came_up(now, ms(self.data.timing.choice_arm_ms));
                }
                action
            }
        }
    }

    /// Steps the media clock to `now`, by at most `timing.max_frame_step_ms`; keep calling it
    /// while frozen, for the action's report timeout.
    pub(crate) fn advance(&mut self, now: Instant) {
        let cap = ms(self.data.timing.max_frame_step_ms);
        let dt = self.last.map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
        self.last = Some(now);
        self.check_report(now);
        if self.frozen() {
            return;
        }
        let dt = dt.min(cap);
        self.media = self.media.saturating_add(dt);
        self.tick(dt);
    }

    /// [`Self::advance`] to `now` in steps of at most `timing.max_frame_step_ms`, so none of a
    /// longer jump is lost: a recording below 10 fps moves its clock further each frame.
    pub(crate) fn catch_up(&mut self, now: Instant) {
        let cap = ms(self.data.timing.max_frame_step_ms);
        let steps = std::iter::successors(self.last, |&at| {
            at.checked_add(cap).filter(|&next| next > at && next < now)
        });
        for at in steps.skip(1) {
            self.advance(at);
        }
        self.advance(now);
    }

    /// What is on screen on `grid`, as of the last `advance`.
    pub(crate) fn view(&self, _now: Instant, grid: Grid) -> ReelView<'_> {
        let mut view = ReelView {
            media: self.media,
            grid,
            scene: self.scene_at(),
            screen: ScreenView::default(),
            leaving: None,
            prompt: None,
            note: None,
            card: None,
        };
        if let Some(leave) = &self.leaving {
            view.leaving = self.leaving_view(leave, grid);
            // Behind an engulf's front is the screen it engulfs as it starts: the bare flood.
            if let (LeaveKind::Engulf(_), Some(play)) = (leave.kind, &self.showing) {
                view.screen = self.screen_view(play, grid, Lens::Live);
            }
            return view;
        }
        match &self.showing {
            Some(play) => {
                view.screen = self.screen_view(play, grid, Lens::Live);
                view.card = self.card_view(play, grid);
                let notice = view.card.as_ref().and_then(|_| self.notice_view(grid));
                view.prompt = notice.or_else(|| self.prompt(play, grid));
            }
            None => view.note = self.note(grid),
        }
        view
    }

    pub(crate) const fn finished(&self) -> bool {
        self.finished
    }

    /// Whether the media clock stands still: suspended, or the parent is performing an action.
    pub(crate) const fn frozen(&self) -> bool {
        self.suspended || self.pending.is_some()
    }

    pub(crate) const fn suspend(&mut self, _now: Instant) {
        self.suspended = true;
    }

    pub(crate) const fn resume(&mut self, now: Instant) {
        self.suspended = false;
        self.last = Some(now);
    }

    /// The scene on screen: the current one, else the one leaving, else the last.
    pub(crate) fn scene(&self) -> usize {
        let current =
            self.showing.as_ref().or_else(|| self.leaving.as_ref().map(|leave| &leave.play));
        current.map_or_else(|| self.scripts.len().saturating_sub(1), |play| play.at.scene)
    }

    pub(crate) const fn data(&self) -> &FilmData {
        &self.data
    }

    /// The answers, the actions asked for, the latest game and the scene on screen.
    pub(crate) fn result(&self) -> FilmResult {
        let mut answers = Vec::new();
        let mut game = None;
        for (scene, screens) in self.data.scenes.iter().zip(&self.scripts) {
            for script in screens {
                game = script.game.as_ref().and_then(GameState::result).or(game);
                let picks = choice::picked(&script.hashed, &script.picks);
                answers.extend(picks.into_iter().map(|(pick, option)| Answer {
                    scene: scene.name.clone(),
                    option: u8::try_from(pick).unwrap_or(u8::MAX),
                    label: option.label.clone(),
                    action: option.action.as_ref().map(|action| action.id),
                }));
            }
        }
        FilmResult {
            scene: self.data.scenes.get(self.scene()).map(|scene| scene.name.clone()),
            answers,
            acted: self.acted.clone(),
            game,
        }
    }

    /// Every screen of scene `index`, complete and at rest, on `grid`, with the answers given
    /// so far: for sixel palettes, stills and look tests.
    pub(crate) fn sample_views(&self, index: usize, grid: Grid) -> Vec<ReelView<'_>> {
        let Some(screens) = self.scripts.get(index) else {
            return Vec::new();
        };
        (0..screens.len())
            .map(|screen| {
                let at = ScreenId {
                    scene: index,
                    screen,
                };
                let mut play = Play::complete(at, self.timeline(at), Duration::ZERO);
                play.tick(AT_REST);
                ReelView {
                    media: self.media,
                    grid,
                    scene: self.scene_view(&play, None),
                    screen: self.screen_view(&play, grid, Lens::AtRest),
                    leaving: None,
                    prompt: None,
                    note: None,
                    card: self.card_view(&play, grid),
                }
            })
            .collect()
    }
}

/// Her rules (W/player/playback.rs:173-558).
impl Reel {
    /// Adds scenes after the last; returns the first screen of the first one.
    fn push(&mut self, scenes: Vec<Scene>) -> Option<ScreenId> {
        let first = self.scripts.len();
        for scene in &scenes {
            self.scripts.push(screens(&scene.steps));
        }
        self.data.scenes.extend(scenes);
        (first < self.scripts.len()).then_some(ScreenId {
            scene: first,
            screen: 0,
        })
    }

    fn input_mode(&self) -> InputMode {
        match self.showing.as_ref().map(Play::waits) {
            Some(Waits::Game) => InputMode::Typing,
            _ => InputMode::Playback,
        }
    }

    /// Applies a key to the game holding the screen, if one does.
    fn type_into_game(&mut self, apply: impl FnOnce(&mut GameState)) -> ReelAction {
        let Some(play) = &self.showing else {
            return ReelAction::Ignored;
        };
        if play.waits() != Waits::Game {
            return ReelAction::Ignored;
        }
        let at = play.at;
        let Some(game) = self.script_mut(at).and_then(|script| script.game.as_mut()) else {
            return ReelAction::Ignored;
        };
        apply(game);
        ReelAction::Moved
    }

    /// Whether the key just now brought the current screen's choice up, as a skip does.
    fn choice_has_just_come_up(&self) -> bool {
        let waits = self.showing.as_ref().map(Play::waits);
        waits
            == Some(Waits::Choice {
                held: Duration::ZERO,
            })
    }

    /// Acts on a key that moves through the film; a choice takes an answer only from a
    /// deliberate press, so a held key can't answer it.
    fn navigate(&mut self, input: Input, press: Press, now: Instant) -> ReelAction {
        let Some(play) = &mut self.showing else {
            if !matches!(input, Input::Left | Input::Back) {
                return ReelAction::Ignored;
            }
            self.back();
            return ReelAction::Moved;
        };
        let moves = matches!(input, Input::Next | Input::Confirm | Input::Right);
        match (play.waits(), input) {
            (Waits::Typing, _) if moves => play.skip(),
            (Waits::Key { .. }, _) if moves => play.start_next_segment(),
            (Waits::End { .. }, _) if moves => self.advance_screen(),
            (Waits::Typing | Waits::Key { .. } | Waits::End { .. }, Input::Left | Input::Back)
            | (Waits::Choice { .. }, Input::Back) => self.back(),
            (Waits::Choice { .. }, Input::Left | Input::Right) => {
                let count = self.holding_choice().map_or(0, <[_]>::len);
                let Some(selected) = self.selected() else {
                    return ReelAction::Ignored;
                };
                let to = if input == Input::Left {
                    selected.saturating_sub(1)
                } else {
                    (selected + 1).min(count.saturating_sub(1))
                };
                if let Some(play) = &mut self.showing {
                    play.selection = Some(to);
                }
            }
            (Waits::Choice { .. }, Input::Confirm) if press == Press::Deliberate => {
                let Some(selected) = self.selected() else {
                    return ReelAction::Ignored;
                };
                return self.pick(selected, now);
            }
            (Waits::Choice { .. }, Input::Number(number)) if press == Press::Deliberate => {
                let Some(pick) = usize::from(number).checked_sub(1) else {
                    return ReelAction::Ignored;
                };
                return self.pick(pick, now);
            }
            _ => return ReelAction::Ignored,
        }
        ReelAction::Moved
    }

    /// The options of the choice holding the current screen.
    fn holding_choice(&self) -> Option<&[atuin_wrapped_film::wire::ChoiceOption]> {
        let play = self.showing.as_ref()?;
        let script = self.script(play.at)?;
        choice::unanswered(&script.shown, &mut script.picks.iter())
    }

    /// The option the selection is on at the holding choice.
    fn selected(&self) -> Option<usize> {
        let play = self.showing.as_ref()?;
        let options = self.holding_choice()?;
        Some(play.selection.unwrap_or_else(|| choice::start(options)))
    }

    /// Answers the holding choice with option `pick`, if it has one.
    fn pick(&mut self, pick: usize, now: Instant) -> ReelAction {
        let Some(option) = self.holding_choice().and_then(|options| options.get(pick)) else {
            return ReelAction::Ignored;
        };
        let action = option.action.as_ref().map(|action| action.id);
        let Some(at) = self.showing.as_ref().map(|play| play.at) else {
            return ReelAction::Ignored;
        };
        if let Some(script) = self.script_mut(at) {
            script.picks.push(pick);
            script.rewound = false;
            if action.is_some() {
                script.kept = script.picks.len();
            }
        }
        let segments = self.timeline(at);
        let Some(play) = &mut self.showing else {
            return ReelAction::Ignored;
        };
        play.answer(segments, action);
        let Some(id) = action else {
            return ReelAction::Moved;
        };
        self.pending = Some((id, now));
        if !self.acted.contains(&id) {
            self.acted.push(id);
        }
        ReelAction::Act(id)
    }

    /// Copies the card if the film shows it (W/player/terminal.rs `Film::copy`).
    fn copy(&mut self, now: Instant) -> ReelAction {
        let shows_card = self.leaving.is_none()
            && self.showing.as_ref().is_some_and(|play| self.exit(play) == Exit::Never);
        let copy = self.data.card.as_ref().map(|card| card.copy);
        let Some(id) = copy.filter(|_| shows_card && !self.frozen()) else {
            return ReelAction::Ignored;
        };
        self.pending = Some((id, now));
        if !self.acted.contains(&id) {
            self.acted.push(id);
        }
        ReelAction::Act(id)
    }

    /// Whether `id` asks for the card's copy.
    fn is_copy(&self, id: ActionId) -> bool {
        self.data.card.as_ref().is_some_and(|card| card.copy == id)
    }

    /// Plays the option on without a report once the parent has taken too long.
    fn check_report(&mut self, now: Instant) {
        let Some((id, since)) = self.pending else {
            return;
        };
        if now.saturating_duration_since(since) < ACTION_REPORT_TIMEOUT {
            return;
        }
        warn!(id = id.0, "no report for the action in 10 s; playing on without it");
        self.pending = None;
        if self.is_copy(id) {
            return;
        }
        let Some(at) = self.showing.as_ref().map(|play| play.at) else {
            return;
        };
        let segments = self.timeline(at);
        if let Some(play) = &mut self.showing {
            play.reported(segments);
        }
    }

    /// Moves on from the end of the screen, or ends the film after the last; a screen that ends
    /// the film stays.
    fn advance_screen(&mut self) {
        let Some(play) = &self.showing else {
            return;
        };
        if self.exit(play) == Exit::Never {
            return;
        }
        let at = play.at;
        let next = self.next(at);
        if next.is_none() && !self.waiting {
            self.finished = true;
            return;
        }
        self.forward(next);
    }

    /// Moves to `to`, or past the last scene; the current screen dissolves into the next of its
    /// scene, or that screen's engulf floods over it, and sweeps out before anything else.
    fn forward(&mut self, to: Option<ScreenId>) {
        let scene_base = self.showing.as_ref().map_or(Duration::ZERO, |play| {
            let same = to.is_some_and(|to| to.scene == play.at.scene);
            if same {
                play.scene_base.saturating_add(play.ticked)
            } else {
                Duration::ZERO
            }
        });
        let showing = to.map(|at| self.arrive(at, scene_base));
        if showing.is_none() {
            self.past_end = Some(self.media);
        }
        let Some(old) = std::mem::replace(&mut self.showing, showing) else {
            return;
        };
        let kind = match to {
            Some(to) if to.scene == old.at.scene => {
                self.engulf(to).map_or(LeaveKind::Dissolve, |(flood, _)| LeaveKind::Engulf(flood))
            }
            Some(to) if self.ending(to) == Some(Ending::Final) => LeaveKind::Finale,
            Some(_) | None => LeaveKind::Sweep,
        };
        self.leaving = Some(Leave {
            game: old.has_reached_game(),
            play: old,
            kind,
            elapsed: Duration::ZERO,
        });
    }

    /// `at` from its start, or complete if a rewind cleared its answers: the viewer has seen it
    /// (W/player/playback.rs:500-518).
    fn arrive(&self, at: ScreenId, scene_base: Duration) -> Play {
        let segments = self.timeline(at);
        if self.script(at).is_some_and(|script| script.rewound) {
            return Play::complete(at, segments, scene_base);
        }
        Play::start(at, segments, scene_base)
    }

    /// Clears the answers on every screen after `to`, so the viewer answers their choices and
    /// plays their games again; the answers on `to` stay (W/player/playback/reel.rs:156-166).
    fn rewind_after(&mut self, to: ScreenId) {
        let later = self.scripts.iter_mut().skip(to.scene).flatten();
        for script in later.skip(to.screen + 1) {
            script.rewind();
        }
    }

    /// The previous screen complete with its answers, the answers after it rewound.
    fn back(&mut self) {
        let to =
            self.showing.as_ref().map_or_else(|| self.last_screen(), |play| self.previous(play.at));
        let Some(to) = to else {
            return;
        };
        let scene_base = self
            .showing
            .as_ref()
            .filter(|play| play.at.scene == to.scene)
            .map_or(Duration::ZERO, |play| play.scene_base.saturating_add(play.ticked));
        self.rewind_after(to);
        self.leaving = None;
        self.past_end = None;
        self.showing = Some(Play::complete(to, self.timeline(to), scene_base));
    }

    fn tick(&mut self, dt: Duration) {
        let Some(dt) = self.tick_leave(dt) else {
            return;
        };
        if let Some(play) = &mut self.showing {
            play.tick(dt);
        }
        self.tick_game(dt);
        // The last screen waits for a key, so an advance by itself never ends the film.
        if self.auto_advance_is_due() {
            self.advance_screen();
        }
    }

    /// Advances the leave; returns the time left over once it has finished.
    fn tick_leave(&mut self, dt: Duration) -> Option<Duration> {
        let duration = self.leaving.as_ref().map(|leave| self.leave_duration(leave.kind));
        let (Some(leave), Some(duration)) = (&mut self.leaving, duration) else {
            return Some(dt);
        };
        leave.elapsed = leave.elapsed.saturating_add(dt);
        let rest = leave.elapsed.checked_sub(duration)?;
        self.leaving = None;
        Some(rest)
    }

    /// Plays the game holding the screen, starting it once the playback reaches it; the screen
    /// dissolves before the game starts.
    fn tick_game(&mut self, dt: Duration) {
        let Some(play) = &self.showing else {
            return;
        };
        if play.waits() != Waits::Game {
            return;
        }
        let at = play.at;
        let game_timing = self.data.timing.game;
        let screens = self.scripts.get_mut(at.scene);
        let Some(script) = screens.and_then(|screens| screens.get_mut(at.screen)) else {
            return;
        };
        if let Some(game) = &mut script.game {
            game.tick(dt);
            if let (true, Some(play)) = (game.finished(), &mut self.showing) {
                play.start_next_segment();
            }
            return;
        }
        let picks = &mut script.picks.iter();
        let Some((target, allowed_ms)) = choice::game(&script.shown, picks) else {
            if let Some(play) = &mut self.showing {
                play.start_next_segment();
            }
            return;
        };
        script.game = Some(GameState::new(target, allowed_ms, game_timing));
        let Some(play) = &mut self.showing else {
            return;
        };
        self.leaving = Some(Leave {
            play: play.clone(),
            game: false,
            kind: LeaveKind::Dissolve,
            elapsed: Duration::ZERO,
        });
        play.gave_way = true;
    }

    fn auto_advance_is_due(&self) -> bool {
        let Some(play) = &self.showing else {
            return false;
        };
        match (play.waits(), self.exit(play)) {
            (Waits::End { held }, Exit::After(delay)) => held >= delay,
            _ => false,
        }
    }

    /// What moves on once `play` has played; the film's last screen waits for its key unless its
    /// scene ends the film, and a revisited one waits too unless the viewer answers a choice on
    /// it (W/player/playback.rs:670-695).
    fn exit(&self, play: &Play) -> Exit {
        if let Some(hold) = self.answer_hold(play.at)
            && play.arrival != Arrival::Revisited
        {
            return Exit::After(hold);
        }
        let Some(ending) = self.ending(play.at) else {
            return Exit::Key;
        };
        let is_last = self.next(play.at).is_none() && !self.waiting;
        match (ending, play.arrival) {
            (Ending::Final, _) => Exit::Never,
            (Ending::AutoAdvance { ms: delay }, Arrival::Played | Arrival::Answered)
                if !is_last =>
            {
                Exit::After(ms(delay))
            }
            (
                Ending::AutoAdvance { .. }
                | Ending::AdvanceAfterAnswer { .. }
                | Ending::WaitForKey
                | Ending::Other,
                _,
            ) => Exit::Key,
        }
    }

    /// How long `at` holds once its choice is answered, if its scene moves answered screens on;
    /// never for the scene's last screen (W/player/playback/reel.rs `answer_hold`).
    fn answer_hold(&self, at: ScreenId) -> Option<Duration> {
        let Ending::AdvanceAfterAnswer { ms: hold } = self.data.scenes.get(at.scene)?.ending else {
            return None;
        };
        let screens = self.scripts.get(at.scene)?;
        let is_last = at.screen + 1 == screens.len();
        let script = screens.get(at.screen)?;
        let has_choice = script.hashed.iter().any(|step| matches!(step, Step::Choice { .. }));
        (!is_last && has_choice).then_some(ms(hold))
    }

    /// The ending of the scene of `at`, if `at` is its last screen.
    fn ending(&self, at: ScreenId) -> Option<Ending> {
        let screens = self.scripts.get(at.scene)?;
        let scene = self.data.scenes.get(at.scene)?;
        (at.screen + 1 == screens.len()).then_some(scene.ending)
    }

    fn next(&self, at: ScreenId) -> Option<ScreenId> {
        let screens = self.scripts.get(at.scene)?;
        if at.screen + 1 < screens.len() {
            return Some(ScreenId {
                screen: at.screen + 1,
                ..at
            });
        }
        (at.scene + 1 < self.scripts.len()).then_some(ScreenId {
            scene: at.scene + 1,
            screen: 0,
        })
    }

    fn previous(&self, at: ScreenId) -> Option<ScreenId> {
        if let Some(screen) = at.screen.checked_sub(1) {
            return Some(ScreenId { screen, ..at });
        }
        self.last_screen_of(at.scene.checked_sub(1)?)
    }

    fn last_screen(&self) -> Option<ScreenId> {
        self.last_screen_of(self.scripts.len().checked_sub(1)?)
    }

    fn last_screen_of(&self, scene: usize) -> Option<ScreenId> {
        let screens = self.scripts.get(scene)?;
        Some(ScreenId {
            scene,
            screen: screens.len().checked_sub(1)?,
        })
    }

    fn script(&self, at: ScreenId) -> Option<&ScreenScript> {
        self.scripts.get(at.scene)?.get(at.screen)
    }

    fn script_mut(&mut self, at: ScreenId) -> Option<&mut ScreenScript> {
        self.scripts.get_mut(at.scene)?.get_mut(at.screen)
    }

    /// The engulf that `at` starts with, if it does.
    fn engulf(&self, at: ScreenId) -> Option<(Flood, Reveals)> {
        match self.script(at)?.hashed.first()? {
            Step::Engulf { flood, reveals } => Some((*flood, *reveals)),
            _ => None,
        }
    }

    /// The segments of `at` with its answers: grid-free, so composed at the minimum grid.
    fn timeline(&self, at: ScreenId) -> Vec<Segment> {
        let Some(script) = self.script(at) else {
            return Vec::new();
        };
        let timing = &self.data.timing;
        let grid = Grid {
            cols: NonZeroU16::new(timing.min_cols).unwrap_or(NonZeroU16::MIN),
            rows: NonZeroU16::new(timing.min_rows).unwrap_or(NonZeroU16::MIN),
        };
        compose(&script.shown, None, &script.picks, script.seed, grid, timing).segments
    }

    /// `at` with its answers on `grid`, ending on the prompt of the engulf after it, if any.
    fn compose_at(&self, at: ScreenId, grid: Grid) -> Composition<'_> {
        let Some(script) = self.script(at) else {
            return Composition::default();
        };
        let engulf = self.engulf_after(at);
        compose(&script.shown, engulf, &script.picks, script.seed, grid, &self.data.timing)
    }

    const fn leave_duration(&self, kind: LeaveKind) -> Duration {
        let timing = &self.data.timing;
        match kind {
            LeaveKind::Dissolve => ms(timing.leave_ms),
            LeaveKind::Engulf(_) => ms(timing.flood_ms),
            LeaveKind::Sweep => ms(timing.scene_leave_ms).saturating_add(ms(timing.scene_gap_ms)),
            LeaveKind::Finale => {
                ms(timing.finale_leave_ms).saturating_add(ms(timing.finale_gap_ms))
            }
        }
    }

    /// The time the leaving screen takes to go; the rest of the leave is the empty stage.
    const fn leave_exit(&self, kind: LeaveKind) -> Duration {
        match kind {
            LeaveKind::Dissolve => ms(self.data.timing.leave_ms),
            LeaveKind::Engulf(_) => ms(self.data.timing.flood_ms),
            LeaveKind::Sweep => ms(self.data.timing.scene_leave_ms),
            LeaveKind::Finale => ms(self.data.timing.finale_leave_ms),
        }
    }
}

/// The screens of a scene; a scene without steps still has one.
fn screens(steps: &[Step]) -> Vec<ScreenScript> {
    let mut screens: Vec<ScreenScript> =
        screen_steps(steps).into_iter().map(ScreenScript::new).collect();
    if screens.is_empty() {
        screens.push(ScreenScript::new(&[]));
    }
    screens
}

/// The steps of each screen of a scene, without empty screens (her `Scene::screens`): a
/// `NewScreen` ends a screen, and an `Engulf` ends one and starts the next.
fn screen_steps(steps: &[Step]) -> Vec<&[Step]> {
    let mut screens = Vec::new();
    let mut start = 0;
    for (index, step) in steps.iter().enumerate() {
        let next = match step {
            Step::NewScreen => index + 1,
            Step::Engulf { .. } => index,
            _ => continue,
        };
        screens.push(&steps[start..index]);
        start = next;
    }
    screens.push(&steps[start..]);
    screens.retain(|screen| !screen.is_empty());
    screens
}

impl ScreenScript {
    fn new(steps: &[Step]) -> Self {
        Self {
            hashed: steps.to_vec(),
            shown: steps.iter().map(shown_step).collect(),
            seed: clock::seed(steps),
            picks: Vec::new(),
            kept: 0,
            rewound: false,
            game: None,
            round: Round::First,
        }
    }

    /// Clears the picks after the kept ones and forgets the game; a game that had started makes
    /// the next one a replay.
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

/// A step as composed: her headings show in uppercase.
fn shown_step(step: &Step) -> Step {
    match step {
        Step::Heading { prose } => Step::Heading {
            prose: layout::uppercase(prose),
        },
        Step::Choice { options } => Step::Choice {
            options: options
                .iter()
                .map(|option| atuin_wrapped_film::wire::ChoiceOption {
                    then: option.then.iter().map(shown_step).collect(),
                    ..option.clone()
                })
                .collect(),
        },
        other => other.clone(),
    }
}

/// Her `ScreenPlay` (W/player/playback/screen.rs).
impl Play {
    /// Plays `at` from its start.
    fn start(at: ScreenId, segments: Vec<Segment>, scene_base: Duration) -> Self {
        let mut play = Self::at(at, segments, Playhead {
            segment: 0,
            elapsed: Duration::ZERO,
        });
        play.scene_base = scene_base;
        play.pass_answered_choices();
        play
    }

    /// Shows `at` complete, every segment at once.
    fn complete(at: ScreenId, segments: Vec<Segment>, scene_base: Duration) -> Self {
        let last = segments.len().saturating_sub(1);
        let elapsed = segments.last().map_or(Duration::ZERO, |last| last.duration);
        let mut play = Self::at(at, segments, Playhead {
            segment: last,
            elapsed,
        });
        play.starts = vec![Duration::ZERO; last + 1];
        play.cuts = (0..=last).map(|segment| (segment, Duration::ZERO, Duration::ZERO)).collect();
        play.reveal = Reveal::AtOnce;
        play.arrival = Arrival::Revisited;
        play.scene_base = scene_base;
        play
    }

    fn at(at: ScreenId, segments: Vec<Segment>, playhead: Playhead) -> Self {
        Self {
            at,
            segments,
            playhead,
            selection: None,
            action: None,
            reveal: Reveal::Typed,
            arrival: Arrival::Played,
            gave_way: false,
            ticked: Duration::ZERO,
            scene_base: Duration::ZERO,
            starts: vec![Duration::ZERO],
            cuts: Vec::new(),
            picked_at: Vec::new(),
            reported_at: None,
        }
    }

    fn waits(&self) -> Waits {
        if self.action.is_some() {
            return Waits::Action;
        }
        let Some(segment) = self.segments.get(self.playhead.segment) else {
            return Waits::End {
                held: self.playhead.elapsed,
            };
        };
        let Some(held) = self.playhead.elapsed.checked_sub(segment.duration) else {
            return Waits::Typing;
        };
        match segment.blocker {
            Blocker::Key => Waits::Key { held },
            Blocker::End => Waits::End { held },
            Blocker::Choice { .. } => Waits::Choice { held },
            Blocker::Game => Waits::Game,
        }
    }

    fn tick(&mut self, dt: Duration) {
        self.ticked = self.ticked.saturating_add(dt);
        self.playhead.elapsed = self.playhead.elapsed.saturating_add(dt);
        self.pass_answered_choices();
    }

    /// Shows the rest of the current segment at once.
    fn skip(&mut self) {
        if let Some(segment) = self.segments.get(self.playhead.segment) {
            let segment_index = self.playhead.segment;
            self.cuts.push((segment_index, self.playhead.elapsed, self.ticked));
            self.playhead.elapsed = self.playhead.elapsed.max(segment.duration);
            self.reveal = Reveal::AtOnce;
        }
        self.pass_answered_choices();
    }

    /// Takes the answer: the option's steps start at once, or wait for its action's report.
    fn answer(&mut self, segments: Vec<Segment>, action: Option<ActionId>) {
        if self.arrival == Arrival::Revisited {
            self.arrival = Arrival::Answered;
        }
        let ordinal = self.holding_ordinal();
        self.recompose(segments);
        self.selection = None;
        if let Some(ordinal) = ordinal {
            self.picked_at.push((ordinal, self.ticked));
        }
        match action {
            Some(id) => self.action = Some(id),
            None => self.start_next_segment(),
        }
    }

    /// The report came, or never will: the picked option's steps start.
    fn reported(&mut self, segments: Vec<Segment>) {
        if self.action.is_none() {
            return;
        }
        self.reported_at = self.holding_ordinal().map(|ordinal| (ordinal, self.ticked));
        self.recompose(segments);
        self.action = None;
        self.start_next_segment();
    }

    /// Whether the playback reached a game, which takes the screen over from then.
    fn has_reached_game(&self) -> bool {
        let mut passed = self.segments.iter().take(self.playhead.segment);
        passed.any(|segment| segment.blocker == Blocker::Game) || self.waits() == Waits::Game
    }

    fn holding_ordinal(&self) -> Option<usize> {
        match self.segments.get(self.playhead.segment)?.blocker {
            Blocker::Choice { ordinal } => Some(ordinal),
            Blocker::Key | Blocker::Game | Blocker::End => None,
        }
    }

    /// Another timeline of the same screen; the playhead stays.
    fn recompose(&mut self, segments: Vec<Segment>) {
        self.segments = segments;
        let last = self.segments.len().saturating_sub(1);
        self.playhead.segment = self.playhead.segment.min(last);
    }

    fn start_next_segment(&mut self) {
        self.enter(self.playhead.segment + 1, Duration::ZERO);
        self.reveal = Reveal::Typed;
        self.pass_answered_choices();
    }

    fn enter(&mut self, segment: usize, elapsed: Duration) {
        self.playhead = Playhead { segment, elapsed };
        self.starts.resize(segment + 1, Duration::ZERO);
        self.starts[segment] = self.ticked.saturating_sub(elapsed);
    }

    /// Plays on through each answered choice the playhead reached, unless an action's report is
    /// awaited; `compose` ends a screen at its first unanswered choice, so a choice that a
    /// segment follows is answered.
    fn pass_answered_choices(&mut self) {
        if self.action.is_some() {
            return;
        }
        while let Some(segment) = self.segments.get(self.playhead.segment)
            && matches!(segment.blocker, Blocker::Choice { .. })
            && self.playhead.segment + 1 < self.segments.len()
            && let Some(rest) = self.playhead.elapsed.checked_sub(segment.duration)
        {
            self.enter(self.playhead.segment + 1, rest);
            self.reveal = Reveal::Typed;
        }
    }

    /// The time since a piece at `when` appeared, or `None` before it has.
    fn age(&self, when: Timed) -> Option<Duration> {
        when.since(self.playhead)?;
        let cut = self
            .cuts
            .iter()
            .find(|&&(segment, elapsed, _)| segment == when.segment && when.at > elapsed);
        if let Some(&(_, _, ticked)) = cut {
            return Some(self.ticked.saturating_sub(ticked));
        }
        let start = self.starts.get(when.segment).copied().unwrap_or(Duration::ZERO);
        Some(self.ticked.saturating_sub(start).saturating_sub(when.at))
    }
}

/// How a screen is looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lens {
    /// As it plays.
    Live,
    /// Leaving, `elapsed` into the leave: complete, its effects running on; `game` if the game
    /// had taken it over.
    Leaving {
        elapsed: Duration,
        game: bool,
    },
    /// Complete and still, for sample views.
    AtRest,
}

/// What the reel shows (her `View`, W/player/playback.rs:67-95, and W/player/draw.rs).
impl Reel {
    fn scene_at(&self) -> SceneAt<'_> {
        match (&self.showing, &self.leaving) {
            (Some(play), _) => self.scene_view(play, None),
            (None, Some(leave)) => self.scene_view(&leave.play, Some(leave.elapsed)),
            (None, None) => {
                let index = self.scripts.len().saturating_sub(1);
                let name = self.data.scenes.get(index).map_or("", |scene| scene.name.as_str());
                let since = self.media.saturating_sub(self.past_end.unwrap_or(self.media));
                SceneAt {
                    index,
                    name,
                    kind: SceneKind::from_name(name),
                    screen: 0,
                    since_scene: since,
                    since_screen: since,
                    hold: Hold::End,
                    revisited: false,
                }
            }
        }
    }

    fn scene_view(&self, play: &Play, leaving: Option<Duration>) -> SceneAt<'_> {
        let name = self.data.scenes.get(play.at.scene).map_or("", |scene| scene.name.as_str());
        let extra = leaving.unwrap_or(Duration::ZERO);
        let hold = match play.waits() {
            Waits::Typing => Hold::Typing,
            Waits::Key { .. } => Hold::Key,
            Waits::Choice { .. } => Hold::Choice,
            Waits::Action => Hold::Action,
            Waits::Game => Hold::Game,
            Waits::End { .. } => Hold::End,
        };
        SceneAt {
            index: play.at.scene,
            name,
            kind: SceneKind::from_name(name),
            screen: u16::try_from(play.at.screen).unwrap_or(u16::MAX),
            since_scene: play.scene_base.saturating_add(play.ticked).saturating_add(extra),
            since_screen: play.ticked.saturating_add(extra),
            hold,
            revisited: matches!(play.arrival, Arrival::Revisited | Arrival::Answered),
        }
    }

    fn leaving_view(&self, leave: &Leave, grid: Grid) -> Option<Leaving<'_>> {
        let exit = self.leave_exit(leave.kind);
        // Between scenes the stage stays empty once the old scene has gone.
        if leave.elapsed >= exit {
            return None;
        }
        let t = leave.elapsed.as_secs_f32() / exit.as_secs_f32().max(f32::MIN_POSITIVE);
        let progress = match leave.kind {
            LeaveKind::Dissolve => t,
            // The box's area grows with the square of its front, so an ease out of the front
            // bursts out and settles at the edges (W/player/effects.rs:239-241).
            LeaveKind::Engulf(_) => quad_out(t),
            LeaveKind::Sweep | LeaveKind::Finale => sine_in_out(t),
        };
        let lens = Lens::Leaving {
            elapsed: leave.elapsed,
            game: leave.game,
        };
        let screen = self.screen_view(&leave.play, grid, lens);
        // The prompt in its content leaves with it; the one on the bottom row goes at once.
        let prompt = self
            .prompt(&leave.play, grid)
            .filter(|prompt| matches!(prompt.place, PromptPlace::Content { .. }));
        Some(Leaving {
            kind: leave.kind,
            progress: progress.clamp(0.0, 1.0),
            scene: self.scene_view(&leave.play, Some(leave.elapsed)),
            screen: Box::new(screen),
            prompt: prompt.map(|prompt| PromptView {
                since_shown: prompt.since_shown.saturating_add(leave.elapsed),
                ..prompt
            }),
        })
    }

    fn screen_view(&self, play: &Play, grid: Grid, lens: Lens) -> ScreenView<'_> {
        let Some(script) = self.script(play.at) else {
            return ScreenView::default();
        };
        let shows_game = match lens {
            Lens::Leaving { game, .. } => game,
            Lens::Live | Lens::AtRest => play.has_reached_game(),
        };
        if shows_game {
            let state = script.game.clone().or_else(|| self.resting_game(script, lens));
            let target = choice::game(&script.shown, &mut script.picks.iter());
            let game = state.zip(target).map(|(state, (target, _))| {
                state.view(target, grid, &self.data.strings, &self.data.timing)
            });
            if game.is_some() || play.gave_way {
                return ScreenView {
                    game,
                    ..ScreenView::default()
                };
            }
        }
        let composition = self.compose_at(play.at, grid);
        let (visible, effects) = match lens {
            Lens::Live => (play.playhead, play.playhead),
            Lens::Leaving { elapsed, .. } => {
                let on = Playhead {
                    elapsed: play.playhead.elapsed.saturating_add(elapsed),
                    ..play.playhead
                };
                (COMPLETE, on)
            }
            Lens::AtRest => (COMPLETE, COMPLETE),
        };
        let age = |when: Timed| -> Option<Duration> {
            when.since(visible)?;
            match lens {
                Lens::Live => play.age(when),
                Lens::Leaving { elapsed, .. } => {
                    Some(play.age(when).map_or(elapsed, |age| age.saturating_add(elapsed)))
                }
                Lens::AtRest => Some(AT_REST),
            }
        };
        let timing = &self.data.timing;
        let mut items: Vec<Item<'_>> = composition
            .items
            .iter()
            .map(|placed| Item {
                step: placed.step.clone(),
                kind: placed.kind,
                rect: placed.rect,
                rows: placed.rows(age),
                frame: placed.frame.map(|(rect, when)| FrameView {
                    rect,
                    progress: fraction(when.since(effects), ms(timing.frame_draw_ms)),
                }),
                bar: placed.bar_shown(age),
                since_shown: age(placed.shown),
                land: placed.land.map(|(when, over)| quad_out(fraction(when.since(effects), over))),
            })
            .collect();
        let choice = composition.choices.last().filter(|choice| age(choice.shown).is_some());
        // An answered choice above the current one keeps its labels, as text.
        let earlier = composition.choices.iter().rev().skip(1);
        items.extend(
            earlier
                .filter(|choice| age(choice.shown).is_some())
                .map(|answered| answered_item(answered, age)),
        );
        ScreenView {
            choice: choice.map(|choice| self.choice_view(play, choice, lens)),
            flood: flood(&composition, effects, timing),
            cursors: if lens == Lens::Live {
                let cursor = cursor(&composition, play, timing);
                let cursors = cursor.into_iter().chain(run_cursors(&composition, play.playhead));
                cursors.filter(|cursor| cursor.at.col < grid.cols.get()).collect()
            } else {
                Vec::new()
            },
            items,
            game: None,
            // A ticker moves on the screen's own clock, leaving or not (W/player/effects.rs:359).
            tickers: composition
                .tickers
                .iter()
                .filter_map(|ticker| ticker.view(effects, timing))
                .collect(),
        }
    }

    fn choice_view<'f>(
        &'f self,
        play: &Play,
        choice: &compose::ChoiceAt<'f>,
        lens: Lens,
    ) -> ChoiceView<'f> {
        let options: Vec<OptionView<'f>> = choice
            .options
            .iter()
            .map(|option| OptionView {
                col: option.col,
                width: option.width,
                label: option.label,
                action: option.action,
            })
            .collect();
        let start = self
            .script(play.at)
            .and_then(|script| choice::unanswered(&script.shown, &mut script.picks.iter()))
            .map_or(0, choice::start);
        let holding = play.holding_ordinal() == Some(choice.ordinal) && choice.answer.is_none();
        let selected = match (choice.answer, holding) {
            (Some(answer), _) => answer,
            (None, true) => play.selection.unwrap_or(start),
            (None, false) => start,
        };
        let since = |ticked: Duration| match lens {
            Lens::Live | Lens::Leaving { .. } => play.ticked.saturating_sub(ticked),
            Lens::AtRest => AT_REST,
        };
        let picked_at = play.picked_at.iter().find(|(ordinal, _)| *ordinal == choice.ordinal);
        let reported_at = play.reported_at.filter(|(ordinal, _)| *ordinal == choice.ordinal);
        ChoiceView {
            row: choice.row,
            options,
            selected: u8::try_from(selected).unwrap_or(u8::MAX),
            picked: choice.answer.map(|answer| u8::try_from(answer).unwrap_or(u8::MAX)),
            since_picked: choice
                .answer
                .map(|_| picked_at.map_or_else(|| since(Duration::ZERO), |&(_, at)| since(at))),
            since_report: reported_at.map(|(_, at)| since(at)),
        }
    }

    /// A game for a sample view that reaches one: typing, nothing typed.
    fn resting_game(&self, script: &ScreenScript, lens: Lens) -> Option<GameState> {
        if lens != Lens::AtRest {
            return None;
        }
        let (target, allowed_ms) = choice::game(&script.shown, &mut script.picks.iter())?;
        let timing = self.data.timing.game;
        let mut game = GameState::new(target, allowed_ms, timing);
        let count = ms(timing.count_ms).saturating_mul(u32::from(timing.count_from));
        let typing = ms(timing.get_ready_ms).saturating_add(count).saturating_add(ms(timing.go_ms));
        game.tick(typing);
        Some(game)
    }

    /// Her prompt (W/player/playback.rs:683-730): centred on the bottom row, or the screen's
    /// own reveal prompt after its content, which asks for the key that ends the screen.
    fn prompt(&self, play: &Play, grid: Grid) -> Option<PromptView<'_>> {
        let strings = &self.data.strings;
        let typed = play.reveal == Reveal::Typed;
        let exit = self.exit(play);
        let (text, since_shown, fade) = match play.waits() {
            Waits::Key { held } => (self.continue_text(play), held, typed),
            Waits::End { held } if matches!(exit, Exit::Key | Exit::Never) => {
                if let Some(reveal) = self.compose_at(play.at, grid).reveal_prompt {
                    return Some(reveal_prompt(reveal, grid, held, typed));
                }
                let text = if exit == Exit::Never {
                    strings.prompt_final.as_str()
                } else {
                    self.continue_text(play)
                };
                (text, held, typed)
            }
            Waits::Choice { held } => (strings.prompt_choose.as_str(), held, typed),
            Waits::Game => return self.skip_prompt(play, grid),
            Waits::Typing | Waits::Action | Waits::End { .. } => return None,
        };
        Some(PromptView {
            text,
            at: centred(text, grid, grid.rows.get().saturating_sub(1)),
            place: PromptPlace::Bottom,
            since_shown,
            fade,
            shine: Shine::Sweeps,
        })
    }

    /// Her summary card on the screen that ends the film, in the middle of `grid` as her
    /// `Rect::centered` puts it, an odd cell over on the right and below, its logo fitted to its
    /// cells' left and centred down them as her image is (W/summary.rs:170-185).
    fn card_view(&self, play: &Play, grid: Grid) -> Option<CardView<'_>> {
        if self.exit(play) != Exit::Never {
            return None;
        }
        let card = self.data.card.as_ref()?;
        let at = Cell {
            col: grid.cols.get().saturating_sub(card.cols).div_ceil(2),
            row: grid.rows.get().saturating_sub(card.rows).div_ceil(2),
        };
        let logo = card.logo.map(|slot| {
            let (cols, rows) = layout::fit_logo(slot.cols, slot.rows);
            let down = slot.rows.saturating_sub(rows) / 2;
            CellRect {
                at: Cell {
                    col: at.col.saturating_add(slot.col),
                    row: at.row.saturating_add(slot.row).saturating_add(down),
                },
                cols,
                rows,
            }
        });
        Some(CardView {
            card,
            at,
            logo,
            since_shown: play.ticked,
        })
    }

    /// Her notice in place of the card's prompt, for `notice_ms` after it came: at once, quiet.
    fn notice_view(&self, grid: Grid) -> Option<PromptView<'_>> {
        let notice = self.notice.as_ref()?;
        let since_shown = self.media.saturating_sub(notice.from);
        if since_shown >= ms(self.data.timing.notice_ms) {
            return None;
        }
        Some(PromptView {
            text: &notice.text,
            at: centred(&notice.text, grid, grid.rows.get().saturating_sub(1)),
            place: PromptPlace::Bottom,
            since_shown,
            fade: false,
            shine: Shine::Never,
        })
    }

    /// Escape, offered quietly from the start of a replayed game through its typing
    /// (W/player/playback.rs:645-660).
    fn skip_prompt(&self, play: &Play, grid: Grid) -> Option<PromptView<'_>> {
        if self.leaving.is_some() {
            return None;
        }
        let script = self.script(play.at)?;
        let game = script.game.as_ref()?;
        let running = match game.phase() {
            GamePhase::GetReady | GamePhase::Countdown | GamePhase::Go | GamePhase::Typing => true,
            GamePhase::Won | GamePhase::Lost { .. } | GamePhase::Done => false,
        };
        if script.round != Round::Replay || !running {
            return None;
        }
        let text = self.data.strings.prompt_skip.as_str();
        Some(PromptView {
            text,
            at: centred(text, grid, grid.rows.get().saturating_sub(1)),
            place: PromptPlace::Bottom,
            since_shown: game.elapsed(),
            fade: true,
            shine: Shine::Never,
        })
    }

    /// The engulf that floods `at` when the viewer moves on, with the prompt naming what it
    /// reveals, if the next screen of its scene starts with one (W/player/playback/reel.rs:133).
    fn engulf_after(&self, at: ScreenId) -> Option<EngulfAfter<'_>> {
        let next = self.next(at).filter(|next| next.scene == at.scene)?;
        let (flood, reveals) = self.engulf(next)?;
        let strings = &self.data.strings;
        let prompt = match reveals {
            Reveals::Archetype => &strings.prompt_reveal_archetype,
            Reveals::SleepSchedule => &strings.prompt_reveal_sleep,
            Reveals::TerminalAge => &strings.prompt_reveal_age,
            Reveals::Other => return None,
        };
        Some(EngulfAfter { flood, prompt })
    }

    fn continue_text(&self, play: &Play) -> &str {
        let strings = &self.data.strings;
        if play.at == ScreenId::FIRST && play.arrival == Arrival::Played {
            &strings.prompt_start
        } else {
            &strings.prompt_continue
        }
    }

    /// The counting note, past the last scene while more are coming.
    fn note(&self, grid: Grid) -> Option<Note<'_>> {
        if !self.waiting {
            return None;
        }
        let text = self.data.strings.counting.as_str();
        Some(Note::Counting {
            text,
            at: centred(text, grid, grid.rows.get() / 2),
            since: self.media.saturating_sub(self.past_end.unwrap_or(self.media)),
        })
    }
}

/// A playhead past every segment: everything shown.
const COMPLETE: Playhead = Playhead {
    segment: usize::MAX,
    elapsed: Duration::MAX,
};

/// An answered choice's labels, as a line of text.
fn answered_item<'f>(
    answered: &compose::ChoiceAt<'f>,
    age: impl Fn(Timed) -> Option<Duration> + Copy,
) -> Item<'f> {
    let glyphs: Vec<_> =
        answered.options.iter().flat_map(|option| option.glyphs.iter().copied()).collect();
    Item {
        step: answered.step.clone(),
        kind: ItemKind::Line,
        rect: view::CellRect {
            at: Cell {
                col: answered.options.first().map_or(0, |option| option.col),
                row: answered.row,
            },
            cols: answered.options.iter().map(|option| option.width).fold(0, u16::saturating_add),
            rows: 1,
        },
        rows: runs(&glyphs, age),
        frame: None,
        bar: Vec::new(),
        since_shown: age(answered.shown),
        land: None,
    }
}

/// The screen's reveal prompt after its content, in a colour of its flood, or on the bottom row
/// when the content leaves it no room (W/player/playback.rs:678-694).
fn reveal_prompt(
    reveal: RevealPrompt<'_>,
    grid: Grid,
    since_shown: Duration,
    fade: bool,
) -> PromptView<'_> {
    let (at, place) = if reveal.rect.cols == 0 || reveal.rect.rows == 0 {
        let bottom = grid.rows.get().saturating_sub(1);
        (centred(reveal.text, grid, bottom), PromptPlace::Bottom)
    } else {
        let flood = reveal.flood;
        (reveal.rect.at, PromptPlace::Content { flood })
    };
    PromptView {
        text: reveal.text,
        at,
        place,
        since_shown,
        fade,
        shine: Shine::Sweeps,
    }
}

/// Where `text` starts, centred on `row`.
fn centred(text: &str, grid: Grid, row: u16) -> Cell {
    let cols = grid.cols.get();
    let width = u16::try_from(text.width()).unwrap_or(u16::MAX).min(cols);
    Cell {
        col: (cols - width) / 2,
        row,
    }
}

/// The latest flood that has started (her `flood_in_force`): swept in over `flood_ms`, or
/// there at once after an engulf.
fn flood(composition: &Composition<'_>, playhead: Playhead, timing: &Timing) -> Option<FloodView> {
    let over = ms(timing.flood_ms);
    composition.floods.iter().rev().find_map(|(flood, when, wash)| {
        let since = when.since(playhead)?;
        let (progress, since_done) = match wash {
            Wash::Sweeps => (sine_in_out(fraction(Some(since), over)), since.checked_sub(over)),
            Wash::Flooded => (1.0, Some(since)),
        };
        Some(FloodView {
            kind: flood.kind,
            background: flood.background,
            foreground: flood.foreground,
            progress,
            since_done,
        })
    })
}

/// The block cursor after the last glyph shown in the current segment, if that glyph was typed,
/// no logo appeared after it, and the segment still types; it blinks in a long pause
/// (W/player/draw.rs:174-200).
fn cursor(composition: &Composition<'_>, play: &Play, timing: &Timing) -> Option<CursorView> {
    let segment = play.playhead.segment;
    let items = composition.items.iter().flat_map(|item| item.glyphs.iter());
    let labels = composition.choices.iter().flat_map(|choice| &choice.options);
    let glyphs = items.chain(labels.flat_map(|option| option.glyphs.iter()));
    let mut in_segment = glyphs.filter(|glyph| glyph.when.segment == segment).peekable();
    let mut last = None;
    while let Some(glyph) = in_segment.next_if(|glyph| glyph.when.at <= play.playhead.elapsed) {
        last = Some(glyph);
    }
    let (last, next) = (last?, in_segment.peek()?);
    // A logo or a ticker that appears with the last glyph came after it: typed text appears a
    // moment after the step before it.
    let after_last = |shown: Timed| {
        shown.segment == segment && shown.at >= last.when.at && shown.at <= play.playhead.elapsed
    };
    let logo = composition.items.iter().filter(|item| item.kind == ItemKind::Art(Art::Logo));
    let tickers = composition.tickers.iter().map(|ticker| Timed {
        segment: ticker.segment,
        at: ticker.at,
    });
    let art_is_last = logo.map(|item| item.shown).chain(tickers).any(after_last);
    if last.glyph.appearance != Appearance::Typed || art_is_last {
        return None;
    }
    let pause = next.when.at.saturating_sub(last.when.at);
    let paused = play.playhead.elapsed.saturating_sub(last.when.at);
    let blink = ms(timing.cursor_blink_ms).as_nanos().max(1);
    let blinked = (paused.as_nanos() / blink) % 2 == 1;
    Some(CursorView {
        at: Cell {
            col: last.at.col.saturating_add(last.glyph.width),
            row: last.at.row,
        },
        visible: !(pause >= ms(timing.blink_min_pause_ms) && blinked),
    })
}

/// A cursor per line typing beside others: after its last glyph shown, or on its first cell
/// before any, from its start until its last glyph appears (W/player/draw.rs:242-272).
fn run_cursors<'c>(
    composition: &'c Composition<'_>,
    playhead: Playhead,
) -> impl Iterator<Item = CursorView> + 'c {
    composition.typing_runs.iter().filter_map(move |run| {
        run.start.since(playhead)?;
        let item = composition.items.get(run.item)?;
        let shown = |glyph: &&PlacedGlyph<'_>| glyph.when.since(playhead).is_some();
        let last = item.glyphs.iter().take_while(shown).last();
        let typed = last.is_some_and(|_| item.glyphs.iter().all(|glyph| shown(&glyph)));
        if item.glyphs.is_empty() || typed {
            return None;
        }
        let at = last.map_or(item.rect.at, |last| Cell {
            col: last.at.col.saturating_add(last.glyph.width),
            row: last.at.row,
        });
        Some(CursorView { at, visible: true })
    })
}

/// How far `since` is into `over`, 0 to 1; 1 for an instant effect.
fn fraction(since: Option<Duration>, over: Duration) -> f32 {
    let Some(since) = since else {
        return 0.0;
    };
    if since >= over {
        return 1.0;
    }
    since.as_secs_f32() / over.as_secs_f32()
}

fn sine_in_out(t: f32) -> f32 {
    -((PI * t).cos() - 1.0) / 2.0
}

fn quad_out(t: f32) -> f32 {
    1.0 - (1.0 - t) * (1.0 - t)
}
