use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Quality {
    pub consistency: f64,
    pub rom: f64,
    pub smoothness: f64,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Activity {
    pub hr: Option<i64>,
    pub zone: Option<String>,
    pub reps: Option<i64>,
    pub intensity: Option<f64>,
    pub rpe: Option<i64>,
    pub quality: Option<Quality>,
    /// Additive MacroBand fields (band sends `resting` on every frame,
    /// `request` only on the frame carrying a call/urgent press).
    /// Old bands omit them; old servers ignore them (Protocol §1).
    #[serde(default)]
    pub resting: Option<bool>,
    #[serde(default)]
    pub request: Option<String>,
    /// Algorithm version for `intensity`/`quality` (MacroBand
    /// `docs/ACTIVITY_SCORING.md` §1), e.g. `"q1"`. Additive: old bands omit
    /// it, old servers ignore it, and stored history stays interpretable when
    /// the metric definitions change. Never reused for different math.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alg: Option<String>,
    /// Seconds of this window spent holding still (plank, wall sit, stretch)
    /// or moving (carry), for exercises tracked by time instead of reps
    /// (MacroBand ACTIVITY_SCORING §5.5). Additive: old bands omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timed_s: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Fix {
    pub dt: i64,
    pub lat: f64,
    pub lon: f64,
    pub acc: Option<f64>,
    pub src: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Location {
    pub fixes: Vec<Fix>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Frame {
    pub seq: i64,
    pub ts: i64,
    pub dur: i64,
    pub v: i64,
    pub battery: Option<i64>,
    pub activity: Option<Activity>,
    pub location: Option<Location>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct FramesPacket {
    pub boot_id: i64,
    pub frames: Vec<Frame>,
}

/// Device → server messages (Protocol §3.1).
/// Unknown `type` values map to `Ignored` so newer bands never break this server.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(tag = "type")]
pub enum DeviceMessage {
    #[serde(rename = "hello")]
    Hello {
        boot_id: i64,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        token: Option<String>,
    },
    #[serde(rename = "frames")]
    Frames { boot_id: i64, frames: Vec<Frame> },
    #[serde(rename = "command_ack")]
    CommandAck {
        cmd_id: i64,
        status: CommandAckStatus,
    },
    #[serde(other)]
    Ignored,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CommandAckStatus {
    Applied,
    Ignored,
    Error,
}

/// A server-to-device command body (Protocol §3.2).
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(tag = "cmd")]
pub enum Command {
    #[serde(rename = "set_block")]
    SetBlock { block: String },
    #[serde(rename = "set_zone")]
    SetZone { low_bpm: i64, high_bpm: i64 },
    #[serde(rename = "set_exercise")]
    SetExercise {
        exercise: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        category: Option<String>,
        /// How the band measures the exercise: `reps`, `hold`, `timed` or
        /// `none`. Omitted means "the category's default" (MacroBand
        /// ACTIVITY_SCORING §5.3). Additive: older bands ignore it.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        tracking: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        target_reps: Option<i64>,
    },
    #[serde(rename = "cue")]
    Cue { kind: String },
}

pub const CUE_OVER_ZONE: &str = "over_zone";
pub const CUE_EASE_OFF: &str = "ease_off";
pub const CUE_HELP_ACK: &str = "help_ack";

/// Server → device/client messages (Protocol §3.2).
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(tag = "type")]
pub enum ServerMessage {
    #[serde(rename = "welcome")]
    Welcome {
        server_time: i64,
        acked_seq: Option<i64>,
    },
    #[serde(rename = "ack")]
    Ack {
        boot_id: i64,
        acked_seq: i64,
        server_time: i64,
    },
    #[serde(rename = "command")]
    Command { cmd_id: i64, #[serde(flatten)] cmd: Command },
    #[serde(rename = "error")]
    Error { code: String, message: String },
}

// Whole-packet validation per API spec §1 + v3 delta.
// Any failure rejects the entire packet (422); the caller maps Err -> invalid_frame.
// Unknown frame `v` is stored, not rejected (ARCHITECTURE §5.5 evolvability).
pub fn validate(packet: &FramesPacket, now_ms: i64) -> Result<(), String> {
    if packet.frames.len() > 100 {
        return Err("too many frames (max 100)".to_string());
    }
    let mut prev_seq: Option<i64> = None;
    for (i, f) in packet.frames.iter().enumerate() {
        if f.v != 2 {
            tracing::warn!(frame = i, v = f.v, "unknown frame schema version, storing as-sent");
        }
        if let Some(prev) = prev_seq {
            if f.seq <= prev {
                return Err(format!("frames[{i}].seq is not increasing"));
            }
        }
        prev_seq = Some(f.seq);
        if !(1000..=60000).contains(&f.dur) {
            return Err(format!("frames[{i}].dur out of range 1000-60000"));
        }
        if chrono::DateTime::from_timestamp_millis(f.ts).is_none() {
            return Err(format!("frames[{i}].ts out of valid timestamp range"));
        }
        if f.ts > now_ms + 60_000 {
            return Err(format!("frames[{i}].ts more than 60s in the future"));
        }
        if let Some(b) = f.battery {
            if !(0..=100).contains(&b) {
                return Err(format!("frames[{i}].battery out of range 0-100"));
            }
        }
        if let Some(a) = &f.activity {
            if let Some(hr) = a.hr {
                if hr <= 0 {
                    return Err(format!("frames[{i}].activity.hr must be positive"));
                }
            }
            if let Some(z) = &a.zone {
                if z != "below" && z != "in" && z != "above" {
                    return Err(format!("frames[{i}].activity.zone must be below|in|above"));
                }
            }
            if let Some(rpe) = a.rpe {
                if !(1..=10).contains(&rpe) {
                    return Err(format!("frames[{i}].activity.rpe out of range 1-10"));
                }
            }
            if let Some(req) = a.request.as_deref() {
                if req != "call" && req != "urgent" {
                    return Err(format!(
                        "frames[{i}].activity.request must be call|urgent"
                    ));
                }
            }
            if let Some(t) = a.timed_s {
                // Never more than the window it describes.
                let max = f.dur as f64 / 1000.0;
                if !t.is_finite() || !(0.0..=max).contains(&t) {
                    return Err(format!(
                        "frames[{i}].activity.timed_s out of range 0-{max}"
                    ));
                }
            }
            if let Some(q) = &a.quality {
                for (name, v) in [
                    ("consistency", q.consistency),
                    ("rom", q.rom),
                    ("smoothness", q.smoothness),
                ] {
                    if !(0.0..=1.0).contains(&v) {
                        return Err(format!(
                            "frames[{i}].activity.quality.{name} out of range 0-1"
                        ));
                    }
                }
            }
            // Algorithm tags are opaque to this server, but a bounded, boring
            // charset keeps logs and exports clean. Unknown *values* are fine
            // (newer band, same server); only malformed ones are rejected.
            if let Some(alg) = a.alg.as_deref() {
                let ok = (1..=16).contains(&alg.len())
                    && alg.bytes().all(|c| {
                        c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c)
                    });
                if !ok {
                    return Err(format!(
                        "frames[{i}].activity.alg must be 1-16 chars of [a-z0-9._-]"
                    ));
                }
            }
        }
        if let Some(l) = &f.location {
            if l.fixes.len() > 20 {
                return Err(format!("frames[{i}].location too many fixes (max 20)"));
            }
            for (j, fix) in l.fixes.iter().enumerate() {
                if !(-90.0..=90.0).contains(&fix.lat) {
                    return Err(format!("frames[{i}].location.fixes[{j}].lat out of range"));
                }
                if !(-180.0..=180.0).contains(&fix.lon) {
                    return Err(format!("frames[{i}].location.fixes[{j}].lon out of range"));
                }
            }
        }
    }
    Ok(())
}
