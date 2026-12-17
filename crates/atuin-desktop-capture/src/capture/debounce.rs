//! Decides when the active window's next snapshot is due.

use std::time::Duration;

use tokio::time::Instant;

use super::config::Timing;
use super::pacing::{Burst, Pacing};
use super::record::{Change, Trigger};

#[derive(Debug, Clone, Copy)]
struct Pending {
    burst: Burst,
    due: Instant,
    /// The strongest change among the changes of the burst.
    held: Held,
}

/// What the changes of a pending burst hold, from the weakest to the strongest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Held {
    /// Activations, rearrangements, polls, sweeps, and the retries after a slow read. Windows
    /// rearrange as they become active, so a rearrangement doesn't show that a window holds a
    /// new document.
    Nothing,
    /// A new document, such as a new title or a page that loaded, or the content that a window
    /// which read blank is about to show.
    Change,
    /// An edit, which the window can take with it when the window closes.
    Edit,
}

impl Held {
    const fn of(trigger: Trigger) -> Self {
        match trigger {
            Trigger::Edited => Self::Edit,
            Trigger::TitleChanged | Trigger::Loaded => Self::Change,
            Trigger::Activated
            | Trigger::Restructured
            | Trigger::Polled
            | Trigger::Swept
            | Trigger::Retried => Self::Nothing,
        }
    }
}

/// Decides when the next snapshot is due.
#[derive(Debug)]
pub struct Debounce {
    timing: Timing,
    pending: Option<Pending>,
    /// What the burst that [`take`](Self::take) last handed out held, so that
    /// [`defer`](Self::defer) keeps it.
    taken: Held,
    last_snapshot: Option<Instant>,
    /// The current shortest time between two content snapshots.
    interval: Duration,
    /// The current time after which a quiet window is read anyway.
    poll: Option<Duration>,
}

impl Debounce {
    pub const fn new(timing: Timing) -> Self {
        Self {
            timing,
            pending: None,
            taken: Held::Nothing,
            last_snapshot: None,
            interval: timing.min_interval,
            poll: timing.poll_interval,
        }
    }

    pub fn poke(&mut self, now: Instant, trigger: Trigger) {
        let burst = match self.pending {
            Some(p) if !rests(p.burst.trigger()) || rests(trigger) => p.burst.with_change(now),
            _ => Burst::new(now, trigger),
        };
        let held = self.pending.map_or(Held::Nothing, |p| p.held).max(Held::of(trigger));
        let mut due = burst.settled(&self.timing);
        if rests(burst.trigger())
            && let Some(last) = self.last_snapshot
            && let Some(earliest) = last.checked_add(self.interval)
        {
            due = due.max(earliest);
        }
        self.pending = Some(Pending { burst, due, held });
    }

    /// When the next snapshot is due: at the pending trigger, or else at the next poll.
    pub fn due(&self) -> Option<Instant> {
        self.pending.map(|p| p.due).or_else(|| self.last_snapshot?.checked_add(self.poll?))
    }

    pub fn take(&mut self, now: Instant) -> Option<Trigger> {
        self.taken = Held::Nothing;
        let trigger = match self.pending.take() {
            Some(pending) => {
                self.taken = pending.held;
                pending.burst.trigger()
            }
            None if self.last_snapshot?.checked_add(self.poll?).is_some_and(|due| now >= due) => {
                Trigger::Polled
            }
            None => return None,
        };
        self.last_snapshot = Some(now);
        Some(trigger)
    }

    /// Sets the rest before the next content snapshot from the cost of the last read.
    pub fn paced(&mut self, read_time: Duration) {
        self.interval = Pacing::active(&self.timing).rest_after(read_time);
    }

    /// Adapts the polling to the result of a snapshot that `trigger` led to. Only a poll or a
    /// change inside the window counts.
    ///
    /// Each unchanged snapshot doubles the wait before the next poll, and a changed snapshot
    /// resets it.
    pub fn observed(&mut self, trigger: Trigger, change: Change) {
        if !(is_content(trigger) || trigger == Trigger::Polled) {
            return;
        }
        self.poll = match change {
            Change::Changed => self.timing.poll_interval,
            Change::Unchanged => self
                .poll
                .map(|poll| poll.saturating_mul(2).min(self.timing.max_poll_interval.max(poll))),
        };
    }

