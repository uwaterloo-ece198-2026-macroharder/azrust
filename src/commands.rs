use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::protocol::{Command, CommandAckStatus, ServerMessage, CUE_EASE_OFF, CUE_OVER_ZONE};

/// Minimum interval between repeated `over_zone` cues while a participant
/// remains above their target HR zone (prevents buzzing on every 5 s frame).
pub const OVER_ZONE_COOLDOWN: Duration = Duration::from_secs(30);

/// A command waiting for a band that is currently offline. Flushed in order
/// on the next WebSocket connection, or drained by the app relay via
/// `GET /api/device/commands` / piggybacked on `POST /api/ingest` and
/// written to the band's BLE `command` characteristic (Protocol §5-§6.2).
#[derive(Clone, Debug)]
pub struct PendingCmd {
    pub cmd_id: i64,
    pub cmd: Command,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Dispatch {
    Sent,
    Queued,
}

/// Kind of instructor-facing command last sent to a band (used to render clear
/// sync feedback on cards and detail panels instead of raw "acked applied").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmdKind {
    Exercise,
    Zone,
    Block,
}

impl CmdKind {
    fn from_command(cmd: &Command) -> Option<Self> {
        match cmd {
            Command::SetExercise { .. } => Some(Self::Exercise),
            Command::SetZone { .. } => Some(Self::Zone),
            Command::SetBlock { .. } => Some(Self::Block),
            Command::Cue { .. } => None,
        }
    }
}

struct Slot {
    watcher: watch::Sender<u64>,
    tx: Option<tokio::sync::mpsc::UnboundedSender<ServerMessage>>,
    pending: VecDeque<PendingCmd>,
    last_ack: Option<(i64, CommandAckStatus)>,
    last_cmd_id: Option<i64>,
    last_cmd_kind: Option<CmdKind>,
    last_zone: Option<String>,
    last_over_zone_cue: Option<Instant>,
}

impl Slot {
    fn new() -> Self {
        let (watcher, _) = watch::channel(0);
        Self {
            watcher,
            tx: None,
            pending: VecDeque::new(),
            last_ack: None,
            last_cmd_id: None,
            last_cmd_kind: None,
            last_zone: None,
            last_over_zone_cue: None,
        }
    }
}

/// Device connection + command registry (Backend §4.6, ARCHITECTURE §4.3).
/// Single live socket per device; newer connections revoke older ones (4409).
/// All critical sections are tiny and never cross an await, so a plain
/// std mutex keeps every method synchronous.
#[derive(Clone)]
pub struct CmdRegistry {
    inner: Arc<Mutex<HashMap<i64, Slot>>>,
    next_id: Arc<AtomicI64>,
}

impl Default for CmdRegistry {
    fn default() -> Self {
        // Seed cmd_id from wall clock inside positive i32 range so server
        // restarts do not collide with the band's 16-entry int32_t dedup
        // ring buffer (MacroBand band_protocol.cpp::g_recent_cmds).
        let centis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| (d.as_millis() / 10) as u64)
            .unwrap_or(0);
        let seed = ((centis % 100_000_000) * 10) as i64;
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            next_id: Arc::new(AtomicI64::new(seed)),
        }
    }
}

impl CmdRegistry {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Slot>> {
        self.inner.lock().expect("registry lock poisoned")
    }

