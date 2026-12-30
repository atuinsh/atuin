//! The viewer's keys as the film reads them (design 08 §8.2, W/player/terminal/keys.rs:11-58).

use crate::term::parse::Key;

/// A key as the film understands it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Input {
    /// Skips the typing or moves on.
    Next,
    /// As [`Input::Next`], and also picks the selected option at a choice.
    Confirm,
    /// Goes back a screen, or selects the option on the left at a choice.
    Left,
    /// Goes back a screen, from a choice too, whichever option is selected.
    Back,
    /// As [`Input::Next`], or selects the option on the right.
    Right,
    /// Picks an option by its 1-based number.
    Number(u8),
    Quit,
    Interrupt,
    Suspend,
    Char(char),
    /// Deletes the last key typed into the game.
    Backspace,
    /// Esc in the game: ends it as if the time ran out.
    GiveUp,
    /// Copies the final card.
    Copy,
}

/// How the film reads keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InputMode {
    /// Keys move through the film.
    Playback,
    /// Keys type into the game, for as long as it holds the screen.
    Typing,
}

/// The input `key` gives in `mode`, if any.
pub(super) const fn input(mode: InputMode, key: Key) -> Option<Input> {
    const CTRL_C: u8 = b'c';
    const CTRL_BACKSLASH: u8 = b'\\';
    const CTRL_Z: u8 = b'z';
    match (mode, key) {
        (_, Key::Ctrl(CTRL_C)) => Some(Input::Interrupt),
        (_, Key::Ctrl(CTRL_Z)) => Some(Input::Suspend),
        (_, Key::Ctrl(CTRL_BACKSLASH)) | (InputMode::Playback, Key::Char('q') | Key::Escape) => {
            Some(Input::Quit)
        }
        (InputMode::Playback, Key::Char(' ')) => Some(Input::Next),
        (InputMode::Playback, Key::Enter) => Some(Input::Confirm),
        (InputMode::Playback, Key::Right) => Some(Input::Right),
        (InputMode::Playback, Key::Left) => Some(Input::Left),
        // Ctrl-H is the byte 0x08, which `term::parse` reads as Backspace, as some terminals send
        // it for Backspace.
        (InputMode::Playback, Key::Backspace) => Some(Input::Back),
        (InputMode::Playback, Key::Char(digit @ '1'..='9')) => {
            Some(Input::Number(digit as u8 - b'0'))
        }
        (InputMode::Playback, Key::Char('c')) => Some(Input::Copy),
        (InputMode::Typing, Key::Char(typed)) => Some(Input::Char(typed)),
        (InputMode::Typing, Key::Backspace) => Some(Input::Backspace),
        (InputMode::Typing, Key::Escape) => Some(Input::GiveUp),
        (_, Key::Ctrl(_) | Key::Up | Key::Down)
        | (InputMode::Playback, Key::Char(_))
        | (InputMode::Typing, Key::Enter | Key::Left | Key::Right) => None,
    }
}
