//! Reading one end of a time range that a user gave, such as the `since` argument of the
//! `atuin_threads_list` MCP tool.

use jiff::{Timestamp, ZonedDateTime};

use super::{Dialect, ParseDateError};

/// Which end of a time range [`Dialect::parse_range_end`] is reading.
///
/// This choice also sets which moment of a named day the end resolves to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeEnd {
    /// The inclusive start of the range: a named day resolves to its first moment.
    Start,
    /// The inclusive end of the range: a named day resolves to the next day's first moment.
    Through,
    /// The exclusive end of the range: a named day resolves to its first moment.
    Before,
}

/// Errors returned by [`Dialect::parse_range_end`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ParseRangeEndError {
    #[error(
        "give an RFC 3339 time such as '2026-11-14T09:30:00+01:00', a duration to count back from \
         now such as '2h' or '1d 12h', or a date such as 'yesterday' or '3 days ago'"
    )]
    Unrecognized,
    #[error("the time is out of range")]
    OutOfRange,
    #[error("the start of the range is later than now")]
    Future,
}

impl Dialect {
    /// Read `text` as one end of a time range: an RFC 3339 time, how long ago the time was, or a
    /// date as [`Self::parse_date`] reads it. For example, `2h` and `1d 12h` say how long ago.
    ///
    /// A day without a clock time, such as `yesterday` or `2026-11-01`, stands for the whole day,
    /// and `end` chooses which boundary of the day to use. A start that is later than `now`
    /// returns [`ParseRangeEndError::Future`].
    pub fn parse_range_end(
        self,
        text: &str,
        now: &ZonedDateTime,
        end: RangeEnd,
    ) -> Result<Timestamp, ParseRangeEndError> {
        let text = text.trim();
        let at = if let Ok(at) = text.parse::<Timestamp>() {
            at
        } else if let Ok(ago) = humantime::parse_duration(text) {
            now.timestamp().checked_sub(ago).map_err(|_| ParseRangeEndError::OutOfRange)?
        } else {
            self.parse_day_or_date(text, now, end)?
        };
        if end == RangeEnd::Start && at > now.timestamp() {
            return Err(ParseRangeEndError::Future);
        }
        Ok(at)
    }

    /// Read `text` as a calendar day or as a date via [`Self::parse_date`], resolved for `end`.
    fn parse_day_or_date(
        self,
        text: &str,
        now: &ZonedDateTime,
        end: RangeEnd,
    ) -> Result<Timestamp, ParseRangeEndError> {
        if text.eq_ignore_ascii_case("today") {
            return day_boundary(now, end);
        }
        if text.eq_ignore_ascii_case("yesterday") {
            let day = now.yesterday().map_err(|_| ParseRangeEndError::OutOfRange)?;
            return day_boundary(&day, end);
        }
        if text.eq_ignore_ascii_case("tomorrow") {
            let day = now.tomorrow().map_err(|_| ParseRangeEndError::OutOfRange)?;
            return day_boundary(&day, end);
        }

        let at = self.parse_date(text, now).map_err(|err| match err {
            ParseDateError::Unrecognized(_) => ParseRangeEndError::Unrecognized,
            ParseDateError::OutOfRange => ParseRangeEndError::OutOfRange,
        })?;
        if !self.names_a_day(text, now, &at) {
            return Ok(at.timestamp());
        }
        day_boundary(&at, end)
    }

    /// Whether `text`, which [`Self::parse_date`] read as `at`, names a day without a clock time.
    ///
    /// The `interim` crate reads a day without a clock time, such as `2026-11-01` or `last
    /// monday`, at the day's first moment. Appending a clock time after a day sets the time that
    /// `interim` parses. When `text` already contains a clock time, `interim` either ignores the
    /// appended clock time or fails to parse the input.
    fn names_a_day(self, text: &str, now: &ZonedDateTime, at: &ZonedDateTime) -> bool {
        if at.start_of_day().ok().as_ref() != Some(at) {
            return false;
        }
        let mut timed = String::with_capacity(text.len() + " 01:00".len());
        timed.push_str(text);
        timed.push(' ');
        let day_len = timed.len();
        let mut at_clock = |clock: &str| {
            timed.truncate(day_len);
            timed.push_str(clock);
            self.parse_at(&timed, now.timestamp(), now.offset().seconds()).ok()
        };
        matches!((at_clock("01:00"), at_clock("02:00")), (Some(one), Some(two)) if one != two)
    }
}

