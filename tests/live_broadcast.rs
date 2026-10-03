// LiveState + broadcaster unit tests (in-memory, no DB).
use ece198_macroharder_azrust::broadcaster::{BroadcastMsg, Broadcaster};
use ece198_macroharder_azrust::live::LiveState;
use std::time::{Duration, Instant};

fn activity(zone: &str) -> serde_json::Value {
    serde_json::json!({"hr": 118, "zone": zone, "reps": 3, "intensity": 0.42})
}

#[test]
fn update_stores_latest_and_marks_dirty() {
    let live = LiveState::default();
    live.update(7, "P-0007", Some(activity("in")), None, Some(82), None);
    let e = live.get(7).expect("entry present");
    assert_eq!(e.code, "P-0007");
    assert_eq!(e.activity.as_ref().unwrap()["zone"], "in");
    assert_eq!(e.battery, Some(82));
    assert!(e.dirty);
}

#[test]
fn drain_collects_dirty_clears_and_broadcasts_once() {
    let live = LiveState::default();
    let b = Broadcaster::new(16);
    let mut rx = b.subscribe();
    live.update(7, "P-0007", Some(activity("above")), None, None, None);
    live.update(7, "P-0007", Some(activity("in")), None, None, None);
    live.update(9, "P-0009", Some(activity("in")), None, None, None);
    let n = b.drain_dirty(&live);
    assert_eq!(n, 2);
    // coalesced: one message per participant, newest data kept
    assert_eq!(live.get(7).unwrap().activity.unwrap()["zone"], "in");
    assert!(!live.get(7).unwrap().dirty);
    let mut got = vec![rx.try_recv().unwrap(), rx.try_recv().unwrap()];
    got.sort_by_key(|m| match m {
        BroadcastMsg::Card { participant_id } => *participant_id,
    });
    assert_eq!(
        got,
        vec![
            BroadcastMsg::Card { participant_id: 7 },
            BroadcastMsg::Card { participant_id: 9 }
        ]
    );
    // second drain is silent
    assert_eq!(b.drain_dirty(&live), 0);
    assert!(rx.try_recv().is_err());
}

#[test]
fn stale_derived_from_last_frame_time() {
    let live = LiveState::default();
    let past = Instant::now() - Duration::from_secs(20);
    live.update_at(7, "P-0007", None, None, None, None, past);
    assert!(live.get(7).unwrap().is_stale(Instant::now()));
    live.update(7, "P-0007", None, None, None, None);
    assert!(!live.get(7).unwrap().is_stale(Instant::now()));
}

#[test]
fn attention_recomputed_on_update() {
    let live = LiveState::default();
    live.update(7, "P-0007", Some(activity("in")), None, None, None);
    assert_eq!(live.get(7).unwrap().attention, 0.0);
    live.update(
        7,
        "P-0007",
        Some(serde_json::json!({"hr": 150, "zone": "above", "reps": 0, "intensity": 0.0})),
        None,
        None,
        None,
    );
    assert_eq!(live.get(7).unwrap().attention, 0.8);
}
