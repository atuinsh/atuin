//! The playback of one screen: how far its composition has played, and what is holding it.

use std::mem;
use std::time::Duration;

use crate::command::client::wrapped::player::compose::{Blocker, Composition, Playhead, Segment};
use crate::command::client::wrapped::player::script::Action;

/// The playback of one screen: how far its composition has played, and what is holding it.
///
/// The playhead's `elapsed` keeps growing once its segment has finished, so the time that a
/// blocker has held the playback is how far `elapsed` is past the segment's duration.
pub struct ScreenPlay {
    composition: Composition,
    playhead: Playhead,
    /// The option that the viewer moved the selection to at the choice that is holding the
    /// playback, or `None` if the selection is still on the choice's start.
    selection: Option<usize>,
    action: ActionState,
    reveal: Reveal,
}

/// How the current segment came to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reveal {
    /// The segment typed itself out.
    Typed,
    /// The viewer skipped the typing or went back to the screen, so the segment showed at once.
    AtOnce,
}

/// What the playback of a screen is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// The current segment is still appearing.
    Typing,
    /// The current segment has appeared `held` ago, and the playback is waiting for a key.
    Key {
        held: Duration,
    },
    /// The current segment has appeared `held` ago, and the playback is waiting for the viewer
    /// to pick an option.
    Choice {
        held: Duration,
    },
    /// The viewer picked an option whose action hasn't reported yet.
    Action,
    /// The typing game has taken the screen over, and the game isn't over.
    Game,
    /// The whole screen has appeared, `held` ago.
    End {
        held: Duration,
    },
}

/// The action of the option that the viewer picked.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ActionState {
    /// The playback isn't waiting for an action.
    Idle,
    /// The playback is waiting for the action, which `take_action` hasn't handed out yet.
    Ready(Action),
    /// The playback is waiting for the report of the action that `take_action` handed out.
    Running,
}

impl ScreenPlay {
    /// Plays the composition from its start.
    pub fn start(composition: Composition) -> Self {
        let mut play = Self::at(composition, Playhead {
            segment: 0,
            elapsed: Duration::ZERO,
        });
        play.pass_answered_choices();
        play
    }

    /// Shows the composition complete.
    pub fn complete(composition: Composition) -> Self {
        let playhead = Playhead {
            segment: composition.segments.len().saturating_sub(1),
            elapsed: composition.segments.last().map_or(Duration::ZERO, |last| last.duration),
        };
        Self {
            reveal: Reveal::AtOnce,
            ..Self::at(composition, playhead)
        }
    }

    pub const fn composition(&self) -> &Composition {
        &self.composition
    }

    pub fn into_composition(self) -> Composition {
        self.composition
    }

    pub const fn playhead(&self) -> Playhead {
        self.playhead
    }

    pub const fn reveal(&self) -> Reveal {
        self.reveal
    }

    pub fn hold(&self) -> Hold {
        if self.action != ActionState::Idle {
            return Hold::Action;
        }
        let Some(segment) = self.segment() else {
            return Hold::End {
                held: self.playhead.elapsed,
            };
        };
        let Some(held) = self.playhead.elapsed.checked_sub(segment.duration) else {
            return Hold::Typing;
        };
        match segment.blocker {
            Blocker::Key => Hold::Key { held },
            Blocker::End => Hold::End { held },
            Blocker::Choice { .. } => Hold::Choice { held },
            Blocker::Game => Hold::Game,
        }
    }

    /// Whether the playback has reached a game, which takes the screen over from then on.
    pub fn has_reached_game(&self) -> bool {
        let mut passed = self.composition.segments.iter().take(self.playhead.segment);
        passed.any(|segment| segment.blocker == Blocker::Game) || self.hold() == Hold::Game
    }

    /// The option that the viewer has selected, if a choice is holding the playback.
    pub fn selection(&self) -> Option<usize> {
        matches!(self.hold(), Hold::Choice { .. }).then(|| self.selected())
    }

    pub fn tick(&mut self, dt: Duration) {
        self.playhead.elapsed = self.playhead.elapsed.saturating_add(dt);
        self.pass_answered_choices();
    }

    /// Shows the rest of the current segment at once.
    pub fn skip(&mut self) {
        if let Some(segment) = self.segment() {
            self.playhead.elapsed = self.playhead.elapsed.max(segment.duration);
            self.reveal = Reveal::AtOnce;
        }
        self.pass_answered_choices();
    }