/// The boundary timestamp of the calendar day of `day` for `end`.
fn day_boundary(day: &ZonedDateTime, end: RangeEnd) -> Result<Timestamp, ParseRangeEndError> {
    // `start_of_day` resolves a midnight that a DST change skips to the day's first moment.
    let bound = match end {
        RangeEnd::Start | RangeEnd::Before => day.start_of_day(),
        RangeEnd::Through => day.tomorrow().and_then(|next| next.start_of_day()),
    };
    bound.map(|bound| bound.timestamp()).map_err(|_| ParseRangeEndError::OutOfRange)
}

#[cfg(test)]
mod tests {
    use eyre::Result;
    use jiff::tz::TimeZone;
    use rstest::rstest;

    use super::*;

    fn noon() -> ZonedDateTime {
        "2026-11-14T12:00:00Z".parse::<Timestamp>().unwrap().to_zoned_datetime(TimeZone::UTC)
    }

    /// Reads `text` as the end `end` of a range at noon UTC on 2026-11-14, and returns the time in
    /// RFC 3339, or the error variant name.
    fn range_end(text: &str, end: RangeEnd) -> String {
        match Dialect::Uk.parse_range_end(text, &noon(), end) {
            Ok(at) => at.to_string(),
            Err(err) => format!("{err:?}"),
        }
    }

    #[rstest]
    #[case::ago("2h", "2026-11-14T10:00:00Z")]
    #[case::compound_ago("1d 12h", "2026-11-13T00:00:00Z")]
    #[case::padded(" 30m ", "2026-11-14T11:30:00Z")]
    #[case::rfc_3339("2026-11-14T09:30:00+01:00", "2026-11-14T08:30:00Z")]
    #[case::words_ago("3 days ago", "2026-11-11T12:00:00Z")]
    #[case::a_date("2026-11-01", "2026-11-01T00:00:00Z")]
    #[case::today("today", "2026-11-14T00:00:00Z")]
    #[case::today_padded(" Today ", "2026-11-14T00:00:00Z")]
    #[case::yesterday("Yesterday", "2026-11-13T00:00:00Z")]
    #[case::a_clock_time("yesterday 3pm", "2026-11-13T15:00:00Z")]
    #[case::a_weekday("last monday", "2026-11-09T00:00:00Z")]
    #[case::now("now", "2026-11-14T12:00:00Z")]
    #[case::tomorrow("tomorrow", "Future")]
    #[case::next_monday("monday", "Future")]
    #[case::a_later_time("2026-11-20T00:00:00Z", "Future")]
    #[case::nonsense("soon", "Unrecognized")]
    #[case::empty("", "Unrecognized")]
    fn range_starts(#[case] text: &str, #[case] expected: &str) {
        assert_eq!(range_end(text, RangeEnd::Start), expected);
    }

    /// As the inclusive end of a range, a named day ends where the next day starts, and a later
    /// time is accepted.
    #[rstest]
    #[case::yesterday("yesterday", "2026-11-14T00:00:00Z")]
    #[case::a_date("2026-11-01", "2026-11-02T00:00:00Z")]
    #[case::tomorrow("tomorrow", "2026-11-16T00:00:00Z")]
    #[case::a_weekday("last monday", "2026-11-10T00:00:00Z")]
    #[case::a_clock_time("yesterday 3pm", "2026-11-13T15:00:00Z")]
    #[case::midnight("2026-11-01 00:00", "2026-11-01T00:00:00Z")]
    #[case::ago("2h", "2026-11-14T10:00:00Z")]
    #[case::words_ago("3 days ago", "2026-11-11T12:00:00Z")]
    fn range_ends(#[case] text: &str, #[case] expected: &str) {
        assert_eq!(range_end(text, RangeEnd::Through), expected);
    }

    /// An exclusive end stops at the first moment of a named day.
    #[rstest]
    #[case::yesterday("yesterday", "2026-11-13T00:00:00Z")]
    #[case::a_date("2026-11-01", "2026-11-01T00:00:00Z")]
    #[case::tomorrow("tomorrow", "2026-11-15T00:00:00Z")]
    #[case::a_clock_time("yesterday 3pm", "2026-11-13T15:00:00Z")]
    fn range_ends_before(#[case] text: &str, #[case] expected: &str) {
        assert_eq!(range_end(text, RangeEnd::Before), expected);
    }

