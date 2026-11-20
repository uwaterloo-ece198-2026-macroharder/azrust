/// Advisory attention score (ARCHITECTURE §4, Backend §2).
/// Shared quality default: below this aggregate the card shows `! check`,
/// the scorer adds attention, and advisory flags quality. The aggregate is the
/// geometric mean of the three subscores (`from_activity`), so one collapsed
/// dimension cannot be hidden by two healthy ones. Exact tuning is still TBD,
/// but every consumer uses this one constant (was 0.5 vs 0.6).
/// Battery is never ranked (low battery is a badge/flag only).
pub const QUALITY_CHECK_BELOW: f64 = 0.6;
pub struct Input<'a> {
    pub zone: Option<&'a str>,
    pub has_hr: bool,
    pub reps: Option<i64>,
    pub intensity: Option<f64>,
    pub quality_avg: Option<f64>,
    pub stale_secs: u64,
    pub request: Option<&'a str>,
    pub resting: Option<bool>,
}

pub const STALE_AFTER_SECS: u64 = 15;

/// Classify a heart rate against the participant's target zone.
///
/// The band sends `zone` only once it has received `set_zone`; the protocol
/// says the server derives the word when the band omits it (§2.2), and every
/// surface should use the same derivation — otherwise a card can show
/// "no zone" next to a zone it already knows, which is what happened before
/// this existed.
pub fn zone_word(hr: Option<i64>, low: Option<i64>, high: Option<i64>) -> Option<&'static str> {
    let (hr, low, high) = (hr?, low?, high?);
    if high < low {
        return None;
    }
    Some(if hr < low {
        "below"
    } else if hr > high {
        "above"
    } else {
        "in"
    })
}

/// Effective HR zone for a single activity JSON object: uses the band's `zone`
/// field when present, otherwise derives it from `hr` and `zone_bounds`.
pub fn effective_zone_value<'a>(
    data: &'a serde_json::Value,
    zone_bounds: Option<(i64, i64)>,
) -> Option<&'a str> {
    data.get("zone")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            let (low, high) = zone_bounds?;
            let hr = data.get("hr").and_then(serde_json::Value::as_i64);
            zone_word(hr, Some(low), Some(high))
        })
}

/// Effective HR zone for an optional activity JSON object.
pub fn effective_zone<'a>(
    activity: &'a Option<serde_json::Value>,
    zone_bounds: Option<(i64, i64)>,
) -> Option<&'a str> {
    activity
        .as_ref()
        .and_then(|a| effective_zone_value(a, zone_bounds))
}

/// Effective HR zone for a parsed [`crate::protocol::Activity`] struct.
pub fn effective_activity_zone<'a>(
    activity: &'a crate::protocol::Activity,
    zone_bounds: Option<(i64, i64)>,
) -> Option<&'a str> {
    activity.zone.as_deref().or_else(|| {
        let (low, high) = zone_bounds?;
        zone_word(activity.hr, Some(low), Some(high))
    })
}

/// Build scorer input from a stored activity section (shared by live
/// updates and the volunteer ranking). `request`/`resting` ride inside the
/// same activity object (MacroBand additive fields); when the live entry
/// holds a latched request newer than the latest activity, callers override
/// `input.request` after this returns.
pub fn from_activity(activity: &Option<serde_json::Value>, stale_secs: u64) -> Input<'_> {
    let zone = activity
        .as_ref()
        .and_then(|a| a.get("zone"))
        .and_then(|z| z.as_str());
    let has_hr = activity
        .as_ref()
        .and_then(|a| a.get("hr"))
        .is_some_and(|h| h.is_i64());
    let reps = activity
        .as_ref()
        .and_then(|a| a.get("reps"))
        .and_then(|r| r.as_i64());
    let intensity = activity
        .as_ref()
        .and_then(|a| a.get("intensity"))
        .and_then(|v| v.as_f64());
    // One aggregation, shared with every display surface (crate::quality).
    let quality_avg = activity
        .as_ref()
        .and_then(|a| a.get("quality"))
        .and_then(crate::quality::Quality::from_json)
        .map(crate::quality::Quality::average);
    let request = activity
        .as_ref()
        .and_then(|a| a.get("request"))
        .and_then(|r| r.as_str());
    let resting = activity
        .as_ref()
        .and_then(|a| a.get("resting"))
        .and_then(|r| r.as_bool());
    Input {
        zone,
        has_hr,
        reps,
        intensity,
        quality_avg,
        stale_secs,
        request,
        resting,
    }
}
/// True during lower-intensity transition phases where standing/stretching or
/// heart rates below the working zone are expected rather than a problem.
pub fn is_gentle_block(block: Option<&str>) -> bool {
    matches!(block, Some("warmup") | Some("cooldown"))
}

pub fn score(i: &Input) -> f32 {
    score_in_block(i, None)
}

