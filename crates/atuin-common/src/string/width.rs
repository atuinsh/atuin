//! The display width of a value's text.

use std::fmt::{self, Display, Write};

use unicode_width::UnicodeWidthStr as _;

/// The columns that `value`'s text takes up on a terminal, measured without allocating.
///
/// The width is the sum of the widths of the pieces that the value writes.
pub fn display_width(value: impl Display) -> usize {
    let mut counter = WidthCounter(0);
    // The counter itself never fails, so an error can come only from the value's own `fmt`, and
    // the width of what the value wrote before the error is as good as any.
    let _ = write!(counter, "{value}");
    counter.0
}

/// Counts the columns of the text that is written to it.
struct WidthCounter(usize);

impl Write for WidthCounter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0 += s.width();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;
    use unicode_width::UnicodeWidthStr as _;

    use super::display_width;

    #[rstest]
    #[case::empty("", 0)]
    #[case::ascii("Tuesday, March 3 at 2:14pm", 26)]
    #[case::wide("日本語", 6)]
    #[case::emoji("🦀", 2)]
    #[case::combining("e\u{301}", 1)]
    fn display_width_cases(#[case] text: &str, #[case] expected: usize) {
        assert_eq!(display_width(text), expected);
    }

    /// A value that writes its text in several pieces is measured across all of them.
    #[rstest]
    fn display_width_counts_every_piece() {
        assert_eq!(display_width(format_args!("{}·{}", 1_234, "日本")), 9);
    }

    proptest! {
        #[test]
        fn display_width_is_the_width_of_the_text(text: String) {
            prop_assert_eq!(display_width(&text), text.width());
        }
    }
}
