use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use crate::live::LiveState;

/// Fan-out from live state to SSE handlers (ARCHITECTURE §4).
/// Persistence happens at ingest; only the broadcast is batched here:
/// one message per changed participant per tick (coalesced to newest).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BroadcastMsg {
    Card { participant_id: i64 },
    /// Participant set changed (connect/disconnect). Grids re-render fully
    /// so newcomers/removals converge even if a card OOB was dropped.
    Snapshot,
}

#[derive(Clone, Debug)]
pub struct Broadcaster {
    tx: tokio::sync::broadcast::Sender<BroadcastMsg>,
    known: Arc<Mutex<HashSet<i64>>>,
}

impl Broadcaster {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = tokio::sync::broadcast::channel(capacity);
        Self {
            tx,
            known: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<BroadcastMsg> {
        self.tx.subscribe()
    }

    /// Collect dirty entries, clear flags, emit one message each.
    /// When the participant set changed since the last tick (connect or
    /// dropout), additionally emit one `Snapshot` after the cards so grids
    /// converge on the new membership even if a card OOB found no target.
    /// Slow/lagged receivers are the SSE handler's problem (fresh snapshot).
    pub fn drain_dirty(&self, live: &LiveState) -> usize {
        let ids = live.take_dirty();
        let n = ids.len();
        for participant_id in ids {
            let _ = self.tx.send(BroadcastMsg::Card { participant_id });
        }
        let current = live.ids();
        let changed = match self.known.lock() {
            Ok(mut known) => {
                if *known == current {
                    false
                } else {
                    *known = current;
                    true
                }
            }
            Err(_) => false,
        };
        if changed {
            let _ = self.tx.send(BroadcastMsg::Snapshot);
        }
        n
    }
}

impl Default for Broadcaster {
    fn default() -> Self {
        Self::new(64)
    }
}

/// 1-second (production) broadcast tick: drain dirty entries per tick.
/// `MissedTickBehavior::Skip` so a stall never bursts catch-up ticks.
pub fn spawn_tick(
    live: LiveState,
    b: Broadcaster,
    interval: std::time::Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut t = tokio::time::interval(interval);
        t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            t.tick().await;
            b.drain_dirty(&live);
        }
    })
}
