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
    /// Cumulative reps observed since the active assignment (reset on new
    /// assignment). Complements DB-summed reps when rendering live cards.
    pub assignment_reps: Option<i64>,
    /// Newest band-side frame timestamp (ms) folded into this entry, used to
    /// prevent old offline catch-up frames from overwriting newer live state.
    pub last_frame_ts: Option<i64>,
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
            assignment_reps: None,
            last_frame_ts: None,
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
fn score_entry(e: &mut LiveEntry, stale_secs: u64, block: Option<&str>) {
    let mut input = scorer::from_activity(&e.activity, stale_secs);
    // The latched request outlives the frame that carried it.
    input.request = e.request.as_deref();
    // The latest resting flag separates a deliberate rest from idleness.
    input.resting = e.resting;
    // A band that never received `set_zone` omits the word; derive it from the
    // HR and the bounds we know, so "above zone" still scores.
    input.zone = scorer::effective_zone(&e.activity, e.zone_bounds);
    e.attention = scorer::score_in_block(&input, block);
}

#[derive(Clone, Default)]
pub struct LiveState {
    inner: Arc<RwLock<HashMap<i64, LiveEntry>>>,
    session_block: Arc<RwLock<Option<String>>>,
}

impl LiveState {
    /// Active session phase (`warmup` | `cardio` | `strength` | `cooldown`).
    pub fn session_block(&self) -> Option<String> {
        self.session_block.read().ok().and_then(|g| g.clone())
    }

