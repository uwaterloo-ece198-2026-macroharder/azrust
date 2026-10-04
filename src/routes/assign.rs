use std::time::Instant;

use askama::Template;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use serde::Deserialize;

use crate::auth::guard::InstructorAuth;
use crate::commands::Dispatch;
use crate::dashboard;
use crate::error::AppError;
use crate::live::LiveEntry;
use crate::protocol::Command as WireCommand;
use crate::state::AppState;

#[derive(Deserialize)]
pub struct AssignBody {
    pub exercise: String,
    pub category: Option<String>,
    pub target_reps: Option<i64>,
    pub target_note: Option<String>,
}

#[derive(Deserialize)]
pub struct ZoneBody {
    pub low_bpm: i64,
    pub high_bpm: i64,
}

#[derive(Deserialize)]
pub struct BulkBody {
    pub participant_ids: Vec<i64>,
    pub exercise: String,
    pub category: Option<String>,
    pub target_reps: Option<i64>,
    pub target_note: Option<String>,
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("application/json"))
}

fn is_htmx(headers: &HeaderMap) -> bool {
    headers.contains_key("hx-request")
}

fn hx_target(headers: &HeaderMap) -> Option<String> {
    headers
        .get("hx-target")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

/// 4xx on htmx requests returns an inline error banner fragment (Dashboard §4),
/// not a JSON body or a redirect.
fn form_err(headers: &HeaderMap, e: AppError) -> Response {
    if is_htmx(headers) {
        let status = e.status();
        (
            status,
            Html(format!(
                "<div class=\"error banner\" role=\"alert\">{}</div>",
                dashboard::html_escape(e.message())
            )),
        )
            .into_response()
    } else {
        e.into_response()
    }
}

/// Accept JSON (bulk bar / API) or form-encoded (htmx forms / no-JS fallback).
fn parse_body<T: for<'de> Deserialize<'de>>(headers: &HeaderMap, body: &[u8]) -> Result<T, AppError> {
    if is_json(headers) {
        serde_json::from_slice(body)
            .map_err(|e| AppError::BadRequest(format!("bad JSON: {e}")))
    } else {
        serde_urlencoded::from_bytes(body)
            .map_err(|e| AppError::BadRequest(format!("bad form: {e}")))
    }
}

/// Open session id or 409 (assignments are session-scoped).
async fn open_session(pool: &sqlx::PgPool) -> Result<i64, AppError> {
    sqlx::query_scalar::<_, i64>("SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1")
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .ok_or_else(|| AppError::Conflict("no open session".to_string()))
}

async fn participant_code(pool: &sqlx::PgPool, pid: i64) -> Result<String, AppError> {
    sqlx::query_scalar::<_, String>("SELECT code FROM participants WHERE id = $1")
        .bind(pid)
    .fetch_optional(pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
    .ok_or_else(|| AppError::NotFound("unknown participant".to_string()))
}

async fn linked_device(pool: &sqlx::PgPool, pid: i64) -> Result<Option<i64>, AppError> {
    sqlx::query_scalar::<_, i64>(
        "SELECT device_id FROM device_links WHERE participant_id = $1 AND unlinked_at IS NULL",
    )
    .bind(pid)
    .fetch_optional(pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))
}

#[derive(askama::Template)]
#[template(path = "detail_panel.html")]
struct DetailPanelTemplate {
    pid: i64,
    assignment: String,
    zone: String,
    cmd_status: String,
}

/// Dispatch outcome as plain-language card copy (Dashboard §6).
fn cmd_status(dev: Option<i64>, outcome: Option<Dispatch>, registry: &crate::commands::CmdRegistry) -> String {
    match (dev, outcome) {
        (None, _) => "no band linked — stored only".to_string(),
        (Some(_), Some(Dispatch::Sent)) => "command sent".to_string(),
        (Some(_), Some(Dispatch::Queued)) => "queued for next connect".to_string(),
        (Some(d), None) => match registry.last_ack(d) {
            Some((_, crate::protocol::CommandAckStatus::Applied)) => "acked applied".to_string(),
            Some((_, crate::protocol::CommandAckStatus::Ignored)) => "command ignored".to_string(),
            Some((_, crate::protocol::CommandAckStatus::Error)) => "command error".to_string(),
            None => String::new(),
        },
    }
}

/// Updated card or detail-panel fragment for htmx swaps (live entry when
/// seen, else a quiet synthetic entry so the fragment always renders).
async fn response_target(
    state: &AppState,
    pid: i64,
    code: &str,
    headers: &HeaderMap,
    status: String,
) -> String {
    if hx_target(headers).as_deref() == Some("detail-panel") {
        let entry = state.live.get(pid).unwrap_or_else(|| LiveEntry {
            participant_id: pid,
            code: code.to_string(),
            activity: None,
            location: None,
            battery: None,
            rpe: None,
            last_frame_at: Instant::now(),
            last_seen: chrono::Utc::now(),
            attention: 0.0,
            dirty: false,
        });
        let d = dashboard::card_data(&state.pool, &entry).await;
        return DetailPanelTemplate {
            pid,
            assignment: dashboard::assignment_line(&d.exercise, d.target_reps),
            zone: match (d.zone_low, d.zone_high) {
                (Some(lo), Some(hi)) => format!("{lo}–{hi} bpm"),
                _ => "—".to_string(),
            },
            cmd_status: status.clone(),
        }
        .render()
        .unwrap_or_else(|_| status);
    }
    match state.live.get(pid) {
        Some(e) => {
            let d = dashboard::card_data(&state.pool, &e).await;
            dashboard::render_card_with_status(&d, Some(&status))
        }
        None => {
            let entry = LiveEntry {
                participant_id: pid,
                code: code.to_string(),
                activity: None,
                location: None,
                battery: None,
                rpe: None,
                last_frame_at: Instant::now(),
                last_seen: chrono::Utc::now(),
                attention: 0.0,
                dirty: false,
            };
            let d = dashboard::card_data(&state.pool, &entry).await;
            dashboard::render_card_with_status(&d, Some(&status))
        }
    }
}

/// Assign or change one participant's workout; pushes `set_exercise`.
pub async fn assign(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(pid): Path<i64>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, AppError> {
    let b: AssignBody = match parse_body(&headers, &body) {
        Ok(b) => b,
        Err(e) => return Ok(form_err(&headers, e)),
    };
    if b.exercise.trim().is_empty() {
        return Ok(form_err(&headers, AppError::BadRequest("exercise required".to_string())));
    }
    let code = match participant_code(&state.pool, pid).await {
        Ok(c) => c,
        Err(e) => return Ok(form_err(&headers, e)),
    };
    let sid = match open_session(&state.pool).await {
        Ok(s) => s,
        Err(e) => return Ok(form_err(&headers, e)),
    };
    let instructor = _auth.0.user_id;
    sqlx::query(
        "INSERT INTO assignments
         (session_id, participant_id, exercise, category, target_reps, target_note, assigned_by)
         VALUES ($1,$2,$3,$4,$5,$6,$7)",
    )
    .bind(sid)
    .bind(pid)
    .bind(b.exercise.trim())
    .bind(b.category.clone())
    .bind(b.target_reps)
    .bind(b.target_note.clone())
    .bind(instructor)
    .execute(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let dev = linked_device(&state.pool, pid).await?;
    let outcome = if let Some(d) = dev {
        let cmd = WireCommand::SetExercise {
            exercise: b.exercise.trim().to_string(),
            category: b.category,
            target_reps: b.target_reps,
        };
        Some(state.registry.dispatch(d, cmd).1)
    } else {
        None
    };
    let status = cmd_status(dev, outcome, &state.registry);
    tracing::info!(pid, exercise = %b.exercise.trim(), by = %_auth.0.username, "assigned");
    Ok((
        StatusCode::OK,
        Html(response_target(&state, pid, &code, &headers, status).await),
    )
        .into_response())
}

/// Set one participant's HR zone; pushes `set_zone`.
pub async fn zone(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(pid): Path<i64>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, AppError> {
    let b: ZoneBody = match parse_body(&headers, &body) {
        Ok(b) => b,
        Err(e) => return Ok(form_err(&headers, e)),
    };
    if b.low_bpm >= b.high_bpm || b.low_bpm < 40 || b.high_bpm > 220 {
        return Ok(form_err(
            &headers,
            AppError::BadRequest("need 40 <= low < high <= 220".to_string()),
        ));
    }
    let code = match participant_code(&state.pool, pid).await {
        Ok(c) => c,
        Err(e) => return Ok(form_err(&headers, e)),
    };
    let sid = match open_session(&state.pool).await {
        Ok(s) => s,
        Err(e) => return Ok(form_err(&headers, e)),
    };
    sqlx::query(
        "INSERT INTO session_zones (session_id, participant_id, low_bpm, high_bpm, set_by)
         VALUES ($1,$2,$3,$4,$5)
         ON CONFLICT (session_id, participant_id)
         DO UPDATE SET low_bpm = $3, high_bpm = $4, set_by = $5, set_at = now()",
    )
    .bind(sid)
    .bind(pid)
    .bind(b.low_bpm as i32)
    .bind(b.high_bpm as i32)
    .bind(_auth.0.user_id)
    .execute(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let dev = linked_device(&state.pool, pid).await?;
    let outcome = if let Some(d) = dev {
        let (_, dispatch) = state.registry.dispatch(
            d,
            WireCommand::SetZone {
                low_bpm: b.low_bpm,
                high_bpm: b.high_bpm,
            },
        );
        Some(dispatch)
    } else {
        None
    };
    let status = cmd_status(dev, outcome, &state.registry);
    tracing::info!(pid, low = b.low_bpm, high = b.high_bpm, by = %_auth.0.username, "zone set");
    Ok((
        StatusCode::OK,
        Html(response_target(&state, pid, &code, &headers, status).await),
    )
        .into_response())
}

/// Group assign (Product §4.3): one txn, per-device live-or-queued dispatch.
/// Per-device failures never roll back stored rows.
pub async fn bulk(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(sid): Path<i64>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, AppError> {
    let b: BulkBody = match parse_body(&headers, &body) {
        Ok(b) => b,
        Err(e) => return Ok(form_err(&headers, e)),
    };
    let open: Option<i64> =
        sqlx::query_scalar("SELECT id FROM sessions WHERE id = $1 AND ended_at IS NULL")
            .bind(sid)
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?
            .flatten();
    if open.is_none() {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sessions WHERE id = $1)")
                .bind(sid)
                .fetch_one(&state.pool)
                .await
                .map_err(|e| AppError::Internal(e.to_string()))?;
        let e = if exists {
            AppError::Conflict("session already ended".to_string())
        } else {
            AppError::NotFound("unknown session".to_string())
        };
        return Ok(form_err(&headers, e));
    }
    if b.exercise.trim().is_empty() {
        return Ok(form_err(&headers, AppError::BadRequest("exercise required".to_string())));
    }
    if b.participant_ids.is_empty() || b.participant_ids.len() > 30 {
        return Ok(form_err(
            &headers,
            AppError::BadRequest("participant_ids must hold 1-30 entries".to_string()),
        ));
    }
    for pid in &b.participant_ids {
        if let Err(e) = participant_code(&state.pool, *pid).await {
            return Ok(form_err(&headers, e));
        }
    }
    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    for pid in &b.participant_ids {
        sqlx::query(
            "INSERT INTO assignments
             (session_id, participant_id, exercise, category, target_reps, target_note, assigned_by)
             VALUES ($1,$2,$3,$4,$5,$6,$7)",
        )
        .bind(sid)
        .bind(pid)
        .bind(b.exercise.trim())
        .bind(b.category.clone())
        .bind(b.target_reps)
        .bind(b.target_note.clone())
        .bind(_auth.0.user_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    }
    tx.commit()
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let mut delivered = 0;
    let mut queued = 0;
    let mut stored = 0;
    for pid in &b.participant_ids {
        if let Some(dev) = linked_device(&state.pool, *pid).await? {
            let (_, outcome) = state.registry.dispatch(
                dev,
                WireCommand::SetExercise {
                    exercise: b.exercise.trim().to_string(),
                    category: b.category.clone(),
                    target_reps: b.target_reps,
                },
            );
            match outcome {
                Dispatch::Sent => delivered += 1,
                Dispatch::Queued => queued += 1,
            }
        } else {
            // No band linked: assignment stored, nothing to dispatch.
            stored += 1;
        }
    }
    if is_htmx(&headers) {
        // Refresh affected cards OOB-style: one card fragment per id.
        let mut out = String::new();
        for pid in &b.participant_ids {
            match state.live.get(*pid) {
                Some(e) => {
                    let d = dashboard::card_data(&state.pool, &e).await;
                    out.push_str(&dashboard::render_card_with_status(
                        &d,
                        Some("command sent"),
                    ));
                }
                None => {
                    let code = participant_code(&state.pool, *pid).await.unwrap_or_default();
                    let entry = LiveEntry {
                        participant_id: *pid,
                        code,
                        activity: None,
                        location: None,
                        battery: None,
                        rpe: None,
                        last_frame_at: Instant::now(),
                        last_seen: chrono::Utc::now(),
                        attention: 0.0,
                        dirty: false,
                    };
                    let d = dashboard::card_data(&state.pool, &entry).await;
                    out.push_str(&dashboard::render_card_with_status(
                        &d,
                        Some("command sent"),
                    ));
                }
            }
        }
        out.push_str(&format!(
            "<div id=\"bulk-result\" hx-swap-oob=\"true\">assigned {} · delivered {} · queued {} · stored {}</div>",
            b.participant_ids.len(),
            delivered,
            queued,
            stored
        ));
        tracing::info!(sid, n = b.participant_ids.len(), delivered, queued, stored, exercise = %b.exercise.trim(), by = %_auth.0.username, "bulk assigned");
        return Ok((StatusCode::OK, Html(out)).into_response());
    }
    Ok((
        StatusCode::OK,
        axum::Json(serde_json::json!({
            "session_id": sid,
            "exercise": b.exercise.trim(),
            "assigned": b.participant_ids.len(),
            "delivered": delivered,
            "queued": queued,
            "stored": stored,
        })),
    )
        .into_response())
}
