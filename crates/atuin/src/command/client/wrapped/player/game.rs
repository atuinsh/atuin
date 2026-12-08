//! The typing game: the viewer races to type a command again in a comically short time.

mod draw;
mod target;

use std::time::Duration;

use unicode_segmentation::UnicodeSegmentation as _;

pub use self::draw::draw_game;
use self::target::{Key, glyphs};
use super::playback::Input;
use super::timing::{
    GAME_COUNT, GAME_COUNT_FROM, GAME_ENDING, GAME_GET_READY, GAME_GO, GAME_MAX_TIME,
    GAME_MIN_TIME, GAME_TIME_CUT, GAME_TYPIST_GRAPHEME,
};

/// A command for the viewer to type again, and the time that the viewer gets to type it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypingGame {
    pub target: String,
    pub allowed: Duration,
}

impl TypingGame {
    /// A game of typing `target` in the time that [`time_allowed`] gives for it.
    pub fn new(target: String) -> Self {
        Self {
            allowed: time_allowed(&target),
            target,
        }
    }
}

/// The time to type `target`: a cut of a fast typist's time, within a floor and a ceiling.
pub fn time_allowed(target: &str) -> Duration {
    let graphemes = u32::try_from(target.graphemes(true).count()).unwrap_or(u32::MAX);
    let typist = GAME_TYPIST_GRAPHEME.saturating_mul(graphemes);
    typist.mul_f64(GAME_TIME_CUT).clamp(GAME_MIN_TIME, GAME_MAX_TIME)
}

/// What a game is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GamePhase {
    /// "Get ready to type!" types out.
    GetReady,
    /// The countdown shows the number.
    Count(u8),
    /// "GO!" shows, and the viewer can type.
    Go,
    /// The viewer can type, and the time left shows.
    Typing,
    /// The time ran out, or the viewer gave up.
    OutOfTime,
    /// The viewer typed the target.
    Done,
}

/// A keystroke of the viewer that either typed the grapheme of the target at its position or
/// didn't.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stroke {
    Right,
    Wrong,
}

/// A game as it plays: its time, and what the viewer has typed.
#[derive(Debug, Clone)]
pub struct GameState {
    /// How the viewer types each grapheme of the target.
    keys: Vec<Key>,
    /// The strokes of the graphemes from the start of the target: a keystroke of the viewer for
    /// each grapheme that has a key, and a right stroke that the game adds for each grapheme that
    /// doesn't.
    strokes: Vec<Stroke>,
    /// The keys that the viewer typed, one char for each stroke that has a key.
    typed: String,
    allowed: Duration,
    /// The time since the game started.
    elapsed: Duration,
    /// How the viewer ended the game early, by typing the target or by giving up.
    stopped: Option<Ended>,
}

/// How and when the typing ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ended {
    end: End,
    /// The time from the start of the game.
    at: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    OutOfTime,
    Typed,
}

impl GameState {
    pub fn new(game: &TypingGame) -> Self {
        let mut state = Self {
            keys: glyphs(&game.target).map(|glyph| glyph.key).collect(),
            strokes: Vec::new(),
            typed: String::new(),
            allowed: game.allowed,
            elapsed: Duration::ZERO,
            stopped: None,
        };
        state.type_automatic_keys();
        state
    }

    pub fn tick(&mut self, dt: Duration) {
        self.elapsed = self.elapsed.saturating_add(dt);
    }

    /// Types a key, or corrects the last keystroke, from when "GO!" shows until the typing ends.
    ///
    /// Escape gives up at any time before the typing ends, which ends the game as if the time ran
    /// out.
    pub fn input(&mut self, input: Input) {
        match input {
            Input::Char(key) if self.takes_typing() => self.type_key(key),
            Input::Backspace if self.takes_typing() => self.correct(),
            Input::Escape if self.ended().is_none() => {
                self.stopped = Some(Ended {
                    end: End::OutOfTime,
                    at: self.elapsed,
                });
            }
            _ => {}
        }
    }

