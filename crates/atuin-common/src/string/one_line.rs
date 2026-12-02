//! A text written on one line.

use std::fmt;

use super::StrExt as _;

/// A text on one line: whitespace runs shrink to one space, and a text of more than `max_chars`
/// characters ends in `…`.
#[derive(Debug, Clone, Copy)]
pub struct OneLine<'a> {
    pub text: &'a str,
    pub max_chars: usize,
}

impl OneLine<'_> {
    /// Returns whether the text is longer than `max_chars` once its whitespace is joined, so
    /// that the display ends in `…`.
    #[must_use]
    pub fn is_cut(&self) -> bool {
        let mut chars = 0usize;
        for (index, word) in self.text.split_whitespace().enumerate() {
            chars =
                chars.saturating_add(usize::from(index > 0)).saturating_add(word.chars().count());
            if chars > self.max_chars {
                return true;
            }
        }
        false
    }
}

impl fmt::Display for OneLine<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut chars = 0usize;
        for (index, word) in self.text.split_whitespace().enumerate() {
            let added = usize::from(index > 0).saturating_add(word.chars().count());
            if chars.saturating_add(added) > self.max_chars {
                if index == 0 {
                    f.write_str(word.truncate_chars(self.max_chars.saturating_sub(1)))?;
                }
                return f.write_str("…");
            }
            if index > 0 {
                f.write_str(" ")?;
            }
            f.write_str(word)?;
            chars += added;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::joins_whitespace("a  b\n\tc", 10, "a b c")]
    #[case::fits("one two", 8, "one two")]
    #[case::cut_at_a_word("one two three", 8, "one two…")]
    #[case::counts_characters("ééé ééé", 4, "ééé…")]
    #[case::blank(" \n ", 5, "")]
    #[case::exactly_full("one two", 7, "one two")]
    #[case::one_over("one two", 6, "one…")]
    #[case::long_first_word("abcdefgh", 5, "abcd…")]
    #[case::long_first_word_multibyte("ééééé", 3, "éé…")]
    #[case::long_first_word_with_more("abcdefgh ijk", 5, "abcd…")]
    #[case::max_one("abc", 1, "…")]
    #[case::max_zero("abc", 0, "…")]
    #[case::blank_max_zero("  ", 0, "")]
    fn one_line(#[case] text: &str, #[case] max_chars: usize, #[case] expected: &str) {
        let line = OneLine { text, max_chars };
        assert_eq!(line.to_string(), expected);
        assert_eq!(line.is_cut(), expected.ends_with('…'));
    }

    proptest! {
        #[rstest]
        fn one_line_stays_single_line_and_within_budget(
            text in "[a-zA-Zé日 \t\n\r]{0,60}",
            max_chars in 0usize..32,
        ) {
            let line = OneLine { text: &text, max_chars };
            let rendered = line.to_string();
            let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");

            prop_assert!(!rendered.contains(['\n', '\r', '\t']));
            prop_assert!(!rendered.contains("  "));
            prop_assert_eq!(rendered.trim(), rendered.as_str());
            prop_assert!(rendered.chars().count() <= max_chars + 1);
            prop_assert_eq!(line.is_cut(), joined.chars().count() > max_chars);
            if line.is_cut() {
                prop_assert!(rendered.ends_with('…'));
                if max_chars >= 2 {
                    prop_assert!(rendered.chars().count() >= 2);
                }
            } else {
                prop_assert_eq!(rendered, joined);
            }
        }
    }
}
