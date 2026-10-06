use std::time::Instant;

use askama::Template;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use serde::Deserialize;

use super::extract::{EnvelopeForm, FragmentForm};
use super::htmx::form_err;
use crate::auth::guard::{InstructorAuth, InstructorPageAuth};
use crate::dashboard;
use crate::error::AppError;
use crate::live::LiveEntry;
use crate::state::AppState;

/// Production Turnstile sitekey for the existing widget. Override with
/// `TURNSTILE_SITEKEY` for local dev (e.g. Cloudflare's public test key
/// `1x00000000000000000000BB` paired with its test secret). The secret's
/// widget and this sitekey must belong to the same Turnstile widget.
pub(crate) fn sitekey() -> String {
    std::env::var("TURNSTILE_SITEKEY")
        .unwrap_or_else(|_| "1x00000000000000000000BB".to_string())
}

#[derive(Template)]
#[template(path = "login.html")]
pub struct LoginTemplate {
    pub sitekey: String,
    /// False when the Turnstile verifier is disabled: the page then omits
    /// the Cloudflare SDK + widget entirely (offline-demo safe).
    pub turnstile_enabled: bool,
    pub has_error: bool,
    pub error: String,
}

pub async fn login_page(State(state): State<AppState>) -> Html<String> {
    Html(
        LoginTemplate {
            sitekey: sitekey(),
            turnstile_enabled: state.turnstile.is_enabled(),
            has_error: false,
            error: String::new(),
        }
        .render()
        .unwrap_or_else(|_| "login unavailable".to_string()),
    )
}

#[derive(Template)]
#[template(path = "grid.html")]
struct GridTemplate {
    sid: i64,
    /// Short display time ("2026-10-03 05:09"); full precision lives in
    /// `started_iso` for the elapsed-ticker script.
    started: String,
    started_iso: String,
    block: String,
    live_count: usize,
    cards: String,
}

/// Session control bar alone (see _session_header.html).
#[derive(Template)]
#[template(path = "_session_header.html")]
struct SessionHeaderTemplate {
    sid: i64,
    started: String,
    started_iso: String,
    block: String,
    live_count: usize,
}

/// Instructor live grid (Dashboard Design §3.2).
/// Logged-out browsers 303 to `/login` via [`InstructorPageAuth`].
pub async fn grid(
    State(state): State<AppState>,
    _auth: InstructorPageAuth,
) -> Result<Html<String>, AppError> {
    let session: Option<(i64, chrono::DateTime<chrono::Utc>, Option<String>)> = sqlx::query_as(
        "SELECT id, started_at, block FROM sessions WHERE ended_at IS NULL LIMIT 1",
    )
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let Some((sid, started_at, block)) = session else {
        return Ok(Html(dashboard::page_shell(
            "Live grid",
            "<section class=\"card\"><h2 class=\"mt-0\">No active session</h2>\
             <p>Start one to see live data.</p>\
             <form method=\"post\" action=\"/sessions\">\
             <select name=\"block\" class=\"field\" aria-label=\"Block\">\
             <option value=\"warmup\">warmup</option><option value=\"cardio\">cardio</option>\
             <option value=\"strength\">strength</option><option value=\"cooldown\">cooldown</option></select>\
             <input name=\"notes\" class=\"field\" placeholder=\"notes\" aria-label=\"Session notes\"/>\
             <button class=\"btn btn-primary\">Start session</button></form></section>",
        )));
    };
    let cards = dashboard::snapshot_html(&state.pool, &state.live).await;
    let live_count = state.live.snapshot().len();
    Ok(Html(
        GridTemplate {
            sid,
            started: started_at.format("%Y-%m-%d %H:%M").to_string(),
            started_iso: started_at.to_rfc3339(),
            block: block.unwrap_or_else(|| "—".to_string()),
            live_count,
            cards,
        }
        .render()
        .map_err(|e| AppError::Internal(e.to_string()))?,
    ))
}

#[derive(Template)]
#[template(path = "detail.html")]
struct DetailTemplate {
    pid: i64,
    code: String,
    rest: String,
    max: String,
    assignment: String,
    zone: String,
    /// Quality good/check cutoff (scorer::QUALITY_CHECK_BELOW) for the
    /// petite-vue + Chart.js island (single source of truth, §3.4).
    quality_cutoff: f64,
    /// Used by the shared detail_panel.html include (empty on first render).
    cmd_status: String,
}

