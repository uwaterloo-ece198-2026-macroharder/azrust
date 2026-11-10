//! Acknowledge a help request from the dashboard.
//!
//! The band sends `call`/`urgent` on one frame only; the server latches it so a
//! request cannot disappear before anyone reads it (protocol §2.2). That latch
//! needs a release valve, and this is it: the instructor who has dealt with the
//! person marks it handled, the banner goes away on every open grid, and the
//! participant drops back down the volunteer ranking.
//!
//! Volunteers cannot do this. Their view is deliberately read-only — marking
//! someone as "resolved" is a clinical-ish judgement, and it belongs to the
//! instructor who went over.

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Response};

use super::assign::participant_code;
use super::htmx::{is_htmx, with_success_toast};
use crate::auth::guard::InstructorAuth;
use crate::dashboard;
use crate::error::AppError;
use crate::live::LiveEntry;
use crate::state::AppState;

/// Clear the latched request and re-render the card.
pub async fn ack(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(pid): Path<i64>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    // Unknown participant is a 404 even though there is nothing to clear: a
    // silent 200 would let a typo look like a successful acknowledgement.
    let code = participant_code(&state.pool, pid).await?;

    let cleared = state.live.ack_request(pid);
    let entry = state
        .live
        .get(pid)
        .unwrap_or_else(|| LiveEntry::placeholder(pid, &code));
    let d = dashboard::card_data(&state.pool, &entry).await;

    // Acknowledge is idempotent: a second click (or a request that already
    // aged out) still returns the current card, just without the claim that
    // something was cleared.
    let status = if cleared {
        "call handled"
    } else {
        "nothing to handle"
    };

    if !is_htmx(&headers) {
        // Plain form post (no JS): send them back to the grid they came from.
        return Ok(axum::response::Redirect::to("/").into_response());
    }

    // The detail page's panel is not a card: it asks for itself back.
    let target = headers
        .get("hx-target")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let html = if target.contains("metrics") {
        crate::routes::pages::metrics_html(&state, pid, &code).await?
    } else {
        dashboard::render_card_with_status(&d, Some(status))
    };

    let resp = (axum::http::StatusCode::OK, Html(html)).into_response();
    Ok(with_success_toast(
        resp,
        &headers,
        if cleared {
            "Marked as handled"
        } else {
            "Nothing to handle"
        },
    ))
}
