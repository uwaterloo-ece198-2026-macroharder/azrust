use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use crate::protocol::FramesPacket;
use crate::scorer::{self, STALE_AFTER_SECS};

/// Latest per-participant dashboard state (Backend §2, ARCHITECTURE §4).
/// Staleness is derived at read time; attention is scored at update time.
#[derive(Clone, Debug)]
pub struct LiveEntry {
    pub participant_id: i64,
    pub code: String,
    pub activity: Option<serde_json::Value>,
    pub location: Option<serde_json::Value>,
    pub battery: Option<i64>,
    pub rpe: Option<i64>,
    /// Latched help request (`call`/`urgent`): the band sends it on one frame
    /// only, and a later frame without the field must not clear it — a request
    /// that vanished before anyone read it would be worse than none. It clears
    /// when an instructor acknowledges it (`ack_request`), never on its own.
    pub request: Option<String>,
    /// Latest deliberate-rest flag (the band sends it on every frame).
    pub resting: Option<bool>,
    /// Target zone for the open session, cached so a frame that omits `zone`
    /// can still be classified (protocol §2.2: the server derives it).
    pub zone_bounds: Option<(i64, i64)>,
    pub last_frame_at: Instant,
    /// Wall-clock twin of `last_frame_at` for API responses.
    pub last_seen: chrono::DateTime<chrono::Utc>,
    pub attention: f32,
    pub dirty: bool,
    /// Staleness last announced to SSE clients. Lets the broadcast tick
    /// re-emit a card when it flips fresh→stale with no new frames —
    /// otherwise a disconnected device would never render as stale.
    pub stale_emitted: bool,
}

impl LiveEntry {
    pub fn is_stale(&self, now: Instant) -> bool {
        now.duration_since(self.last_frame_at).as_secs() >= STALE_AFTER_SECS
    }

    /// An entry for a participant that has not reported this boot. Pages render
    /// "no data" from this rather than a 404, so one shared constructor keeps
    /// every one of them consistent — the literal used to be copied into four
    /// call sites.
    pub fn placeholder(participant_id: i64, code: &str) -> LiveEntry {
        LiveEntry {
            participant_id,
            code: code.to_string(),
            activity: None,
            location: None,
            battery: None,
            rpe: None,
            request: None,
            resting: None,
            zone_bounds: None,
            last_frame_at: Instant::now(),
            last_seen: chrono::Utc::now(),
            attention: 0.0,
            dirty: false,
            stale_emitted: false,
        }
    }
}

/// Recompute attention from an entry's merged view.
///
/// One function for every caller — a new frame, an acknowledged request, a
/// stale flip — because three copies of this logic is how a card ends up
/// scoring differently from the list it sits in.
fn score_entry(e: &mut LiveEntry, stale_secs: u64) {
    let mut input = scorer::from_activity(&e.activity, stale_secs);
    // The latched request outlives the frame that carried it.
    input.request = e.request.as_deref();
    // The latest resting flag separates a deliberate rest from idleness.
    input.resting = e.resting;
    // A band that never received `set_zone` omits the word; derive it from the
    // HR and the bounds we know, so "above zone" still scores.
    if input.zone.is_none() {
        if let Some((low, high)) = e.zone_bounds {
            let hr = e
                .activity
                .as_ref()
                .and_then(|a| a.get("hr"))
                .and_then(serde_json::Value::as_i64);
            input.zone = scorer::zone_word(hr, Some(low), Some(high));
        }
    }
    e.attention = scorer::score(&input);
}

#[derive(Clone, Default)]
pub struct LiveState {
    inner: Arc<RwLock<HashMap<i64, LiveEntry>>>,
}

impl LiveState {
    pub fn update(
        &self,
        participant_id: i64,
        code: &str,
        activity: Option<serde_json::Value>,
        location: Option<serde_json::Value>,
        battery: Option<i64>,
        rpe: Option<i64>,
        request: Option<String>,
        resting: Option<bool>,
    ) {
        self.update_at(
            participant_id,
            code,
            activity,
            location,
            battery,
            rpe,
            request,
            resting,
            Instant::now(),
        );
    }

    pub fn update_at(
        &self,
        participant_id: i64,
        code: &str,
        activity: Option<serde_json::Value>,
        location: Option<serde_json::Value>,
        battery: Option<i64>,
        rpe: Option<i64>,
        request: Option<String>,
        resting: Option<bool>,
        now: Instant,
    ) {
        let mut map = self.inner.write().expect("live lock poisoned");
        let e = map.entry(participant_id).or_insert_with(|| LiveEntry {
            participant_id,
            code: code.to_string(),
            activity: None,
            location: None,
            battery: None,
            rpe: None,
            request: None,
            resting: None,
            zone_bounds: None,
            last_frame_at: now,
            last_seen: chrono::Utc::now(),
            attention: 0.0,
            dirty: false,
            stale_emitted: false,
        });
        e.code = code.to_string();
        if activity.is_some() {
            e.activity = activity;
        }
        if location.is_some() {
            e.location = location;
        }
        if battery.is_some() {
            e.battery = battery;
        }
        if rpe.is_some() {
            e.rpe = rpe;
        }
        if request.is_some() {
            e.request = request;
        }
        if resting.is_some() {
            e.resting = resting;
        }
        // Score from the merged live view: the latched request outlives the
        // single activity object that carried it, and the latest resting
        // flag distinguishes deliberate rest from idle.
        score_entry(e, 0);
        e.last_frame_at = now;
        e.last_seen = chrono::Utc::now();
        e.dirty = true;
    }