pub async fn detail(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(pid): Path<i64>,
) -> Result<Html<String>, AppError> {
    let row: Option<(String, Option<i32>, Option<i32>)> = sqlx::query_as(
        "SELECT code, rest_hr, max_hr FROM participants WHERE id = $1",
    )
    .bind(pid)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let Some((code, rest_hr, max_hr)) = row else {
        return Err(AppError::NotFound("unknown participant".to_string()));
    };
    let entry = state.live.get(pid).unwrap_or_else(|| LiveEntry {
        participant_id: pid,
        code: code.clone(),
        activity: None,
        location: None,
        battery: None,
        rpe: None,
        last_frame_at: Instant::now(),
        last_seen: chrono::Utc::now(),
        attention: 0.0,
        dirty: false,
        stale_emitted: false,
    });
    let d = dashboard::card_data(&state.pool, &entry).await;
    let opt = |o: Option<i64>| o.map(|v| v.to_string()).unwrap_or_else(|| "—".to_string());
    Ok(Html(
        DetailTemplate {
            pid,
            code,
            rest: opt(rest_hr.map(i64::from)),
            max: opt(max_hr.map(i64::from)),
            assignment: dashboard::assignment_line(&d.exercise, d.target_reps),
            zone: match (d.zone_low, d.zone_high) {
                (Some(lo), Some(hi)) => format!("{lo}–{hi} bpm"),
                _ => "—".to_string(),
            },
            quality_cutoff: crate::scorer::QUALITY_CHECK_BELOW,
            cmd_status: String::new(),
        }
        .render()
        .map_err(|e| AppError::Internal(e.to_string()))?,
    ))
}

#[derive(Template)]
#[template(path = "location.html")]
struct LocationTemplate {
    pid: i64,
    code: String,
    rows: Vec<LocationRow>,
}

struct LocationRow {
    ts: String,
    lat: String,
    lon: String,
    acc: String,
    src: String,
}

