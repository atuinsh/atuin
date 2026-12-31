//! A percentage, or an absolute value.

use std::str::FromStr;

use serde_with::{DeserializeFromStr, SerializeDisplay};

use super::{Percent, PercentParseError};

/// A share of something such as `80%`, or an absolute value such as `100`.
#[derive(
    Clone, Copy, Debug, PartialEq, DeserializeFromStr, SerializeDisplay, derive_more::Display,
)]
pub enum PercentOr<T> {
    #[display("{_0}")]
    Percent(Percent),
    #[display("{_0}")]
    Value(T),
}

impl<T> PercentOr<T> {
    /// Round a percentage up to a whole one, for programs that don't take fractions.
    #[must_use]
    pub fn ceil_percent(self) -> Self {
        match self {
            Self::Percent(percent) => Self::Percent(percent.ceil()),
            Self::Value(_) => self,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PercentOrParseError<E> {
    #[error("invalid percentage: {0}")]
    Percent(#[source] PercentParseError),
    #[error("expected a percentage like `80%` or an absolute value: {0}")]
    Value(E),
}

impl<T: FromStr> FromStr for PercentOr<T> {
    type Err = PercentOrParseError<T::Err>;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        if s.ends_with('%') {
            return s.parse().map(Self::Percent).map_err(PercentOrParseError::Percent);
        }
        s.parse().map(Self::Value).map_err(PercentOrParseError::Value)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::percent("80%", PercentOr::Percent(Percent::new(80.0)))]
    #[case::fraction("12.5%", PercentOr::Percent(Percent::new(12.5)))]
    #[case::value("100", PercentOr::Value(100))]
    fn either_kind_round_trips(#[case] text: &str, #[case] expected: PercentOr<u16>) {
        assert_eq!(text.parse(), Ok(expected));
        assert_eq!(expected.to_string(), text);
        assert_eq!(serde_json::to_value(expected).unwrap(), text);
        assert_eq!(serde_json::from_value::<PercentOr<u16>>(text.into()).unwrap(), expected);
    }

    #[rstest]
    #[case::percent("ten%", "invalid percentage: `ten` is not a number")]
    #[case::value(
        "ten",
        "expected a percentage like `80%` or an absolute value: invalid digit found in string"
    )]
    fn an_error_names_the_kind_that_was_meant(#[case] text: &str, #[case] expected: &str) {
        assert_eq!(text.parse::<PercentOr<u16>>().unwrap_err().to_string(), expected);
    }

    #[rstest]
    #[case::whole("80%", "80%")]
    #[case::fraction("12.5%", "13%")]
    #[case::value("100", "100")]
    fn only_a_fraction_of_a_percent_is_rounded(#[case] text: &str, #[case] expected: &str) {
        assert_eq!(text.parse::<PercentOr<u16>>().unwrap().ceil_percent().to_string(), expected);
    }
}
