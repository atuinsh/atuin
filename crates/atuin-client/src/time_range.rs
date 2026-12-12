//! Reading a time, or a time range, from the text that a user gave.
//!
//! For example, the ends of a range can come from a command's `--after` and `--before` flags.

use std::fmt;

use atuin_common::time::TimestampExt as _;
use jiff::tz::Offset;
use jiff::{Timestamp, ZonedDateTime};

use crate::settings::{Dialect, ParseDateError};

/// Errors returned by [`Dialect::parse_time`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ParseTimeError {
    #[error(
        "give an RFC 3339 time such as '2026-11-14T09:30:00+01:00', a duration to count back from \
         now such as '2h' or '1d 12h', or a date such as 'yesterday' or '3 days ago'"
    )]
    Unrecognized,
    #[error("the time is out of range")]
    OutOfRange,
}

impl Dialect {
    /// Read the time range that `given` describes, with each time in a form that
    /// [`Self::parse_time`] accepts.
    ///
    /// The range reaches to now if `given.end` is `None`.
    ///
    /// # Errors
    ///
    /// Fails when [`Self::parse_time`] fails for either time, when a user-given start is later
    /// than `now`, or when the range is empty because `given.end` is not later than the range's
    /// start.
    pub fn parse_range(
        self,
        given: GivenRange<'_>,
        now: &ZonedDateTime,
    ) -> Result<TimeRange, TimeRangeError> {
        let parse = |given_time: GivenTime<'_>| {
            self.parse_time(given_time.text, now).map_err(|source| TimeRangeError::Time {
                name: given_time.name,
                text: given_time.text.to_owned(),
                source,
            })
        };
        let from = match given.start {
            RangeStart::Given(start) => {
                let from = parse(start)?;
                if from > now.timestamp() {
                    return Err(TimeRangeError::FutureStart {
                        name: start.name,
                        text: start.text.to_owned(),
                    });
                }
                from
            }
            RangeStart::Default(start) => start,
        };
        let Some(end) = given.end else {
            return Ok(TimeRange { from, to: None });
        };
        let to = parse(end)?;
        if from >= to {
            return Err(match given.start {
                RangeStart::Given(start) => TimeRangeError::Empty {
                    start: start.name,
                    end: end.name,
                },
                RangeStart::Default(default_start) => TimeRangeError::EmptyFromDefaultStart {
                    end: end.name,
                    default_start,
                    offset: now.time_zone().to_offset(default_start),
                },
            });
        }
        Ok(TimeRange { from, to: Some(to) })
    }

    /// Read `text` as a timestamp: an RFC 3339 time, how long ago the time was, or a date as
    /// [`Self::parse_date`] reads it. For example, `2h` and `1d 12h` say how long ago.
    ///
    /// A day without a clock time stands for the day's first moment. For example, `yesterday` and
    /// `2026-11-01` resolve to the start of those days.
    ///
    /// # Errors
    ///
    /// Fails when `text` cannot be parsed or when the resulting time is out of range.
    pub fn parse_time(self, text: &str, now: &ZonedDateTime) -> Result<Timestamp, ParseTimeError> {
        let text = text.trim();
        if let Ok(at) = text.parse::<Timestamp>() {
            Ok(at)
        } else if let Ok(ago) = humantime::parse_duration(text) {
            now.timestamp().checked_sub(ago).map_err(|_| ParseTimeError::OutOfRange)
        } else {
            self.parse_day_or_date(text, now)
        }
    }

    /// Read `text` as a calendar day or as a date via [`Self::parse_date`].
    fn parse_day_or_date(
        self,
        text: &str,
        now: &ZonedDateTime,
    ) -> Result<Timestamp, ParseTimeError> {
        // When a DST change skips midnight, `start_of_day` resolves to the day's first moment.
        let day = if text.eq_ignore_ascii_case("today") {
            now.start_of_day()
        } else if text.eq_ignore_ascii_case("yesterday") {
            now.yesterday().and_then(|day| day.start_of_day())
        } else if text.eq_ignore_ascii_case("tomorrow") {
            now.tomorrow().and_then(|day| day.start_of_day())
        } else {
            let at = self.parse_date(text, now).map_err(|err| match err {
                ParseDateError::Unrecognized(_) => ParseTimeError::Unrecognized,
                ParseDateError::OutOfRange => ParseTimeError::OutOfRange,
            })?;
            return Ok(at.timestamp());
        };
        day.map(|day| day.timestamp()).map_err(|_| ParseTimeError::OutOfRange)
    }
}

/// A time as given by the user, paired with the name of the argument that supplied the time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GivenTime<'a> {
    /// The name of the argument that supplied this time. Errors will include this name.
    pub name: &'static str,
    /// The text that the user gave for this time.
    pub text: &'a str,
}

