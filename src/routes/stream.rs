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
            match sub.recv().await {
                Ok(BroadcastMsg::Card { participant_id }) => {
                    let html = match state.live.get(participant_id) {
                        Some(e) => {
                            dashboard::render_card(
                                &dashboard::card_data(&state.pool, &e).await,
                            )
                        }
                        None => continue,
                    };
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
