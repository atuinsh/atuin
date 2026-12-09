//! How the film words numbers: counts with their nouns, factors, shares, averages per day and
//! lengths of time.

use std::fmt::{self, Display};
use std::time::Duration;

use atuin_common::num::Grouped;

/// The most hours that a length of [`Talking`] reads in. A longer time reads in days as well.
const HOURS_MAX: u64 = 72;

/// A whole number of a unit, such as "1 day" or "1,234 days".
pub struct Count {
    number: u64,
    unit: &'static str,
}

impl Count {
    pub const fn new(number: u64, unit: &'static str) -> Self {
        Self { number, unit }
    }
}

impl Display for Count {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", Grouped(self.number), Noun::new(self.number, self.unit))
    }
}

/// The noun for a number of things: the noun alone for one thing, and with an `s` for any other
/// number.
pub struct Noun {
    number: u64,
    singular: &'static str,
}

impl Noun {
    pub const fn new(number: u64, singular: &'static str) -> Self {
        Self { number, singular }
    }
}

impl Display for Noun {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.singular)?;
        if self.number != 1 {
            f.write_str("s")?;
        }
        Ok(())
    }
}

/// How many times one count is another, such as the `5.2` of "5.2x", as a whole number from 10
/// up and with one decimal place below 10.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Factor(f64);

impl Factor {
    pub const fn new(value: f64) -> Self {
        Self(value)
    }

    /// Whether the factor shows as `1.0` or less.
    pub fn reads_as_one(self) -> bool {
        tenths(self.0) <= 10
    }
}

impl Display for Factor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_figure(self.0, f)
    }
}

/// One count's share of a total, rounded down to a tenth of a percent, such as "99.9%".
///
/// A share of less than the whole total never reads as `100.0%`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Share {
    thousandths: u64,
}

impl Share {
    /// The share of `part` in `whole`, which is all of `whole` if `whole` is zero.
    pub fn of(part: u64, whole: u64) -> Self {
        let thousandths =
            (u128::from(part) * 1_000).checked_div(u128::from(whole)).unwrap_or(1_000);
        Self {
            thousandths: u64::try_from(thousandths).unwrap_or(u64::MAX),
        }
    }
}

impl Display for Share {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}%", Grouped(self.thousandths / 10), self.thousandths % 10)
    }
}

/// An average per day, as a whole number from 10 up and with one decimal place below 10.
pub struct PerDay(f64);

impl PerDay {
    /// The average `value`, or `None` if the average would read as `0.0`.
    pub fn of(value: f64) -> Option<Self> {
        (tenths(value) > 0).then_some(Self(value))
    }
}

impl Display for PerDay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_figure(self.0, f)
    }
}

/// A length of time spent talking, to the minute.
///
/// The time reads in hours and minutes up to [`HOURS_MAX`] hours, and in days, hours and minutes
/// beyond that. A unit that counts zero is left out.
pub struct Talking(Duration);

impl Talking {
    pub const fn new(time: Duration) -> Self {
        Self(time)
    }
}

impl Talking {
    /// The time as days, hours and minutes in short units, such as "17d 4h 47m", where a day is
    /// 24 hours. A unit that counts zero is left out, and a time below a minute reads "<1m".
    pub const fn short(&self) -> ShortTalking {
        ShortTalking(self.0)
    }
}

/// The short form of [`Talking`].
pub struct ShortTalking(Duration);

impl Display for ShortTalking {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const HOUR: u64 = 60;
        const DAY: u64 = 24 * HOUR;

        let minutes = self.0.as_secs() / 60;
        if minutes == 0 {
            return f.write_str("<1m");
        }
        let units = [(minutes / DAY, "d"), (minutes % DAY / HOUR, "h"), (minutes % HOUR, "m")];
        let mut shown = units.into_iter().filter(|&(number, _)| number > 0);
        if let Some((number, unit)) = shown.next() {
            write!(f, "{}{unit}", Grouped(number))?;
        }
        for (number, unit) in shown {
            write!(f, " {number}{unit}")?;
        }
        Ok(())
    }
}

impl Display for Talking {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const HOUR: u64 = 60;
        const DAY: u64 = 24 * HOUR;

        let minutes = self.0.as_secs() / 60;
        if minutes == 0 {
            return f.write_str("less than a minute");
        }
        let days = if minutes > HOURS_MAX * HOUR {
            minutes / DAY
        } else {
            0
        };
        let rest = minutes - days * DAY;
        let units = [
            Count::new(days, "day"),
            Count::new(rest / HOUR, "hour"),
            Count::new(rest % HOUR, "minute"),
        ];
        let shown = units.iter().filter(|unit| unit.number > 0);
        let last = shown.clone().count() - 1;
        for (index, unit) in shown.enumerate() {
            let separator = match index {
                0 => "",
                _ if index == last => " and ",
                _ => ", ",
            };
            write!(f, "{separator}{unit}")?;
        }
        Ok(())
    }
}

/// Writes `value` as a whole number from 10 up and with one decimal place below 10.
fn write_figure(value: f64, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    let tenths = tenths(value);
    if tenths < 100 {
        write!(f, "{}.{}", tenths / 10, tenths % 10)
    } else {
        write!(f, "{}", Grouped(rounded(value)))
    }
}

/// `value` in tenths, rounded to the nearest tenth.
fn tenths(value: f64) -> u64 {
    rounded(value * 10.0)
}