/// Where a time range starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeStart<'a> {
    /// The start that the user gave.
    Given(GivenTime<'a>),
    /// The start to use because the user didn't give one.
    Default(Timestamp),
}

/// Input describing a time range for [`Dialect::parse_range`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GivenRange<'a> {
    /// The inclusive start of the range. A named day as `start` starts at the day's first moment.
    pub start: RangeStart<'a>,
    /// The exclusive end of the range. A named day as `end` stops at the day's first moment.
    pub end: Option<GivenTime<'a>>,
}

/// Errors returned by [`Dialect::parse_range`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TimeRangeError {
    #[error("{name} {text:?}: {source}")]
    Time {
        /// The name of the argument that supplied the time.
        name: &'static str,
        /// The text that the user gave for the time.
        text: String,
        #[source]
        source: ParseTimeError,
    },
    #[error("{name} {text:?}: the start of the range is later than now")]
    FutureStart {
        /// The name of the argument that supplied the start.
        name: &'static str,
        /// The text that the user gave for the start.
        text: String,
    },
    #[error("{end} must be later than {start}")]
    Empty {
        /// The name of the argument that supplied the start.
        start: &'static str,
        /// The name of the argument that supplied the end.
        end: &'static str,
    },
    #[error(
        "{end} must be later than {}, where the range starts by default",
        format_default_start(*default_start, *offset)
    )]
    EmptyFromDefaultStart {
        /// The name of the argument that supplied the end.
        end: &'static str,
        /// The start of the range when the user left out the start.
        default_start: Timestamp,
        /// The UTC offset of the caller's time zone at `default_start`.
        offset: Offset,
    },
}

/// Format `at` to whole seconds in RFC 3339 at `offset`.
fn format_default_start(at: Timestamp, offset: Offset) -> impl fmt::Display {
    let (secs, _) = at.to_timespec();
    let whole = Timestamp::from_second(secs).unwrap_or(at);
    fmt::from_fn(move |f| {
        if offset == Offset::UTC {
            write!(f, "{whole}")
        } else {
            write!(f, "{}", whole.display_with_offset(offset))
        }
    })
}

/// A half-open time range `[from, to)`, or `[from, now]` when `to` is `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeRange {
    /// The inclusive start of the range.
    pub from: Timestamp,
    /// The exclusive end of the range, or `None` when the range reaches to now.
    pub to: Option<Timestamp>,
}