/// Location history as a plain table (Dashboard §3.4: no map in v1).
pub async fn location(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(pid): Path<i64>,
) -> Result<Html<String>, AppError> {
    let code: Option<String> =
        sqlx::query_scalar("SELECT code FROM participants WHERE id = $1")
            .bind(pid)
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?
            .flatten();
    let Some(code) = code else {
        return Err(AppError::NotFound("unknown participant".to_string()));
    };
    let rows: Vec<(chrono::DateTime<chrono::Utc>, serde_json::Value)> = sqlx::query_as(
        "SELECT ts, data FROM records
         WHERE participant_id = $1 AND type = 'location'
         ORDER BY ts DESC LIMIT 500",
    )
    .bind(pid)
    .fetch_all(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let rows = rows
        .into_iter()
        .flat_map(|(ts, data)| {
            let fixes = data
                .get("fixes")
                .and_then(|f| f.as_array().cloned())
                .unwrap_or_default();
            let ts = ts.format("%Y-%m-%d %H:%M:%S").to_string();
            if fixes.is_empty() {
                return vec![LocationRow {
                    ts,
                    lat: "—".to_string(),
                    lon: "—".to_string(),
                    acc: "—".to_string(),
                    src: "—".to_string(),
                }];
            }
            fixes
                .into_iter()
                .map(|f| LocationRow {
                    ts: ts.clone(),
                    lat: f.get("lat").map(|v| v.to_string()).unwrap_or_else(|| "—".into()),
                    lon: f.get("lon").map(|v| v.to_string()).unwrap_or_else(|| "—".into()),
                    acc: f.get("acc").map(|v| format!("{v} m")).unwrap_or_else(|| "—".into()),
                    src: f
                        .get("src")
                        .and_then(|v| v.as_str())
                        .unwrap_or("—")
                        .to_string(),
                })
                .collect::<Vec<_>>()
        })
        .collect();
    LocationTemplate { pid, code, rows }
        .render()
        .map(Html)
        .map_err(|e| AppError::Internal(e.to_string()))
}

#[derive(Template)]
#[template(path = "sessions.html")]
struct SessionsTemplate {
    sessions: Vec<SessionRow>,
    /// The still-open session, if any: the start form renders disabled while
    /// set, so the 409 "already open" rejection is unreachable by clicking.
    open_sid: Option<i64>,
}

struct SessionRow {
    id: i64,
    started: String,
    ended: String,
    block: String,
    participants: i64,
    frames: i64,
}

pub async fn sessions(
    State(state): State<AppState>,
    _auth: InstructorAuth,
) -> Result<Html<String>, AppError> {
    let rows: Vec<(i64, chrono::DateTime<chrono::Utc>, Option<chrono::DateTime<chrono::Utc>>, Option<String>, Option<i64>, Option<i64>)> =
        sqlx::query_as(
            "SELECT s.id, s.started_at, s.ended_at, s.block,
                    COUNT(DISTINCT r.participant_id) AS participants,
                    COUNT(r.id) AS frames
             FROM sessions s
             LEFT JOIN records r ON r.session_id = s.id
             GROUP BY s.id, s.started_at, s.ended_at, s.block
             ORDER BY s.started_at DESC",
        )
            .fetch_all(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
    let open_sid = rows
        .iter()
        .find(|r| r.2.is_none())
        .map(|r| r.0);
    Ok(Html(
        SessionsTemplate {
            open_sid,
            sessions: rows
                .into_iter()
                .map(|(id, started, ended, block, participants, frames)| SessionRow {
                    id,
                    started: started.format("%Y-%m-%d %H:%M").to_string(),
                    ended: ended
                        .map(|e| e.format("%Y-%m-%d %H:%M").to_string())
                        .unwrap_or_else(|| "open".to_string()),
                    block: block.unwrap_or_else(|| "—".to_string()),
                    participants: participants.unwrap_or(0),
                    frames: frames.unwrap_or(0),
                })
                .collect(),
        }
        .render()
        .map_err(|e| AppError::Internal(e.to_string()))?,
    ))
}

#[derive(Template)]
#[template(path = "session.html")]
struct SessionTemplate {
    sid: i64,
    rows: Vec<SummaryRow>,
    highlights: Vec<String>,
}

struct SummaryRow {
    code: String,
    frames: usize,
    avg_hr: String,
    below: i64,
    in_z: i64,
    above: i64,
    reps: i64,
    quality: String,
    rpe: String,
    assigned: String,
    done: String,
}

pub async fn session_detail(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(sid): Path<i64>,
) -> Result<Html<String>, AppError> {
    let sum = crate::summary::session_summary(&state.pool, sid).await?;
    let rows = sum
        .participants
        .iter()
        .map(|p| {
            let num = |o: Option<f64>| o.map(|v| format!("{v:.1}")).unwrap_or_else(|| "—".to_string());
            SummaryRow {
                code: p.code.clone(),
                frames: p.frames,
                avg_hr: num(p.avg_hr),
                below: p.time_in_zone_s.below,
                in_z: p.time_in_zone_s.in_zone,
                above: p.time_in_zone_s.above,
                reps: p.total_reps,
                quality: format!(
                    "{}/{}/{}",
                    num(p.avg_quality.consistency),
                    num(p.avg_quality.rom),
                    num(p.avg_quality.smoothness)
                ),
                rpe: match (p.rpe.max, p.rpe.last) {
                    (Some(m), last) => format!(
                        "max {m}{} (n={})",
                        last.map(|l| format!(", last {l}")).unwrap_or_default(),
                        p.rpe.count
                    ),
                    (None, _) => "—".to_string(),
                },
                assigned: dashboard::assignment_line(
                    &p.assigned.as_ref().map(|a| a.exercise.clone()),
                    p.assigned.as_ref().and_then(|a| a.target_reps),
                ),
                done: p.done_vs_assigned.clone().unwrap_or_else(|| "—".to_string()),
            }
        })
        .collect();
    Ok(Html(
        SessionTemplate {
            sid,
            rows,
            highlights: crate::summary::advisories(&sum),
        }
        .render()
        .map_err(|e| AppError::Internal(e.to_string()))?,
    ))
}

#[derive(Deserialize)]
pub struct SessionForm {
    pub block: Option<String>,
    pub notes: Option<String>,
}

const BLOCKS: [&str; 4] = ["warmup", "cardio", "strength", "cooldown"];

/// Start a session; 409 when one is already open.
pub async fn start_session(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    EnvelopeForm(f): EnvelopeForm<SessionForm>,
) -> Result<Response, AppError> {
    if let Some(b) = &f.block {
        if !BLOCKS.contains(&b.as_str()) {
            tracing::warn!(block = %b, by = %_auth.0.username, "start_session rejected: bad_block");
            return Err(AppError::BadRequest("bad block".to_string()));
        }
    }
    let r = sqlx::query(
        "INSERT INTO sessions (started_at, created_by, block, notes)
         VALUES (now(), $1, $2, $3)",
    )
    .bind(_auth.0.user_id)
    .bind(f.block.clone())
    .bind(f.notes.clone())
    .execute(&state.pool)
    .await;
    match r {
        Ok(_) => {
            tracing::info!(by = %_auth.0.username, block = ?f.block, "session started");
            Ok((StatusCode::SEE_OTHER, [("location", "/sessions")], "").into_response())
        }
        Err(e) if is_unique_violation(&e) => {
            tracing::warn!(by = %_auth.0.username, "start_session rejected: already_open");
            Err(AppError::Conflict("a session is already open".to_string()))
        }
        Err(e) => Err(AppError::Internal(e.to_string())),
    }
}

/// End a session.
pub async fn end_session(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(sid): Path<i64>,
) -> Result<Response, AppError> {
    let r: Option<bool> = sqlx::query_scalar(
        "UPDATE sessions SET ended_at = now() WHERE id = $1 AND ended_at IS NULL
         RETURNING true",
    )
    .bind(sid)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
    .flatten();
    match r {
        Some(true) => {
            tracing::info!(sid, by = %_auth.0.username, "session ended");
            Ok((StatusCode::SEE_OTHER, [("location", "/sessions")], "").into_response())
        }
        _ => {
            let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sessions WHERE id = $1)")
                .bind(sid)
                .fetch_one(&state.pool)
                .await
                .map_err(|e| AppError::Internal(e.to_string()))?;
            if exists {
                tracing::warn!(sid, by = %_auth.0.username, "end_session rejected: already_ended");
                Err(AppError::Conflict("session already ended".to_string()))
            } else {
                tracing::warn!(sid, by = %_auth.0.username, "end_session rejected: unknown_session");
                Err(AppError::NotFound("unknown session".to_string()))
            }
        }
    }
}

#[derive(Deserialize)]
pub struct BlockForm {
    pub block: String,
}

/// Set the current block. htmx requests (HX-Request) get just the session
/// header fragment for the outerHTML swap; plain posts redirect to `/`.
/// Returning a full page here would nest a duplicate header + bulk bar
/// inside #session-header.
pub async fn set_block(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(sid): Path<i64>,
    headers: HeaderMap,
    FragmentForm(f): FragmentForm<BlockForm>,
) -> Result<Response, AppError> {
    if !BLOCKS.contains(&f.block.as_str()) {
        tracing::warn!(sid, block = %f.block, by = %_auth.0.username, "set_block rejected: bad_block");
        return Ok(form_err(&headers, AppError::BadRequest("bad block".to_string())));
    }
    let n = sqlx::query("UPDATE sessions SET block = $1 WHERE id = $2 AND ended_at IS NULL")
        .bind(&f.block)
        .bind(sid)
        .execute(&state.pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .rows_affected();
    if n == 0 {
        // Realistic race: the session ended between page render and click.
        // htmx swaps only 2xx, so route through the toast contract.
        tracing::warn!(sid, by = %_auth.0.username, "set_block rejected: no_open_session");
        return Ok(form_err(&headers, AppError::NotFound("no open session".to_string())));
    }
    if headers.contains_key("hx-request") {
        let session: Option<(chrono::DateTime<chrono::Utc>,)> =
            sqlx::query_as("SELECT started_at FROM sessions WHERE id = $1")
                .bind(sid)
                .fetch_optional(&state.pool)
                .await
                .map_err(|e| AppError::Internal(e.to_string()))?;
        let Some((started_at,)) = session else {
            return Ok(form_err(&headers, AppError::NotFound("no open session".to_string())));
        };
        let html = SessionHeaderTemplate {
            sid,
            started: started_at.format("%Y-%m-%d %H:%M").to_string(),
            started_iso: started_at.to_rfc3339(),
            block: f.block.clone(),
            live_count: state.live.snapshot().len(),
        }
        .render()
        .map_err(|e| AppError::Internal(e.to_string()))?;
        tracing::info!(sid, block = %f.block, by = %_auth.0.username, "block set");
        return Ok(Html(html).into_response());
    }
    tracing::info!(sid, block = %f.block, by = %_auth.0.username, "block set");
    Ok((StatusCode::SEE_OTHER, [("location", "/")], "").into_response())
}

#[derive(Template)]
#[template(path = "admin_participants.html")]
struct AdminParticipantsTemplate {
    rows: Vec<AdminParticipantRow>,
}

struct AdminParticipantRow {
    id: i64,
    code: String,
    rest: String,
    max: String,
    device: String,
}

pub async fn admin_participants(
    State(state): State<AppState>,
    _auth: InstructorAuth,
) -> Result<Html<String>, AppError> {
    let rows: Vec<(i64, String, Option<i32>, Option<i32>, Option<String>)> = sqlx::query_as(
        "SELECT p.id, p.code, p.rest_hr, p.max_hr, d.hw_id FROM participants p
         LEFT JOIN device_links l ON l.participant_id = p.id AND l.unlinked_at IS NULL
         LEFT JOIN devices d ON d.id = l.device_id
         WHERE p.archived_at IS NULL ORDER BY p.code",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let opt = |o: Option<i32>| o.map(|v| v.to_string()).unwrap_or_else(|| "—".to_string());
    Ok(Html(
        AdminParticipantsTemplate {
            rows: rows
                .into_iter()
                .map(|(id, code, rest, max, device)| AdminParticipantRow {
                    id,
                    code,
                    rest: opt(rest),
                    max: opt(max),
                    device: device.unwrap_or_else(|| "—".to_string()),
                })
                .collect(),
        }
        .render()
        .map_err(|e| AppError::Internal(e.to_string()))?,
    ))
}

#[derive(Deserialize)]
pub struct ParticipantForm {
    pub code: String,
    pub rest_hr: Option<String>,
    pub max_hr: Option<String>,
}

fn opt_int(s: Option<String>) -> Result<Option<i32>, AppError> {
    match s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
        Some(v) => v
            .parse::<i32>()
            .map(Some)
            .map_err(|_| AppError::BadRequest("bad integer".to_string())),
        None => Ok(None),
    }
}

pub async fn admin_create_participant(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    headers: HeaderMap,
    FragmentForm(f): FragmentForm<ParticipantForm>,
) -> Result<Response, AppError> {
    if f.code.trim().is_empty() {
        return Ok(form_err(&headers, AppError::BadRequest("code required".to_string())));
    }
    let rest_hr = match opt_int(f.rest_hr) {
        Ok(v) => v,
        Err(e) => return Ok(form_err(&headers, e)),
    };
    let max_hr = match opt_int(f.max_hr) {
        Ok(v) => v,
        Err(e) => return Ok(form_err(&headers, e)),
    };
    let rest_txt = rest_hr.map(|v| v.to_string()).unwrap_or_else(|| "—".to_string());
    let max_txt = max_hr.map(|v| v.to_string()).unwrap_or_else(|| "—".to_string());
    let r = sqlx::query_scalar::<_, i64>(
        "INSERT INTO participants (code, rest_hr, max_hr) VALUES ($1,$2,$3) RETURNING id",
    )
    .bind(f.code.trim())
    .bind(rest_hr)
    .bind(max_hr)
    .fetch_one(&state.pool)
    .await;
    match r {
        Ok(id) if headers.contains_key("hx-request") => {
            tracing::info!(code = %f.code.trim(), id, by = %_auth.0.username, "participant created");
            Ok(Html(format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>—</td>\
                 <td><form method=\"post\" action=\"/admin/participants/{}/archive\" \
                 hx-post=\"/admin/participants/{}/archive\" hx-target=\"closest tr\" hx-swap=\"outerHTML\">\
                 <button class=\"btn btn-ghost btn-sm\">Archive</button></form></td></tr>",
                dashboard::html_escape(f.code.trim()),
                dashboard::html_escape(&rest_txt),
                dashboard::html_escape(&max_txt),
                id,
                id
            ))
            .into_response())
        }
        Ok(_) => {
            tracing::info!(code = %f.code.trim(), by = %_auth.0.username, "participant created");
            Ok((
            StatusCode::SEE_OTHER,
            [("location", "/admin/participants")],
            "",
        )
            .into_response())
        }
        Err(e) if is_unique_violation(&e) => {
            tracing::warn!(code = %f.code.trim(), by = %_auth.0.username, "admin_create_participant rejected: code_taken");
            Ok(form_err(&headers, AppError::Conflict("code taken".to_string())))
        }
        Err(e) => Err(AppError::Internal(e.to_string())),
    }
}

/// Archive a participant (soft delete). htmx swap removes the row; plain
/// posts redirect back to the list.
pub async fn admin_archive_participant(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    headers: HeaderMap,
    Path(pid): Path<i64>,
) -> Result<Response, AppError> {
    let n = sqlx::query("UPDATE participants SET archived_at = now() WHERE id = $1 AND archived_at IS NULL")
        .bind(pid)
        .execute(&state.pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .rows_affected();
    if n == 0 {
        tracing::warn!(pid, by = %_auth.0.username, "archive rejected: unknown_participant");
        return Ok(form_err(&headers, AppError::NotFound("unknown participant".to_string())));
    }
    tracing::info!(pid, by = %_auth.0.username, "participant archived");
    if headers.contains_key("hx-request") {
        return Ok(Html(String::new()).into_response());
    }
    Ok((StatusCode::SEE_OTHER, [("location", "/admin/participants")], "").into_response())
}

#[derive(Template)]
#[template(path = "admin_devices.html")]
struct AdminDevicesTemplate {
    rows: Vec<AdminDeviceRow>,
}

struct AdminDeviceRow {
    hw: String,
    linked: String,
}

pub async fn admin_devices(
    State(state): State<AppState>,
    _auth: InstructorAuth,
) -> Result<Html<String>, AppError> {
    let rows: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT d.hw_id, p.code FROM devices d
         LEFT JOIN device_links l ON l.device_id = d.id AND l.unlinked_at IS NULL
         LEFT JOIN participants p ON p.id = l.participant_id
         ORDER BY d.hw_id",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(Html(
        AdminDevicesTemplate {
            rows: rows
                .into_iter()
                .map(|(hw, linked)| AdminDeviceRow {
                    hw,
                    linked: linked.unwrap_or_else(|| "—".to_string()),
                })
                .collect(),
        }
        .render()
        .map_err(|e| AppError::Internal(e.to_string()))?,
    ))
}

