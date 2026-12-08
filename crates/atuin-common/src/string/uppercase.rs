//! Uppercase display of any value.

use std::fmt::{self, Display, Write};

/// Displays the value in uppercase.
///
/// The formatter's options, such as its width, don't apply to the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Uppercase<T>(pub T);

impl<T: Display> Display for Uppercase<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(UppercaseWriter(f), "{}", self.0)
    }
}

/// Writes text to a formatter in uppercase.
struct UppercaseWriter<'a, 'f>(&'a mut fmt::Formatter<'f>);

impl Write for UppercaseWriter<'_, '_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        s.chars().flat_map(char::to_uppercase).try_for_each(|c| self.0.write_char(c))
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;

    use super::Uppercase;

    #[rstest]
    #[case::words("Night Owl", "NIGHT OWL")]
    #[case::already_uppercase("AI", "AI")]
    #[case::one_letter_to_two("Straße", "STRASSE")]
    #[case::empty("", "")]
    fn uppercases_text(#[case] text: &str, #[case] expected: &str) {
        assert_eq!(Uppercase(text).to_string(), expected);
    }

    #[rstest]
    fn displays_any_value() {
        assert_eq!(Uppercase(42).to_string(), "42");
        assert_eq!(Uppercase(Uppercase("nested")).to_string(), "NESTED");
    }

    proptest! {
        #[rstest]
        fn matches_str_to_uppercase(text in any::<String>()) {
            prop_assert_eq!(Uppercase(&text).to_string(), text.to_uppercase());
        }
    }
}