    /// Starts the next segment, after the viewer pressed a key at a key blocker.
    pub fn pass_key(&mut self) {
        self.start_next_segment();
    }

    /// Starts the next segment, once the game that is holding the playback is over.
    pub fn pass_game(&mut self) {
        self.start_next_segment();
    }

    /// Hands out what the screen shows, for the screen to leave as a game takes it over.
    ///
    /// The playback keeps its place, because the composition keeps its segments.
    pub fn give_way(&mut self) -> Composition {
        let mut shown = mem::take(&mut self.composition);
        self.composition.segments = mem::take(&mut shown.segments);
        shown
    }

    pub fn select_previous(&mut self) {
        self.selection = Some(self.selected().saturating_sub(1));
    }

    pub fn select_next(&mut self) {
        let last = self.option_count().saturating_sub(1);
        self.selection = Some((self.selected() + 1).min(last));
    }

    /// Replaces the composition with one that has the viewer's answer to the choice that is
    /// holding the playback.
    ///
    /// If the option has an action, the playback will wait at the choice until
    /// [`ScreenPlay::report`]. Otherwise, the option's steps start at once.
    pub fn answer(&mut self, composition: Composition, action: Option<Action>) {
        self.recompose(composition);
        self.selection = None;
        match action {
            Some(action) => self.action = ActionState::Ready(action),
            None => self.start_next_segment(),
        }
    }

    /// Hands out the action of the picked option, once.
    pub fn take_action(&mut self) -> Option<Action> {
        match mem::replace(&mut self.action, ActionState::Idle) {
            ActionState::Ready(action) => {
                self.action = ActionState::Running;
                Some(action)
            }
            other => {
                self.action = other;
                None
            }
        }
    }

    /// Whether the playback is waiting for the report of an action that `take_action` handed
    /// out.
    pub fn awaits_report(&self) -> bool {
        self.action == ActionState::Running
    }

    /// Replaces the composition with one that has the action's report, and starts the picked
    /// option's steps.
    pub fn report(&mut self, composition: Composition) {
        self.recompose(composition);
        self.action = ActionState::Idle;
        self.start_next_segment();
    }

    /// Replaces the composition with another composition of the same screen, and keeps the
    /// playhead.
    pub fn recompose(&mut self, composition: Composition) {
        self.composition = composition;
        let last = self.composition.segments.len().saturating_sub(1);
        self.playhead.segment = self.playhead.segment.min(last);
    }

    const fn at(composition: Composition, playhead: Playhead) -> Self {
        Self {
            composition,
            playhead,
            selection: None,
            action: ActionState::Idle,
            reveal: Reveal::Typed,
        }
    }

    fn segment(&self) -> Option<&Segment> {
        self.composition.segments.get(self.playhead.segment)
    }

    fn option_count(&self) -> usize {
        match self.segment().map(|segment| &segment.blocker) {
            Some(Blocker::Choice { options, .. }) => options.len(),
            _ => 0,
        }
    }

    /// The option that the selection is on at the current segment's choice.
    fn selected(&self) -> usize {
        self.selection.unwrap_or_else(|| match self.segment().map(|segment| &segment.blocker) {
            Some(&Blocker::Choice { start, .. }) => start,
            _ => 0,
        })
    }

    /// Whether the current segment ends with a choice that the viewer has answered.
    ///
    /// `compose` ends a screen at its first unanswered choice, so a choice that some segment
    /// follows has an answer.
    fn is_answered_choice(&self) -> bool {
        let is_choice = matches!(
            self.segment(),
            Some(Segment {
                blocker: Blocker::Choice { .. },
                ..
            })
        );
        is_choice && self.playhead.segment + 1 < self.composition.segments.len()
    }

    fn start_next_segment(&mut self) {
        self.playhead = Playhead {
            segment: self.playhead.segment + 1,
            elapsed: Duration::ZERO,
        };
        self.reveal = Reveal::Typed;
        self.pass_answered_choices();
    }

    /// Plays on through each answered choice that the playhead has reached, unless the
    /// playback is waiting for the picked option's action.
    fn pass_answered_choices(&mut self) {
        if self.action != ActionState::Idle {
            return;
        }
        while self.is_answered_choice()
            && let Some(segment) = self.segment()
            && let Some(rest) = self.playhead.elapsed.checked_sub(segment.duration)
        {
            self.playhead = Playhead {
                segment: self.playhead.segment + 1,
                elapsed: rest,
            };
            self.reveal = Reveal::Typed;
        }
    }
}
