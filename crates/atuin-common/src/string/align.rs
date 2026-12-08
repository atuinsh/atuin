//! Extension trait for padding a string to a budget with an alignment.

use std::borrow::Cow;
use std::fmt::{self, Write as _};

use super::Measure;

/// Which side to pad toward when the string is shorter than the budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alignment {
    /// Content flush to the start, padding on the end (left-aligned).
    Start,
    /// Content centered, padding split across both sides.
    Center,
    /// Content flush to the end, padding on the start (right-aligned).
    End,
}

pub trait AlignExt: AsRef<str> {
    /// Pad `self` with spaces to fill `budget`, distributing the padding per `align`.
    ///
    /// Does not truncate.
    fn pad_to(&self, budget: Measure, align: Alignment) -> Cow<'_, str> {
        let s = self.as_ref();
        let pad = budget.amount().saturating_sub(budget.cost(s));
        if pad == 0 {
            return Cow::Borrowed(s);
        }
        Cow::Owned(align.pad(s, s.len(), pad))
    }
}

impl Alignment {
    /// A new string of `text` with `pad` spaces split across its two sides per this alignment.
    ///
    /// `len` is the byte length of `text`, which sizes the string.
    pub(super) fn pad(self, text: impl fmt::Display, len: usize, pad: usize) -> String {
        let (before, after) = match self {
            Self::Start => (0, pad),
            Self::End => (pad, 0),
            Self::Center => (pad / 2, pad - pad / 2),
        };
        let mut out = String::with_capacity(len + pad);
        let _ = write!(out, "{:before$}{text}{:after$}", "", "");
        out
    }
}

impl<T: AsRef<str>> AlignExt for T {}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{AlignExt, Alignment};
    use crate::string::Measure;

    #[rstest]
    #[case::start_pads_on_the_end("hi", Measure::Columns(5), Alignment::Start, "hi   ")]
    #[case::end_pads_on_the_start("hi", Measure::Columns(5), Alignment::End, "   hi")]
    #[case::center_splits_evenly("hi", Measure::Columns(6), Alignment::Center, "  hi  ")]
    #[case::center_odd_extra_on_right("hi", Measure::Columns(5), Alignment::Center, " hi  ")]
    #[case::exact_fit_unchanged("hello", Measure::Columns(5), Alignment::Start, "hello")]
    #[case::empty_pads("", Measure::Columns(3), Alignment::End, "   ")]
    #[case::wide_glyph_pads_by_display_columns("世", Measure::Columns(3), Alignment::Start, "世 ")]
    #[case::pads_by_bytes_under_byte_budget("世", Measure::Bytes(4), Alignment::Start, "世 ")]
    #[case::too_wide_is_never_truncated(
        "hello world",
        Measure::Columns(3),
        Alignment::Start,
        "hello world"
    )]
    fn pads_per_table(
        #[case] input: &str,
        #[case] budget: Measure,
        #[case] align: Alignment,
        #[case] expected: &str,
    ) {
        assert_eq!(input.pad_to(budget, align).as_ref(), expected);
    }

    #[rstest]
    #[case::borrowed_exact_fit("hello", Measure::Columns(5), Alignment::Start, true)]
    #[case::borrowed_too_wide("hello world", Measure::Columns(3), Alignment::Start, true)]
    #[case::owned_padding_needed("hi", Measure::Columns(5), Alignment::Start, false)]
    fn borrows_only_when_no_padding_needed(
        #[case] input: &str,
        #[case] budget: Measure,
        #[case] align: Alignment,
        #[case] expected_borrowed: bool,
    ) {
        let result = input.pad_to(budget, align);
        assert_eq!(matches!(result, std::borrow::Cow::Borrowed(_)), expected_borrowed);
    }
}
