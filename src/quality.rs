//! One definition of "how good was that movement".
//!
//! Every consumer of `activity.quality` goes through this module — the attention
//! scorer, the dashboard card, the session summary, the chart API — so the
//! number an instructor reads on a card and the number that drives the badge on
//! the same card cannot disagree. That happened before: the card rendered the
//! arithmetic mean while the scorer used the geometric one, so half range of
//! motion showed "quality ✓ good (0.60)" next to "▲ needs help".
//!
//! The aggregate is the geometric mean (MacroBand `docs/ACTIVITY_SCORING.md`
//! §10): it collapses to zero when any one dimension collapses, which is the
//! case the check flag exists for. An arithmetic mean caps a dead dimension at
//! 0.67 and lets it through.

use serde_json::Value;

/// The three subscores the band sends, all 0.0-1.0, higher is better.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quality {
    pub consistency: f64,
    pub rom: f64,
    pub smoothness: f64,
}

impl Quality {
    /// Parse the `quality` object. Each subscore is clamped to 0-1: ingest
    /// rejects out-of-range values, but old or foreign rows can carry anything.
    pub fn from_json(v: &Value) -> Option<Quality> {
        let get = |k: &str| v.get(k).and_then(Value::as_f64).map(|x| x.clamp(0.0, 1.0));
        Some(Quality {
            consistency: get("consistency")?,
            rom: get("rom")?,
            smoothness: get("smoothness")?,
        })
    }

    /// The aggregate every surface displays and scores.
    pub fn average(self) -> f64 {
        geometric_mean(&[self.consistency, self.rom, self.smoothness])
    }

    /// Name/value pairs, for a tooltip or a review table.
    pub fn parts(self) -> [(&'static str, f64); 3] {
        [
            ("consistency", self.consistency),
            ("rom", self.rom),
            ("smoothness", self.smoothness),
        ]
    }
}

/// Geometric mean over 0-1 values. Any zero makes the result zero, which is the
/// point: a participant with no range of motion has no useful quality score,
/// however consistent they are while not moving.
pub fn geometric_mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut log_sum = 0.0;
    for v in values {
        let c = v.clamp(0.0, 1.0);
        if c <= 0.0 {
            return 0.0;
        }
        log_sum += c.ln();
    }
    (log_sum / values.len() as f64).exp()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn healthy_set_tracks_the_arithmetic_mean() {
        let q = Quality::from_json(&json!({"consistency": 0.8, "rom": 0.85, "smoothness": 0.9}))
            .unwrap();
        assert!((q.average() - 0.85).abs() < 0.01, "got {}", q.average());
    }

    #[test]
    fn one_dead_dimension_collapses_the_aggregate() {
        let q = Quality::from_json(&json!({"consistency": 0.9, "rom": 0.0, "smoothness": 0.9}))
            .unwrap();
        // The arithmetic mean here is exactly the 0.60 check threshold.
        assert_eq!(q.average(), 0.0);
    }

    #[test]
    fn out_of_range_subscores_are_clamped() {
        let q = Quality::from_json(&json!({"consistency": 2.0, "rom": 0.8, "smoothness": -1.0}))
            .unwrap();
        assert!(q.average().is_finite() && (0.0..=1.0).contains(&q.average()));
        assert_eq!(q.consistency, 1.0);
        assert_eq!(q.smoothness, 0.0);
    }

    #[test]
    fn a_missing_subscore_is_not_a_partial_score() {
        assert!(Quality::from_json(&json!({"consistency": 0.8, "rom": 0.9})).is_none());
        assert!(Quality::from_json(&json!({})).is_none());
    }
}