    /// Resets the poll interval back to its initial configured value.
    pub const fn reset_poll(&mut self) {
        self.poll = self.timing.poll_interval;
    }

    /// Reschedules the snapshot that `take` just handed out, because the window of the snapshot
    /// was not ready to be read.
    pub fn defer(&mut self, now: Instant, trigger: Trigger) {
        self.last_snapshot = None;
        self.poke(now, trigger);
        if let Some(pending) = &mut self.pending {
            pending.held = pending.held.max(self.taken);
        }
    }

    /// Schedules another snapshot soon, because the last one found nothing to read.
    pub fn retry(&mut self, now: Instant) {
        self.last_snapshot = None;
        self.pending = Some(Pending {
            burst: Burst::new(now, Trigger::Restructured),
            due: now + self.timing.content_settle,
            held: Held::Change,
        });
    }

    /// The current shortest time between two content snapshots.
    #[cfg(test)]
    pub const fn interval(&self) -> Duration {
        self.interval
    }

    /// The longest that changes or loading can postpone a snapshot.
    pub const fn max_wait(&self) -> Duration {
        self.timing.max_wait
    }

    /// Whether an edit scheduled the waiting snapshot, whichever change of its burst came first.
    pub fn has_pending_edit(&self) -> bool {
        self.pending.is_some_and(|pending| pending.held == Held::Edit)
    }

    /// Whether a change inside the window scheduled the waiting snapshot, whichever change of its
    /// burst came first. An edit is a change too.
    pub fn has_pending_change(&self) -> bool {
        self.pending.is_some_and(|pending| pending.held >= Held::Change)
    }

    /// Forgets the pending snapshot and the snapshot history of the previous window.
    pub const fn reset(&mut self) {
        self.pending = None;
        self.taken = Held::Nothing;
        self.last_snapshot = None;
        self.interval = self.timing.min_interval;
        self.poll = self.timing.poll_interval;
    }
}

/// Whether the trigger reports a change inside a window that was already captured.
const fn is_content(trigger: Trigger) -> bool {
    matches!(trigger, Trigger::Edited | Trigger::Restructured)
}

