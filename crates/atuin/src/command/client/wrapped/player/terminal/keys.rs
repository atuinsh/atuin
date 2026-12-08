//! Turning the keys that the viewer presses into the player's inputs.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::command::client::wrapped::player::playback::{Input, InputMode};

/// The input that `key` gives in `mode`, if any.
///
/// Ctrl-C interrupts in every mode, Ctrl-Z suspends on Unix, and Ctrl-H gives what Backspace gives.
/// Any other key with Ctrl or Alt held gives `None`.
pub fn key_to_input(key: KeyEvent, mode: InputMode) -> Option<Input> {
    if key.kind == KeyEventKind::Release {
        return None;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return Some(Input::Interrupt);
    }
    // Raw mode turns off the terminal's own handling of Ctrl-Z, so the key arrives as a key.
    // TODO: Windows lacks job control, so Ctrl-Z does nothing there.
    if cfg!(unix) && key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('z')
    {
        return Some(Input::Suspend);
    }
    // TODO: crossterm reports AltGr as Ctrl+Alt on Windows, so a target character that needs AltGr
    // can't be typed in the game there. Let Ctrl+Alt with a printable character through in Typing
    // mode on Windows.
    let code = match (key.code, key.modifiers) {
        // A terminal that sends `^H` for Backspace, such as urxvt in some setups, reaches
        // crossterm as Ctrl-H.
        (KeyCode::Char('h'), KeyModifiers::CONTROL) => KeyCode::Backspace,
        (_, modifiers) if modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
            return None;
        }
        (code, _) => code,
    };
    match mode {
        InputMode::Playback => playback_input(code),
        InputMode::Typing => typing_input(code),
    }
}

fn playback_input(code: KeyCode) -> Option<Input> {
    match code {
        KeyCode::Char(' ') => Some(Input::Next),
        KeyCode::Enter => Some(Input::Confirm),
        KeyCode::Right => Some(Input::Right),
        KeyCode::Left => Some(Input::Left),
        KeyCode::Backspace => Some(Input::Back),
        KeyCode::Char(digit @ '1'..='9') => {
            let number = digit.to_digit(10).and_then(|number| u8::try_from(number).ok());
            number.map(Input::Number)
        }
        KeyCode::Char('q' | 'Q') | KeyCode::Esc => Some(Input::Quit),
        KeyCode::Char('c' | 'C') => Some(Input::Copy),
        _ => None,
    }
}

const fn typing_input(code: KeyCode) -> Option<Input> {
    match code {
        KeyCode::Char(typed) => Some(Input::Char(typed)),
        KeyCode::Backspace => Some(Input::Backspace),
        KeyCode::Esc => Some(Input::Escape),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    use rstest::rstest;

    use super::{InputMode, key_to_input};
    use crate::command::client::wrapped::player::playback::Input;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn release(code: KeyCode) -> KeyEvent {
        KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Release)
    }

    #[rstest]
    #[case::space(press(KeyCode::Char(' ')), InputMode::Playback, Some(Input::Next))]
    #[case::enter(press(KeyCode::Enter), InputMode::Playback, Some(Input::Confirm))]
    #[case::right(press(KeyCode::Right), InputMode::Playback, Some(Input::Right))]
    #[case::left(press(KeyCode::Left), InputMode::Playback, Some(Input::Left))]
    #[case::one(press(KeyCode::Char('1')), InputMode::Playback, Some(Input::Number(1)))]
    #[case::nine(press(KeyCode::Char('9')), InputMode::Playback, Some(Input::Number(9)))]
    #[case::zero(press(KeyCode::Char('0')), InputMode::Playback, None)]
    #[case::q(press(KeyCode::Char('q')), InputMode::Playback, Some(Input::Quit))]
    #[case::esc(press(KeyCode::Esc), InputMode::Playback, Some(Input::Quit))]
    #[case::ctrl_c(ctrl('c'), InputMode::Playback, Some(Input::Interrupt))]
    #[case::ctrl_q(ctrl('q'), InputMode::Playback, None)]
    #[case::ctrl_h(ctrl('h'), InputMode::Playback, Some(Input::Back))]
    #[case::c(press(KeyCode::Char('c')), InputMode::Playback, Some(Input::Copy))]
    #[case::capital_c(
        KeyEvent::new(KeyCode::Char('C'), KeyModifiers::SHIFT),
        InputMode::Playback,
        Some(Input::Copy)
    )]
    #[case::capital_q(
        KeyEvent::new(KeyCode::Char('Q'), KeyModifiers::SHIFT),
        InputMode::Playback,
        Some(Input::Quit)
    )]
    #[case::other_letter(press(KeyCode::Char('x')), InputMode::Playback, None)]
    #[case::backspace(press(KeyCode::Backspace), InputMode::Playback, Some(Input::Back))]
    #[case::released(release(KeyCode::Char(' ')), InputMode::Playback, None)]
    #[case::typed_q(press(KeyCode::Char('q')), InputMode::Typing, Some(Input::Char('q')))]
    #[case::typed_space(press(KeyCode::Char(' ')), InputMode::Typing, Some(Input::Char(' ')))]
    #[case::typed_c(press(KeyCode::Char('c')), InputMode::Typing, Some(Input::Char('c')))]
    #[case::typed_digit(press(KeyCode::Char('1')), InputMode::Typing, Some(Input::Char('1')))]
    #[case::typed_capital(
        KeyEvent::new(KeyCode::Char('Q'), KeyModifiers::SHIFT),
        InputMode::Typing,
        Some(Input::Char('Q'))
    )]
    #[case::typing_backspace(press(KeyCode::Backspace), InputMode::Typing, Some(Input::Backspace))]
    #[case::typing_enter(press(KeyCode::Enter), InputMode::Typing, None)]
    #[case::typing_esc(press(KeyCode::Esc), InputMode::Typing, Some(Input::Escape))]
    #[case::typing_ctrl_c(ctrl('c'), InputMode::Typing, Some(Input::Interrupt))]
    #[case::typing_ctrl_w(ctrl('w'), InputMode::Typing, None)]
    #[case::typing_ctrl_h(ctrl('h'), InputMode::Typing, Some(Input::Backspace))]
    #[case::typing_left(press(KeyCode::Left), InputMode::Typing, None)]
    #[case::typing_released(release(KeyCode::Char('a')), InputMode::Typing, None)]
    fn key_to_input_cases(
        #[case] key: KeyEvent,
        #[case] mode: InputMode,
        #[case] expected: Option<Input>,
    ) {
        assert_eq!(key_to_input(key, mode), expected);
    }

    #[cfg(unix)]
    #[rstest]
    fn ctrl_z_suspends_in_every_mode(
        #[values(InputMode::Playback, InputMode::Typing)] mode: InputMode,
    ) {
        assert_eq!(key_to_input(ctrl('z'), mode), Some(Input::Suspend));
        let released = KeyEvent::new_with_kind(
            KeyCode::Char('z'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        );
        assert_eq!(key_to_input(released, mode), None);
    }

    #[cfg(not(unix))]
    #[rstest]
    fn ctrl_z_does_nothing_without_job_control(
        #[values(InputMode::Playback, InputMode::Typing)] mode: InputMode,
    ) {
        assert_eq!(key_to_input(ctrl('z'), mode), None);
    }
}
