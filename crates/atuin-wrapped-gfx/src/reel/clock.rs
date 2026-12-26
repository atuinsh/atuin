//! Taylor's typing clock: when each grapheme of a screen appears (W/player/compose/clock.rs,
//! seed.rs).
//!
//! The times depend only on the screen's text and the wire's `Timing`, never on the grid, so a
//! resize keeps every grapheme's time.

use std::time::Duration;

use atuin_wrapped_film::wire::{Beat, Piece, Prose, Step, Timing};
use xxhash_rust::xxh3::Xxh3Default;

use super::layout::{Appearance, GlyphKind, Text};

/// The typing pace of the wire's `Timing`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Pace {
    char: Duration,
    /// How far one grapheme's time strays from `char`, as a fraction of it.
    jitter: f64,
    comma: Duration,
    stop: Duration,
    beat_short: Duration,
    beat_long: Duration,
}

impl Pace {
    pub(super) const fn new(timing: &Timing) -> Self {
        Self {
            char: ms(timing.char_ms),
            jitter: timing.jitter,
            comma: ms(timing.comma_ms),
            stop: ms(timing.stop_ms),
            beat_short: ms(timing.beat_short_ms),
            beat_long: ms(timing.beat_long_ms),
        }
    }

    /// The pause a beat adds; an unknown beat adds none.
    pub(super) const fn beat(&self, beat: Beat) -> Duration {
        match beat {
            Beat::Short => self.beat_short,
            Beat::Long => self.beat_long,
            Beat::Other => Duration::ZERO,
        }
    }

    /// The pause after `symbol` when a space, a line break or the end of the text follows it.
    fn punctuation(&self, symbol: Option<&str>) -> Duration {
        match symbol {
            Some("." | "!" | "?" | ":") => self.stop,
            Some(",") => self.comma,
            _ => Duration::ZERO,
        }
    }
}

pub(super) const fn ms(ms: u32) -> Duration {
    Duration::from_millis(ms as u64)
}

/// The time within a segment, which advances as text appears.
#[derive(Debug, Clone)]
pub(super) struct Clock {
    now: Duration,
    jitter: Jitter,
    pace: Pace,
}

impl Clock {
    /// A clock whose typing varies by the same amounts for the same `seed`.
    pub(super) const fn new(seed: u64, pace: Pace) -> Self {
        Self {
            now: Duration::ZERO,
            jitter: Jitter { state: seed },
            pace,
        }
    }

    pub(super) const fn now(&self) -> Duration {
        self.now
    }

    pub(super) const fn pace(&self) -> &Pace {
        &self.pace
    }

    pub(super) const fn wait(&mut self, pause: Duration) {
        self.now = self.now.saturating_add(pause);
    }

    /// Starts again from zero, for a new segment.
    pub(super) const fn restart(&mut self) {
        self.now = Duration::ZERO;
    }

    /// Times the glyphs to appear one at a time, as if typed.
    pub(super) fn type_out(&mut self, text: &mut Text<'_>) {
        let mut previous = None;
        for glyph in &mut text.glyphs {
            if glyph.kind != GlyphKind::Word {
                self.wait(self.pace.punctuation(previous));
            }
            self.wait(glyph.beat);
            let typing = self.jitter.scale(self.pace.char, self.pace.jitter);
            self.wait(typing);
            glyph.at = self.now;
            glyph.appearance = Appearance::Typed;
            previous = Some(glyph.symbol);
        }
        self.wait(self.pace.punctuation(previous));
        self.wait(text.trailing_beat);
    }

    /// Times the glyphs to appear one at a time from `start`, `char` apart without jitter, beats
    /// or pauses; returns how many there are.
    pub(super) fn type_evenly(&self, start: Duration, text: &mut Text<'_>) -> usize {
        let mut at = start;
        for glyph in &mut text.glyphs {
            at = at.saturating_add(self.pace.char);
            glyph.at = at;
            glyph.appearance = Appearance::Parallel;
        }
        text.glyphs.len()
    }

    /// Waits for `glyphs` glyphs typed evenly.
    pub(super) fn wait_for_typing(&mut self, glyphs: usize) {
        let glyphs = u32::try_from(glyphs).unwrap_or(u32::MAX);
        self.wait(self.pace.char.saturating_mul(glyphs));
    }

    /// Times the glyphs to appear together once their beats have passed, and returns when.
    pub(super) fn show(&mut self, text: &mut Text<'_>) -> Duration {
        let beats = text.glyphs.iter().map(|glyph| glyph.beat);
        let beats = beats.fold(text.trailing_beat, Duration::saturating_add);
        self.wait(beats);
        for glyph in &mut text.glyphs {
            glyph.at = self.now;
            glyph.appearance = Appearance::Shown;
        }
        self.now
    }
}

/// Her linear congruential generator of factors close to 1.
#[derive(Debug, Clone)]
struct Jitter {
    state: u64,
}

impl Jitter {
    /// `char` times the next factor, between `1 - jitter` and `1 + jitter`; `char` itself when
    /// the factor is not a time (a wire `jitter` above 1 or NaN).
    fn scale(&mut self, char: Duration, jitter: f64) -> Duration {
        // The multiplier and increment of Knuth's MMIX.
        self.state = self
            .state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        // The high bits of an LCG are the most random ones.
        let high = (self.state >> 32) as u32;
        let unit = f64::from(high) / f64::from(u32::MAX);
        let factor = jitter.mul_add(unit.mul_add(2.0, -1.0), 1.0);
        // `Duration::mul_f64` exactly, without its panic.
        Duration::try_from_secs_f64(factor * char.as_secs_f64()).unwrap_or(char)
    }
}

/// The seed of a screen's jitter: its text, every option of every choice included, so
/// answering keeps the times of everything before the choice.
pub(super) fn seed(steps: &[Step]) -> u64 {
    let mut hasher = Xxh3Default::new();
    hash_steps(steps, &mut hasher);
    hasher.digest()
}

fn hash_steps(steps: &[Step], hasher: &mut Xxh3Default) {
    for step in steps {
        match step {
            Step::Line { prose }
            | Step::Heading { prose }
            | Step::Subtitle { prose }
            | Step::Boxed { prose, .. } => hash_prose(prose, hasher),
            Step::Reveal { lead, prose, .. } => {
                lead.iter().chain([prose]).for_each(|prose| hash_prose(prose, hasher));
            }
            Step::Quote {
                words, attribution, ..
            } => {
                hash_prose(words, hasher);
                hash_prose(attribution, hasher);
            }
            Step::Columns { columns, .. } => {
                for column in columns {
                    hash_prose(&column.title, hasher);
                    for (index, item) in column.items.iter().enumerate() {
                        column
                            .labels
                            .get(index)
                            .into_iter()
                            .for_each(|label| hash_prose(label, hasher));
                        hash_prose(item, hasher);
                    }
                }
            }
            Step::Choice { options } => {
                for option in options {
                    hasher.update(option.label.as_bytes());
                    hash_steps(&option.then, hasher);
                }
            }
            Step::Blank
            | Step::Pause { .. }
            | Step::NewScreen
            | Step::Engulf { .. }
            | Step::WaitForKey
            | Step::Art { .. }
            | Step::Game { .. }
            | Step::Ticker { .. }
            | Step::Unknown => {}
        }
    }
}

fn hash_prose(prose: &Prose, hasher: &mut Xxh3Default) {
    for piece in &prose.0 {
        if let Piece::Text { text, .. } = piece {
            hasher.update(text.as_bytes());
        }
    }
}
