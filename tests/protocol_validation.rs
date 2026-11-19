use ece198_macroharder_azrust::protocol::{
    Activity, Fix, Frame, FramesPacket, Location, Quality, validate,
};

fn packet(frames: Vec<Frame>) -> FramesPacket {
    FramesPacket {
        boot_id: 7731902845112,
        frames,
    }
}

fn base_frame(seq: i64) -> Frame {
    Frame {
        seq,
        ts: 1_790_000_000_000,
        dur: 5000,
        v: 2,
        battery: None,
        activity: Some(Activity {
            hr: Some(118),
            zone: Some("in".to_string()),
            reps: Some(3),
            intensity: Some(0.42),
            rpe: None,
            resting: None,
            request: None,
            alg: Some("q1".to_string()),
            timed_s: None,
            quality: Some(Quality {
                consistency: 0.88,
                rom: 0.72,
                smoothness: 0.80,
            }),
        }),
        location: None,
    }
}

const NOW_MS: i64 = 1_790_000_001_000;

#[test]
fn accepts_valid_single_activity_frame() {
    let p = packet(vec![base_frame(41)]);
    assert!(validate(&p, NOW_MS).is_ok());
}

#[test]
fn accepts_optional_rpe_and_battery() {
    let mut f = base_frame(41);
    f.battery = Some(82);
    f.activity.as_mut().unwrap().rpe = Some(5);
    assert!(validate(&packet(vec![f]), NOW_MS).is_ok());
}

#[test]
fn accepts_macroband_call_and_resting_fields() {
    // MacroBand rides `resting` on every frame and `request` on the single
    // frame carrying a call/urgent press (band_protocol.cpp). The server
    // must accept both so the dashboard can surface them.
    let mut f = base_frame(41);
    let a = f.activity.as_mut().unwrap();
    a.resting = Some(true);
    a.request = Some("call".to_string());
    assert!(validate(&packet(vec![f]), NOW_MS).is_ok());
    let mut g = base_frame(42);
    let a = g.activity.as_mut().unwrap();
    a.resting = Some(false);
    a.request = Some("urgent".to_string());
    assert!(validate(&packet(vec![g]), NOW_MS).is_ok());
}

#[test]
fn rejects_unknown_request_value() {
    let mut f = base_frame(41);
    f.activity.as_mut().unwrap().request = Some("help".to_string());
    assert!(validate(&packet(vec![f]), NOW_MS).is_err());
}

#[test]
fn accepts_old_band_without_algorithm_tag() {
    // `alg` is additive (MacroBand ACTIVITY_SCORING §1); bands that predate it
    // must keep validating and the field must round-trip as absent.
    let mut f = base_frame(41);
    f.activity.as_mut().unwrap().alg = None;
    assert!(validate(&packet(vec![f]), NOW_MS).is_ok());
}

#[test]
fn accepts_unknown_algorithm_tag() {
    // A newer band may send a version this server has never seen. The tag is
    // opaque: only its shape is checked, never its value.
    let mut f = base_frame(41);
    f.activity.as_mut().unwrap().alg = Some("q2-experimental".to_string());
    assert!(validate(&packet(vec![f]), NOW_MS).is_ok());
}

#[test]
fn accepts_timed_seconds_within_the_window() {
    for ok in [0.0, 2.5, 5.0] {
        let mut f = base_frame(41);
        f.activity.as_mut().unwrap().timed_s = Some(ok);
        assert!(validate(&packet(vec![f]), NOW_MS).is_ok(), "timed_s {ok} should pass");
    }
}

#[test]
fn rejects_timed_seconds_outside_the_window() {
    // dur is 5000 ms, so more than 5 s of hold in one window is impossible.
    for bad in [-0.1, 5.1, f64::NAN, f64::INFINITY] {
        let mut f = base_frame(41);
        f.activity.as_mut().unwrap().timed_s = Some(bad);
        assert!(
            validate(&packet(vec![f]), NOW_MS).is_err(),
            "timed_s {bad} should be rejected"
        );
    }
}

#[test]
fn rejects_malformed_algorithm_tag() {
    for bad in ["", "Q1", "q1 ", "has space", "12345678901234567"] {
        let mut f = base_frame(41);
        f.activity.as_mut().unwrap().alg = Some(bad.to_string());
        assert!(
            validate(&packet(vec![f]), NOW_MS).is_err(),
            "alg {bad:?} should be rejected"
        );
    }
}

#[test]
fn rejects_non_increasing_seq() {
    let p = packet(vec![base_frame(41), base_frame(41)]);
    assert!(validate(&p, NOW_MS).is_err());
}

#[test]
fn rejects_dur_out_of_range() {
    let mut f = base_frame(41);
    f.dur = 500;
    assert!(validate(&packet(vec![f]), NOW_MS).is_err());
}

#[test]
fn rejects_ts_more_than_60s_in_future() {
    let mut f = base_frame(41);
    f.ts = NOW_MS + 61_000;
    assert!(validate(&packet(vec![f]), NOW_MS).is_err());
}

#[test]
fn rejects_ts_out_of_datetime_range() {
    let mut f = base_frame(41);
    f.ts = i64::MIN;
    assert!(validate(&packet(vec![f]), NOW_MS).is_err());
}

#[test]
fn rejects_unknown_zone_value() {
    let mut f = base_frame(41);
    f.activity.as_mut().unwrap().zone = Some("hyper".to_string());
    assert!(validate(&packet(vec![f]), NOW_MS).is_err());
}

#[test]
fn rejects_rpe_out_of_range() {
    let mut f = base_frame(41);
    f.activity.as_mut().unwrap().rpe = Some(11);
    assert!(validate(&packet(vec![f]), NOW_MS).is_err());
}

#[test]
fn rejects_battery_out_of_range() {
    let mut f = base_frame(41);
    f.battery = Some(101);
    assert!(validate(&packet(vec![f]), NOW_MS).is_err());
}

#[test]
fn rejects_quality_out_of_range() {
    let mut f = base_frame(41);
    f.activity.as_mut().unwrap().quality = Some(Quality {
        consistency: 1.5,
        rom: 0.7,
        smoothness: 0.8,
    });
    assert!(validate(&packet(vec![f]), NOW_MS).is_err());
}

#[test]
fn rejects_lat_out_of_range() {
    let mut f = base_frame(41);
    f.location = Some(Location {
        fixes: vec![Fix {
            dt: 1000,
            lat: 91.0,
            lon: 0.0,
            acc: None,
            src: None,
        }],
    });
    assert!(validate(&packet(vec![f]), NOW_MS).is_err());
}

#[test]
fn rejects_more_than_100_frames() {
    let frames: Vec<Frame> = (0..101).map(base_frame).collect();
    assert!(validate(&packet(frames), NOW_MS).is_err());
}

#[test]
fn rejects_more_than_20_fixes() {
    let fixes: Vec<Fix> = (0..21)
        .map(|_| Fix {
            dt: 100,
            lat: 43.4,
            lon: -80.5,
            acc: None,
            src: None,
        })
        .collect();
    let mut f = base_frame(41);
    f.location = Some(Location { fixes });
    assert!(validate(&packet(vec![f]), NOW_MS).is_err());
}