    pub fn phase(&self) -> GamePhase {
        if let Some(ended) = self.ended() {
            return match ended.end {
                End::OutOfTime => GamePhase::OutOfTime,
                End::Typed => GamePhase::Done,
            };
        }
        let Some(counted) = self.elapsed.checked_sub(GAME_GET_READY) else {
            return GamePhase::GetReady;
        };
        let steps = counted.as_nanos() / GAME_COUNT.as_nanos().max(1);
        if let Ok(step) = u8::try_from(steps)
            && step < GAME_COUNT_FROM
        {
            return GamePhase::Count(GAME_COUNT_FROM - step);
        }
        if self.elapsed.saturating_sub(typing_start()) < GAME_GO {
            GamePhase::Go
        } else {
            GamePhase::Typing
        }
    }

    /// The time since the game started.
    pub const fn elapsed(&self) -> Duration {
        self.elapsed
    }

    /// Whether the game is over: the typing has ended, and its ending has shown for
    /// [`GAME_ENDING`].
    pub fn finished(&self) -> bool {
        self.ended().is_some_and(|ended| self.elapsed >= ended.at.saturating_add(GAME_ENDING))
    }

    /// The time that is left to type, which stays as it was once the viewer has typed the
    /// target, and is zero once the viewer has given up.
    pub fn time_left(&self) -> Duration {
        let now = match self.ended() {
            Some(Ended {
                end: End::OutOfTime,
                ..
            }) => return Duration::ZERO,
            Some(Ended { at, .. }) => at,
            None => self.elapsed,
        };
        self.allowed.saturating_sub(now.saturating_sub(typing_start()))
    }

    pub fn strokes(&self) -> &[Stroke] {
        &self.strokes
    }

    /// The key that the viewer typed for each of [`strokes`](Self::strokes) that was wrong, and
    /// `None` for each stroke that was right.
    pub fn wrong_keys(&self) -> impl Iterator<Item = Option<&str>> + Clone {
        let mut typed = self.typed.char_indices();
        self.keys.iter().zip(&self.strokes).map(move |(&key, &stroke)| {
            if key == Key::Automatic {
                return None;
            }
            let (at, typed) = typed.next()?;
            (stroke == Stroke::Wrong).then(|| &self.typed[at..at + typed.len_utf8()])
        })
    }

    /// The fraction of the allowed time that is left.
    fn fraction_left(&self) -> f64 {
        self.time_left().as_secs_f64() / self.allowed.as_secs_f64().max(f64::MIN_POSITIVE)
    }

    /// The time since the current phase started.
    fn in_phase(&self) -> Duration {
        let started = match self.phase() {
            GamePhase::GetReady => Duration::ZERO,
            GamePhase::Count(number) => {
                let counted = u32::from(GAME_COUNT_FROM.saturating_sub(number));
                GAME_GET_READY.saturating_add(GAME_COUNT.saturating_mul(counted))
            }
            GamePhase::Go => typing_start(),
            GamePhase::Typing => typing_start().saturating_add(GAME_GO),
            GamePhase::OutOfTime | GamePhase::Done => {
                self.ended().map_or(Duration::ZERO, |ended| ended.at)
            }
        };
        self.elapsed.saturating_sub(started)
    }

    /// How and when the typing ended: early, or when the time ran out.
    fn ended(&self) -> Option<Ended> {
        let deadline = typing_start().saturating_add(self.allowed);
        self.stopped.or_else(|| {
            (self.elapsed >= deadline).then_some(Ended {
                end: End::OutOfTime,
                at: deadline,
            })
        })
    }

    fn takes_typing(&self) -> bool {
        matches!(self.phase(), GamePhase::Go | GamePhase::Typing)
    }

    fn type_key(&mut self, key: char) {
        if let Some(&expected) = self.keys.get(self.strokes.len()) {
            self.strokes.push(if expected == Key::Char(key) {
                Stroke::Right
            } else {
                Stroke::Wrong
            });
            self.typed.push(key);
            self.type_automatic_keys();
        }
        let complete = self.strokes.len() == self.keys.len();
        if complete && self.strokes.iter().all(|&stroke| stroke == Stroke::Right) {
            self.stopped = Some(Ended {
                end: End::Typed,
                at: self.elapsed,
            });
        }
    }

