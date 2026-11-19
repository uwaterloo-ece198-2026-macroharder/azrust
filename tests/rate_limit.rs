// Sliding-window per-device rate limiter unit tests (no DB).
// Default per spec §7: 20 packets/second/device.
use ece198_macroharder_azrust::ratelimit::RateLimiter;
use std::time::{Duration, Instant};

#[test]
fn allows_up_to_max_within_window() {
    let l = RateLimiter::new(3, Duration::from_secs(1));
    let t = Instant::now();
    assert!(l.check_at(1, t));
    assert!(l.check_at(1, t));
    assert!(l.check_at(1, t));
    assert!(!l.check_at(1, t));
}

#[test]
fn window_slides_and_refills() {
    let l = RateLimiter::new(2, Duration::from_secs(1));
    let t = Instant::now();
    assert!(l.check_at(1, t));
    assert!(l.check_at(1, t));
    assert!(!l.check_at(1, t));
    // both slots free again after a full window: two passes, then full
    let later = t + Duration::from_millis(1001);
    assert!(l.check_at(1, later));
    assert!(l.check_at(1, later));
    assert!(!l.check_at(1, later));
}

#[test]
fn devices_are_independent() {
    let l = RateLimiter::new(1, Duration::from_secs(60));
    let t = Instant::now();
    assert!(l.check_at(1, t));
    assert!(!l.check_at(1, t));
    assert!(l.check_at(2, t));
}

#[test]
fn default_is_20_per_second() {
    let l = RateLimiter::default();
    for _ in 0..20 {
        assert!(l.check(1));
    }
    assert!(!l.check(1));
}

#[test]
fn periodic_eviction_cleans_expired_buckets() {
    let l = RateLimiter::new(5, Duration::from_secs(1));
    let t0 = Instant::now();
    for k in 0..300 {
        assert!(l.check_at(k, t0));
    }
    assert!(l.tracked_keys() >= 250);
    // Advance past the window and trigger the periodic eviction sweep.
    let later = t0 + Duration::from_secs(2);
    for k in 1000..1300 {
        assert!(l.check_at(k, later));
    }
    assert!(
        l.tracked_keys() <= 300,
        "expired keys from t0 should have been evicted, got {}",
        l.tracked_keys()
    );
}
