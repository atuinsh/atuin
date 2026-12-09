//! The time between the viewer's keys, which tells a deliberate press from the repeats of a held
//! key.

use std::time::Duration;

use super::Input;
use crate::command::client::wrapped::player::timing::{CHOICE_ARM, CHOICE_DEBOUNCE};

/// The time since the viewer's previous key, and since a key that brought up a choice.
#[derive(Debug, Clone, Copy, Default)]
pub struct KeyGap {
    /// `None` until the viewer presses a key.
    since: Option<Duration>,
    /// The previous key.
    last: Option<Input>,
    /// The time that is left before the choice that a key brought up takes an answer from the same
    /// key, if no other key came in between.
    arming: Duration,
    /// The key that brought up the choice.
    arming_key: Option<Input>,
}

/// How a key came after the viewer's previous keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    /// The first key, a key that differs from the previous key, a key at least
    /// [`CHOICE_DEBOUNCE`] after the previous key, or a key at least [`CHOICE_ARM`] after the
    /// same key brought up a choice.
    Deliberate,
    /// The same key as the previous key within [`CHOICE_DEBOUNCE`], as the repeats of a held key
    /// come, or the same key as the key that brought up a choice within [`CHOICE_ARM`] of that
    /// key, as the first repeat comes.
    TooSoon,
}

impl KeyGap {
    pub fn tick(&mut self, dt: Duration) {
        if let Some(since) = &mut self.since {
            *since = since.saturating_add(dt);
        }
        self.arming = self.arming.saturating_sub(dt);
    }

    /// Records that the latest key brought up a choice.
    pub const fn choice_came_up(&mut self) {
        self.arming = CHOICE_ARM;
        self.arming_key = self.last;
    }

    /// Records `key`, and tells how it came after the previous keys.
    ///
    /// Only the repeat of a key can come too soon, because a held key repeats itself.
    pub fn press(&mut self, key: Input) -> Press {
        let since = self.since.replace(Duration::ZERO);
        let last = self.last.replace(key);
        let repeat = last == Some(key) && since.is_some_and(|since| since < CHOICE_DEBOUNCE);
        let arming =
            self.arming > Duration::ZERO && self.arming_key == Some(key) && last == Some(key);
        if repeat || arming {
            Press::TooSoon
        } else {
            Press::Deliberate
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rstest::rstest;

    use super::{Input, KeyGap, Press};
    use crate::command::client::wrapped::player::timing::{CHOICE_ARM, CHOICE_DEBOUNCE};

    const MS: Duration = Duration::from_millis(1);

    #[rstest]
    #[case::first_key(&[], Press::Deliberate)]
    #[case::key_repeat(&[Duration::from_millis(30)], Press::TooSoon)]
    #[case::just_too_soon(&[CHOICE_DEBOUNCE.saturating_sub(MS)], Press::TooSoon)]
    #[case::after_the_debounce(&[CHOICE_DEBOUNCE], Press::Deliberate)]
    #[case::ticks_add_up(&[Duration::from_millis(100), Duration::from_millis(100)], Press::Deliberate)]
    fn press_cases(#[case] ticks: &[Duration], #[case] expected: Press) {
        let mut gap = KeyGap::default();
        if !ticks.is_empty() {
            assert_eq!(gap.press(Input::Confirm), Press::Deliberate);
            for &dt in ticks {
                gap.tick(dt);
            }
        }
        assert_eq!(gap.press(Input::Confirm), expected);
    }

    /// A different key than the previous key answers at once, and the same key within the debounce
    /// doesn't.
    #[rstest]
    #[case::right_then_enter(Input::Right, Input::Confirm, Duration::ZERO, Press::Deliberate)]
    #[case::right_then_number(Input::Right, Input::Number(1), 50 * MS, Press::Deliberate)]
    #[case::number_then_other_number(Input::Number(1), Input::Number(2), 10 * MS, Press::Deliberate)]
    #[case::enter_then_enter(Input::Confirm, Input::Confirm, 100 * MS, Press::TooSoon)]
    #[case::number_then_same_number(Input::Number(2), Input::Number(2), 10 * MS, Press::TooSoon)]
    #[case::right_then_right(Input::Right, Input::Right, 100 * MS, Press::TooSoon)]
    fn only_a_repeat_of_the_same_key_is_too_soon(
        #[case] first: Input,
        #[case] second: Input,
        #[case] gap: Duration,
        #[case] expected: Press,
    ) {
        let mut keys = KeyGap::default();
        keys.press(first);
        keys.tick(gap);
        assert_eq!(keys.press(second), expected);
    }

    /// A choice that a key brought up ignores the same key within [`CHOICE_ARM`] of that key, as
    /// the first repeat of a held key comes after the OS's repeat delay. A different key answers
    /// at once.
    #[rstest]
    #[case::first_repeat(Input::Confirm, Input::Confirm, 500 * MS, Press::TooSoon)]
    #[case::just_before_armed(Input::Confirm, Input::Confirm, CHOICE_ARM.saturating_sub(MS), Press::TooSoon)]
    #[case::armed(Input::Confirm, Input::Confirm, CHOICE_ARM, Press::Deliberate)]
    #[case::right_then_enter(Input::Right, Input::Confirm, 200 * MS, Press::Deliberate)]
    #[case::right_then_number(Input::Right, Input::Number(1), 200 * MS, Press::Deliberate)]
    #[case::right_then_right(Input::Right, Input::Right, 200 * MS, Press::TooSoon)]
    fn choice_that_a_key_brought_up_arms_later(
        #[case] brought_up_by: Input,
        #[case] answer: Input,
        #[case] gap: Duration,
        #[case] expected: Press,
    ) {
        let mut keys = KeyGap::default();
        keys.press(brought_up_by);
        keys.choice_came_up();
        keys.tick(gap);
        assert_eq!(keys.press(answer), expected);
    }

    /// A key that comes between the key that brought up a choice and the answer ends the arm,
    /// because a held key can't have produced the answer.
    #[rstest]
    #[case::enter_right_enter(Input::Confirm, Input::Right, Input::Confirm)]
    #[case::enter_number_enter(Input::Confirm, Input::Number(2), Input::Confirm)]
    fn a_key_between_ends_the_arm(
        #[case] brought_up_by: Input,
        #[case] between: Input,
        #[case] answer: Input,
    ) {
        let mut keys = KeyGap::default();
        keys.press(brought_up_by);
        keys.choice_came_up();
        keys.tick(120 * MS);
        keys.press(between);
        keys.tick(120 * MS);
        assert_eq!(keys.press(answer), Press::Deliberate);
    }

    /// Every key restarts the gap, so a stream of repeats stays too soon however long it lasts.
    #[rstest]
    fn repeats_stay_too_soon() {
        let mut gap = KeyGap::default();
        gap.press(Input::Right);
        for _ in 0..100 {
            gap.tick(Duration::from_millis(30));
            assert_eq!(gap.press(Input::Right), Press::TooSoon);
        }
    }
}