    /// A day starts at its own midnight, so a DST change does not shift the start by an hour or
    /// resolve `today`, `yesterday`, or `tomorrow` to the wrong calendar day.
    ///
    /// US Eastern springs forward from -5 to -4 on 2026-03-08 and falls back from -4 to -5 on
    /// 2026-11-01.
    #[rstest]
    #[case::today_on_fall_back(
        "2026-11-01T19:30:00-05:00[America/New_York]",
        "today",
        RangeEnd::Start,
        Ok("2026-11-01T00:00:00-04:00")
    )]
    #[case::yesterday_on_fall_back(
        "2026-11-01T19:30:00-05:00[America/New_York]",
        "yesterday",
        RangeEnd::Start,
        Ok("2026-10-31T00:00:00-04:00")
    )]
    #[case::end_of_today_on_fall_back(
        "2026-11-01T19:30:00-05:00[America/New_York]",
        "today",
        RangeEnd::Through,
        Ok("2026-11-02T00:00:00-05:00")
    )]
    #[case::yesterday_late_on_fall_back(
        "2026-11-01T23:30:00-05:00[America/New_York]",
        "yesterday",
        RangeEnd::Start,
        Ok("2026-10-31T00:00:00-04:00")
    )]
    #[case::yesterday_late_on_fall_back_through(
        "2026-11-01T23:30:00-05:00[America/New_York]",
        "yesterday",
        RangeEnd::Through,
        Ok("2026-11-01T00:00:00-04:00")
    )]
    #[case::yesterday_early_after_spring_forward(
        "2026-03-09T00:30:00-04:00[America/New_York]",
        "yesterday",
        RangeEnd::Start,
        Ok("2026-03-08T00:00:00-05:00")
    )]
    #[case::yesterday_early_after_spring_forward_through(
        "2026-03-09T00:30:00-04:00[America/New_York]",
        "yesterday",
        RangeEnd::Through,
        Ok("2026-03-09T00:00:00-04:00")
    )]
    #[case::tomorrow_early_on_fall_back_start(
        "2026-11-01T00:30:00-04:00[America/New_York]",
        "tomorrow",
        RangeEnd::Start,
        Err(ParseRangeEndError::Future)
    )]
    #[case::tomorrow_early_on_fall_back_before(
        "2026-11-01T00:30:00-04:00[America/New_York]",
        "tomorrow",
        RangeEnd::Before,
        Ok("2026-11-02T00:00:00-05:00")
    )]
    #[case::tomorrow_early_on_fall_back_through(
        "2026-11-01T00:30:00-04:00[America/New_York]",
        "tomorrow",
        RangeEnd::Through,
        Ok("2026-11-03T00:00:00-05:00")
    )]
    #[case::tomorrow_late_before_spring_forward_start(
        "2026-03-07T23:30:00-05:00[America/New_York]",
        "tomorrow",
        RangeEnd::Start,
        Err(ParseRangeEndError::Future)
    )]
    #[case::tomorrow_late_before_spring_forward_before(
        "2026-03-07T23:30:00-05:00[America/New_York]",
        "tomorrow",
        RangeEnd::Before,
        Ok("2026-03-08T00:00:00-05:00")
    )]
    #[case::tomorrow_late_before_spring_forward_through(
        "2026-03-07T23:30:00-05:00[America/New_York]",
        "tomorrow",
        RangeEnd::Through,
        Ok("2026-03-09T00:00:00-04:00")
    )]
    fn range_ends_across_dst(
        #[case] now: &str,
        #[case] text: &str,
        #[case] end: RangeEnd,
        #[case] expected: Result<&str, ParseRangeEndError>,
    ) -> Result<()> {
        let now: ZonedDateTime = now.parse()?;
        let actual = Dialect::Uk.parse_range_end(text, &now, end);
        match expected {
            Ok(ts) => assert_eq!(actual?, ts.parse::<Timestamp>()?),
            Err(err) => assert_eq!(actual, Err(err)),
        }
        Ok(())
    }
}
