use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::watch;

use crate::protocol::{Command, CommandAckStatus, ServerMessage};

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

struct Slot {
    watcher: watch::Sender<u64>,
    tx: Option<tokio::sync::mpsc::UnboundedSender<ServerMessage>>,
    pending: VecDeque<PendingCmd>,
    last_ack: Option<(i64, CommandAckStatus)>,
}

/// Device connection + command registry (Backend §4.6, ARCHITECTURE §4.3).
/// Single live socket per device; newer connections revoke older ones (4409).
/// All critical sections are tiny and never cross an await, so a plain
/// std mutex keeps every method synchronous.
#[derive(Clone, Default)]
pub struct CmdRegistry {
    inner: Arc<Mutex<HashMap<i64, Slot>>>,
    next_id: Arc<AtomicI64>,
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
        let slot = map.entry(device_id).or_insert_with(|| {
            let (watcher, _) = watch::channel(0);
            Slot {
                watcher,
                tx: None,
                pending: VecDeque::new(),
                last_ack: None,
            }
        });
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
        let slot = map.entry(device_id).or_insert_with(|| {
            let (watcher, _) = watch::channel(0);
            Slot {
                watcher,
                tx: None,
                pending: VecDeque::new(),
                last_ack: None,
            }
        });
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

    pub fn record_ack(&self, device_id: i64, cmd_id: i64, status: CommandAckStatus) {
        if let Some(slot) = self.lock().get_mut(&device_id) {
            slot.last_ack = Some((cmd_id, status));
        }
    }

    /// Last `command_ack` seen from a device (drives the assign-response UX).
    pub fn last_ack(&self, device_id: i64) -> Option<(i64, CommandAckStatus)> {
        self.lock()
            .get(&device_id)
            .and_then(|s| s.last_ack)
    }
}
