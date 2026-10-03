use std::time::Instant;

use askama::Template;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::Form;
use serde::Deserialize;

use crate::auth::guard::InstructorAuth;
use crate::dashboard;
use crate::error::AppError;
use crate::live::LiveEntry;
use crate::state::AppState;

/// Cloudflare test sitekey (public, always passes); override for prod.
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
pub async fn grid(
    State(state): State<AppState>,
    _auth: InstructorAuth,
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
            "<p>No active session — <a href=\"/sessions\">start one</a> to see live data.</p>",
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
        }
        .render()
        .map_err(|e| AppError::Internal(e.to_string()))?,
    ))
}

#[derive(Template)]
#[template(path = "sessions.html")]
struct SessionsTemplate {
    sessions: Vec<SessionRow>,
}

struct SessionRow {
    id: i64,
    started: String,
    ended: String,
    block: String,
}

pub async fn sessions(
    State(state): State<AppState>,
    _auth: InstructorAuth,
) -> Result<Html<String>, AppError> {
    let rows: Vec<(i64, chrono::DateTime<chrono::Utc>, Option<chrono::DateTime<chrono::Utc>>, Option<String>)> =
        sqlx::query_as("SELECT id, started_at, ended_at, block FROM sessions ORDER BY started_at DESC")
            .fetch_all(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(Html(
        SessionsTemplate {
            sessions: rows
                .into_iter()
                .map(|(id, started, ended, block)| SessionRow {
                    id,
                    started: started.to_rfc3339(),
                    ended: ended.map(|e| e.to_rfc3339()).unwrap_or_else(|| "open".to_string()),
                    block: block.unwrap_or_else(|| "—".to_string()),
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
                rpe: p.rpe.max.map(|m| format!("max {m} (n={})", p.rpe.count)).unwrap_or_else(|| "—".to_string()),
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
    Form(f): Form<SessionForm>,
) -> Result<Response, AppError> {
    if let Some(b) = &f.block {
        if !BLOCKS.contains(&b.as_str()) {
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
        Ok(_) => Ok((StatusCode::SEE_OTHER, [("location", "/sessions")], "").into_response()),
        Err(e) if is_unique_violation(&e) => {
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
        Some(true) => Ok((StatusCode::SEE_OTHER, [("location", "/sessions")], "").into_response()),
        _ => {
            let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sessions WHERE id = $1)")
                .bind(sid)
                .fetch_one(&state.pool)
                .await
                .map_err(|e| AppError::Internal(e.to_string()))?;
            if exists {
                Err(AppError::Conflict("session already ended".to_string()))
            } else {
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
    Form(f): Form<BlockForm>,
) -> Result<Response, AppError> {
    if !BLOCKS.contains(&f.block.as_str()) {
        return Err(AppError::BadRequest("bad block".to_string()));
    }
    let n = sqlx::query("UPDATE sessions SET block = $1 WHERE id = $2 AND ended_at IS NULL")
        .bind(&f.block)
        .bind(sid)
        .execute(&state.pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound("no open session".to_string()));
    }
    if headers.contains_key("hx-request") {
        let session: Option<(chrono::DateTime<chrono::Utc>,)> =
            sqlx::query_as("SELECT started_at FROM sessions WHERE id = $1")
                .bind(sid)
                .fetch_optional(&state.pool)
                .await
                .map_err(|e| AppError::Internal(e.to_string()))?;
        let Some((started_at,)) = session else {
            return Err(AppError::NotFound("no open session".to_string()));
        };
        let html = SessionHeaderTemplate {
            sid,
            started: started_at.format("%Y-%m-%d %H:%M").to_string(),
            started_iso: started_at.to_rfc3339(),
            block: f.block,
            live_count: state.live.snapshot().len(),
        }
        .render()
        .map_err(|e| AppError::Internal(e.to_string()))?;
        return Ok(Html(html).into_response());
    }
    Ok((StatusCode::SEE_OTHER, [("location", "/")], "").into_response())
}

#[derive(Template)]
#[template(path = "admin_participants.html")]
struct AdminParticipantsTemplate {
    rows: Vec<AdminParticipantRow>,
}

struct AdminParticipantRow {
    code: String,
    rest: String,
    max: String,
    device: String,
}

pub async fn admin_participants(
    State(state): State<AppState>,
    _auth: InstructorAuth,
) -> Result<Html<String>, AppError> {
    let rows: Vec<(String, Option<i32>, Option<i32>, Option<String>)> = sqlx::query_as(
        "SELECT p.code, p.rest_hr, p.max_hr, d.hw_id FROM participants p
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
                .map(|(code, rest, max, device)| AdminParticipantRow {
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
    Form(f): Form<ParticipantForm>,
) -> Result<Response, AppError> {
    if f.code.trim().is_empty() {
        return Err(AppError::BadRequest("code required".to_string()));
    }
    let r = sqlx::query(
        "INSERT INTO participants (code, rest_hr, max_hr) VALUES ($1,$2,$3)",
    )
    .bind(f.code.trim())
    .bind(opt_int(f.rest_hr)?)
    .bind(opt_int(f.max_hr)?)
    .execute(&state.pool)
    .await;
    match r {
        Ok(_) => Ok((
            StatusCode::SEE_OTHER,
            [("location", "/admin/participants")],
            "",
        )
            .into_response()),
        Err(e) if is_unique_violation(&e) => {
            Err(AppError::Conflict("code taken".to_string()))
        }
        Err(e) => Err(AppError::Internal(e.to_string())),
    }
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
    Form(f): Form<DeviceForm>,
) -> Result<Response, AppError> {
    if f.hw_id.trim().is_empty() || f.token.is_empty() {
        return Err(AppError::BadRequest("hw_id and token required".to_string()));
    }
    let r = sqlx::query("INSERT INTO devices (hw_id, token_hash) VALUES ($1,$2)")
        .bind(f.hw_id.trim())
        .bind(crate::routes::sha256_hex(&f.token))
        .execute(&state.pool)
        .await;
    match r {
        Ok(_) => Ok(Html(format!(
            "<p>Token for {} (shown once — copy it now): <code>{}</code></p>\
             <p><a href=\"/admin/devices\">Back to devices</a></p>",
            dashboard::html_escape(&f.hw_id),
            dashboard::html_escape(&f.token),
        ))
        .into_response()),
        Err(e) if is_unique_violation(&e) => {
            Err(AppError::Conflict("device already registered".to_string()))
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
    Form(f): Form<StaffForm>,
) -> Result<Response, AppError> {
    if f.role != "instructor" && f.role != "volunteer" {
        return Err(AppError::BadRequest("role must be instructor|volunteer".to_string()));
    }
    if f.username.trim().is_empty() || f.password.is_empty() {
        return Err(AppError::BadRequest("username and password required".to_string()));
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
        Ok(_) => Ok((
            StatusCode::SEE_OTHER,
            [("location", "/admin/staff")],
            "",
        )
            .into_response()),
        Err(e) if is_unique_violation(&e) => {
            Err(AppError::Conflict("username taken".to_string()))
        }
        Err(e) => Err(AppError::Internal(e.to_string())),
    }
}

fn is_unique_violation(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .is_some_and(|d| d.code().as_deref() == Some("23505"))
}
