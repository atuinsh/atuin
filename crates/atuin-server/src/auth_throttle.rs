use std::collections::HashMap;
use std::hash::Hash;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

const ATTEMPT_WINDOW: Duration = Duration::from_secs(60);
const IP_ATTEMPT_LIMIT: u32 = 30;
const USERNAME_ATTEMPT_LIMIT: u32 = 10;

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
    attempts: HashMap<K, Attempts>,
    last_pruned: Instant,
}

impl<K> Default for FixedWindow<K> {
    fn default() -> Self {
        Self {
            attempts: HashMap::new(),
            last_pruned: Instant::now(),
        }
    }
}

struct Attempts {
    window_start: Instant,
    count: u32,
}

impl<K: Eq + Hash> FixedWindow<K> {
    fn check_at(&mut self, key: K, limit: u32, now: Instant) -> Result<(), Duration> {
        if now.saturating_duration_since(self.last_pruned) >= ATTEMPT_WINDOW {
            self.attempts.retain(|_, attempts| {
                now.saturating_duration_since(attempts.window_start) < ATTEMPT_WINDOW
            });
            self.last_pruned = now;
        }

        let attempts = self.attempts.entry(key).or_insert(Attempts {
            window_start: now,
            count: 0,
        });
        let elapsed = now.saturating_duration_since(attempts.window_start);
        if elapsed >= ATTEMPT_WINDOW {
            attempts.window_start = now;
            attempts.count = 0;
        }

        if attempts.count >= limit {
            return Err(ATTEMPT_WINDOW.saturating_sub(elapsed));
        }
        attempts.count += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;
    use std::time::{Duration, Instant};

    use rstest::rstest;

    use super::{
        ATTEMPT_WINDOW, AuthThrottle, FixedWindow, IP_ATTEMPT_LIMIT, USERNAME_ATTEMPT_LIMIT,
    };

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
        assert!(throttle.check_at(ip, "bob", now).is_ok());

        for i in 0..IP_ATTEMPT_LIMIT - USERNAME_ATTEMPT_LIMIT - 2 {
            throttle.check_at(ip, &format!("user-{i}"), now).unwrap();
        }
        assert!(throttle.check_at(ip, "carol", now).is_err());
        assert!(throttle.check_at(other_ip, "carol", now).is_ok());
    }

    #[rstest]
    fn a_window_expires_and_old_keys_are_pruned() {
        let mut limiter = FixedWindow::default();
        let start = limiter.last_pruned;
        limiter.check_at("alice", 1, start).unwrap();
        assert_eq!(limiter.check_at("alice", 1, start), Err(ATTEMPT_WINDOW));

        assert!(limiter.check_at("alice", 1, start + ATTEMPT_WINDOW).is_ok());
        limiter.check_at("bob", 1, start + ATTEMPT_WINDOW + Duration::from_secs(1)).unwrap();
        limiter.check_at("carol", 1, start + 2 * ATTEMPT_WINDOW).unwrap();
        assert_eq!(limiter.attempts.len(), 2);
        assert!(!limiter.attempts.contains_key("alice"));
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
