//! Deterministic mixing, and a seed that differs per process and per call.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// One splitmix64 step (research/content.md §14), used for ids, names and samples.
#[must_use]
pub const fn splitmix64(z: u64) -> u64 {
    let z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// A seed mixed from the pid, nanoseconds since a process-wide `Instant`, a stack address and a
/// call counter, so two calls never return the same value.
#[must_use]
pub fn process_seed() -> u64 {
    static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);
    static CALLS: AtomicU64 = AtomicU64::new(0);

    let local = 0_u8;
    let address = std::ptr::from_ref(&local).addr() as u64;
    let nanos = u64::try_from(EPOCH.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let call = CALLS.fetch_add(1, Ordering::Relaxed);
    // Mixing between inputs keeps two inputs that differ by the same delta from cancelling out.
    let mixed = splitmix64(u64::from(std::process::id()) ^ splitmix64(nanos));
    splitmix64(mixed ^ splitmix64(address ^ splitmix64(call)))
}

/// `v` in base 36 (`0-9a-z`), most significant digit first, with no leading zeros.
#[must_use]
pub fn base36(v: u64) -> String {
    let mut digits = Vec::new();
    let mut rest = v;
    loop {
        digits.push(digit(rest % 36));
        rest /= 36;
        if rest == 0 {
            break;
        }
    }
    digits.iter().rev().collect()
}

/// The low `n` base-36 digits of `v`, zero-padded to exactly `n` characters.
#[must_use]
pub fn base36_fixed(v: u64, n: usize) -> String {
    let mut digits: Vec<char> = std::iter::successors(Some(v), |rest| Some(rest / 36))
        .take(n)
        .map(|rest| digit(rest % 36))
        .collect();
    digits.reverse();
    digits.into_iter().collect()
}

fn digit(d: u64) -> char {
    u32::try_from(d % 36).ok().and_then(|d| char::from_digit(d, 36)).unwrap_or('0')
}