    /// Clear a latched help request once a human has dealt with it. Returns
    /// whether there was one to clear; the caller re-renders the card and the
    /// broadcast tick re-emits it, so every open grid drops the banner and the
    /// volunteer ranking moves.
    pub fn ack_request(&self, participant_id: i64) -> bool {
        let mut map = self.inner.write().expect("live lock poisoned");
        let Some(e) = map.get_mut(&participant_id) else {
            return false;
        };
        if e.request.is_none() {
            return false;
        }
        e.request = None;
        // The latest activity object still carries the field the band sent on
        // that one frame, and the card falls back to it when the latch is
        // empty — so the banner would come straight back. Strip it from the
        // live copy only: the stored record keeps what the band actually sent.
        if let Some(map) = e.activity.as_mut().and_then(|a| a.as_object_mut()) {
            map.remove("request");
        }
        score_entry(e, 0);
        e.dirty = true;
        true
    }

    /// Remember the open session's zone bounds for this participant, so frames
    /// that omit `zone` can still be classified and scored. Re-scores only when
    /// the bounds actually changed: this runs once per packet.
    pub fn set_zone_bounds(&self, participant_id: i64, bounds: Option<(i64, i64)>) {
        let mut map = self.inner.write().expect("live lock poisoned");
        let Some(e) = map.get_mut(&participant_id) else {
            return;
        };
        if e.zone_bounds == bounds {
            return;
        }
        e.zone_bounds = bounds;
        score_entry(e, 0);
        e.dirty = true;
    }

    pub fn get(&self, participant_id: i64) -> Option<LiveEntry> {
        self.inner.read().ok()?.get(&participant_id).cloned()
    }

