use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Per-device sliding-window rate limiter (Backend §7, API spec §7).
/// Default: 20 packets/second/device. Single-process; entries are tiny
/// (one per device) and never evicted in v1.
#[derive(Clone)]
pub struct RateLimiter {
    inner: Arc<Mutex<HashMap<i64, VecDeque<Instant>>>>,
    max: u32,
    window: Duration,
}

impl RateLimiter {
    pub fn new(max_per_window: u32, window: Duration) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            max: max_per_window,
            window,
        }
    }

    /// Returns true when the packet is allowed (and records it).
    pub fn check(&self, key: i64) -> bool {
        self.check_at(key, Instant::now())
    }

    pub fn check_at(&self, key: i64, now: Instant) -> bool {
        let mut map = self.inner.lock().expect("limiter lock poisoned");
        let q = map.entry(key).or_default();
        while q
            .front()
            .is_some_and(|t| now.duration_since(*t) >= self.window)
        {
            q.pop_front();
        }
        if q.len() as u32 >= self.max {
            return false;
        }
        q.push_back(now);
        true
    }
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new(20, Duration::from_secs(1))
    }
}
