//! Timing attacks on [`atuin_common::futures::Backoff`], the retry primitive the daemon's sync
//! worker relies on. A user feels a broken backoff two ways: "sync hammered the server" (retries
//! fired too fast / back-to-back / above the ceiling) or "sync gave up too early / never" (the
//! timeout and value/reason threading are wrong). Every test states the invariant a human relies on
//! and asserts virtual-time elapsed in RANGES that absorb the engine's +/-10% jitter, so a correct
//! run is never flaky. Time is driven by `start_paused`, so a "10s" sleep costs no wall-clock time.
//!
//! Nothing here is `#[ignore]`d: these behaviors are all correct-as-designed, and these tests are
//! the guard rail that keeps them so. The one counterintuitive behavior -- the eager first call
//! running OUTSIDE the timeout -- is documented ("Be warned") and pinned as a passing guard, not a
//! defect.

use std::future::ready;
use std::num::NonZeroU32;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use atuin_common::futures::Backoff;
use tokio::time::Instant;

const SEC: Duration = Duration::from_secs(1);

/// A backoff delay is jittered by up to +/-10%; assert the observed gap lands in that band. Uses a
/// slightly wider `0.89..=1.11` window than the nominal `0.9..=1.1` so integer rounding in the
/// engine's jitter arithmetic never trips a correct run.
#[track_caller]
fn assert_in_band(actual: Duration, expected: Duration, label: &str) {
    let lo = expected.mul_f64(0.89);
    let hi = expected.mul_f64(1.11);
    assert!(
        actual >= lo && actual <= hi,
        "{label}: {actual:?} is outside the +/-10% jitter band of {expected:?} ({lo:?}..={hi:?})"
    );
}

/// The virtual instant, relative to `start`, of each consecutive attempt.
fn gaps(stamps: &[Duration]) -> Vec<Duration> {
    stamps.windows(2).map(|w| w[1] - w[0]).collect()
}

/// The first call is eager and awaited OUTSIDE the timeout, so an episode can run far past its
/// `timeout` when that first attempt is slow -- exactly what the doc warns about. A user must not
/// assume `timeout` bounds total wall time: a single slow attempt blows through it.
#[tokio::test(start_paused = true)]
async fn eager_first_call_can_exceed_the_timeout() {
    let first_call_cost = Duration::from_secs(100);
    let timeout = Duration::from_millis(1);
    let calls = AtomicUsize::new(0);

    let start = Instant::now();
    let result: Result<(), ()> = Backoff::Constant(Duration::from_secs(10))
        .retry(
            || async {
                calls.fetch_add(1, Ordering::SeqCst);
                // The first (and here only) attempt is not wrapped by the timeout.
                tokio::time::sleep(first_call_cost).await;
                ControlFlow::Continue(())
            },
            timeout,
        )
        .await;

    // The eager attempt ran to completion despite the 1ms budget; the loop's first backoff sleep
    // then tripped the timeout, so the reason from that one attempt comes back as the error.
    assert!(result.is_err(), "a never-succeeding episode must time out");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "only the eager attempt ran before the timeout");
    assert!(
        start.elapsed() >= first_call_cost,
        "episode returned in {:?}, but the eager first call alone costs {first_call_cost:?} and \
         is outside the {timeout:?} budget",
        start.elapsed()
    );
}

/// `Constant(ZERO)` spins -- it polls as fast as possible with no delay -- yet still terminates the
/// instant the closure returns `Break`. Guards the documented busy-poll mode against both a hidden
/// delay creeping in and an infinite loop that never honors `Break`.
#[tokio::test(start_paused = true)]
async fn constant_zero_spins_with_no_delay() {
    let calls = AtomicUsize::new(0);
    let start = Instant::now();
    let result: Result<usize, ()> = Backoff::Constant(Duration::ZERO)
        .retry_sync(
            || {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                if n >= 500 {
                    ControlFlow::Break(n)
                } else {
                    ControlFlow::Continue(())
                }
            },
            Duration::from_secs(10_000),
        )
        .await;

    assert_eq!(result, Ok(500), "spinning must still honor Break and thread its value");
    assert_eq!(calls.load(Ordering::SeqCst), 500);
    assert_eq!(start.elapsed(), Duration::ZERO, "a ZERO constant backoff must insert no delay");
}

/// When the timeout elapses mid-backoff, the error carries the LATEST `Continue` reason -- so a
/// caller that gives up learns why the most recent attempt failed, not a stale earlier reason.
#[tokio::test(start_paused = true)]
async fn timeout_mid_backoff_returns_the_last_continue_reason() {
    let calls = AtomicUsize::new(0);
    // Attempts land at ~0s, ~10s, ~20s (reasons 0, 1, 2); the fourth backoff would reach ~30s but
    // the 25s timeout fires first, so the error must carry the reason from attempt #3.
    let result: Result<(), usize> = Backoff::Constant(10 * SEC)
        .retry_sync(|| ControlFlow::Continue(calls.fetch_add(1, Ordering::SeqCst)), 25 * SEC)
        .await;

    assert_eq!(result, Err(2), "timeout must surface the most recent Continue reason");
    assert_eq!(calls.load(Ordering::SeqCst), 3, "exactly three attempts fit inside the timeout");
}

