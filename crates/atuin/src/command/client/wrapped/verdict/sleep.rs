//! The sleep schedule that the user's activity implies.

use std::ops::Range;

use jiff::civil::Time;

use crate::command::client::wrapped::facts::activity::Activity;

/// The fewest days with activity that support a verdict.
const MIN_DAYS: u32 = 10;
const SLOTS: usize = 96;
/// The fewest slots (3 hours) in a window that supports a verdict.
const MIN_WINDOW_SLOTS: usize = 12;
const ALL_HOURS_SLOTS: usize = 92;
const NEEDS_HELP_SLOTS: usize = 80;
/// The slots (midnight up to 04:00) in which a `NightOwl` window can start.
const NIGHT_OWL_STARTS: Range<usize> = 0..16;
/// The earliest slot (01:00) at which a `NightOwl` window that crosses midnight can end.
const NIGHT_OWL_ENDS_FROM: usize = 4;
/// The slots (04:00 up to 07:00) in which an `EarlyBird` window starts.
const EARLY_BIRD_STARTS: Range<usize> = 16..28;

/// A circular run of slots.
#[derive(Debug, Clone, Copy)]
struct Run {
    start: usize,
    len: usize,
}

impl Run {
    const fn end(self) -> usize {
        (self.start + self.len) % SLOTS
    }

    const fn crosses_midnight(self) -> bool {
        self.start + self.len > SLOTS
    }

    /// Whether the run starts between midnight and 04:00, or crosses midnight and ends at 01:00 or
    /// later.
    fn is_night(self) -> bool {
        NIGHT_OWL_STARTS.contains(&self.start)
            || (self.crosses_midnight() && self.end() >= NIGHT_OWL_ENDS_FROM)
    }

    fn window(self) -> Window {
        Window {
            start: slot_time(self.start),
            end: slot_time(self.end()),
        }
    }
}

fn slot_time(slot: usize) -> Time {
    let minutes = slot * 15;
    let hour = i8::try_from(minutes / 60).unwrap_or_default();
    let minute = i8::try_from(minutes % 60).unwrap_or_default();
    Time::new(hour, minute, 0, 0).unwrap_or(Time::midnight())
}

/// The run of slots outside the longest circular run of quiet slots.
fn active_run(slots: &[u32; SLOTS], total: u64) -> Run {
    let is_quiet = |slot: usize| u64::from(slots[slot % SLOTS]) * SLOTS as u64 * 5 < total;
    let mut quiet = Run { start: 0, len: 0 };
    for start in (0..SLOTS).filter(|&slot| is_quiet(slot) && !is_quiet(slot + SLOTS - 1)) {
        let len = (0..SLOTS).take_while(|&offset| is_quiet(start + offset)).count();
        if len > quiet.len {
            quiet = Run { start, len };
        }
    }
    if quiet.len == 0 {
        Run {
            start: 0,
            len: SLOTS,
        }
    } else {
        Run {
            start: (quiet.start + quiet.len) % SLOTS,
            len: SLOTS - quiet.len,
        }
    }
}

/// The part of the day that holds the user's activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub start: Time,
    /// The time of the exclusive end slot.
    pub end: Time,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SleepSchedule {
    NightOwl(Window),
    EarlyBird(Window),
    ResponsibleAdult(Window),
    NeedsHelp(Window),
    AllHours,
}

impl SleepSchedule {
    /// The schedule that `activity` implies, or `None` when the user was active on too few days
    /// or in too short a window.
    ///
    /// A slot is quiet when it was active on fewer days than a fifth of the mean slot. The active
    /// window is everything except the longest circular run of quiet slots, and the earliest run
    /// wins ties.
    #[must_use]
    pub fn of(activity: &Activity) -> Option<Self> {
        if activity.active_days() < MIN_DAYS {
            return None;
        }
        let slots = activity.days_per_slot();
        let total = slots.iter().map(|&days| u64::from(days)).sum();
        let run = active_run(&slots, total);
        if run.len < MIN_WINDOW_SLOTS {
            return None;
        }
        Some(if run.len >= ALL_HOURS_SLOTS {
            Self::AllHours
        } else if run.len >= NEEDS_HELP_SLOTS {
            Self::NeedsHelp(run.window())
        } else if run.is_night() {
            Self::NightOwl(run.window())
        } else if EARLY_BIRD_STARTS.contains(&run.start) {
            Self::EarlyBird(run.window())
        } else {
            Self::ResponsibleAdult(run.window())
        })
    }
}

#[cfg(test)]
mod tests {
    use jiff::ToSpan as _;
    use jiff::civil::{date, time};
    use rstest::rstest;

    use super::*;

    /// One command in every slot from `from` up to `to`, on each of `days` days.
    ///
    /// The range wraps past midnight, and equal times cover the whole day.
    fn between(from: Time, to: Time, days: i64) -> Activity {
        let quarter = |at: Time| i64::from(at.hour()) * 4 + i64::from(at.minute()) / 15;
        let len = match (quarter(to) - quarter(from)).rem_euclid(96) {
            0 => 96,
            len => len,
        };
        let mut activity = Activity::default();
        for day in 0..days {
            let day = date(2026, 1, 1).checked_add(day.days()).unwrap();
            for offset in 0..len {
                let at = day.at(0, 0, 0, 0) + ((quarter(from) + offset) % 96 * 15).minutes();
                activity.record(&at.in_tz("UTC").unwrap());
            }
        }
        activity
    }

