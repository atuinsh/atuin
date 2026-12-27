//! Copying text with OSC 52, which asks the terminal to put the text on its machine's clipboard.
//!
//! Terminals that don't support OSC 52 ignore the request. tmux forwards the request only with
//! `set-clipboard on`.

use std::io::{self, IsTerminal as _, Write};

/// Ask the terminal to copy `text`.
///
/// The request goes to stdout, or to `/dev/tty` when stdout is captured. For example, a shell
/// widget's `$(atuin search)` captures stdout.
pub fn copy(text: &str) -> io::Result<()> {
    let stdout = io::stdout();
    if stdout.is_terminal() {
        copy_to(stdout.lock(), text)
    } else {
        copy_to(std::fs::File::options().write(true).open("/dev/tty")?, text)
    }
}

/// Write the OSC 52 request that copies `text` to `terminal`.
fn copy_to(mut terminal: impl Write, text: &str) -> io::Result<()> {
    let base64 = base64::display::Base64Display::new(
        text.as_bytes(),
        &base64::engine::general_purpose::STANDARD,
    );
    write!(terminal, "\x1b]52;c;{base64}\x07")?;
    terminal.flush()
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::plain("text", "dGV4dA==")]
    #[case::multi_line("first\nsecond\n", "Zmlyc3QKc2Vjb25kCg==")]
    #[case::non_ascii("ünïcödé ✓", "w7xuw69jw7Zkw6kg4pyT")]
    fn the_request_carries_the_text_in_base64(#[case] text: &str, #[case] base64: &str) {
        let mut terminal = Vec::new();
        copy_to(&mut terminal, text).unwrap();
        assert_eq!(terminal, format!("\x1b]52;c;{base64}\x07").into_bytes());
    }
}