    /// Removes the last keystroke of the viewer, and the strokes of the graphemes after it that
    /// the game typed.
    fn correct(&mut self) {
        let last_typed =
            self.keys[..self.strokes.len()].iter().rposition(|&key| key != Key::Automatic);
        if let Some(index) = last_typed {
            self.strokes.truncate(index);
            self.typed.pop();
            self.type_automatic_keys();
        }
    }

    /// Adds a right stroke for each grapheme that has no key, from the next grapheme on.
    fn type_automatic_keys(&mut self) {
        while self.keys.get(self.strokes.len()) == Some(&Key::Automatic) {
            self.strokes.push(Stroke::Right);
        }
    }
}

/// The time from the start of a game to "GO!", when the viewer can start typing.
fn typing_start() -> Duration {
    GAME_GET_READY.saturating_add(GAME_COUNT.saturating_mul(u32::from(GAME_COUNT_FROM)))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rstest::{fixture, rstest};

    use super::{GamePhase, GameState, Stroke, TypingGame, time_allowed};
    use crate::command::client::wrapped::player::playback::Input;
    use crate::command::client::wrapped::player::timing::{
        GAME_COUNT, GAME_COUNT_FROM, GAME_ENDING, GAME_GET_READY, GAME_GO,
    };

    const MILLI: Duration = Duration::from_millis(1);

    /// The time from the start of a game to "GO!".
    fn go_at() -> Duration {
        GAME_GET_READY + GAME_COUNT * u32::from(GAME_COUNT_FROM)
    }

    /// `ls -la`, with four seconds to type it.
    #[fixture]
    fn game() -> TypingGame {
        TypingGame {
            target: "ls -la".to_owned(),
            allowed: Duration::from_secs(4),
        }
    }

    /// The game of `game` as "GO!" shows.
    fn at_go(game: &TypingGame) -> GameState {
        let mut state = GameState::new(game);
        state.tick(go_at());
        state
    }

    fn type_keys(state: &mut GameState, keys: &str) {
        for key in keys.chars() {
            state.input(Input::Char(key));
        }
    }

    #[rstest]
    #[case::short(10, 3_000)]
    #[case::medium(100, 4_375)]
    #[case::long(280, 8_000)]
    #[case::empty(0, 3_000)]
    fn time_allowed_cases(#[case] graphemes: usize, #[case] millis: u64) {
        let allowed = time_allowed(&"x".repeat(graphemes));
        let expected = Duration::from_millis(millis);
        assert!(allowed.abs_diff(expected) < MILLI, "{allowed:?}");
    }

    #[rstest]
    fn time_allowed_counts_graphemes() {
        assert_eq!(time_allowed(&"e\u{301}".repeat(100)), time_allowed(&"e".repeat(100)));
    }

    #[rstest]
    fn new_game_allows_the_time_for_its_target() {
        let game = TypingGame::new("x".repeat(100));
        assert_eq!(game.allowed, time_allowed(&game.target));
    }

    /// A moment when the phase of a game changes.
    #[derive(Debug, PartialEq, Eq)]
    struct Change {
        at: Duration,
        phase: GamePhase,
    }

    #[rstest]
    fn game_phase_sequence(game: TypingGame) {
        let mut state = GameState::new(&game);
        let mut at = Duration::ZERO;
        let mut changes = vec![Change {
            at,
            phase: state.phase(),
        }];
        while !state.finished() {
            state.tick(MILLI);
            at += MILLI;
            let phase = state.phase();
            if changes.last().is_none_or(|change| change.phase != phase) {
                changes.push(Change { at, phase });
            }
        }

        let mut expected = vec![Change {
            at: Duration::ZERO,
            phase: GamePhase::GetReady,
        }];
        for (step, number) in (0..).zip((1..=GAME_COUNT_FROM).rev()) {
            expected.push(Change {
                at: GAME_GET_READY + GAME_COUNT * step,
                phase: GamePhase::Count(number),
            });
        }
        expected.extend([
            Change {
                at: go_at(),
                phase: GamePhase::Go,
            },
            Change {
                at: go_at() + GAME_GO,
                phase: GamePhase::Typing,
            },
            Change {
                at: go_at() + game.allowed,
                phase: GamePhase::OutOfTime,
            },
        ]);
        assert_eq!(changes, expected);
        assert_eq!(at, go_at() + game.allowed + GAME_ENDING);
    }

    #[rstest]
    fn keys_before_go_type_nothing(game: TypingGame) {
        let mut state = GameState::new(&game);
        state.tick(GAME_GET_READY);
        type_keys(&mut state, "ls");
        state.input(Input::Backspace);
        assert_eq!(state.strokes(), []);
        assert_eq!(state.phase(), GamePhase::Count(GAME_COUNT_FROM));
        assert_eq!(state.time_left(), game.allowed);
    }

    #[rstest]
    fn typing_marks_errors(game: TypingGame) {
        let mut state = at_go(&game);
        type_keys(&mut state, "lx -");
        assert_eq!(state.strokes(), [Stroke::Right, Stroke::Wrong, Stroke::Right, Stroke::Right]);
        assert_eq!(state.phase(), GamePhase::Go);
    }

    #[rstest]
    fn wrong_keys_are_kept(game: TypingGame) {
        let mut state = at_go(&game);
        type_keys(&mut state, "lx日");
        assert_eq!(state.wrong_keys().collect::<Vec<_>>(), [None, Some("x"), Some("日")]);
        state.input(Input::Backspace);
        assert_eq!(state.wrong_keys().collect::<Vec<_>>(), [None, Some("x")]);
        type_keys(&mut state, " -la and more");
        assert_eq!(state.wrong_keys().flatten().collect::<Vec<_>>(), ["x"]);
        assert_eq!(state.strokes().len(), 6, "a key for each grapheme of the target at most");
    }

    #[rstest]
    fn backspace_corrects(game: TypingGame) {
        let mut state = at_go(&game);
        state.input(Input::Backspace);
        type_keys(&mut state, "lx");
        state.input(Input::Backspace);
        type_keys(&mut state, "s");
        assert_eq!(state.strokes(), [Stroke::Right, Stroke::Right]);
    }

    #[rstest]
    fn out_of_time_ends(game: TypingGame) {
        let mut state = at_go(&game);
        type_keys(&mut state, "ls");
        state.tick(game.allowed.saturating_sub(MILLI));
        assert_eq!(state.phase(), GamePhase::Typing);
        assert_eq!(state.time_left(), MILLI);

        state.tick(MILLI);
        assert_eq!(state.phase(), GamePhase::OutOfTime);
        assert_eq!(state.time_left(), Duration::ZERO);
        type_keys(&mut state, " -la");
        state.input(Input::Backspace);
        assert_eq!(state.strokes().len(), 2, "the viewer can't type once the time is out");

        state.tick(GAME_ENDING.saturating_sub(MILLI));
        assert!(!state.finished());
        state.tick(MILLI);
        assert!(state.finished());
        assert_eq!(state.phase(), GamePhase::OutOfTime);
    }

    #[rstest]
    #[case::getting_ready(Duration::ZERO)]
    #[case::counting_down(GAME_GET_READY)]
    #[case::typing(Duration::from_secs(4))]
    fn escape_gives_up(game: TypingGame, #[case] at: Duration) {
        let mut state = GameState::new(&game);
        state.tick(at);
        state.input(Input::Escape);
        assert_eq!(state.phase(), GamePhase::OutOfTime);
        assert_eq!(state.time_left(), Duration::ZERO);
        state.tick(GAME_ENDING);
        assert!(state.finished());
    }

    #[rstest]
    fn matching_target_is_done(game: TypingGame) {
        let mut state = at_go(&game);
        state.tick(Duration::from_secs(1));
        type_keys(&mut state, "ls -la");
        assert_eq!(state.phase(), GamePhase::Done);
        assert_eq!(state.time_left(), game.allowed.saturating_sub(Duration::from_secs(1)));
        assert!(!state.finished());

        state.tick(game.allowed);
        assert_eq!(
            state.phase(),
            GamePhase::Done,
            "the time can't run out once the target is typed"
        );
        assert!(state.finished());
    }

    #[rstest]
    fn wrong_keystroke_holds_up_the_end(game: TypingGame) {
        let mut state = at_go(&game);
        type_keys(&mut state, "ls -lx");
        assert_eq!(state.phase(), GamePhase::Go);
        type_keys(&mut state, "a");
        assert_eq!(state.strokes().len(), 6, "the target has no room for more keystrokes");

        state.input(Input::Backspace);
        type_keys(&mut state, "a");
        assert_eq!(state.phase(), GamePhase::Done);
    }

    #[rstest]
    #[case::next(Input::Next)]
    #[case::confirm(Input::Confirm)]
    #[case::left(Input::Left)]
    #[case::right(Input::Right)]
    #[case::number(Input::Number(1))]
    #[case::quit(Input::Quit)]
    #[case::interrupt(Input::Interrupt)]
    fn other_inputs_type_nothing(game: TypingGame, #[case] input: Input) {
        let mut state = at_go(&game);
        state.input(input);
        assert_eq!(state.strokes(), []);
        assert_eq!(state.phase(), GamePhase::Go);
    }

    #[rstest]
    #[case::space_and_q("q q", "q q")]
    #[case::tab_as_a_space("a\tb", "a b")]
    #[case::wide_graphemes("日本", "日本")]
    #[case::precomposed("café", "café")]
    #[case::control_left_out("a\u{7}b", "ab")]
    fn keys_type_their_graphemes(#[case] target: &str, #[case] keys: &str) {
        let game = TypingGame {
            target: target.to_owned(),
            allowed: Duration::from_secs(4),
        };
        let mut state = at_go(&game);
        type_keys(&mut state, keys);
        assert_eq!(state.phase(), GamePhase::Done);
    }

    /// The state of a game for `target` as "GO!" shows.
    fn at_go_for(target: &str) -> GameState {
        at_go(&TypingGame {
            target: target.to_owned(),
            allowed: Duration::from_secs(4),
        })
    }

    #[rstest]
    fn decomposed_accent_is_typable() {
        let mut state = at_go_for("cat cafe\u{301}.txt");
        type_keys(&mut state, "cat caf\u{e9}.txt");
        assert_eq!(state.phase(), GamePhase::Done);
        assert!(state.strokes().iter().all(|&stroke| stroke == Stroke::Right));
    }

    #[rstest]
    fn precomposed_target_still_typable() {
        let mut state = at_go_for("cat caf\u{e9}.txt");
        type_keys(&mut state, "cat caf\u{e9}.txt");
        assert_eq!(state.phase(), GamePhase::Done);
    }

    #[rstest]
    fn decomposed_key_is_not_typed_for_a_precomposed_target() {
        let mut state = at_go_for("caf\u{e9}");
        type_keys(&mut state, "cafe");
        assert_eq!(state.strokes().last(), Some(&Stroke::Wrong));
        assert_eq!(state.phase(), GamePhase::Go);
    }

    #[rstest]
    #[case::two_marks("a\u{323}\u{301}", "")]
    #[case::zwj_emoji("\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}", "")]
    #[case::flag("\u{1f1ef}\u{1f1f5}", "")]
    #[case::between_letters("x\u{1f1ef}\u{1f1f5}y", "xy")]
    #[case::before_an_accent("\u{1f468}\u{200d}\u{1f469}e\u{301}", "\u{e9}")]
    fn graphemes_without_a_precomposed_form_are_typed_for_the_viewer(
        #[case] target: &str,
        #[case] keys: &str,
    ) {
        let mut state = at_go_for(target);
        type_keys(&mut state, keys);
        // A target of only such graphemes completes at the first key after "GO!".
        type_keys(
            &mut state,
            if keys.is_empty() {
                " "
            } else {
                ""
            },
        );
        assert_eq!(state.phase(), GamePhase::Done);
    }

    #[rstest]
    fn backspace_keeps_the_typed_grapheme_in_step() {
        let mut state = at_go_for("x\u{1f1ef}\u{1f1f5}y");
        type_keys(&mut state, "xz");
        assert_eq!(state.strokes().len(), 3, "the flag follows x, and z is on y");
        state.input(Input::Backspace);
        assert_eq!(state.strokes().len(), 2);
        type_keys(&mut state, "y");
        assert_eq!(state.phase(), GamePhase::Done);

        let mut state = at_go_for("x\u{1f1ef}\u{1f1f5}y");
        type_keys(&mut state, "x");
        state.input(Input::Backspace);
        assert_eq!(state.strokes(), []);
        type_keys(&mut state, "xy");
        assert_eq!(state.phase(), GamePhase::Done);
    }
}
