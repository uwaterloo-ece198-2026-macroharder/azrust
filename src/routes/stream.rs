use std::convert::Infallible;
use std::time::Duration;

use axum::extract::State;
use axum::response::sse::{Event, KeepAlive, KeepAliveStream, Sse};
use tokio_stream::wrappers::UnboundedReceiverStream;

use crate::auth::guard::InstructorAuth;
use crate::broadcaster::BroadcastMsg;
use crate::dashboard;
use crate::error::AppError;
use crate::state::AppState;

/// Instructor live stream (API spec §5): full `snapshot` first, then one
/// `card` event per changed participant per tick. Lagged subscribers get a
/// fresh `snapshot` instead of a gap.
pub async fn stream(
    State(state): State<AppState>,
    _auth: InstructorAuth,
) -> Result<
    Sse<KeepAliveStream<UnboundedReceiverStream<Result<Event, Infallible>>>>,
    AppError,
> {
    // Subscribe before the snapshot so nothing between is lost; anything
    // that changed in between arrives as card events right after.
    let mut sub = state.broadcaster.subscribe();
    let snap = dashboard::snapshot_html(&state.pool, &state.live).await;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tx.send(Ok(Event::default().event("snapshot").data(snap)))
        .map_err(|_| AppError::Internal("stream closed".to_string()))?;
    tokio::spawn(async move {
        loop {
            let msg = tokio::select! {
                _ = tx.closed() => break,
                m = sub.recv() => m,
            };
            match msg {
                // Membership changed (or a lagged gap): full re-render so
                // newcomers/removals converge without a page refresh.
                Ok(BroadcastMsg::Snapshot) => {
                    let snap = dashboard::snapshot_html(&state.pool, &state.live).await;
                    if tx
                        .send(Ok(Event::default().event("snapshot").data(snap)))
                        .is_err()
                    {
                        break;
                    }
                }
                Ok(BroadcastMsg::Card { participant_id }) => {
                    let Some(e) = state.live.get(participant_id) else {
                        continue;
                    };
                    // Location is a separate JSON event (Dashboard §4; grid
                    // ignores it, detail islands may subscribe).
                    if let Some(loc) = &e.location {
                        let payload = serde_json::json!({
                            "participant_id": participant_id,
                            "fixes": loc.get("fixes").cloned().unwrap_or(serde_json::Value::Null),
                            "ts": e.last_seen.timestamp_millis(),
                        });
                        if tx
                            .send(Ok(Event::default().event("location").data(payload.to_string())))
                            .is_err()
                        {
                            break;
                        }
                    }
                    let d = dashboard::card_data(&state.pool, &e).await;
                    let ack_note = dashboard::latest_ack_note(&state.pool, &state.registry, participant_id).await;
                    let html = dashboard::render_card_oob_with_status(&d, ack_note);
                    if tx
                        .send(Ok(Event::default().event("card").data(html)))
                        .is_err()
                    {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    let snap = dashboard::snapshot_html(&state.pool, &state.live).await;
                    if tx
                        .send(Ok(Event::default().event("snapshot").data(snap)))
                        .is_err()
                    {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
    Ok(Sse::new(UnboundedReceiverStream::new(rx)).keep_alive(
        KeepAlive::new().interval(Duration::from_secs(15)).text("ping"),
    ))
}