impl TimeRange {
    /// The start of the range, in milliseconds since the Unix epoch, clamped to `0` before the
    /// epoch.
    #[must_use]
    pub fn from_ms(&self) -> i64 {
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

    #[rstest]
    #[case::ago("2h", Ok("2026-11-14T10:00:00Z"))]
    #[case::compound_ago("1d 12h", Ok("2026-11-13T00:00:00Z"))]
    #[case::padded(" 30m ", Ok("2026-11-14T11:30:00Z"))]
    #[case::rfc_3339("2026-11-14T09:30:00+01:00", Ok("2026-11-14T08:30:00Z"))]
    #[case::words_ago("3 days ago", Ok("2026-11-11T12:00:00Z"))]
    #[case::a_date("2026-11-01", Ok("2026-11-01T00:00:00Z"))]
    #[case::midnight("2026-11-01 00:00", Ok("2026-11-01T00:00:00Z"))]
    #[case::today("today", Ok("2026-11-14T00:00:00Z"))]
    #[case::today_padded(" Today ", Ok("2026-11-14T00:00:00Z"))]
    #[case::yesterday("Yesterday", Ok("2026-11-13T00:00:00Z"))]
    #[case::a_clock_time("yesterday 3pm", Ok("2026-11-13T15:00:00Z"))]
    #[case::a_weekday("last monday", Ok("2026-11-09T00:00:00Z"))]
    #[case::now("now", Ok("2026-11-14T12:00:00Z"))]
    #[case::tomorrow("tomorrow", Ok("2026-11-15T00:00:00Z"))]
    #[case::next_monday("monday", Ok("2026-11-16T00:00:00Z"))]
    #[case::a_later_time("2026-11-20T00:00:00Z", Ok("2026-11-20T00:00:00Z"))]
    #[case::nonsense("soon", Err(ParseTimeError::Unrecognized))]
    #[case::empty("", Err(ParseTimeError::Unrecognized))]
    fn times_parse(#[case] text: &str, #[case] expected: Result<&str, ParseTimeError>) {
        let actual = Dialect::Uk.parse_time(text, &noon());
        assert_eq!(actual, expected.map(|ts| ts.parse::<Timestamp>().unwrap()));
    }

    /// A day starts at its own first moment, so a DST change does not shift the start by an hour
    /// or resolve `today`, `yesterday`, or `tomorrow` to the wrong calendar day.
    ///
    /// US Eastern springs forward from -5 to -4 on 2026-03-08 and falls back from -4 to -5 on
    /// 2026-11-01. Cuba skips midnight on 2026-03-08, jumping from 00:00 (-5) to 01:00 (-4).
    #[rstest]
    #[case::today_on_fall_back(
        "2026-11-01T19:30:00-05:00[America/New_York]",
        "today",
        "2026-11-01T00:00:00-04:00"
    )]
    #[case::yesterday_on_fall_back(
        "2026-11-01T19:30:00-05:00[America/New_York]",
        "yesterday",
        "2026-10-31T00:00:00-04:00"
    )]
    #[case::yesterday_late_on_fall_back(
        "2026-11-01T23:30:00-05:00[America/New_York]",
        "yesterday",
        "2026-10-31T00:00:00-04:00"
    )]
    #[case::yesterday_early_after_spring_forward(
        "2026-03-09T00:30:00-04:00[America/New_York]",
        "yesterday",
        "2026-03-08T00:00:00-05:00"
    )]
    #[case::tomorrow_early_on_fall_back(
        "2026-11-01T00:30:00-04:00[America/New_York]",
        "tomorrow",
        "2026-11-02T00:00:00-05:00"
    )]
    #[case::tomorrow_late_before_spring_forward(
        "2026-03-07T23:30:00-05:00[America/New_York]",
        "tomorrow",
        "2026-03-08T00:00:00-05:00"
    )]
    #[case::today_when_dst_skips_midnight(
        "2026-03-08T12:00:00-04:00[America/Havana]",
        "today",
        "2026-03-08T01:00:00-04:00"
    )]
    fn times_across_dst(
        #[case] now: &str,
        #[case] text: &str,
        #[case] expected: &str,
    ) -> Result<()> {
        let now: ZonedDateTime = now.parse()?;
        assert_eq!(Dialect::Uk.parse_time(text, &now)?, expected.parse::<Timestamp>()?);
        Ok(())
    }

    /// The range from `from` to `to`, both in RFC 3339.
    fn range(from: &str, to: Option<&str>) -> TimeRange {
        TimeRange {
            from: from.parse().unwrap(),
            to: to.map(|to| to.parse().unwrap()),
        }
    }

    /// The default start timestamp used by [`ranges_parse`]: 24 hours before [`noon`].
    fn default_start() -> Timestamp {
        noon().timestamp() - SignedDuration::from_hours(24)
    }

    /// A named day as `start` starts at the day's first moment, and a named day as `end` also
    /// stops at the day's first moment. A range that is empty or backwards is refused, as is a
    /// start later than now.
    ///
    /// The range starts 24 hours ago by default.
    #[rstest]
    #[case::a_day(
        Some("yesterday"),
        Some("today"),
        Ok(range("2026-11-13T00:00:00Z", Some("2026-11-14T00:00:00Z")))
    )]
    #[case::default_open_ended(None, None, Ok(range("2026-11-13T12:00:00Z", None)))]
    #[case::from_the_default_start(
        None,
        Some("today"),
        Ok(range("2026-11-13T12:00:00Z", Some("2026-11-14T00:00:00Z")))
    )]
    #[case::open_ended(Some("2h"), None, Ok(range("2026-11-14T10:00:00Z", None)))]
    #[case::starting_at_now(Some("now"), None, Ok(range("2026-11-14T12:00:00Z", None)))]
    #[case::future_end(
        Some("2h"),
        Some("tomorrow"),
        Ok(range("2026-11-14T10:00:00Z", Some("2026-11-15T00:00:00Z")))
    )]
    #[case::tomorrow_start(
        Some("tomorrow"),
        None,
        Err(TimeRangeError::FutureStart {
            name: "after",
            text: "tomorrow".to_owned(),
        })
    )]
    #[case::next_monday_start(
        Some("monday"),
        None,
        Err(TimeRangeError::FutureStart {
            name: "after",
            text: "monday".to_owned(),
        })
    )]
    #[case::a_later_time_start(
        Some("2026-11-20T00:00:00Z"),
        None,
        Err(TimeRangeError::FutureStart {
            name: "after",
            text: "2026-11-20T00:00:00Z".to_owned(),
        })
    )]
    #[case::an_unknown_time(
        None,
        Some("soon"),
        Err(TimeRangeError::Time {
            name: "before",
            text: "soon".to_owned(),
            source: ParseTimeError::Unrecognized,
        })
    )]
    #[case::backwards(
        Some("1h"),
        Some("2h"),
        Err(TimeRangeError::Empty {
            start: "after",
            end: "before",
        })
    )]
    #[case::empty(
        Some("yesterday"),
        Some("yesterday"),
        Err(TimeRangeError::Empty {
            start: "after",
            end: "before",
        })
    )]
    #[case::empty_from_the_default_start(
        None,
        Some("24h"),
        Err(TimeRangeError::EmptyFromDefaultStart {
            end: "before",
            default_start: default_start(),
            offset: Offset::UTC,
        })
    )]
    #[case::before_the_default_start(
        None,
        Some("3 days ago"),
        Err(TimeRangeError::EmptyFromDefaultStart {
            end: "before",
            default_start: default_start(),
            offset: Offset::UTC,
        })
    )]
    fn ranges_parse(
        #[case] start: Option<&str>,
        #[case] end: Option<&str>,
        #[case] expected: Result<TimeRange, TimeRangeError>,
    ) {
        let now = noon();
        let given = GivenRange {
            start: start.map_or(RangeStart::Default(default_start()), |text| {
                RangeStart::Given(GivenTime {
                    name: "after",
                    text,
                })
            }),
            end: end.map(|text| GivenTime {
                name: "before",
                text,
            }),
        };
        assert_eq!(Dialect::Uk.parse_range(given, &now), expected);
    }

    #[rstest]
    #[case::future_start(
        "2026-11-14T12:00:00Z[UTC]",
        Some("tomorrow"),
        None,
        "after \"tomorrow\": the start of the range is later than now"
    )]
    #[case::unrecognized(
        "2026-11-14T12:00:00Z[UTC]",
        None,
        Some("soon"),
        "before \"soon\": give an RFC 3339 time such as '2026-11-14T09:30:00+01:00', a duration \
         to count back from now such as '2h' or '1d 12h', or a date such as 'yesterday' or '3 \
         days ago'"
    )]
    #[case::empty(
        "2026-11-14T12:00:00Z[UTC]",
        Some("1h"),
        Some("2h"),
        "before must be later than after"
    )]
    #[case::default_start_utc(
        "2026-11-14T12:00:00.482917362Z[UTC]",
        None,
        Some("24h"),
        "before must be later than 2026-11-13T12:00:00Z, where the range starts by default"
    )]
    #[case::default_start_local_offset(
        "2026-11-14T08:00:00.482917362-05:00[America/New_York]",
        None,
        Some("24h"),
        "before must be later than 2026-11-13T08:00:00-05:00, where the range starts by default"
    )]
    #[case::default_start_across_dst(
        "2026-11-01T12:00:00-05:00[America/New_York]",
        None,
        Some("24h"),
        "before must be later than 2026-10-31T13:00:00-04:00, where the range starts by default"
    )]
    fn range_error_messages(
        #[case] now: &str,
        #[case] start: Option<&str>,
        #[case] end: Option<&str>,
        #[case] expected: &str,
    ) -> Result<()> {
        let now: ZonedDateTime = now.parse()?;
        let default = now.timestamp() - SignedDuration::from_hours(24);
        let given = GivenRange {
            start: start.map_or(RangeStart::Default(default), |text| {
                RangeStart::Given(GivenTime {
                    name: "after",
                    text,
                })
            }),
            end: end.map(|text| GivenTime {
                name: "before",
                text,
            }),
        };
        let err = Dialect::Uk.parse_range(given, &now).unwrap_err();
        assert_eq!(err.to_string(), expected);
        Ok(())
    }

    #[rstest]
    fn parse_range_error_propagates_to_eyre() {
        fn parse(start: &str, end: &str) -> Result<TimeRange> {
            let given = GivenRange {
                start: RangeStart::Given(GivenTime {
                    name: "--after",
                    text: start,
                }),
                end: Some(GivenTime {
                    name: "--before",
                    text: end,
                }),
            };
            Ok(Dialect::Uk.parse_range(given, &noon())?)
        }

        let err = parse("soon", "today").unwrap_err();
        assert!(err.to_string().starts_with("--after \"soon\":"), "{err}");
    }

    #[rstest]
    #[case::pre_epoch("1969-01-01T00:00:00Z", 0)]
    #[case::epoch("1970-01-01T00:00:00Z", 0)]
    #[case::post_epoch("2026-11-14T12:00:00Z", 1_794_657_600_000)]
    fn from_ms_clamps_pre_epoch_to_zero(#[case] from: &str, #[case] expected: i64) {
        let range = TimeRange {
            from: from.parse().unwrap(),
            to: None,
        };
        assert_eq!(range.from_ms(), expected);
    }

    #[rstest]
    fn from_ms_clamps_long_ago_duration_to_zero() {
        let given = GivenRange {
            start: RangeStart::Given(GivenTime {
                name: "after",
                text: "100y",
            }),
            end: None,
        };
        let range = Dialect::Uk.parse_range(given, &noon()).unwrap();
        assert_eq!(range.from_ms(), 0);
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