    /// One command in every slot from `from` up to `to` (in hours), on each of `days` days.
    fn hours(from: i8, to: i8, days: i64) -> Activity {
        between(at(from), at(to), days)
    }

    /// `commands` commands at `hour:minute` on the first day of [`between`].
    fn burst(hour: i8, minute: i8, commands: u32) -> Activity {
        let mut activity = Activity::default();
        for _ in 0..commands {
            activity.record(&date(2026, 1, 1).at(hour, minute, 0, 0).in_tz("UTC").unwrap());
        }
        activity
    }

    fn plus(mut activity: Activity, other: &Activity) -> Activity {
        activity.merge(other);
        activity
    }

    fn at(hour: i8) -> Time {
        time(hour, 0, 0, 0)
    }

    fn window(start: i8, end: i8) -> Window {
        Window {
            start: at(start),
            end: at(end),
        }
    }

    #[rstest]
    #[case::responsible_adult(
        hours(9, 23, 20),
        Some(SleepSchedule::ResponsibleAdult(window(9, 23)))
    )]
    #[case::night_owl(hours(22, 3, 20), Some(SleepSchedule::NightOwl(window(22, 3))))]
    #[case::early_bird(hours(5, 20, 20), Some(SleepSchedule::EarlyBird(window(5, 20))))]
    #[case::needs_help(hours(2, 23, 20), Some(SleepSchedule::NeedsHelp(window(2, 23))))]
    #[case::all_hours(hours(0, 0, 10), Some(SleepSchedule::AllHours))]
    #[case::too_few_days(hours(9, 17, 9), None)]
    #[case::enough_days(hours(9, 17, 10), Some(SleepSchedule::ResponsibleAdult(window(9, 17))))]
    #[case::many_commands_on_too_few_days(
        plus(hours(9, 17, 9), &burst(12, 0, 500)),
        None
    )]
    #[case::empty(Activity::default(), None)]
    #[case::ends_before_one(
        between(at(18), time(0, 45, 0, 0), 20),
        Some(SleepSchedule::ResponsibleAdult(Window { start: at(18), end: time(0, 45, 0, 0) }))
    )]
    #[case::ends_at_one(hours(18, 1, 20), Some(SleepSchedule::NightOwl(window(18, 1))))]
    #[case::ends_after_one(
        between(at(18), time(1, 15, 0, 0), 20),
        Some(SleepSchedule::NightOwl(Window { start: at(18), end: time(1, 15, 0, 0) }))
    )]
    #[case::ends_at_midnight(
        hours(18, 0, 20),
        Some(SleepSchedule::ResponsibleAdult(window(18, 0)))
    )]
    #[case::starts_at_midnight(hours(0, 6, 20), Some(SleepSchedule::NightOwl(window(0, 6))))]
    #[case::starts_after_midnight(hours(1, 5, 20), Some(SleepSchedule::NightOwl(window(1, 5))))]
    #[case::starts_before_four(hours(3, 18, 20), Some(SleepSchedule::NightOwl(window(3, 18))))]
    #[case::starts_at_four(hours(4, 18, 20), Some(SleepSchedule::EarlyBird(window(4, 18))))]
    #[case::starts_at_seven(hours(7, 22, 20), Some(SleepSchedule::ResponsibleAdult(window(7, 22))))]
    #[case::starts_before_seven(hours(6, 22, 20), Some(SleepSchedule::EarlyBird(window(6, 22))))]
    #[case::sporadic_night_commands_ignored(
        plus(hours(9, 23, 20), &burst(3, 0, 1)),
        Some(SleepSchedule::ResponsibleAdult(window(9, 23)))
    )]
    #[case::a_burst_counts_as_one_day(
        plus(hours(9, 18, 30), &burst(21, 15, 5000)),
        Some(SleepSchedule::ResponsibleAdult(window(9, 18)))
    )]
    #[case::longer_quiet_run_wins(
        plus(hours(9, 12, 20), &hours(14, 23, 20)),
        Some(SleepSchedule::ResponsibleAdult(window(9, 23)))
    )]
    #[case::tied_quiet_runs_pick_earliest(
        plus(hours(0, 6, 20), &hours(12, 18, 20)),
        Some(SleepSchedule::NightOwl(window(12, 6)))
    )]
    #[case::one_hour_of_the_night(hours(3, 4, 200), None)]
    #[case::one_slot(between(time(21, 15, 0, 0), time(21, 30, 0, 0), 200), None)]
    #[case::under_three_hours(between(at(14), time(16, 45, 0, 0), 30), None)]
    #[case::three_hours(hours(14, 17, 30), Some(SleepSchedule::ResponsibleAdult(window(14, 17))))]
    fn sleep_cases(#[case] activity: Activity, #[case] expected: Option<SleepSchedule>) {
        assert_eq!(SleepSchedule::of(&activity), expected);
    }
}
