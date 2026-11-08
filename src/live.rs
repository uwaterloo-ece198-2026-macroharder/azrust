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
    /// Latched help request (`call`/`urgent`): the band sends it on one
    /// frame only, but the grid must keep flagging it until the session
    /// ends. Never cleared by a later frame without the field.
    pub request: Option<String>,
    /// Latest deliberate-rest flag (the band sends it on every frame).
    pub resting: Option<bool>,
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
        let mut input = scorer::from_activity(&e.activity, 0);
        input.request = e.request.as_deref();
        input.resting = e.resting;
        e.attention = scorer::score(&input);
        e.last_frame_at = now;
        e.last_seen = chrono::Utc::now();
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
}
