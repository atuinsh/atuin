//! The time between the viewer's keys, which tells a deliberate press from the repeats of a held
//! key (`W/player/playback/key_gap.rs`).

use std::time::{Duration, Instant};

use super::input::Input;

/// The viewer's last key and when it came, and the choice that a key brought up.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct KeyGap {
    /// `None` until the viewer presses a key.
    last: Option<(Input, Instant)>,
    /// When the choice that a key brought up takes that same key, and the key; `None` until a key
    /// brings up a choice.
    armed: Option<(Input, Instant)>,
}

/// How a key came after the viewer's previous keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Press {
    /// The first key, a key other than the previous one, or the same key past the debounce and,
    /// if it brought up a choice, past the arming.
    Deliberate,
    /// A held key's repeat, or its first repeat while the choice it brought up arms.
    TooSoon,
}

impl KeyGap {
    /// Records `key` at `now`, `debounce` being the gap that a held key's repeats fall within. Only
    /// the same key again can come too soon, as only a held key repeats.
    pub(super) fn press(&mut self, key: Input, now: Instant, debounce: Duration) -> Press {
        let last = self.last.replace((key, now));
        let Some((last, at)) = last.filter(|&(last, _)| last == key) else {
            return Press::Deliberate;
        };
        let repeat = now.saturating_duration_since(at) < debounce;
        let arming = self.armed.is_some_and(|(armer, armed)| armer == last && now < armed);
        if repeat || arming {
            Press::TooSoon
        } else {
            Press::Deliberate
        }
    }

    /// Records that the last key, at `now`, brought up a choice, which takes that key `arm` later.
    pub(super) fn choice_came_up(&mut self, now: Instant, arm: Duration) {
        self.armed = self.last.zip(now.checked_add(arm)).map(|((key, _), armed)| (key, armed));
    }
}