#[derive(Deserialize)]
pub struct DeviceForm {
    pub hw_id: String,
    pub token: String,
}

/// Register a device; the token is shown once (never stored in clear).
pub async fn admin_create_device(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    headers: HeaderMap,
    FragmentForm(f): FragmentForm<DeviceForm>,
) -> Result<Response, AppError> {
    if f.hw_id.trim().is_empty() || f.token.is_empty() {
        return Ok(form_err(&headers, AppError::BadRequest("hw_id and token required".to_string())));
    }
    let r = sqlx::query("INSERT INTO devices (hw_id, token_hash) VALUES ($1,$2)")
        .bind(f.hw_id.trim())
        .bind(crate::routes::sha256_hex(&f.token))
        .execute(&state.pool)
        .await;
    match r {
        Ok(_) if headers.contains_key("hx-request") => {
            tracing::info!(hw_id = %f.hw_id.trim(), by = %_auth.0.username, "device registered");
            Ok(Html(format!(
                "<tr><td>{}</td><td>—</td></tr>\
             <div id=\"token-banner\" hx-swap-oob=\"true\" class=\"advisory\">\
             Token for {} (shown once — copy it now): <code>{}</code>\
             <button type=\"button\" class=\"btn btn-ghost btn-sm\" onclick=\"document.getElementById('token-banner').remove()\" aria-label=\"Dismiss\">Dismiss</button></div>",
            dashboard::html_escape(f.hw_id.trim()),
            dashboard::html_escape(f.hw_id.trim()),
            dashboard::html_escape(&f.token),
        ))
        .into_response())
        }
        Ok(_) => {
            tracing::info!(hw_id = %f.hw_id.trim(), by = %_auth.0.username, "device registered");
            Ok(Html(dashboard::page_shell(
                "Device registered",
            &format!(
                "<div class=\"advisory\">Token for {} (shown once — copy it now): <code>{}</code></div>\
                 <p><a href=\"/admin/devices\">Back to devices</a></p>",
                dashboard::html_escape(f.hw_id.trim()),
                dashboard::html_escape(&f.token),
            ),
        ))
        .into_response())
        }
        Err(e) if is_unique_violation(&e) => {
            tracing::warn!(hw_id = %f.hw_id.trim(), by = %_auth.0.username, "admin_create_device rejected: already_registered");
            Ok(form_err(&headers, AppError::Conflict("device already registered".to_string())))
        }
        Err(e) => Err(AppError::Internal(e.to_string())),
    }
}

