// Attention scorer unit tests (pure logic, no DB).
// Weights are defaults per ARCHITECTURE §4; exact tuning is TBD.
use ece198_macroharder_azrust::scorer::{reasons, score, Input};

fn base() -> Input<'static> {
    Input {
        zone: Some("in"),
        has_hr: true,
        reps: Some(3),
        intensity: Some(0.42),
        quality_avg: Some(0.8),
        stale_secs: 0,
        request: None,
        resting: None,
    }
}

#[test]
fn in_zone_active_full_signal_scores_zero() {
    assert_eq!(score(&base()), 0.0);
}

#[test]
fn above_zone_adds_half() {
    let mut i = base();
    i.zone = Some("above");
    assert_eq!(score(&i), 0.5);
}

#[test]
fn below_zone_adds_quarter() {
    let mut i = base();
    i.zone = Some("below");
    assert_eq!(score(&i), 0.25);
}

#[test]
fn idle_adds_to_score() {
    let mut i = base();
    i.reps = Some(0);
    i.intensity = Some(0.01);
    assert_eq!(score(&i), 0.3);
}

#[test]
fn resting_is_not_idle() {
    // A deliberate rest flag (MacroBand long-V) must not read as idleness.
    let mut i = base();
    i.reps = Some(0);
    i.intensity = Some(0.01);
    i.resting = Some(true);
    assert_eq!(score(&i), 0.0);
    assert!(reasons(&i).contains(&"resting"));
    assert!(!reasons(&i).contains(&"idle"));
}

#[test]
fn call_and_urgent_top_attention() {
    let mut i = base();
    i.request = Some("call");
    assert_eq!(score(&i), 0.7);
    assert!(reasons(&i).contains(&"needs help (call)"));
    i.request = Some("urgent");
    assert_eq!(score(&i), 0.9);
    assert!(reasons(&i).contains(&"urgent help"));
}

#[test]
fn missing_hr_flags_weak_signal() {
    let mut i = base();
    i.has_hr = false;
    assert_eq!(score(&i), 0.2);
}

#[test]
fn low_quality_flags_check() {
    let mut i = base();
    i.quality_avg = Some(0.3);
    assert_eq!(score(&i), 0.2);
}

#[test]
fn stale_flags_heavily() {
    let mut i = base();
    i.stale_secs = 20;
    assert_eq!(score(&i), 0.4);
}

#[test]
fn score_clamps_at_one() {
    let i = Input {
        zone: Some("above"),
        has_hr: false,
        reps: Some(0),
        intensity: Some(0.0),
        quality_avg: Some(0.1),
        stale_secs: 60,
        request: None,
        resting: None,
    };
    assert_eq!(score(&i), 1.0);
}

#[test]
fn reasons_list_all_active_flags() {
    let i = Input {
        zone: Some("above"),
        has_hr: true,
        reps: Some(0),
        intensity: Some(0.0),
        quality_avg: Some(0.9),
        stale_secs: 0,
        request: None,
        resting: None,
    };
    let r = reasons(&i);
    assert!(r.contains(&"above zone"));
    assert!(r.contains(&"idle"));
    assert!(!r.contains(&"weak signal"));
}
