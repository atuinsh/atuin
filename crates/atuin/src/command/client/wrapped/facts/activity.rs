//! When in the day the user was active.

use jiff::ZonedDateTime;

/// The number of 15-minute slots in a day.
const SLOTS: usize = 96;

/// The days of the year on which the user was active in each 15-minute slot of the local day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    /// The days of each slot, which live on the heap to keep the facts and the futures that carry
    /// them small.
    slots: Box<[Days; SLOTS]>,
}

impl Default for Activity {
    fn default() -> Self {
        Self {
            slots: Box::new([Days::NONE; SLOTS]),
        }
    }
}

impl Activity {
    /// Records activity at `at`, in the time zone of `at`.
    ///
    /// A slot counts each day once, however many times it records activity on that day. Times of
    /// different years count as the same day if they fall on the same day of the year.
    pub fn record(&mut self, at: &ZonedDateTime) {
        let slot = usize::try_from(at.hour() * 4 + at.minute() / 15).unwrap_or_default();
        self.slots[slot].insert(at.day_of_year());
    }

    /// Adds the days of `other` to this activity.
    pub fn merge(&mut self, other: &Self) {
        for (slot, added) in self.slots.iter_mut().zip(other.slots.iter()) {
            *slot = slot.union(*added);
        }
    }

    /// The number of days on which each slot was active.
    #[must_use]
    pub fn days_per_slot(&self) -> [u32; SLOTS] {
        self.slots.map(Days::len)
    }

    /// The number of days on which any slot was active.
    #[must_use]
    pub fn active_days(&self) -> u32 {
        self.slots.iter().fold(Days::NONE, |all, days| all.union(*days)).len()
    }
}

/// A set of days of the year, which are numbered from 1 to 366.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Days([u64; Self::WORDS]);

impl Days {
    const WORDS: usize = 366 / 64 + 1;
    const NONE: Self = Self([0; Self::WORDS]);

    fn insert(&mut self, day: i16) {
        let day = usize::try_from(day).unwrap_or_default();
        self.0[day / 64] |= 1 << (day % 64);
    }

    fn union(mut self, other: Self) -> Self {
        for (word, added) in self.0.iter_mut().zip(other.0) {
            *word |= added;
        }
        self
    }

    fn len(self) -> u32 {
        self.0.iter().map(|word| word.count_ones()).sum()
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use rstest::rstest;

    use super::*;

    fn zoned(timestamp: &str, tz: &str) -> ZonedDateTime {
        timestamp.parse::<Timestamp>().unwrap().in_tz(tz).unwrap()
    }

    /// The activity of commands that ran at `timestamps`, in UTC.
    fn activity_at(timestamps: &[&str]) -> Activity {
        let mut activity = Activity::default();
        for timestamp in timestamps {
            activity.record(&zoned(timestamp, "UTC"));
        }
        activity
    }

    #[rstest]
    fn activity_uses_local_slots() {
        let mut activity = Activity::default();
        activity.record(&zoned("2026-03-01T14:20:00Z", "America/New_York"));
        assert_eq!(activity.days_per_slot()[9 * 4 + 1], 1);
        assert_eq!(activity.active_days(), 1);
    }

    #[rstest]
    #[case::first_slot("2026-01-01T00:00:00Z", 0)]
    #[case::slot_boundary("2026-01-01T00:15:00Z", 1)]
    #[case::before_boundary("2026-01-01T00:14:59Z", 0)]
    #[case::last_slot("2026-01-01T23:59:59Z", 95)]
    #[case::last_day_of_a_leap_year("2024-12-31T23:59:59Z", 95)]
    fn record_picks_slot(#[case] at: &str, #[case] slot: usize) {
        let activity = activity_at(&[at]);
        assert_eq!(activity.days_per_slot()[slot], 1);
    }

    /// A slot counts the days on which it was active, however many commands ran in it on each
    /// day.
    #[rstest]
    #[case::one_command(&["2026-01-01T06:00:00Z"], 1, 1)]
    #[case::a_burst_on_one_day(
        &["2026-01-01T06:00:00Z", "2026-01-01T06:01:00Z", "2026-01-01T06:14:59Z"],
        1,
        1
    )]
    #[case::two_days(&["2026-01-01T06:00:00Z", "2026-01-02T06:10:00Z"], 2, 2)]
    #[case::two_slots_of_one_day(&["2026-01-01T06:00:00Z", "2026-01-01T07:00:00Z"], 1, 1)]
    fn slots_count_active_days(
        #[case] timestamps: &[&str],
        #[case] days_at_six: u32,
        #[case] active_days: u32,
    ) {
        let activity = activity_at(timestamps);
        assert_eq!(activity.days_per_slot()[24], days_at_six);
        assert_eq!(activity.active_days(), active_days);
    }

    /// A slot that was active on the same day in both activities counts that day once.
    #[rstest]
    fn merge_unites_the_days() {
        let mut left = activity_at(&["2026-01-01T06:00:00Z"]);
        let right =
            activity_at(&["2026-01-01T06:05:00Z", "2026-01-02T06:00:00Z", "2026-01-03T07:00:00Z"]);

        left.merge(&right);
        assert_eq!(left.days_per_slot()[24], 2);
        assert_eq!(left.days_per_slot()[28], 1);
        assert_eq!(left.active_days(), 3);
    }
}
