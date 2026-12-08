//! The clock that times glyphs as they appear.

use std::time::Duration;

use super::composition::Appearance;
use super::text::{GlyphKind, Text};
use crate::command::client::wrapped::player::timing;

/// The time within a segment, which advances as text appears.
#[derive(Debug, Clone)]
pub struct Clock {
    now: Duration,
    jitter: Jitter,
}

impl Clock {
    /// Makes a clock whose typing speed varies by the same amounts for the same `seed`.
    pub const fn new(seed: u64) -> Self {
        Self {
            now: Duration::ZERO,
            jitter: Jitter { state: seed },
        }
    }

    pub const fn now(&self) -> Duration {
        self.now
    }

    pub fn wait(&mut self, pause: Duration) {
        self.now = self.now.saturating_add(pause);
    }

    /// Starts the clock again from zero, for a new segment.
    pub const fn restart(&mut self) {
        self.now = Duration::ZERO;
    }

    /// Times the glyphs to appear one at a time, as if they were being typed.
    pub fn type_out(&mut self, text: &mut Text<'_>) {
        let mut previous = None;
        for glyph in &mut text.glyphs {
            if glyph.kind != GlyphKind::Word {
                self.wait(punctuation_pause(previous));
            }
            self.wait(glyph.beat);
            let typing = timing::CHAR.mul_f64(self.jitter.next_factor());
            self.wait(typing);
            glyph.at = self.now;
            glyph.appearance = Appearance::Typed;
            previous = Some(glyph.symbol);
        }
        self.wait(punctuation_pause(previous));
        self.wait(text.trailing_beat);
    }

    /// Times the glyphs of `text` to appear one at a time from `start`, each `CHAR` after the
    /// glyph before it, and returns the number of glyphs.
    pub fn type_evenly(start: Duration, text: &mut Text<'_>) -> usize {
        let mut at = start;
        for glyph in &mut text.glyphs {
            at = at.saturating_add(timing::CHAR);
            glyph.at = at;
            glyph.appearance = Appearance::Parallel;
        }
        text.glyphs.len()
    }

    /// Moves the clock to the end of typing `glyphs` glyphs one at a time, `CHAR` apart.
    pub fn wait_for_typing(&mut self, glyphs: usize) {
        let glyphs = u32::try_from(glyphs).unwrap_or(u32::MAX);
        self.wait(timing::CHAR.saturating_mul(glyphs));
    }

    /// Times the glyphs to appear together once their beats have passed, and returns when they
    /// appear.
    pub fn show(&mut self, text: &mut Text<'_>) -> Duration {
        let beats = text.glyphs.iter().map(|glyph| glyph.beat);
        self.wait(beats.sum::<Duration>() + text.trailing_beat);
        for glyph in &mut text.glyphs {
            glyph.at = self.now;
            glyph.appearance = Appearance::Shown;
        }
        self.now
    }
}

/// The pause after `symbol` when a space, a line break or the end of the text follows it.
fn punctuation_pause(symbol: Option<&str>) -> Duration {
    match symbol {
        Some("." | "!" | "?" | ":") => timing::STOP_PAUSE,
        Some(",") => timing::COMMA_PAUSE,
        _ => Duration::ZERO,
    }
}

/// A linear congruential generator of factors close to 1, which vary the time to type each
/// grapheme.
#[derive(Debug, Clone)]
struct Jitter {
    state: u64,
}

impl Jitter {
    /// The next factor, between `1 - JITTER` and `1 + JITTER`.
    fn next_factor(&mut self) -> f64 {
        // The multiplier and increment of Knuth's MMIX.
        self.state = self
            .state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        // The high bits of an LCG are the most random ones.
        let high = (self.state >> 32) as u32;
        let unit = f64::from(high) / f64::from(u32::MAX);
        timing::JITTER.mul_add(unit.mul_add(2.0, -1.0), 1.0)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use proptest::prelude::*;
    use rstest::rstest;

    use super::Clock;
    use crate::command::client::wrapped::player::compose::text::Text;
    use crate::command::client::wrapped::player::prose::{Role, prose};
    use crate::command::client::wrapped::player::timing::{
        BEAT_LONG, BEAT_SHORT, CHAR, COMMA_PAUSE, JITTER, STOP_PAUSE,
    };

    /// The time from `earlier` to `later`.
    fn between(earlier: Duration, later: Duration) -> Duration {
        later.checked_sub(earlier).unwrap_or_else(|| panic!("{later:?} comes before {earlier:?}"))
    }

    fn typed(text: &str, seed: u64) -> Text<'_> {
        let mut text = Text::plain(text, Role::Plain);
        Clock::new(seed).type_out(&mut text);
        text
    }