/// `retry_forever` has no timeout: it retries until the closure returns `Break`, backing off
/// geometrically between attempts, and returns the break value directly (there is no error case, so
/// no `Result` to unwrap). Guards the "retry until it works" entry point the sync worker relies on.
#[tokio::test(start_paused = true)]
async fn retry_forever_backs_off_until_break() {
    let backoff = Backoff::Exponential {
        initial: SEC,
        max: Duration::from_secs(1000),
        factor: NonZeroU32::new(2).unwrap(),
    };
    let start = Instant::now();
    let mut stamps = Vec::new();
    let out: &str = backoff
        .retry_forever(|| {
            stamps.push(start.elapsed());
            ready(if stamps.len() > 5 {
                ControlFlow::Break("done")
            } else {
                ControlFlow::Continue(())
            })
        })
        .await;

    assert_eq!(out, "done", "retry_forever returns the Break value directly");
    assert_eq!(stamps.len(), 6, "five failures then a break");
    assert_eq!(stamps[0], Duration::ZERO, "the first attempt fires eagerly");
    let expected = [SEC, 2 * SEC, 4 * SEC, 8 * SEC, 16 * SEC];
    for (i, (got, want)) in gaps(&stamps).iter().zip(expected).enumerate() {
        assert_in_band(*got, want, &format!("retry_forever backoff #{}", i + 1));
    }
}

/// `retry_forever` never gives up. Unlike `retry`, there is no episode budget that could abandon a
/// still-failing operation and let the caller reset the ramp back to `initial`. It saturates at
/// `max` and keeps probing there until success, however long that takes -- the "hit the ceiling and
/// keep retrying at that cadence until it works" contract the daemon sync loop needs.
#[tokio::test(start_paused = true)]
async fn retry_forever_saturates_at_max_and_never_gives_up() {
    let max = 5 * SEC;
    let backoff = Backoff::Exponential {
        initial: SEC,
        max,
        factor: NonZeroU32::new(10).unwrap(), // saturates after a single step
    };
    // Fail far more times than any sane timeout episode would tolerate, then finally succeed.
    let fails = 100usize;
    let start = Instant::now();
    let mut stamps = Vec::new();
    let out: usize = backoff
        .retry_forever(|| {
            stamps.push(start.elapsed());
            ready(if stamps.len() > fails {
                ControlFlow::Break(stamps.len())
            } else {
                ControlFlow::Continue(())
            })
        })
        .await;

    assert_eq!(out, fails + 1, "it kept retrying through every failure until Break");
    assert_eq!(stamps.len(), fails + 1);
    // Every delay after the first saturates at ~max and never collapses back to `initial`: the ramp
    // is never reset out from under us.
    for (i, got) in gaps(&stamps).iter().enumerate().skip(1) {
        assert_in_band(*got, max, &format!("saturated retry_forever gap #{}", i + 1));
    }
    // Total virtual time far exceeds any single bounded episode -- proof it did not give up.
    assert!(
        start.elapsed() > 50 * max,
        "retry_forever gave up early: only {:?} elapsed across {fails} failures",
        start.elapsed()
    );
}

/// `retry_sync` is `retry` for a synchronous closure: identical timing, identical result threading.
/// A caller must be able to reach for whichever fits without changing behavior.
#[tokio::test(start_paused = true)]
async fn retry_sync_matches_retry() {
    let backoff = Backoff::Exponential {
        initial: 2 * SEC,
        max: Duration::from_secs(1000),
        factor: NonZeroU32::new(3).unwrap(),
    };
    let timeout = Duration::from_secs(10_000);
    let expected = [2 * SEC, 6 * SEC]; // initial, initial*factor

    // Synchronous path.
    let sync_start = Instant::now();
    let mut sync_stamps = Vec::new();
    let sync_result: Result<&str, ()> = backoff
        .retry_sync(
            || {
                sync_stamps.push(sync_start.elapsed());
                if sync_stamps.len() > 2 {
                    ControlFlow::Break("ok")
                } else {
                    ControlFlow::Continue(())
                }
            },
            timeout,
        )
        .await;

    // Asynchronous path, same scenario driven through ready futures.
    let async_start = Instant::now();
    let mut async_stamps = Vec::new();
    let async_result: Result<&str, ()> = backoff
        .retry(
            || {
                async_stamps.push(async_start.elapsed());
                ready(if async_stamps.len() > 2 {
                    ControlFlow::Break("ok")
                } else {
                    ControlFlow::Continue(())
                })
            },
            timeout,
        )
        .await;

    assert_eq!(sync_result, Ok("ok"));
    assert_eq!(async_result, sync_result, "retry_sync and retry must return the same value");
    for (path, stamps) in [("sync", &sync_stamps), ("async", &async_stamps)] {
        assert_eq!(stamps.len(), 3, "{path}: two failures then a break");
        assert_eq!(stamps[0], Duration::ZERO, "{path}: eager first attempt");
        for (i, (got, want)) in gaps(stamps).iter().zip(expected).enumerate() {
            assert_in_band(*got, want, &format!("{path} backoff #{}", i + 1));
        }
    }
}