/// Phase-aware attention score: during `warmup` and `cooldown`, standing still
/// (`idle`) and being below working HR zone are normal and do not inflate the
/// attention queue; safety flags (`urgent`, `call`, `above`, `stale`, `weak
/// signal`, `check form`) keep full weight.
pub fn score_in_block(i: &Input, block: Option<&str>) -> f32 {
    let gentle = is_gentle_block(block);
    let mut s: f32 = 0.0;
    match i.request {
        Some("urgent") => s += 0.9,
        Some("call") => s += 0.7,
        _ => {}
    }
    match i.zone {
        Some("above") => s += 0.5,
        Some("below") if !gentle => s += 0.25,
        _ => {}
    }
    // A deliberate rest (or a warm-up/cool-down phase) is not idleness.
    let idle = !gentle
        && matches!(i.reps, Some(0))
        && i.intensity.is_none_or(|v| v < 0.05)
        && i.resting != Some(true);
    if idle {
        s += 0.3;
    }
    if !i.has_hr {
        s += 0.2;
    }
    if i.quality_avg.is_some_and(|q| q < QUALITY_CHECK_BELOW) {
        s += 0.2;
    }
    if i.stale_secs >= STALE_AFTER_SECS {
        s += 0.4;
    }
    s.min(1.0)
}

/// Plain-language flag reasons for the volunteer view (Product §5.4).
pub fn reasons(i: &Input) -> Vec<&'static str> {
    reasons_in_block(i, None)
}

/// Phase-aware flag reasons matching [`score_in_block`].
pub fn reasons_in_block(i: &Input, block: Option<&str>) -> Vec<&'static str> {
    let gentle = is_gentle_block(block);
    let mut r = Vec::new();
    match i.request {
        Some("urgent") => r.push("urgent help"),
        Some("call") => r.push("needs help (call)"),
        _ => {}
    }
    if i.resting == Some(true) {
        r.push("resting");
    }
    match i.zone {
        Some("above") => r.push("above zone"),
        Some("below") if !gentle => r.push("below zone"),
        _ => {}
    }
    if !gentle
        && matches!(i.reps, Some(0))
        && i.intensity.is_none_or(|v| v < 0.05)
        && i.resting != Some(true)
    {
        r.push("idle");
    }
    if !i.has_hr {
        r.push("weak signal");
    }
    if i.quality_avg.is_some_and(|q| q < QUALITY_CHECK_BELOW) {
        r.push("check form");
    }
    if i.stale_secs >= STALE_AFTER_SECS {
        r.push("stale");
    }
    r
}

#[cfg(test)]
mod zone_tests {
    use super::zone_word;

    #[test]
    fn classifies_against_the_bounds() {
        assert_eq!(zone_word(Some(94), Some(60), Some(120)), Some("in"));
        assert_eq!(zone_word(Some(59), Some(60), Some(120)), Some("below"));
        assert_eq!(zone_word(Some(121), Some(60), Some(120)), Some("above"));
        // boundaries belong to the zone, matching "safe range" in the product
        assert_eq!(zone_word(Some(60), Some(60), Some(120)), Some("in"));
        assert_eq!(zone_word(Some(120), Some(60), Some(120)), Some("in"));
    }

    #[test]
    fn refuses_to_guess() {
        assert_eq!(zone_word(None, Some(60), Some(120)), None);
        assert_eq!(zone_word(Some(94), None, Some(120)), None);
        assert_eq!(zone_word(Some(94), Some(60), None), None);
        // a swapped pair is a data error, not an "above"/"below" answer
        assert_eq!(zone_word(Some(94), Some(120), Some(60)), None);
    }

    #[test]
    fn gentle_blocks_soften_idle_and_below_zone_without_hiding_safety_flags() {
        let base = super::Input {
            zone: Some("below"),
            has_hr: true,
            reps: Some(0),
            intensity: Some(0.0),
            quality_avg: None,
            stale_secs: 0,
            request: None,
            resting: Some(false),
        };
        // Working phase: below (0.25) + idle (0.3) = 0.55.
        assert!((super::score_in_block(&base, Some("strength")) - 0.55).abs() < 1e-5);
        assert_eq!(
            super::reasons_in_block(&base, Some("strength")),
            vec!["below zone", "idle"]
        );
        // Warm-up / Cool-down: calm (0.0), no false alarms.
        assert_eq!(super::score_in_block(&base, Some("warmup")), 0.0);
        assert_eq!(super::score_in_block(&base, Some("cooldown")), 0.0);
        assert!(super::reasons_in_block(&base, Some("cooldown")).is_empty());

        // Above zone and help calls still fire at full weight during cool-down.
        let urgent = super::Input {
            zone: Some("above"),
            request: Some("urgent"),
            ..base
        };
        assert_eq!(super::score_in_block(&urgent, Some("cooldown")), 1.0);
        let rs = super::reasons_in_block(&urgent, Some("cooldown"));
        assert!(rs.contains(&"urgent help") && rs.contains(&"above zone"));
    }
}
