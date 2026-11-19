use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct State {
    buckets: HashMap<i64, VecDeque<Instant>>,
    ops: u64,
    last_evict: Instant,
}

/// Per-key sliding-window rate limiter (Backend §7, API spec §7).
/// Default: 20 packets/second/device. Periodically evicts expired buckets so
/// long-running servers stay bounded in memory.
#[derive(Clone)]
pub struct RateLimiter {
    inner: Arc<Mutex<State>>,
    max: u32,
    window: Duration,
}

const EVICT_EVERY_OPS: u64 = 256;

impl RateLimiter {
    pub fn new(max_per_window: u32, window: Duration) -> Self {
        Self {
            inner: Arc::new(Mutex::new(State {
                buckets: HashMap::new(),
                ops: 0,
                last_evict: Instant::now(),
            })),
            max: max_per_window,
            window,
        }
    }

    /// Returns true when the request is allowed (and records it).
    pub fn check(&self, key: i64) -> bool {
        self.check_at(key, Instant::now())
    }

    pub fn check_at(&self, key: i64, now: Instant) -> bool {
        let mut st = self.inner.lock().expect("limiter lock poisoned");
        st.ops = st.ops.wrapping_add(1);
        if st.ops % EVICT_EVERY_OPS == 0
            && now.saturating_duration_since(st.last_evict) >= self.window
        {
            let window = self.window;
            st.buckets.retain(|_, q| {
                while q
                    .front()
                    .is_some_and(|t| now.saturating_duration_since(*t) >= window)
                {
                    q.pop_front();
                }
                !q.is_empty()
            });
            st.last_evict = now;
        }
        let q = st.buckets.entry(key).or_default();
        while q
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= self.window)
        {
            q.pop_front();
        }
        if q.len() as u32 >= self.max {
            return false;
        }
        q.push_back(now);
        true
    }

    /// Number of currently tracked keys (for tests / diagnostics).
    pub fn tracked_keys(&self) -> usize {
        self.inner.lock().expect("limiter lock poisoned").buckets.len()
    }
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new(20, Duration::from_secs(1))
    }
}
