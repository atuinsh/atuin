//! A time range that a user gave as two optional ends, such as a command's `--after` and
//! `--before` flags.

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

/// How the upper end of a [`TimeRange`] treats a named day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpperEnd {
    /// Include the named day by resolving the end to the next day's first moment.
    Through,
    /// Stop before the named day by resolving the end to the named day's first moment.
    Before,
}

impl From<UpperEnd> for RangeEnd {
    fn from(end: UpperEnd) -> Self {
        match end {
            UpperEnd::Through => Self::Through,
            UpperEnd::Before => Self::Before,
        }
    }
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

/// One end of a range as the user gave it.
#[derive(Debug, Clone, Copy)]
pub struct GivenEnd<'a> {
    /// The name of the argument that supplied this end. Errors include this name.
    pub name: &'static str,
    pub text: &'a str,
}

/// Describes why the ends of a range could not be read.
#[derive(Debug, thiserror::Error)]
pub enum TimeRangeError {
    #[error("{name} {text:?}: {source}")]
    Time {
        /// The name of the argument that gave the end.
        name: &'static str,
        text: String,
        #[source]
        source: ParseRangeEndError,
    },
    #[error("{from} is later than {to}")]
    Backwards {
        /// The name of the argument that gave the start.
        from: &'static str,
        /// The name of the argument that gave the end.
        to: &'static str,
    },
    #[error("{to} is earlier than {default_from}, where the range starts by default")]
    BeforeDefaultStart {
        /// The name of the argument that gave the end.
        to: &'static str,
        default_from: Timestamp,
    },
}

/// A time range, read from the two ends that a user gave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeRange {
    pub from: Timestamp,
    /// `None` when the range reaches to now.
    pub to: Option<Timestamp>,
}

impl TimeRange {
    /// Reads `from` and `to` with [`Dialect::parse_range_end`], using `to_end` for `to`.
    ///
    /// An absent `from` defaults to `default_from`, and an absent `to` reaches to now.
    ///
    /// # Errors
    ///
    /// Fails when either end cannot be parsed, or when the start of the range is later than `to`.
    pub fn parse(
        from: Option<GivenEnd<'_>>,
        to: Option<GivenEnd<'_>>,
        to_end: UpperEnd,
        default_from: Timestamp,
        now: &ZonedDateTime,
        dialect: Dialect,
    ) -> Result<Self, TimeRangeError> {
        let to_end = RangeEnd::from(to_end);
        let parse = |given: GivenEnd<'_>, end| {
            dialect.parse_range_end(given.text, now, end).map_err(|source| TimeRangeError::Time {
                name: given.name,
                text: given.text.to_owned(),
                source,
            })
        };
        let start = from.map(|from| parse(from, RangeEnd::Start)).transpose()?;
        let end = to.map(|to| parse(to, to_end)).transpose()?;
        let range = Self {
            from: start.unwrap_or(default_from),
            to: end,
        };
        if let (Some(to), Some(end)) = (to, end)
            && range.from > end
        {
            return Err(match from {
                Some(from) => TimeRangeError::Backwards {
                    from: from.name,
                    to: to.name,
                },
                None => TimeRangeError::BeforeDefaultStart {
                    to: to.name,
                    default_from,
                },
            });
        }
        Ok(range)
    }

    /// The start of the range, in milliseconds since the Unix epoch, clamped to `0` before the
    /// epoch.
    #[must_use]
    pub fn start_ms(&self) -> i64 {
        self.from.as_millisecond().max(0)
    }

    /// The end of the range, in milliseconds since the Unix epoch, clamped to `0` before the
    /// epoch.
    ///
    /// Returns `None` when the range reaches to now.
    #[must_use]
    pub fn to_ms(&self) -> Option<i64> {
        self.to.map(|to| to.as_millisecond().max(0))
    }
}

#[cfg(test)]
mod tests {
    use eyre::Result;
    use jiff::SignedDuration;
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