    #[rstest]
    #[case::comma("a, b", COMMA_PAUSE)]
    #[case::full_stop("a. b", STOP_PAUSE)]
    #[case::exclamation_mark("a! b", STOP_PAUSE)]
    #[case::question_mark("a? b", STOP_PAUSE)]
    #[case::colon("a: b", STOP_PAUSE)]
    #[case::line_break("a.\nb", STOP_PAUSE)]
    #[case::thousands("1,234", Duration::ZERO)]
    #[case::decimal("3.4", Duration::ZERO)]
    #[case::path("a:b", Duration::ZERO)]
    fn punctuation_pauses_before_a_space(
        #[case] text: &str,
        #[case] pause: Duration,
        #[values(0, 1, 2)] seed: u64,
    ) {
        let text = typed(text, seed);
        let gap = between(text.glyphs[1].at, text.glyphs[2].at);
        assert!(gap >= pause + CHAR.mul_f64(1.0 - JITTER), "{gap:?}");
        assert!(gap <= pause + CHAR.mul_f64(1.0 + JITTER), "{gap:?}");
    }

    #[rstest]
    #[case::stop("Done.", STOP_PAUSE)]
    #[case::comma("Done,", COMMA_PAUSE)]
    #[case::word("Done", Duration::ZERO)]
    fn punctuation_pauses_at_the_end(#[case] text: &str, #[case] pause: Duration) {
        let mut text = Text::plain(text, Role::Plain);
        let mut clock = Clock::new(0);
        clock.type_out(&mut text);
        let last = text.glyphs.last().expect("the text isn't empty");
        assert_eq!(between(last.at, clock.now()), pause);
    }

    #[rstest]
    fn typing_waits_for_beats() {
        let prose = prose!("a|b||");
        let mut text = Text::from_prose(&prose);
        let mut clock = Clock::new(0);
        clock.type_out(&mut text);
        let gap = between(text.glyphs[0].at, text.glyphs[1].at);
        assert!(gap >= BEAT_SHORT + CHAR.mul_f64(1.0 - JITTER), "{gap:?}");
        assert_eq!(between(text.glyphs[1].at, clock.now()), BEAT_LONG);
    }

    #[rstest]
    fn show_waits_for_beats_then_shows_everything() {
        let prose = prose!("|a b||");
        let mut text = Text::from_prose(&prose);
        let mut clock = Clock::new(0);
        clock.wait(CHAR);
        let at = clock.show(&mut text);
        assert_eq!(at, CHAR + BEAT_SHORT + BEAT_LONG);
        assert!(text.glyphs.iter().all(|glyph| glyph.at == at));
        assert_eq!(clock.now(), at);
    }

    #[rstest]
    fn restart_starts_from_zero() {
        let mut clock = Clock::new(0);
        clock.wait(CHAR);
        clock.restart();
        assert_eq!(clock.now(), Duration::ZERO);
    }

    proptest! {
        /// Every grapheme takes `CHAR` give or take `JITTER`, and the same seed gives the same
        /// times.
        #[test]
        fn jitter_stays_within_bounds(seed in any::<u64>()) {
            let text = typed("abcdefghijklmnopqrstuvwxyz", seed);
            let mut previous = Duration::ZERO;
            for glyph in &text.glyphs {
                let gap = between(previous, glyph.at);
                prop_assert!(gap >= CHAR.mul_f64(1.0 - JITTER), "{gap:?}");
                prop_assert!(gap <= CHAR.mul_f64(1.0 + JITTER), "{gap:?}");
                previous = glyph.at;
            }
            prop_assert_eq!(text, typed("abcdefghijklmnopqrstuvwxyz", seed));
        }
    }
}
