use std::borrow::Cow;

/// Extension trait for anything that can behave like a string to make it easy to
/// escape control characters into a printable, `cat -v`-style representation.
///
/// Intended to help prevent control characters being printed and interpreted by
/// the terminal when printing history as well as to ensure the commands that
/// appear in the interactive search reflect the actual command run rather than
/// just the printable characters.
///
/// The representation is the POSIX caret/meta notation used by `cat -v`:
/// - C0 controls (`0x00..=0x1F`) and DEL (`0x7F`) become `^` followed by the
///   character xor'd with `0x40`, so NUL is `^@`, tab is `^I`, ESC is `^[`, and
///   DEL is `^?`.
/// - C1 controls (`0x80..=0x9F`) become `M-^` followed by their low 7 bits
///   xor'd with `0x40`, so U+009B (single-byte CSI) is `M-^[`.
///
/// Everything else — including spaces and printable multi-byte Unicode — is
/// left untouched.
pub trait EscapeNonPrintablePosixExt: AsRef<str> {
    fn escape_non_printable(&self) -> Cow<'_, str> {
        let s = self.as_ref();
        if !s.contains(|c: char| c.is_control()) {
            return Cow::Borrowed(s);
        }

        Cow::Owned(s.chars().flat_map(escape_char).collect())
    }

    /// Equivalent to [`Self::escape_non_printable`], except that line feeds and tabs stay, so
    /// that multi-line text keeps its layout.
    fn escape_non_printable_keeping_layout(&self) -> Cow<'_, str> {
        let kept = |c: char| matches!(c, '\n' | '\t');
        let s = self.as_ref();
        if !s.contains(|c: char| c.is_control() && !kept(c)) {
            return Cow::Borrowed(s);
        }

        Cow::Owned(
            s.chars()
                .flat_map(|c| {
                    let (prefix, payload) = if kept(c) {
                        ("", c)
                    } else {
                        escaped(c)
                    };
                    prefix.chars().chain(std::iter::once(payload))
                })
                .collect(),
        )
    }

    /// Equivalent to [`Self::escape_non_printable`], except that a line feed stays, so that
    /// multi-line text keeps its lines.
    fn escape_non_printable_lines(&self) -> Cow<'_, str> {
        let s = self.as_ref();
        if !s.contains(|c: char| c.is_control() && c != '\n') {
            return Cow::Borrowed(s);
        }

        let lines: Vec<_> = s.split('\n').map(|line| line.escape_non_printable()).collect();
        Cow::Owned(lines.join("\n"))
    }
}

impl<T: AsRef<str> + ?Sized> EscapeNonPrintablePosixExt for T {}

/// The characters that stand for `c`: a prefix, which is empty for a printable character, and
/// one payload character. Every character yields the same iterator type.
fn escape_char(c: char) -> std::iter::Chain<std::str::Chars<'static>, std::iter::Once<char>> {
    let (prefix, payload) = escaped(c);
    prefix.chars().chain(std::iter::once(payload))
}

