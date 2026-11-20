use std::convert::Infallible;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::response::sse::{Event, KeepAlive, KeepAliveStream, Sse};
use axum::response::Html;
use tokio_stream::wrappers::UnboundedReceiverStream;

use crate::auth::guard::{StaffAuth, StaffPageAuth};
use crate::dashboard;
use crate::error::AppError;
use crate::state::AppState;
use askama::Template;

#[derive(Template)]
#[template(path = "volunteer.html")]
struct VolunteerTemplate {
    is_instructor: bool,
    list: String,
}

#[derive(Template)]
#[template(path = "volunteer_detail.html")]
struct VolunteerDetailTemplate {
    is_instructor: bool,
    pid: i64,
    code: String,
    assignment: String,
    progress: String,
    reasons: Vec<String>,
    attention: String,
    last_seen: String,
    has_request: bool,
    can_ack: bool,
    is_urgent: bool,
    request_class: &'static str,
    request_banner: String,
    hr: String,
    zone_class: &'static str,
    zone_label: String,
    zone_range: String,
    is_resting: bool,
    battery: String,
}

/// Ranked read-only "who needs help now" page (Product §5.4, Dashboard §3.6).
/// Links only — no forms, no write controls; enforcement is server-side.
pub async fn list(
    State(state): State<AppState>,
    auth: StaffPageAuth,
) -> Result<Html<String>, AppError> {
    let entries = dashboard::ranked_list(&state.pool, &state.live).await;
    let list = dashboard::render_vol_list(&entries);
    VolunteerTemplate {
        is_instructor: auth.0.is_instructor_or_admin(),
        list,
    }
    .render()
    .map(Html)
    .map_err(|e| AppError::Internal(e.to_string()))
}

/// Volunteer tap-through: read-only status, help alert, vitals, and flag reasons.
pub async fn detail(
    State(state): State<AppState>,
    auth: StaffPageAuth,
    Path(pid): Path<i64>,
) -> Result<Html<String>, AppError> {
    let entries = dashboard::ranked_list(&state.pool, &state.live).await;
    match entries.iter().find(|e| e.pid == pid) {
        Some(e) => {
            let (request_class, request_banner) = dashboard::request_banner(e.request.as_deref());
            let (zone_class, zone_label) = match e.zone.as_deref() {
                Some("below") => ("zone-below", "▼ below zone".to_string()),
                Some("in") => ("zone-in", "● in zone".to_string()),
                Some("above") => ("zone-above", "▲ above zone".to_string()),
                _ if e.hr.is_some() => ("zone-weak", "○ no zone".to_string()),
                _ => ("zone-weak", "○ signal weak".to_string()),
            };
            let hr = e
                .hr
                .map(|h| format!("{h} bpm"))
                .unwrap_or_else(|| "—".to_string());
            let battery = match e.battery {
                Some(b) if b <= 20 => format!("⚠ Low ({b}%)"),
                Some(b) => format!("{b}%"),
                None => "—".to_string(),
            };
            let is_instructor = auth.0.is_instructor_or_admin();
            let is_urgent = e.request.as_deref() == Some("urgent");
            let can_ack = e.request.is_some() && (is_instructor || !is_urgent);
            VolunteerDetailTemplate {
                is_instructor,
                pid: e.pid,
                code: e.code.clone(),
                assignment: e.assignment.clone(),
                progress: if e.progress.is_empty() {
                    "—".to_string()
                } else {
                    e.progress.clone()
                },
                reasons: e.reasons.clone(),
                attention: format!("{:.2}", e.attention),
                last_seen: format!("{}s ago", e.last_seen_secs_ago),
                has_request: e.request.is_some(),
                can_ack,
                is_urgent,
                request_class,
                request_banner,
                hr,
                zone_class,
                zone_label,
                zone_range: e.zone_range.clone(),
                is_resting: e.resting,
                battery,
            }
            .render()
            .map(Html)
            .map_err(|e| AppError::Internal(e.to_string()))
        }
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
            let msg = tokio::select! {
                _ = tx.closed() => break,
                m = sub.recv() => m,
            };
            match msg {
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
