use std::convert::Infallible;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::response::sse::{Event, KeepAlive, KeepAliveStream, Sse};
use axum::response::Html;
use tokio_stream::wrappers::UnboundedReceiverStream;

use crate::auth::guard::StaffAuth;
use crate::dashboard;
use crate::error::AppError;
use crate::state::AppState;

/// Ranked read-only "who needs help now" page (Product §5.4, Dashboard §3.6).
/// Links only — no forms, no write controls; enforcement is server-side.
pub async fn list(
    State(state): State<AppState>,
    _auth: StaffAuth,
) -> Result<Html<String>, AppError> {
    let entries = dashboard::ranked_list(&state.pool, &state.live).await;
    let body = format!(
        "<h1>Who needs help now</h1>{}<p class=\"advisory\">Advisory — the instructor decides.</p>",
        dashboard::render_vol_list(&entries)
    );
    Ok(Html(dashboard::page_shell("Volunteer", &body)))
}

/// Volunteer tap-through: code, assignment, and flag reason only.
pub async fn detail(
    State(state): State<AppState>,
    _auth: StaffAuth,
    Path(pid): Path<i64>,
) -> Result<Html<String>, AppError> {
    let entries = dashboard::ranked_list(&state.pool, &state.live).await;
    match entries.iter().find(|e| e.pid == pid) {
        Some(e) => Ok(Html(dashboard::render_vol_detail(e))),
        None => Err(AppError::NotFound("unknown participant".to_string())),
    }
}

/// Ranked-list SSE feed: full `list` on connect, re-rendered on any change
/// (bursts coalesced to one render). Same auth as the page.
pub async fn stream(
    State(state): State<AppState>,
    _auth: StaffAuth,
) -> Result<
    Sse<KeepAliveStream<UnboundedReceiverStream<Result<Event, Infallible>>>>,
    AppError,
> {
    let mut sub = state.broadcaster.subscribe();
    let first = dashboard::render_vol_list(
        &dashboard::ranked_list(&state.pool, &state.live).await,
    );
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tx.send(Ok(Event::default().event("list").data(first)))
        .map_err(|_| AppError::Internal("stream closed".to_string()))?;
    tokio::spawn(async move {
        let render = || async {
            dashboard::render_vol_list(
                &dashboard::ranked_list(&state.pool, &state.live).await,
            )
        };
        loop {
            match sub.recv().await {
                Ok(_) => {
                    // coalesce bursts to a single re-render
                    while sub.try_recv().is_ok() {}
                    if tx
                        .send(Ok(Event::default().event("list").data(render().await)))
                        .is_err()
                    {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    if tx
                        .send(Ok(Event::default().event("list").data(render().await)))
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