    pub fn snapshot(&self) -> Vec<LiveEntry> {
        self.inner
            .read()
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Collect dirty ids and clear flags (called once per broadcast tick).
    /// Entries also qualify when their *staleness* flipped since the last
    /// drain with no new frames (fresh→stale on disconnect): staleness is
    /// derived at render time, so without this nothing would ever re-render
    /// a silent device into its stale state.
    pub fn take_dirty(&self) -> Vec<i64> {
        let now = Instant::now();
        let mut map = match self.inner.write() {
            Ok(m) => m,
            Err(_) => return Vec::new(),
        };
        let mut ids = Vec::new();
        for (id, e) in map.iter_mut() {
            let stale = e.is_stale(now);
            if e.dirty {
                e.dirty = false;
                e.stale_emitted = stale;
                ids.push(*id);
            } else if stale != e.stale_emitted {
                e.stale_emitted = stale;
                // A band that stopped reporting is exactly the case the stale
                // weight exists for, and nothing else re-scores it: without
                // this a dead band keeps its last attention value and sits at
                // the bottom of the volunteer list, which is the opposite of
                // what it should do.
                score_entry(e, if stale { STALE_AFTER_SECS } else { 0 });
                ids.push(*id);
            }
        }
        ids
    }

    /// Current participant id set (membership tracking for snapshots).
    pub fn ids(&self) -> HashSet<i64> {
        self.inner
            .read()
            .map(|m| m.keys().copied().collect())
            .unwrap_or_default()
    }

    /// Test hook: age an entry without new frames (drives stale-flip tests).
    #[cfg(test)]
    pub fn set_last_frame_at(&self, participant_id: i64, at: Instant) {
        if let Ok(mut map) = self.inner.write() {
            if let Some(e) = map.get_mut(&participant_id) {
                e.last_frame_at = at;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A band that has not received `set_zone` omits the word; the server
    /// derives it, so "above zone" still scores even before the band echoes it.
    #[test]
    fn zone_is_derived_when_the_frame_omits_it() {
        let live = LiveState::default();
        let activity = serde_json::json!({"hr": 130});
        live.update(7, "P-0007", Some(activity), None, None, None, None, None);
        assert!(
            live.get(7).unwrap().attention < 0.05,
            "no zone known yet means no zone weight"
        );
        live.set_zone_bounds(7, Some((60, 120)));
        let e = live.get(7).unwrap();
        assert!(
            e.attention >= 0.5,
            "130 bpm against 60-120 is above zone, got {}",
            e.attention
        );
        // Inside the zone and otherwise quiet: back to zero.
        live.update(
            7,
            "P-0007",
            Some(serde_json::json!({"hr": 94})),
            None,
            None,
            None,
            None,
            None,
        );
        assert!(live.get(7).unwrap().attention < 0.05, "94 bpm is in zone");
    }

    /// A device that goes silent must re-emit once it flips fresh→stale,
    /// with no new frames arriving — otherwise the grid never marks it.
    #[test]
    fn stale_flip_rebroadcasts_without_new_frames() {
        let live = LiveState::default();
        live.update(7, "P-0007", None, None, None, None, None, None);
        assert_eq!(live.take_dirty(), vec![7]);
        assert!(live.take_dirty().is_empty(), "quiet while fresh");
        // silence: 20s pass, no frames
        live.set_last_frame_at(7, Instant::now() - Duration::from_secs(20));
        assert_eq!(live.take_dirty(), vec![7], "stale flip re-emits");
        assert!(
            live.take_dirty().is_empty(),
            "announced once, then quiet again"
        );
        // and the flip is scored, not just broadcast: a dead band has to climb
        // the volunteer list, not keep its last value
        let e = live.get(7).expect("entry");
        assert!(
            e.attention >= 0.4,
            "stale adds its weight, got {}",
            e.attention
        );
    }

    #[test]
    fn acking_a_call_clears_it_and_drops_the_score() {
        let live = LiveState::default();
        live.update_at(
            7,
            "P-0007",
            Some(serde_json::json!({"hr": 120, "zone": "in"})),
            None,
            None,
            None,
            Some("call".to_string()),
            None,
            Instant::now(),
        );
        assert!(live.get(7).unwrap().attention >= 0.7, "call tops the score");
        assert!(live.ack_request(7), "the call was latched");
        let e = live.get(7).unwrap();
        assert!(e.request.is_none(), "banner is gone");
        assert!(
            e.attention < 0.05,
            "back to a quiet card, got {}",
            e.attention
        );
        assert!(!live.ack_request(7), "acking twice is a no-op");
        assert!(!live.ack_request(999), "unknown participant is a no-op");
    }

    #[test]
    fn fresh_update_after_stale_announces_fresh() {
        let live = LiveState::default();
        live.update_at(
            7,
            "P-0007",
            None,
            None,
            None,
            None,
            None,
            None,
            Instant::now() - Duration::from_secs(20),
        );
        assert_eq!(live.take_dirty(), vec![7]);
        live.update(7, "P-0007", None, None, None, None, None, None);
        assert_eq!(live.take_dirty(), vec![7], "fresh frames re-emit");
        assert!(live.take_dirty().is_empty());
    }
}

/// Fold one stored packet into live state (shared by HTTP + WS ingest).
/// Unlinked packets never reach here; missing participant rows are skipped.
pub async fn record_packet(
    pool: &sqlx::PgPool,
    live: &LiveState,
    participant_id: i64,
    packet: &FramesPacket,
) {
    let code: Option<String> =
        sqlx::query_scalar("SELECT code FROM participants WHERE id=$1")
            .bind(participant_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .flatten();
    let Some(code) = code else { return };
    // Target zone for the open session: a band that has not received
    // `set_zone` omits the word, and the server derives it from this.
    let bounds: Option<(i32, i32)> = sqlx::query_as(
        "SELECT z.low_bpm, z.high_bpm
           FROM session_zones z
           JOIN sessions s ON s.id = z.session_id
          WHERE s.ended_at IS NULL AND z.participant_id = $1
          LIMIT 1",
    )
    .bind(participant_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let mut activity = None;
    let mut location = None;
    let mut battery = None;
    let mut rpe = None;
    let mut request: Option<String> = None;
    let mut resting: Option<bool> = None;
    for f in &packet.frames {
        if let Some(a) = &f.activity {
            let mut v = serde_json::to_value(a).unwrap_or(serde_json::Value::Null);
            if let Some(b) = f.battery {
                v["battery"] = b.into();
            }
            if let Some(r) = a.rpe {
                rpe = Some(r);
            }
            if let Some(req) = a.request.as_deref() {
                request = Some(req.to_string());
            }
            if a.resting.is_some() {
                resting = a.resting;
            }
            activity = Some(v);
        }
        if let Some(l) = &f.location {
            location = Some(serde_json::to_value(l).unwrap_or(serde_json::Value::Null));
        }
        if f.battery.is_some() {
            battery = f.battery;
        }
    }
    live.update(
        participant_id,
        &code,
        activity,
        location,
        battery,
        rpe,
        request,
        resting,
    );
    // After the update, so the entry exists: this re-scores with the derived
    // zone when the bounds are new, and is a no-op when they are unchanged.
    live.set_zone_bounds(
        participant_id,
        bounds.map(|(lo, hi)| (i64::from(lo), i64::from(hi))),
    );
}