    /// Update the active session phase and re-score every live participant if
    /// it changed so warm-up/cool-down transitions update the grid & volunteer
    /// queue immediately.
    pub fn set_session_block(&self, block: Option<String>) {
        let changed = {
            let mut cur = self.session_block.write().expect("block lock poisoned");
            if *cur == block {
                false
            } else {
                *cur = block.clone();
                true
            }
        };
        if !changed {
            return;
        }
        let now = Instant::now();
        let mut map = self.inner.write().expect("live lock poisoned");
        for e in map.values_mut() {
            let stale_secs = now.duration_since(e.last_frame_at).as_secs();
            score_entry(e, stale_secs, block.as_deref());
            e.dirty = true;
        }
    }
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
            assignment_reps: None,
            last_frame_ts: None,
            last_frame_at: now,
            last_seen: chrono::Utc::now(),
            attention: 0.0,
            dirty: false,
            stale_emitted: false,
        });
        e.code = code.to_string();
        if let Some(act) = activity {
            if let Some(r) = act.get("reps").and_then(serde_json::Value::as_i64) {
                if r >= 0 {
                    e.assignment_reps = Some(e.assignment_reps.unwrap_or(0) + r);
                }
            }
            e.activity = Some(act);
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
        if let Some(req) = request {
            // Never allow a lower-priority "call" to downgrade an
            // unacknowledged "urgent" request.
            if e.request.as_deref() != Some("urgent") || req == "urgent" {
                e.request = Some(req);
            }
        }
        if resting.is_some() {
            e.resting = resting;
        }
        // Score from the merged live view: the latched request outlives the
        // single activity object that carried it, and the latest resting
        // flag distinguishes deliberate rest from idle.
        let block = self.session_block();
        score_entry(e, 0, block.as_deref());
        e.last_frame_at = now;
        e.last_seen = chrono::Utc::now();
        e.dirty = true;
    }

    /// Clear a latched help request once a human has dealt with it. Returns
    /// whether there was one to clear; the caller re-renders the card and the
    /// broadcast tick re-emits it, so every open grid drops the banner and the
    /// volunteer ranking moves.
    pub fn ack_request(&self, participant_id: i64) -> bool {
        let block = self.session_block();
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
        let stale_secs = Instant::now().duration_since(e.last_frame_at).as_secs();
        score_entry(e, stale_secs, block.as_deref());
        e.dirty = true;
        true
    }

    /// Remember the open session's zone bounds for this participant, so frames
    /// that omit `zone` can still be classified and scored. Re-scores only when
    /// the bounds actually changed: this runs once per packet.
    pub fn set_zone_bounds(&self, participant_id: i64, bounds: Option<(i64, i64)>) {
        let block = self.session_block();
        let mut map = self.inner.write().expect("live lock poisoned");
        let Some(e) = map.get_mut(&participant_id) else {
            return;
        };
        if e.zone_bounds == bounds {
            return;
        }
        e.zone_bounds = bounds;
        let stale_secs = Instant::now().duration_since(e.last_frame_at).as_secs();
        score_entry(e, stale_secs, block.as_deref());
        e.dirty = true;
    }

    /// Mark a live entry dirty so SSE clients re-render it on the next tick
    /// (e.g. after a command ack or assignment change).
    pub fn mark_dirty(&self, participant_id: i64) {
        let mut map = self.inner.write().expect("live lock poisoned");
        if let Some(e) = map.get_mut(&participant_id) {
            e.dirty = true;
        }
    }

    /// Reset cumulative assignment reps and mark dirty when a new exercise is
    /// assigned to this participant.
    pub fn reset_assignment_reps(&self, participant_id: i64) {
        let mut map = self.inner.write().expect("live lock poisoned");
        if let Some(e) = map.get_mut(&participant_id) {
            e.assignment_reps = None;
            e.dirty = true;
        }
    }

    /// Record the newest band-side timestamp folded into this entry.
    pub fn set_last_frame_ts(&self, participant_id: i64, ts: i64) {
        let mut map = self.inner.write().expect("live lock poisoned");
        if let Some(e) = map.get_mut(&participant_id) {
            e.last_frame_ts = Some(ts);
        }
    }

    /// Add extra reps from earlier frames in a multi-frame packet.
    pub fn add_assignment_reps(&self, participant_id: i64, extra_reps: i64) {
        if extra_reps <= 0 {
            return;
        }
        let mut map = self.inner.write().expect("live lock poisoned");
        if let Some(e) = map.get_mut(&participant_id) {
            e.assignment_reps = Some(e.assignment_reps.unwrap_or(0) + extra_reps);
        }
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
        let block = self.session_block();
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
                score_entry(e, if stale { STALE_AFTER_SECS } else { 0 }, block.as_deref());
                ids.push(*id);
            }
        }
        ids
    }

    /// Reset session-scoped latches (help requests, cumulative assignment reps,
    /// zone bounds, RPE, and active phase) when a session starts, ends, or is
    /// cancelled so alerts and counters from one session never leak into the next.
    pub fn reset_session_state(&self) {
        {
            let mut cur = self.session_block.write().expect("block lock poisoned");
            *cur = None;
        }
        let now = Instant::now();
        let mut map = self.inner.write().expect("live lock poisoned");
        for e in map.values_mut() {
            e.request = None;
            e.assignment_reps = None;
            e.zone_bounds = None;
            e.rpe = None;
            if let Some(obj) = e.activity.as_mut().and_then(|a| a.as_object_mut()) {
                obj.remove("request");
            }
            let stale_secs = now.duration_since(e.last_frame_at).as_secs();
            score_entry(e, stale_secs, None);
            e.dirty = true;
        }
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

    #[test]
    fn ack_and_zone_bounds_preserve_stale_attention_weight() {
        let live = LiveState::default();
        let stale_at = Instant::now() - Duration::from_secs(25);
        live.update_at(
            7,
            "P-0007",
            Some(serde_json::json!({"hr": 100})),
            None,
            None,
            None,
            Some("call".to_string()),
            None,
            stale_at,
        );
        // Acking a call on a stale band must preserve the 0.4 stale weight.
        assert!(live.ack_request(7));
        let att = live.get(7).unwrap().attention;
        assert!(
            att >= 0.39,
            "stale attention weight must survive ack_request, got {att}"
        );
        // Setting zone bounds on a stale band must also preserve stale weight.
        live.set_zone_bounds(7, Some((60, 120)));
        let att2 = live.get(7).unwrap().attention;
        assert!(
            att2 >= 0.39,
            "stale attention weight must survive set_zone_bounds, got {att2}"
        );
    }

    #[test]
    fn call_does_not_downgrade_unacknowledged_urgent() {
        let live = LiveState::default();
        live.update(
            7,
            "P-0007",
            Some(serde_json::json!({"hr": 110, "zone": "in"})),
            None,
            None,
            None,
            Some("urgent".to_string()),
            None,
        );
        assert_eq!(live.get(7).unwrap().request.as_deref(), Some("urgent"));
        // A subsequent "call" must not downgrade an unacknowledged "urgent".
        live.update(
            7,
            "P-0007",
            Some(serde_json::json!({"hr": 110, "zone": "in"})),
            None,
            None,
            None,
            Some("call".to_string()),
            None,
        );
        let e = live.get(7).unwrap();
        assert_eq!(e.request.as_deref(), Some("urgent"));
        assert!(e.attention >= 0.89, "urgent score preserved, got {}", e.attention);
    }

    #[test]
    fn reset_session_state_clears_latches_and_preserves_device_presence() {
        let live = LiveState::default();
        live.update(
            7,
            "P-0007",
            Some(serde_json::json!({"hr": 115, "reps": 12, "request": "urgent"})),
            None,
            Some(82),
            Some(7),
            Some("urgent".to_string()),
            Some(false),
        );
        live.set_zone_bounds(7, Some((90, 130)));
        assert!(live.get(7).unwrap().attention >= 0.89);

        live.reset_session_state();
        let e = live.get(7).expect("participant stays in live map");
        assert_eq!(e.request, None);
        assert_eq!(e.assignment_reps, None);
        assert_eq!(e.zone_bounds, None);
        assert_eq!(e.rpe, None);
        assert_eq!(e.battery, Some(82));
        assert!(
            e.activity
                .as_ref()
                .and_then(|a| a.get("request"))
                .is_none(),
            "request stripped from cached activity"
        );
        assert!(e.attention < 0.05, "attention reset after clearing urgent, got {}", e.attention);
        assert!(e.dirty, "marked dirty so SSE grids refresh");
    }

    #[test]
    fn switching_session_block_rescores_live_participants() {
        let live = LiveState::default();
        live.set_session_block(Some("strength".to_string()));
        live.update(
            9,
            "P-0009",
            Some(serde_json::json!({"hr": 80, "zone": "below", "reps": 0, "intensity": 0.0})),
            None,
            None,
            None,
            None,
            Some(false),
        );
        // Strength: below (0.25) + idle (0.3) = 0.55.
        assert!((live.get(9).unwrap().attention - 0.55).abs() < 1e-5);
        let _ = live.take_dirty();

        // Switching to cool-down calms false idle/below-zone alarms immediately.
        live.set_session_block(Some("cooldown".to_string()));
        let e = live.get(9).unwrap();
        assert_eq!(e.attention, 0.0);
        assert!(e.dirty, "block change marks entries dirty for SSE");
    }
}