/// The prefix and the payload character that stand for `c`.
fn escaped(c: char) -> (&'static str, char) {
    if c.is_ascii_control() {
        // C0 controls and DEL: `^@`..`^_` and `^?`.
        ("^", (c as u8 ^ 0x40) as char)
    } else if c.is_control() {
        // C1 controls (U+0080..=U+009F): `cat -v` meta+caret notation.
        ("M-^", ((c as u8 & 0x7f) ^ 0x40) as char)
    } else {
        // Printable (including spaces and multi-byte Unicode): unchanged.
        ("", c)
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use proptest::prelude::*;
    use rstest::rstest;

    use super::EscapeNonPrintablePosixExt;

    /// Table-driven examples of the exact `cat -v` mapping. Each case is its own
    /// test, so a failure names precisely which input broke.
    #[rstest]
    // Nothing to escape — returned unchanged (space is printable).
    #[case::plain_text_unchanged("plain text", "plain text")]
    #[case::two_words_unchanged("two words", "two words")]
    // Printable multi-byte Unicode is preserved; only the control char changes.
    #[case::multibyte_unicode_preserved_around_escaped_control("🐢\x1b[32m🦀", "🐢^[[32m🦀")]
    // C0 controls and DEL → caret notation (`^` + byte ^ 0x40).
    #[case::esc_0x1b("\x1b[31mfoo", "^[[31mfoo")] // ESC (0x1b)
    #[case::tab_0x09("foo\tbar", "foo^Ibar")] // TAB (0x09)
    #[case::nul_0x00("a\0b", "a^@b")] // NUL (0x00) — the core of issue #3589
    #[case::del_0x7f("a\x7fb", "a^?b")] // DEL (0x7f ^ 0x40 == '?')
    // C1 controls (U+0080..=U+009F) → `cat -v` meta+caret notation.
    #[case::c1_control_0x80("\u{80}", "M-^@")]
    #[case::single_char_csi_0x9b("a\u{9b}b", "aM-^[b")] // single-char CSI: 0x9b & 0x7f == 0x1b → ^[
    #[case::c1_control_0x9f("\u{9f}", "M-^_")]
    fn escapes_as_cat_v(#[case] input: &str, #[case] expected: &str) {
        assert_eq!(input.escape_non_printable(), expected);
    }

    #[rstest]
    fn escapes_all_c0_controls_as_caret() {
        // Exhaustively check every C0 control 0x00..=0x1f → '^' + (byte ^ 0x40).
        for byte in 0x00u8..=0x1f {
            let input = (byte as char).to_string();
            let expected = format!("^{}", (byte ^ 0x40) as char);
            assert_eq!(input.escape_non_printable(), expected, "byte {byte:#04x}");
        }
    }

    #[rstest]
    #[case::plain_text_unchanged("plain text", "plain text")]
    #[case::line_feeds_kept("one\ntwo\n", "one\ntwo\n")]
    #[case::esc_on_a_line("one\n\x1b]0;title\x07two", "one\n^[]0;title^Gtwo")]
    #[case::carriage_return("one\r\ntwo", "one^M\ntwo")]
    #[case::tab("a\tb", "a^Ib")]
    #[case::c1_control("a\u{9b}b", "aM-^[b")]
    fn escapes_all_but_line_feeds(#[case] input: &str, #[case] expected: &str) {
        assert_eq!(input.escape_non_printable_lines(), expected);
    }

    #[rstest]
    #[case::plain_text_unchanged("plain text", "plain text")]
    #[case::layout_kept("one\n\ttwo\n", "one\n\ttwo\n")]
    #[case::osc_52("a\x1b]52;c;aGk=\x07b", "a^[]52;c;aGk=^Gb")]
    #[case::carriage_return("one\r\ntwo", "one^M\ntwo")]
    #[case::c1_control("a\u{9b}b", "aM-^[b")]
    fn escapes_all_but_layout(#[case] input: &str, #[case] expected: &str) {
        assert_eq!(input.escape_non_printable_keeping_layout(), expected);
    }

    proptest! {
        /// The layout-keeping variant never outputs a control character other than a line feed
        /// or a tab, and keeps every line feed and tab.
        #[rstest]
        fn layout_escaping_keeps_only_line_feeds_and_tabs(s in r"(?s).*") {
            let escaped = s.escape_non_printable_keeping_layout();
            prop_assert!(!escaped.chars().any(|c| c.is_control() && c != '\n' && c != '\t'));
            prop_assert_eq!(escaped.matches(['\n', '\t']).count(), s.matches(['\n', '\t']).count());
        }

        /// The line-keeping variant never outputs a control character other than a line feed, and
        /// keeps every line feed.
        #[rstest]
        fn line_escaping_keeps_only_line_feeds(s in r"(?s).*") {
            let escaped = s.escape_non_printable_lines();
            prop_assert!(!escaped.chars().any(|c| c.is_control() && c != '\n'));
            prop_assert_eq!(escaped.matches('\n').count(), s.matches('\n').count());
        }

        /// The whole point of the function: for ANY input string, the escaped
        /// output never contains a control character.
        #[rstest]
        fn output_never_contains_control_chars(s in r"(?s).*") {
            let escaped = s.escape_non_printable();
            prop_assert!(!escaped.chars().any(char::is_control));
        }

        /// A string with no control characters is returned borrowed (zero-copy),
        /// and is therefore byte-for-byte unchanged.
        #[rstest]
        fn control_free_input_is_borrowed(s in r"[^\p{Cc}]*") {
            prop_assert!(matches!(s.escape_non_printable(), Cow::Borrowed(_)));
        }

        /// Escaping is idempotent: the output is already fully printable, so
        /// escaping it a second time changes nothing.
        #[rstest]
        fn escaping_is_idempotent(s in r"(?s).*") {
            let once = s.escape_non_printable().into_owned();
            let twice = once.escape_non_printable().into_owned();
            prop_assert_eq!(once, twice);
        }
    }
}
