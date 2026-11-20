//! Acknowledge a help request from the dashboard or volunteer view.
//!
//! The band sends `call`/`urgent` on one frame only; the server latches it so a
//! request cannot disappear before anyone reads it (protocol §2.2). Marking it
//! handled clears the latch on every open grid/queue AND pushes a `help_ack`
//! cue back to the participant's band ("Help on the way" + reassuring double
//! beep).
//!
//! Role boundary:
//! - Instructors and admins can acknowledge both `call` and `urgent` requests.
//! - Volunteers can acknowledge regular `call` requests, but `urgent` requests
//!   require an instructor or admin (returns 403 Forbidden for volunteers).

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Response};

use super::assign::participant_code;
use super::htmx::{form_err, is_htmx, with_success_toast};
use crate::auth::guard::StaffAuth;
use crate::dashboard;
use crate::error::AppError;
use crate::live::LiveEntry;
use crate::protocol::{Command as WireCommand, CUE_HELP_ACK};
use crate::state::AppState;

/// Clear the latched request, push `help_ack` to the band, and re-render the target.
pub async fn ack(
    State(state): State<AppState>,
    auth: StaffAuth,
    Path(pid): Path<i64>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    // Unknown participant is a 404 even though there is nothing to clear: a
    // silent 200 would let a typo look like a successful acknowledgement.
    let code = match participant_code(&state.pool, pid).await {
        Ok(c) => c,
        Err(e) => return Ok(form_err(&headers, e)),
    };

    // Volunteers may handle regular `call` requests, never `urgent` ones.
    let current_req = state.live.get(pid).and_then(|e| e.request);
    if current_req.as_deref() == Some("urgent") && !auth.is_instructor_or_admin() {
        tracing::warn!(pid, by = %auth.username, "volunteer ack rejected: urgent_requires_instructor");
        return Ok(form_err(
            &headers,
            AppError::Forbidden(
                "only instructors can mark urgent requests as handled".to_string(),
            ),
        ));
    }

    let cleared = state.live.ack_request(pid);
    let mut notified_band = false;
    if cleared {
        if let Ok(Some(dev_id)) = sqlx::query_scalar::<_, i64>(
            "SELECT device_id FROM device_links WHERE participant_id = $1 AND unlinked_at IS NULL",
        )
        .bind(pid)
        .fetch_optional(&state.pool)
        .await
        {
            let _ = state.registry.dispatch(
                dev_id,
                WireCommand::Cue {
                    kind: CUE_HELP_ACK.to_string(),
                },
            );
            notified_band = true;
        }
        tracing::info!(pid, by = %auth.username, role = %auth.role, notified_band, "help request handled");
    }

    let entry = state
        .live
        .get(pid)
        .unwrap_or_else(|| LiveEntry::placeholder(pid, &code));
    let d = dashboard::card_data(&state.pool, &entry).await;

    // Acknowledge is idempotent: a second click (or a request that already
    // aged out) still returns the current view, without claiming it cleared.
    let status = if cleared {
        if notified_band {
            dashboard::CmdNote::ok("✓ Call handled · band notified")
        } else {
            dashboard::CmdNote::ok("✓ Call handled")
        }
    } else {
        dashboard::CmdNote::pending("nothing to handle")
    };

    if !is_htmx(&headers) {
        let dest = if auth.is_instructor_or_admin() {
            "/"
        } else {
            "/volunteer"
        };
        return Ok(axum::response::Redirect::to(dest).into_response());
    }

    // Target-aware fragment swap: detail metrics panel, volunteer queue,
    // volunteer detail banner, or default instructor live card.
    let target = headers
        .get("hx-target")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let html = if target.contains("metrics") {
        crate::routes::pages::metrics_html(&state, pid, &code).await?
    } else if target.contains("vol-wrap") {
        let entries = dashboard::ranked_list(&state.pool, &state.live).await;
        dashboard::render_vol_list(&entries)
    } else if target.contains("vol-detail-alert") {
        String::new()
    } else {
        dashboard::render_card_with_status(&d, Some(status))
    };

    let toast = if cleared {
        if notified_band {
            "Marked as handled · notified band"
        } else {
            "Marked as handled"
        }
    } else {
        "Nothing to handle"
    };

    let resp = (axum::http::StatusCode::OK, Html(html)).into_response();
    Ok(with_success_toast(resp, &headers, toast))
}