    /// A named day as the end reaches to the day's end or stops at its start, according to
    /// `to_end`. A start that is later than now or later than the end is refused.
    ///
    /// The range starts 24 hours ago by default.
    #[rstest]
    #[case::a_day_through_its_end(
        Some("yesterday"),
        Some("yesterday"),
        UpperEnd::Through,
        Ok(("2026-11-13T00:00:00Z", Some("2026-11-14T00:00:00Z")))
    )]
    #[case::a_day_before_its_start(
        None,
        Some("today"),
        UpperEnd::Before,
        Ok(("2026-11-13T12:00:00Z", Some("2026-11-14T00:00:00Z")))
    )]
    #[case::open_ended(Some("2h"), None, UpperEnd::Through, Ok(("2026-11-14T10:00:00Z", None)))]
    #[case::a_later_start(
        Some("tomorrow"),
        None,
        UpperEnd::Through,
        Err("from \"tomorrow\": the start of the range is later than now")
    )]
    #[case::an_unknown_time(
        None,
        Some("soon"),
        UpperEnd::Through,
        Err("to \"soon\": give an RFC 3339 time")
    )]
    #[case::backwards(Some("1h"), Some("2h"), UpperEnd::Before, Err("from is later than to"))]
    #[case::an_end_before_the_default_start(
        None,
        Some("3 days ago"),
        UpperEnd::Through,
        Err("to is earlier than 2026-11-13T12:00:00Z, where the range starts by default")
    )]
    fn ranges_parse(
        #[case] from: Option<&'static str>,
        #[case] to: Option<&'static str>,
        #[case] to_end: UpperEnd,
        #[case] expected: Result<(&str, Option<&str>), &str>,
    ) {
        let range = TimeRange::parse(
            from.map(|text| GivenEnd { name: "from", text }),
            to.map(|text| GivenEnd { name: "to", text }),
            to_end,
            noon().timestamp() - SignedDuration::from_hours(24),
            &noon(),
            Dialect::Uk,
        );
        match (range, expected) {
            (Ok(range), Ok((from, to))) => assert_eq!(range, TimeRange {
                from: from.parse().unwrap(),
                to: to.map(|to| to.parse().unwrap()),
            }),
            (Err(err), Err(start)) => assert!(err.to_string().starts_with(start), "{err}"),
            (Ok(range), Err(_)) => panic!("{range:?}"),
            (Err(err), Ok(_)) => panic!("{err}"),
        }
    }

    #[rstest]
    #[case::pre_epoch("1969-01-01T00:00:00Z", 0)]
    #[case::epoch("1970-01-01T00:00:00Z", 0)]
    #[case::post_epoch("2026-11-14T12:00:00Z", 1_794_657_600_000)]
    fn start_ms_clamps_pre_epoch_to_zero(#[case] from: &str, #[case] expected: i64) {
        let range = TimeRange {
            from: from.parse().unwrap(),
            to: None,
        };
        assert_eq!(range.start_ms(), expected);
    }

    #[rstest]
    fn start_ms_clamps_long_ago_duration_to_zero() {
        let range = TimeRange::parse(
            Some(GivenEnd {
                name: "from",
                text: "100y",
            }),
            None,
            UpperEnd::Through,
            Timestamp::UNIX_EPOCH,
            &noon(),
            Dialect::Uk,
        )
        .unwrap();
        assert_eq!(range.start_ms(), 0);
    }

    #[rstest]
    #[case::to_now(None, None)]
    #[case::pre_epoch(Some(-1_000), Some(0))]
    #[case::epoch(Some(0), Some(0))]
    #[case::to_a_time(Some(1_700_000_000_000), Some(1_700_000_000_000))]
    fn to_ms_distinguishes_now_from_epoch(#[case] to: Option<i64>, #[case] expected: Option<i64>) {
        let range = TimeRange {
            from: Timestamp::UNIX_EPOCH,
            to: to.map(|ms| Timestamp::from_millisecond(ms).unwrap()),
        };
        assert_eq!(range.to_ms(), expected);
    }
}