/// `value` rounded to the nearest whole number.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the values are ratios of counts, which are finite, positive and far below 2^64"
)]
fn rounded(value: f64) -> u64 {
    value.round() as u64
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::none(0, "time", "0 times")]
    #[case::one(1, "time", "1 time")]
    #[case::thousands(1_234, "day", "1,234 days")]
    fn count_text_cases(#[case] number: u64, #[case] unit: &'static str, #[case] expected: &str) {
        assert_eq!(Count::new(number, unit).to_string(), expected);
    }

    #[rstest]
    #[case::none(0, "threads")]
    #[case::one(1, "thread")]
    #[case::two(2, "threads")]
    fn noun_text_cases(#[case] number: u64, #[case] expected: &str) {
        assert_eq!(Noun::new(number, "thread").to_string(), expected);
    }

    #[rstest]
    #[case::whole(3.0, "3.0")]
    #[case::rounds_down_to_one(1.04, "1.0")]
    #[case::rounds_to_a_tenth(5.222, "5.2")]
    #[case::just_under_ten(9.94, "9.9")]
    #[case::rounds_up_to_ten(9.96, "10")]
    #[case::ten(10.0, "10")]
    #[case::rounds_to_a_whole(20.95, "21")]
    #[case::thousands(1_234.56, "1,235")]
    fn factor_text_cases(#[case] factor: f64, #[case] expected: &str) {
        assert_eq!(Factor::new(factor).to_string(), expected);
    }

    #[rstest]
    #[case::one(1.0, true)]
    #[case::rounds_down_to_one(1.04, true)]
    #[case::rounds_up_past_one(1.05, false)]
    #[case::two(2.0, false)]
    fn factor_reads_as_one_cases(#[case] factor: f64, #[case] expected: bool) {
        assert_eq!(Factor::new(factor).reads_as_one(), expected);
    }

    #[rstest]
    #[case::most(999, 1_000, "99.9%")]
    #[case::rounds_down_below_all(999_999, 1_000_000, "99.9%")]
    #[case::most_of_a_few(30, 33, "90.9%")]
    #[case::half(5, 10, "50.0%")]
    #[case::all(7, 7, "100.0%")]
    #[case::of_nothing(0, 0, "100.0%")]
    fn share_text_cases(#[case] part: u64, #[case] whole: u64, #[case] expected: &str) {
        assert_eq!(Share::of(part, whole).to_string(), expected);
    }

    proptest! {
        /// Less than the whole total never reads as all of it.
        #[rstest]
        fn share_of_less_than_all_is_below_all(part in 0..u64::MAX / 2, rest in 1..u64::MAX / 2) {
            prop_assert_ne!(Share::of(part, part + rest).to_string(), "100.0%");
        }
    }

    #[rstest]
    #[case::none(0.0, None)]
    #[case::rounds_down_to_none(0.049, None)]
    #[case::rounds_up_to_a_tenth(0.05, Some("0.1"))]
    #[case::under_ten(5.278, Some("5.3"))]
    #[case::rounds_up_to_ten(9.96, Some("10"))]
    #[case::ten(10.0, Some("10"))]
    #[case::rounds_to_a_whole(27.56, Some("28"))]
    #[case::thousands(1_234.4, Some("1,234"))]
    fn per_day_text_cases(#[case] per_day: f64, #[case] expected: Option<&str>) {
        assert_eq!(PerDay::of(per_day).map(|average| average.to_string()).as_deref(), expected);
    }

    #[rstest]
    #[case::nothing(0, "less than a minute")]
    #[case::seconds(59, "less than a minute")]
    #[case::a_minute(60, "1 minute")]
    #[case::minutes_drop_seconds(41 * 60 + 59, "41 minutes")]
    #[case::an_hour(60 * 60, "1 hour")]
    #[case::an_hour_and_a_minute(61 * 60, "1 hour and 1 minute")]
    #[case::hours_and_minutes((41 * 60 + 12) * 60, "41 hours and 12 minutes")]
    #[case::at_the_limit(72 * 60 * 60, "72 hours")]
    #[case::seconds_past_the_limit(72 * 60 * 60 + 59, "72 hours")]
    #[case::a_minute_past_the_limit((72 * 60 + 1) * 60, "3 days and 1 minute")]
    #[case::days_hours_and_minutes(((4 * 24 + 6) * 60 + 41) * 60, "4 days, 6 hours and 41 minutes")]
    #[case::one_of_each(((24 + 1) * 60 + 1) * 60 + 72 * 60 * 60, "4 days, 1 hour and 1 minute")]
    #[case::days_and_hours((4 * 24 + 6) * 60 * 60, "4 days and 6 hours")]
    #[case::days(4 * 24 * 60 * 60, "4 days")]
    #[case::thousands_of_days(
        ((1_234 * 24 + 23) * 60 + 59) * 60,
        "1,234 days, 23 hours and 59 minutes"
    )]
    fn talking_duration_format_cases(#[case] seconds: u64, #[case] expected: &str) {
        assert_eq!(Talking::new(Duration::from_secs(seconds)).to_string(), expected);
    }

    #[rstest]
    #[case::nothing(0, "<1m")]
    #[case::seconds(59, "<1m")]
    #[case::a_minute(60, "1m")]
    #[case::an_hour(60 * 60, "1h")]
    #[case::an_hour_and_a_minute(61 * 60, "1h 1m")]
    #[case::just_under_a_day(((23 * 60) + 59) * 60, "23h 59m")]
    #[case::a_day(24 * 60 * 60, "1d")]
    #[case::days_hours_and_minutes(((17 * 24 + 4) * 60 + 47) * 60, "17d 4h 47m")]
    #[case::days_and_minutes((17 * 24 * 60 + 47) * 60, "17d 47m")]
    #[case::thousands_of_days(((1_234 * 24 + 23) * 60 + 59) * 60, "1,234d 23h 59m")]
    fn short_talking_duration_format_cases(#[case] seconds: u64, #[case] expected: &str) {
        assert_eq!(Talking::new(Duration::from_secs(seconds)).short().to_string(), expected);
    }
}