    pub fn connect(
        &self,
        device_id: i64,
    ) -> (
        watch::Receiver<u64>,
        tokio::sync::mpsc::UnboundedReceiver<ServerMessage>,
    ) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut map = self.lock();
        let slot = map.entry(device_id).or_insert_with(Slot::new);
        slot.watcher.send_modify(|g| *g += 1);
        slot.tx = Some(tx);
        (slot.watcher.subscribe(), rx)
    }

    /// Commands queued while offline, oldest first. Called once per connect.
    pub fn take_pending(&self, device_id: i64) -> Vec<PendingCmd> {
        self.lock()
            .get_mut(&device_id)
            .map(|s| s.pending.drain(..).collect())
            .unwrap_or_default()
    }

    pub fn next_cmd_id(&self) -> i64 {
        self.next_id.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Push to the live socket when connected, else queue for the next
    /// connection. Returns the cmd_id the device will echo in `command_ack`.
    pub fn dispatch(&self, device_id: i64, cmd: Command) -> (i64, Dispatch) {
        let cmd_id = self.next_cmd_id();
        let mut map = self.lock();
        let slot = map.entry(device_id).or_insert_with(Slot::new);
        if let Some(kind) = CmdKind::from_command(&cmd) {
            slot.last_cmd_id = Some(cmd_id);
            slot.last_cmd_kind = Some(kind);
        }
        let msg = || ServerMessage::Command {
            cmd_id,
            cmd: cmd.clone(),
        };
        if slot
            .tx
            .as_ref()
            .is_some_and(|tx| tx.send(msg()).is_ok())
        {
            (cmd_id, Dispatch::Sent)
        } else {
            slot.tx = None;
            slot.pending.push_back(PendingCmd { cmd_id, cmd });
            (cmd_id, Dispatch::Queued)
        }
    }

    /// Evaluate HR-zone transitions for cue dispatch (A4):
    /// - Entering `"above"` emits `"over_zone"` immediately.
    /// - Remaining `"above"` emits `"over_zone"` at most once per
    ///   [`OVER_ZONE_COOLDOWN`] (30 s).
    /// - Leaving `"above"` back to `"in"` or `"below"` emits `"ease_off"`.
    /// - `None` (missing/unknown zone) leaves the last known zone untouched.
    pub fn evaluate_zone_cue(
        &self,
        device_id: i64,
        zone: Option<&str>,
        now: Instant,
    ) -> Option<&'static str> {
        let zone = zone?;
        let mut map = self.lock();
        let slot = map.entry(device_id).or_insert_with(Slot::new);
        let prev = slot.last_zone.as_deref();
        match zone {
            "above" => {
                let entering = prev != Some("above");
                let cooled_down = slot
                    .last_over_zone_cue
                    .is_none_or(|t| now.saturating_duration_since(t) >= OVER_ZONE_COOLDOWN);
                slot.last_zone = Some("above".to_string());
                if entering || cooled_down {
                    slot.last_over_zone_cue = Some(now);
                    Some(CUE_OVER_ZONE)
                } else {
                    None
                }
            }
            "in" | "below" => {
                let was_above = prev == Some("above");
                slot.last_zone = Some(zone.to_string());
                if was_above {
                    slot.last_over_zone_cue = None;
                    Some(CUE_EASE_OFF)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub fn record_ack(&self, device_id: i64, cmd_id: i64, status: CommandAckStatus) {
        let mut map = self.lock();
        let slot = map.entry(device_id).or_insert_with(Slot::new);
        slot.last_ack = Some((cmd_id, status));
    }

    /// Last `command_ack` seen from a device (drives the assign-response UX).
    pub fn last_ack(&self, device_id: i64) -> Option<(i64, CommandAckStatus)> {
        self.lock()
            .get(&device_id)
            .and_then(|s| s.last_ack)
    }

    /// Kind + status of the last ack when it acknowledges the latest non-cue
    /// command dispatched to this device (avoids showing stale acks after a
    /// newer send).
    pub fn latest_ack(&self, device_id: i64) -> Option<(Option<CmdKind>, CommandAckStatus)> {
        let map = self.lock();
        let slot = map.get(&device_id)?;
        let (ack_id, status) = slot.last_ack?;
        match slot.last_cmd_id {
            Some(last_id) if last_id != ack_id => None,
            Some(_) => Some((slot.last_cmd_kind, status)),
            None => Some((None, status)),
        }
    }

    /// Status of the last ack when it acknowledges the latest non-cue command
    /// dispatched to this device (avoids showing stale acks after a newer send).
    pub fn latest_ack_status(&self, device_id: i64) -> Option<CommandAckStatus> {
        self.latest_ack(device_id).map(|(_, status)| status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zone_cue_rate_limits_over_zone_and_emits_ease_off() {
        let reg = CmdRegistry::default();
        let t0 = Instant::now();
        // Entering above -> over_zone immediately.
        assert_eq!(reg.evaluate_zone_cue(1, Some("above"), t0), Some(CUE_OVER_ZONE));
        // Staying above 5s later -> suppressed by 30s cooldown.
        assert_eq!(
            reg.evaluate_zone_cue(1, Some("above"), t0 + Duration::from_secs(5)),
            None
        );
        // Staying above 31s later -> re-emits over_zone.
        assert_eq!(
            reg.evaluate_zone_cue(1, Some("above"), t0 + Duration::from_secs(31)),
            Some(CUE_OVER_ZONE)
        );
        // Returning to in -> emits ease_off once.
        assert_eq!(
            reg.evaluate_zone_cue(1, Some("in"), t0 + Duration::from_secs(36)),
            Some(CUE_EASE_OFF)
        );
        // Staying in -> quiet.
        assert_eq!(
            reg.evaluate_zone_cue(1, Some("in"), t0 + Duration::from_secs(41)),
            None
        );
        // Re-entering above -> immediately emits over_zone again.
        assert_eq!(
            reg.evaluate_zone_cue(1, Some("above"), t0 + Duration::from_secs(46)),
            Some(CUE_OVER_ZONE)
        );
        // Missing zone (weak signal) does not clear "above" prematurely.
        assert_eq!(
            reg.evaluate_zone_cue(1, None, t0 + Duration::from_secs(50)),
            None
        );
        // Dropping to below from above -> emits ease_off.
        assert_eq!(
            reg.evaluate_zone_cue(1, Some("below"), t0 + Duration::from_secs(55)),
            Some(CUE_EASE_OFF)
        );
    }

    #[test]
    fn latest_ack_tracks_command_kind_and_clears_when_superseded() {
        let reg = CmdRegistry::default();
        let (z_id, _) = reg.dispatch(1, Command::SetZone { low_bpm: 100, high_bpm: 140 });
        assert_eq!(reg.latest_ack(1), None);

        reg.record_ack(1, z_id, CommandAckStatus::Applied);
        assert_eq!(reg.latest_ack(1), Some((Some(CmdKind::Zone), CommandAckStatus::Applied)));

        // Cue commands do not clear or overwrite the instructor command ack.
        let _ = reg.dispatch(1, Command::Cue { kind: CUE_OVER_ZONE.to_string() });
        assert_eq!(reg.latest_ack(1), Some((Some(CmdKind::Zone), CommandAckStatus::Applied)));

        // A newer instructor command clears the old ack until it is acked itself.
        let (ex_id, _) = reg.dispatch(
            1,
            Command::SetExercise {
                exercise: "Squat".to_string(),
                category: None,
                tracking: None,
                target_reps: Some(12),
            },
        );
        assert_eq!(reg.latest_ack(1), None);

        reg.record_ack(1, ex_id, CommandAckStatus::Applied);
        assert_eq!(
            reg.latest_ack(1),
            Some((Some(CmdKind::Exercise), CommandAckStatus::Applied))
        );
    }

    #[test]
    fn cmd_ids_are_positive_monotonic_and_fit_band_int32() {
        let reg = CmdRegistry::default();
        let a = reg.next_cmd_id();
        let b = reg.next_cmd_id();
        assert!(a >= 1, "cmd_id must be positive, got {a}");
        assert_eq!(b, a + 1, "cmd_id must increment monotonically");
        assert!(
            b < i32::MAX as i64,
            "cmd_id must fit in MacroBand int32_t, got {b}"
        );
    }
}
