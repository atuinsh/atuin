//! The calendar year that a Wrapped covers.

use eyre::{Result, WrapErr as _, ensure};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};

/// A calendar year in the user's time zone.
#[derive(Debug, Clone)]
pub struct WrappedYear {
    pub year: i16,
    /// The first instant of the year.
    pub start: Timestamp,
    /// The last nanosecond of the year.
    pub end: Timestamp,
    /// The number of days of the year that have started so far, which is every day for a past year.
    pub days_counted: u16,
    pub tz: TimeZone,
}

impl WrappedYear {
    /// Resolve the year to cover.
    ///
    /// Without a requested year, December covers the current year and every other month covers
    /// the previous year.
    pub fn resolve(requested: Option<i32>, now: &ZonedDateTime) -> Result<Self> {
        let current = now.year();
        let year = match requested {
            Some(year) => i16::try_from(year).wrap_err("the year is out of range")?,
            None if now.month() == 12 => current,
            None => current - 1,
        };
        ensure!(year <= current, "{year} hasn't started yet");

        let tz = now.time_zone().clone();
        let start = Date::new(year, 1, 1)?.to_zoned_datetime(tz.clone())?;
        let end =
            Date::new(year, 12, 31)?.at(23, 59, 59, 999_999_999).to_zoned_datetime(tz.clone())?;
        let days_counted = if year == current {
            now.date().day_of_year()
        } else {
            end.date().day_of_year()
        };

        Ok(Self {
            year,
            start: start.timestamp(),
            end: end.timestamp(),
            days_counted: u16::try_from(days_counted)?,
            tz,
        })
    }

    /// Whether `at` falls within the year.
    #[must_use]
    #[cfg_attr(not(feature = "ai"), allow(dead_code, reason = "only the thread facts use it"))]
    pub fn contains(&self, at: Timestamp) -> bool {
        (self.start..=self.end).contains(&at)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn zoned(day: &str) -> ZonedDateTime {
        let tz = TimeZone::get("Europe/Berlin").unwrap();
        day.parse::<jiff::civil::Date>().unwrap().at(12, 0, 0, 0).to_zoned_datetime(tz).unwrap()
    }

    #[rstest]
    #[case(None, "2026-12-07", 2026, 341)]
    #[case(None, "2026-11-30", 2025, 365)]
    #[case(Some(2024), "2026-12-07", 2024, 366)]
    #[case(None, "2026-12-31", 2026, 365)]
    fn resolve_picks_year_and_days(
        #[case] requested: Option<i32>,
        #[case] now: &str,
        #[case] year: i16,
        #[case] days: u16,
    ) {
        let resolved = WrappedYear::resolve(requested, &zoned(now)).unwrap();
        assert_eq!(resolved.year, year);
        assert_eq!(resolved.days_counted, days);

        let start = resolved.start.to_zoned_datetime(resolved.tz.clone());
        assert_eq!((start.month(), start.day(), start.hour(), start.minute()), (1, 1, 0, 0));
        let end = resolved.end.to_zoned_datetime(resolved.tz.clone());
        assert_eq!((end.month(), end.day(), end.hour()), (12, 31, 23));
        assert_eq!(end.subsec_nanosecond(), 999_999_999);
        assert!(resolved.contains(resolved.start));
        assert!(resolved.contains(resolved.end));
        assert!(!resolved.contains(resolved.end + std::time::Duration::from_nanos(1)));
    }

    #[rstest]
    #[case::future(2027)]
    #[case::far_past(-20000)]
    #[case::beyond_jiff(-10000)]
    #[case::beyond_i16(100_000)]
    fn unrepresentable_year_is_an_error(#[case] year: i32) {
        assert!(WrappedYear::resolve(Some(year), &zoned("2026-12-07")).is_err());
    }
}