#[derive(Template)]
#[template(path = "admin_staff.html")]
struct AdminStaffTemplate {
    rows: Vec<AdminStaffRow>,
}

struct AdminStaffRow {
    username: String,
    role: String,
}

pub async fn admin_staff(
    State(state): State<AppState>,
    _auth: InstructorAuth,
) -> Result<Html<String>, AppError> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT username, role FROM users WHERE role <> 'participant' ORDER BY username")
            .fetch_all(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(Html(
        AdminStaffTemplate {
            rows: rows
                .into_iter()
                .map(|(username, role)| AdminStaffRow { username, role })
                .collect(),
        }
        .render()
        .map_err(|e| AppError::Internal(e.to_string()))?,
    ))
}

#[derive(Deserialize)]
pub struct StaffForm {
    pub username: String,
    pub password: String,
    pub role: String,
}

pub async fn admin_create_staff(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    headers: HeaderMap,
    FragmentForm(f): FragmentForm<StaffForm>,
) -> Result<Response, AppError> {
    if f.role != "instructor" && f.role != "volunteer" {
        tracing::warn!(username = %f.username.trim(), role = %f.role, by = %_auth.0.username, "admin_create_staff rejected: bad_role");
        return Ok(form_err(&headers, AppError::BadRequest("role must be instructor|volunteer".to_string())));
    }
    if f.username.trim().is_empty() || f.password.is_empty() {
        return Ok(form_err(&headers, AppError::BadRequest("username and password required".to_string())));
    }
    let hash = tokio::task::spawn_blocking(move || crate::auth::password::hash(&f.password))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .map_err(AppError::Internal)?;
    let r = sqlx::query(
        "INSERT INTO users (username, password_hash, role) VALUES ($1,$2,$3)",
    )
    .bind(f.username.trim())
    .bind(&hash)
    .bind(&f.role)
    .execute(&state.pool)
    .await;
    match r {
        Ok(_) if headers.contains_key("hx-request") => {
            tracing::info!(username = %f.username.trim(), role = %f.role, by = %_auth.0.username, "staff created");
            Ok(Html(format!(
                "<tr><td>{}</td><td>{}</td></tr>",
            dashboard::html_escape(f.username.trim()),
            dashboard::html_escape(&f.role),
        ))
        .into_response())
        }
        Ok(_) => {
            tracing::info!(username = %f.username.trim(), role = %f.role, by = %_auth.0.username, "staff created");
            Ok((
            StatusCode::SEE_OTHER,
            [("location", "/admin/staff")],
            "",
        )
        .into_response())
        }
        Err(e) if is_unique_violation(&e) => {
            tracing::warn!(username = %f.username.trim(), by = %_auth.0.username, "admin_create_staff rejected: username_taken");
            Ok(form_err(&headers, AppError::Conflict("username taken".to_string())))
        }
        Err(e) => Err(AppError::Internal(e.to_string())),
    }
}

fn is_unique_violation(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .is_some_and(|d| d.code().as_deref() == Some("23505"))
}
