//! Keeping a store's disk usage under a budget, by deleting its oldest entries.

use std::fmt::Debug;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use atuin_common::units::{ByteSize, Percent};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;
use tracing::error;

/// A running estimate of the bytes that a store uses.
///
/// The estimate starts at the store's size on disk, and then grows with each insert and shrinks
/// with each deletion. Stores keep their own estimate because fjall reclaims the space of a
/// deletion only later, so the size on disk lags behind deletions.
#[derive(Debug, Default)]
pub struct DiskUsage(AtomicU64);

impl DiskUsage {
    #[must_use]
    pub const fn new(bytes: u64) -> Self {
        Self(AtomicU64::new(bytes))
    }

    #[cfg_attr(
        all(not(feature = "desktop-capture"), not(test)),
        expect(dead_code, reason = "only desktop capture resets usage on reopen")
    )]
    pub fn set(&self, bytes: u64) {
        self.0.store(bytes, Ordering::Relaxed);
    }

    pub fn add(&self, bytes: u64) {
        self.0.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn sub(&self, bytes: u64) {
        let _ = self.0.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |usage| {
            Some(usage.saturating_sub(bytes))
        });
    }

    #[must_use]
    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// A store that a [`Gc`] keeps under a budget.
pub trait Evict: Send + Sync + 'static {
    type Error: Debug + Send;

    /// The bytes that the store uses, by the store's own running estimate.
    ///
    /// The estimate must shrink as soon as an eviction returns. The disk usage that the
    /// filesystem reports lags behind deletions, and a [`Gc`] that read it would evict the same
    /// space again.
    fn estimated_disk_space(&self) -> impl Future<Output = u64> + Send;

    /// Deletes the oldest entries until they add up to at least `bytes`, or until nothing that
    /// can be deleted is left.
    fn evict(&self, bytes: u64) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// A task that keeps a store under a budget for as long as the `Gc` lives.
#[derive(Debug)]
pub struct Gc {
    task: JoinHandle<()>,
}

impl Gc {
    /// The period at which the garbage collector ticks, roughly.
    const INTERVAL: Duration = Duration::from_mins(1);

    /// The minimum share of the budget before cleanup runs.
    const TRIGGER_SHARE: Percent = Percent::new(95.0);

    /// The share of the budget that cleanup trims down to once triggered.
    const TARGET_SHARE: Percent = Percent::new(90.0);

    pub fn spawn<S: Evict>(store: Arc<S>, budget: ByteSize) -> Self {
        let budget = budget.as_u64();
        let task = tokio::task::spawn(async move {
            let mut interval = tokio::time::interval(Self::INTERVAL);
            interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

            loop {
                interval.tick().await;

                let size = store.estimated_disk_space().await;

                let trigger = budget * Self::TRIGGER_SHARE;
                let target = budget * Self::TARGET_SHARE;
                let reclaim = size.saturating_sub(target);
                if size < trigger || reclaim == 0 {
                    continue;
                }

                if let Err(err) = store.evict(reclaim).await {
                    error!(?err, "failed to evict entries");
                }
            }
        });

        Self { task }
    }

    /// Aborts the garbage collector and waits for its task to end.
    #[cfg_attr(
        all(not(feature = "desktop-capture"), not(test)),
        expect(dead_code, reason = "only desktop capture stops its garbage collector")
    )]
    pub async fn stop(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }
}

impl Drop for Gc {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use parking_lot::Mutex;
    use rstest::rstest;
    use tokio::sync::Notify;

    use super::*;

    struct FakeStore {
        usage: DiskUsage,
        evictions: Mutex<Vec<u64>>,
        fail: AtomicBool,
        evicted: Notify,
    }

    impl FakeStore {
        fn new(bytes: u64) -> Arc<Self> {
            Arc::new(Self {
                usage: DiskUsage::new(bytes),
                evictions: Mutex::new(Vec::new()),
                fail: AtomicBool::new(false),
                evicted: Notify::new(),
            })
        }

        fn evictions(&self) -> Vec<u64> {
            self.evictions.lock().clone()
        }
    }

    impl Evict for FakeStore {
        type Error = &'static str;

        async fn estimated_disk_space(&self) -> u64 {
            self.usage.get()
        }

        async fn evict(&self, bytes: u64) -> Result<(), Self::Error> {
            self.evictions.lock().push(bytes);
            let result = if self.fail.load(Ordering::Relaxed) {
                Err("simulated eviction error")
            } else {
                self.usage.sub(bytes);
                Ok(())
            };
            self.evicted.notify_one();
            result
        }
    }

    #[rstest]
    fn disk_usage_saturates_on_underflow() {
        let usage = DiskUsage::new(100);
        usage.add(50);
        assert_eq!(usage.get(), 150);
        usage.sub(40);
        assert_eq!(usage.get(), 110);
        usage.sub(500);
        assert_eq!(usage.get(), 0);
        usage.set(42);
        assert_eq!(usage.get(), 42);
    }

    #[rstest]
    #[case::under_trigger(940, 1_000)]
    #[case::zero_budget_empty_store(0, 0)]
    #[case::tiny_budget_zero_reclaim(9, 10)]
    #[tokio::test(start_paused = true)]
    async fn gc_skips_eviction_when_under_trigger_or_nothing_to_reclaim(
        #[case] usage: u64,
        #[case] budget: u64,
    ) {
        let store = FakeStore::new(usage);
        let gc = Gc::spawn(Arc::clone(&store), ByteSize::b(budget));

        for _ in 0..3 {
            tokio::time::advance(Gc::INTERVAL).await;
            tokio::task::yield_now().await;
        }
        gc.stop().await;

        assert!(store.evictions().is_empty());
    }

    #[rstest]
    #[tokio::test(start_paused = true)]
    async fn gc_evicts_across_multiple_rounds_and_recovers_after_error() {
        let store = FakeStore::new(980);
        store.fail.store(true, Ordering::Relaxed);
        let gc = Gc::spawn(Arc::clone(&store), ByteSize::b(1_000));

        // The first tick fails to evict, so the usage stays above the trigger.
        store.evicted.notified().await;
        assert_eq!(store.evictions(), [80]);
        assert_eq!(store.estimated_disk_space().await, 980);

        // The next tick tries again and trims the usage down to the target of 900.
        store.fail.store(false, Ordering::Relaxed);
        tokio::time::advance(Gc::INTERVAL).await;
        store.evicted.notified().await;
        assert_eq!(store.evictions(), [80, 80]);
        assert_eq!(store.estimated_disk_space().await, 900);

        // A tick doesn't evict when the usage is under the trigger.
        tokio::time::advance(Gc::INTERVAL).await;
        tokio::task::yield_now().await;
        assert_eq!(store.evictions(), [80, 80]);

        // Growth past the trigger makes the next tick evict again.
        store.usage.add(60);
        tokio::time::advance(Gc::INTERVAL).await;
        store.evicted.notified().await;
        assert_eq!(store.evictions(), [80, 80, 60]);
        assert_eq!(store.estimated_disk_space().await, 900);

        gc.stop().await;
    }
}