/// Whether the snapshot waits for the window to rest after its last read.
const fn rests(trigger: Trigger) -> bool {
    is_content(trigger) || matches!(trigger, Trigger::Retried)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use tokio::time::Instant;

    use super::*;
    use crate::capture::tests::{MS, timing};

    #[rstest]
    #[case::activation_settles_quickly(&[(0, Trigger::Activated)], 400, Trigger::Activated)]
    #[case::content_settles_slowly(&[(0, Trigger::Edited)], 1500, Trigger::Edited)]
    #[case::a_rearrangement_settles_quickly(&[(0, Trigger::Restructured)], 400, Trigger::Restructured)]
    #[case::later_changes_postpone(&[(0, Trigger::Edited), (1000, Trigger::Edited)], 2500, Trigger::Edited)]
    #[case::first_trigger_wins(&[(0, Trigger::Activated), (100, Trigger::Edited)], 500, Trigger::Activated)]
    #[case::max_wait_bounds_postponement(
        &[(0, Trigger::Edited), (1400, Trigger::Edited), (2800, Trigger::Edited), (4200, Trigger::Edited)],
        5000,
        Trigger::Edited
    )]
    fn debounce_schedules_snapshots(
        timing: Timing,
        #[case] pokes: &[(u64, Trigger)],
        #[case] due_ms: u64,
        #[case] trigger: Trigger,
    ) {
        let start = Instant::now();
        let mut debounce = Debounce::new(timing);
        for &(at_ms, trigger) in pokes {
            debounce.poke(start + Duration::from_millis(at_ms), trigger);
        }
        let due = start + Duration::from_millis(due_ms);
        assert_eq!(debounce.due(), Some(due));
        assert_eq!(debounce.take(due), Some(trigger));
        assert_eq!(debounce.due(), None);
    }

    #[rstest]
    #[case::content_waits_for_the_interval(Trigger::Edited, 10_400)]
    #[case::navigation_is_immediate(Trigger::Loaded, 1400)]
    fn min_interval_applies_to_content_changes(
        timing: Timing,
        #[case] trigger: Trigger,
        #[case] due_ms: u32,
    ) {
        let start = Instant::now();
        let mut debounce = Debounce::new(timing);
        debounce.poke(start, Trigger::Activated);
        debounce.take(start + 400 * MS);

        debounce.poke(start + 1000 * MS, trigger);
        assert_eq!(debounce.due(), Some(start + due_ms * MS));
    }

    #[rstest]
    #[case::cheap_reads_keep_the_shortest_rest(20, 10_000)]
    #[case::costly_reads_rest_longer(1_000, 20_000)]
    #[case::the_rest_is_capped(5_000, 40_000)]
    fn the_rest_between_content_snapshots_follows_the_read_cost(
        timing: Timing,
        #[case] read_ms: u32,
        #[case] rest_ms: u32,
    ) {
        let mut debounce = Debounce::new(timing);
        debounce.paced(read_ms * MS);
        assert_eq!(debounce.interval(), rest_ms * MS);
    }

    #[rstest]
    fn a_quiet_window_is_polled_at_a_growing_interval(timing: Timing) {
        let start = Instant::now();
        let mut debounce = Debounce::new(Timing {
            poll_interval: Some(30_000 * MS),
            ..timing
        });
        // Nothing is polled before the first snapshot of a window.
        assert_eq!(debounce.due(), None);
        debounce.poke(start, Trigger::Activated);
        debounce.take(start + 400 * MS);

        assert_eq!(debounce.due(), Some(start + 30_400 * MS));
        assert_eq!(debounce.take(start + 20_000 * MS), None);
        assert_eq!(debounce.take(start + 30_400 * MS), Some(Trigger::Polled));
        debounce.observed(Trigger::Polled, Change::Unchanged);
        assert_eq!(debounce.due(), Some(start + 90_400 * MS));
        debounce.observed(Trigger::Polled, Change::Changed);
        assert_eq!(debounce.due(), Some(start + 60_400 * MS));
    }

    #[rstest]
    #[case::alone(&[Trigger::Edited], true)]
    #[case::after_a_rearrangement(&[Trigger::Restructured, Trigger::Edited], true)]
    #[case::before_a_rearrangement(&[Trigger::Edited, Trigger::Restructured], true)]
    #[case::before_a_title_change(&[Trigger::Edited, Trigger::TitleChanged], true)]
    #[case::before_a_navigation(&[Trigger::Edited, Trigger::Loaded], true)]
    #[case::none(&[Trigger::Restructured, Trigger::Loaded], false)]
    fn an_edit_anywhere_in_the_burst_schedules_the_snapshot(
        timing: Timing,
        #[case] pokes: &[Trigger],
        #[case] pending_edit: bool,
    ) {
        let start = Instant::now();
        let mut debounce = Debounce::new(timing);
        for (i, &trigger) in (0_u32..).zip(pokes) {
            debounce.poke(start + i * 100 * MS, trigger);
        }
        assert_eq!(debounce.has_pending_edit(), pending_edit);
        debounce.take(start + 10_000 * MS);
        assert!(!debounce.has_pending_edit());
    }

    #[rstest]
    #[case::an_activation(&[Trigger::Activated], false)]
    #[case::a_retry(&[Trigger::Retried], false)]
    #[case::a_new_title(&[Trigger::TitleChanged], true)]
    #[case::a_navigation(&[Trigger::Loaded], true)]
    #[case::a_rearrangement(&[Trigger::Activated, Trigger::Restructured], false)]
    #[case::a_new_title_after_an_activation(&[Trigger::Activated, Trigger::TitleChanged], true)]
    #[case::an_edit(&[Trigger::Edited], true)]
    fn a_change_anywhere_in_the_burst_schedules_the_snapshot(
        timing: Timing,
        #[case] pokes: &[Trigger],
        #[case] pending_change: bool,
    ) {
        let start = Instant::now();
        let mut debounce = Debounce::new(timing);
        for (i, &trigger) in (0_u32..).zip(pokes) {
            debounce.poke(start + i * 100 * MS, trigger);
        }
        assert_eq!(debounce.has_pending_change(), pending_change);
        debounce.take(start + 10_000 * MS);
        assert!(!debounce.has_pending_change());
    }

    /// A snapshot that waits for its window keeps what its burst held, also when the burst
    /// started with an activation.
    #[rstest]
    fn a_deferred_snapshot_keeps_its_change(timing: Timing) {
        let start = Instant::now();
        let mut debounce = Debounce::new(timing);
        debounce.poke(start, Trigger::Activated);
        debounce.poke(start + 100 * MS, Trigger::Edited);
        let trigger = debounce.take(start + 500 * MS).expect("the snapshot is due");
        debounce.defer(start + 500 * MS, trigger);
        assert!(debounce.has_pending_edit());
        debounce.take(start + 10_000 * MS);
        debounce.poke(start + 10_000 * MS, Trigger::Activated);
        assert!(!debounce.has_pending_change(), "a later burst starts empty");
    }

    /// A retry after a read that found nothing readable stands for content on its way, which
    /// would be lost if the window left before the retry.
    #[rstest]
    fn a_retry_after_a_blank_read_counts_as_a_change(timing: Timing) {
        let mut debounce = Debounce::new(timing);
        debounce.retry(Instant::now());
        assert!(debounce.has_pending_change());
        assert!(!debounce.has_pending_edit());
    }

    #[rstest]
    fn retry_ignores_the_minimum_interval(timing: Timing) {
        let start = Instant::now();
        let mut debounce = Debounce::new(timing);
        debounce.poke(start, Trigger::Activated);
        debounce.take(start + 400 * MS);

        debounce.retry(start + 400 * MS);
        assert_eq!(debounce.due(), Some(start + 1900 * MS));
    }

    #[rstest]
    #[case::title_changed(Trigger::TitleChanged)]
    #[case::loaded(Trigger::Loaded)]
    fn non_resting_trigger_replaces_pending_resting_trigger(
        timing: Timing,
        #[case] trigger: Trigger,
    ) {
        let start = Instant::now();
        let mut debounce = Debounce::new(timing);
        debounce.poke(start, Trigger::Activated);
        debounce.take(start + 400 * MS);

        // An edit rests until `last_snapshot + min_interval` (10_400 ms).
        debounce.poke(start + 1000 * MS, Trigger::Edited);
        assert_eq!(debounce.due(), Some(start + 10_400 * MS));

        // A navigation or title change replaces the resting edit and settles quickly.
        debounce.poke(start + 1500 * MS, trigger);
        assert_eq!(debounce.due(), Some(start + 1900 * MS));
        assert_eq!(debounce.take(start + 1900 * MS), Some(trigger));
    }

    #[rstest]
    fn title_change_before_first_snapshot_preserves_activation(timing: Timing) {
        let start = Instant::now();
        let mut debounce = Debounce::new(timing);
        debounce.poke(start, Trigger::Activated);
        debounce.poke(start + 100 * MS, Trigger::TitleChanged);
        assert_eq!(debounce.take(start + 500 * MS), Some(Trigger::Activated));
    }

    #[rstest]
    fn poll_backoff_never_shrinks_or_overflows(timing: Timing) {
        let start = Instant::now();
        let long_poll = Duration::from_secs(600);
        let mut debounce = Debounce::new(Timing {
            poll_interval: Some(long_poll),
            max_poll_interval: Duration::from_secs(300),
            ..timing
        });
        debounce.poke(start, Trigger::Activated);
        debounce.take(start + 400 * MS);
        debounce.observed(Trigger::Polled, Change::Unchanged);
        assert_eq!(debounce.due(), Some(start + 400 * MS + long_poll));

        let mut extreme = Debounce::new(Timing {
            poll_interval: Some(Duration::MAX),
            max_poll_interval: Duration::MAX,
            ..timing
        });
        extreme.poke(start, Trigger::Activated);
        extreme.take(start + 400 * MS);
        extreme.observed(Trigger::Polled, Change::Unchanged);
        assert_eq!(extreme.due(), None);
        assert_eq!(extreme.take(start + 1000 * MS), None);
    }
}