/// Fold one stored packet into live state (shared by HTTP + WS ingest).
/// Unlinked packets never reach here; missing participant rows are skipped.
/// Returns the open session's target zone bounds for this participant (if any)
/// so the caller can derive effective zones for cue dispatch without a second
/// DB query.
pub async fn record_packet(
    pool: &sqlx::PgPool,
    live: &LiveState,
    participant_id: i64,
    packet: &FramesPacket,
) -> Option<(i64, i64)> {
    let code: Option<String> =
        sqlx::query_scalar("SELECT code FROM participants WHERE id=$1")
            .bind(participant_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .flatten();
    let Some(code) = code else { return None };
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
    let bounds_i64 = bounds.map(|(lo, hi)| (i64::from(lo), i64::from(hi)));
    // Keep LiveState's phase synced with the open session (handles server restarts).
    let open_block: Option<String> = sqlx::query_scalar::<_, Option<String>>(
        "SELECT block FROM sessions WHERE ended_at IS NULL LIMIT 1",
    )
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .flatten();
    live.set_session_block(open_block);
    let mut activity = None;
    let mut location = None;
    let mut battery = None;
    let mut rpe = None;
    let mut request: Option<String> = None;
    let mut resting: Option<bool> = None;
    let mut total_packet_reps = 0i64;
    let mut last_activity_reps = 0i64;
    let mut max_ts: Option<i64> = None;
    for f in &packet.frames {
        max_ts = Some(max_ts.map_or(f.ts, |m| m.max(f.ts)));
        if let Some(a) = &f.activity {
            let mut v = serde_json::to_value(a).unwrap_or(serde_json::Value::Null);
            if let Some(b) = f.battery {
                v["battery"] = b.into();
            }
            if let Some(r) = a.rpe {
                rpe = Some(r);
            }
            if let Some(req) = a.request.as_deref() {
                if request.as_deref() != Some("urgent") || req == "urgent" {
                    request = Some(req.to_string());
                }
            }
            if a.resting.is_some() {
                resting = a.resting;
            }
            if let Some(reps) = a.reps {
                if reps > 0 {
                    total_packet_reps += reps;
                    last_activity_reps = reps;
                } else {
                    last_activity_reps = 0;
                }
            } else {
                last_activity_reps = 0;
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
    // `update` already folded the final activity's reps; add any earlier
    // frames in this batch so multi-frame packets don't under-count.
    let earlier_reps = total_packet_reps - last_activity_reps;
    if earlier_reps > 0 {
        live.add_assignment_reps(participant_id, earlier_reps);
    }
    if let Some(ts) = max_ts {
        live.set_last_frame_ts(participant_id, ts);
    }
    // After the update, so the entry exists: this re-scores with the derived
    // zone when the bounds are new, and is a no-op when they are unchanged.
    live.set_zone_bounds(participant_id, bounds_i64);
    bounds_i64
}
