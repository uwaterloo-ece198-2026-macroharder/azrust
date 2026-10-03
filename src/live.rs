use std::collections::HashMap;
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
    pub last_frame_at: Instant,
    /// Wall-clock twin of `last_frame_at` for API responses.
    pub last_seen: chrono::DateTime<chrono::Utc>,
    pub attention: f32,
    pub dirty: bool,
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
    ) {
        self.update_at(
            participant_id,
            code,
            activity,
            location,
            battery,
            rpe,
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
        now: Instant,
    ) {
        let attention = scorer::score(&scorer::from_activity(&activity, 0));
        let mut map = self.inner.write().expect("live lock poisoned");
        let e = map.entry(participant_id).or_insert_with(|| LiveEntry {
            participant_id,
            code: code.to_string(),
            activity: None,
            location: None,
            battery: None,
            rpe: None,
            last_frame_at: now,
            last_seen: chrono::Utc::now(),
            attention: 0.0,
            dirty: false,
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
        e.last_frame_at = now;
        e.last_seen = chrono::Utc::now();
        e.attention = attention;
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
    pub fn take_dirty(&self) -> Vec<i64> {
        let mut map = match self.inner.write() {
            Ok(m) => m,
            Err(_) => return Vec::new(),
        };
        let mut ids = Vec::new();
        for (id, e) in map.iter_mut() {
            if e.dirty {
                e.dirty = false;
                ids.push(*id);
            }
        }
        ids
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
    for f in &packet.frames {
        if let Some(a) = &f.activity {
            let mut v = serde_json::to_value(a).unwrap_or(serde_json::Value::Null);
            if let Some(b) = f.battery {
                v["battery"] = b.into();
            }
            if let Some(r) = a.rpe {
                rpe = Some(r);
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
    live.update(participant_id, &code, activity, location, battery, rpe);
}
