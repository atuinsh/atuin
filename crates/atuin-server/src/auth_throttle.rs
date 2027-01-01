use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hash};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

const ATTEMPT_WINDOW: Duration = Duration::from_secs(60);
const IP_ATTEMPT_LIMIT: u32 = 30;
const USERNAME_ATTEMPT_LIMIT: u32 = 10;
const BUCKET_COUNT: usize = 65_536;

#[derive(Clone, Default)]
pub struct AuthThrottle {
    by_ip: Arc<Mutex<FixedWindow<IpAddr>>>,
    by_username: Arc<Mutex<FixedWindow<(IpAddr, String)>>>,
}

impl AuthThrottle {
    /// Record an authentication attempt, returning how long the client must wait when limited.
    pub fn check(&self, ip: IpAddr, username: &str) -> Result<(), Duration> {
        self.check_at(ip, username, Instant::now())
    }

    fn check_at(&self, ip: IpAddr, username: &str, now: Instant) -> Result<(), Duration> {
        self.by_ip.lock().check_at(ip, IP_ATTEMPT_LIMIT, now)?;
        self.by_username.lock().check_at((ip, username.to_owned()), USERNAME_ATTEMPT_LIMIT, now)
    }
}

struct FixedWindow<K> {
    attempts: HashMap<usize, Attempts>,
    hasher: RandomState,
    last_pruned: Instant,
    key: std::marker::PhantomData<K>,
}

impl<K> Default for FixedWindow<K> {
    fn default() -> Self {
        Self {
            attempts: HashMap::new(),
            hasher: RandomState::new(),
            last_pruned: Instant::now(),
            key: std::marker::PhantomData,
        }
    }
}

struct Attempts {
    window_start: Instant,
    count: u32,
}

impl Attempts {
    fn check_at(&mut self, limit: u32, now: Instant) -> Result<(), Duration> {
        let elapsed = now.saturating_duration_since(self.window_start);
        if elapsed >= ATTEMPT_WINDOW {
            self.window_start = now;
            self.count = 0;
        }

        if self.count >= limit {
            return Err(ATTEMPT_WINDOW.saturating_sub(elapsed));
        }
        self.count += 1;
        Ok(())
    }
}

impl<K: Hash> FixedWindow<K> {
    fn bucket(&self, key: &K) -> usize {
        usize::try_from(self.hasher.hash_one(key) % BUCKET_COUNT as u64)
            .expect("the bucket count fits in a usize")
    }

    fn check_at(&mut self, key: K, limit: u32, now: Instant) -> Result<(), Duration> {
        if now.saturating_duration_since(self.last_pruned) >= ATTEMPT_WINDOW {
            self.attempts.retain(|_, attempts| {
                now.saturating_duration_since(attempts.window_start) < ATTEMPT_WINDOW
            });
            self.last_pruned = now;
        }

        let bucket = self.bucket(&key);
        self.attempts
            .entry(bucket)
            .or_insert(Attempts {
                window_start: now,
                count: 0,
            })
            .check_at(limit, now)
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;
    use std::time::{Duration, Instant};

    use rstest::rstest;

    use super::{
        ATTEMPT_WINDOW, AuthThrottle, BUCKET_COUNT, FixedWindow, IP_ATTEMPT_LIMIT,
        USERNAME_ATTEMPT_LIMIT,
    };

    fn username_bucket(throttle: &AuthThrottle, ip: IpAddr, username: &str) -> usize {
        throttle.by_username.lock().bucket(&(ip, username.to_owned()))
    }

    fn distinct_username(throttle: &AuthThrottle, ip: IpAddr, prefix: &str, other: &str) -> String {
        (0..100)
            .map(|i| format!("{prefix}{i}"))
            .find(|username| {
                username_bucket(throttle, ip, username) != username_bucket(throttle, ip, other)
            })
            .expect("one of the candidate names has a distinct bucket")
    }

    #[rstest]
    fn limits_ips_and_usernames_independently() {
        let throttle = AuthThrottle::default();
        let now = Instant::now();
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let other_ip: IpAddr = "192.0.2.2".parse().unwrap();

        for _ in 0..USERNAME_ATTEMPT_LIMIT {
            throttle.check_at(ip, "alice", now).unwrap();
        }
        assert!(throttle.check_at(ip, "alice", now).is_err());
        assert!(throttle.check_at(other_ip, "alice", now).is_ok());
        let bob = distinct_username(&throttle, ip, "bob", "alice");
        assert!(throttle.check_at(ip, &bob, now).is_ok());

        for i in 0..IP_ATTEMPT_LIMIT - USERNAME_ATTEMPT_LIMIT - 2 {
            let username = distinct_username(&throttle, ip, &format!("user-{i}"), "alice");
            throttle.check_at(ip, &username, now).unwrap();
        }
        let carol = distinct_username(&throttle, other_ip, "carol", "alice");
        assert!(throttle.check_at(ip, &carol, now).is_err());
        assert!(throttle.check_at(other_ip, &carol, now).is_ok());
    }

    #[rstest]
    fn a_window_expires_and_old_keys_are_pruned() {
        let mut limiter = FixedWindow::default();
        let start = limiter.last_pruned;
        limiter.check_at("alice", 1, start).unwrap();
        assert_eq!(limiter.check_at("alice", 1, start), Err(ATTEMPT_WINDOW));

        assert!(limiter.check_at("alice", 1, start + ATTEMPT_WINDOW).is_ok());
        let bob = ["bob0", "bob1", "bob2"]
            .into_iter()
            .find(|name| limiter.bucket(name) != limiter.bucket(&"alice"))
            .unwrap();
        limiter.check_at(bob, 1, start + ATTEMPT_WINDOW + Duration::from_secs(1)).unwrap();
        let carol = ["carol0", "carol1", "carol2"]
            .into_iter()
            .find(|name| limiter.bucket(name) != limiter.bucket(&bob))
            .unwrap();
        limiter.check_at(carol, 1, start + 2 * ATTEMPT_WINDOW).unwrap();
        assert_eq!(limiter.attempts.len(), 2);
        assert!(limiter.attempts.values().all(|attempts| attempts.window_start > start));
    }

    #[rstest]
    fn hashed_buckets_stay_bounded_without_resetting_active_limits() {
        let mut limiter = FixedWindow::default();
        let start = limiter.last_pruned;
        for key in 0..BUCKET_COUNT + 10 {
            let _ = limiter.check_at(key, 1, start);
        }

        assert!(limiter.attempts.len() <= BUCKET_COUNT);
        let _ = limiter.check_at(BUCKET_COUNT + 20, 1, start);
        assert!(limiter.check_at(BUCKET_COUNT + 20, 1, start).is_err());
        assert!(limiter.check_at(BUCKET_COUNT + 30, 1, start + ATTEMPT_WINDOW).is_ok());
    }

    #[rstest]
    fn retry_after_tracks_the_remaining_window() {
        let start = Instant::now();
        let mut limiter = FixedWindow::default();
        limiter.check_at("alice", 1, start).unwrap();

        let remaining = Duration::from_secs(17);
        assert_eq!(
            limiter.check_at("alice", 1, start + ATTEMPT_WINDOW - remaining),
            Err(remaining)
        );
    }
}
