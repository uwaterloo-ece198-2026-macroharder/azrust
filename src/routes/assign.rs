use std::time::Instant;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::Json;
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

/// Updated card fragment for htmx swaps (live entry when seen, else a
/// quiet synthetic entry so the fragment always renders).
async fn card_fragment(state: &AppState, pid: i64, code: &str) -> String {
    match state.live.get(pid) {
        Some(e) => dashboard::render_card(&dashboard::card_data(&state.pool, &e).await),
        None => dashboard::render_card(&dashboard::card_data(
            &state.pool,
            &LiveEntry {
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
            },
        )
        .await),
    }
}

/// Assign or change one participant's workout; pushes `set_exercise`.
pub async fn assign(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(pid): Path<i64>,
    Json(b): Json<AssignBody>,
) -> Result<Response, AppError> {
    if b.exercise.trim().is_empty() {
        return Err(AppError::BadRequest("exercise required".to_string()));
    }
    let code = participant_code(&state.pool, pid).await?;
    let sid = open_session(&state.pool).await?;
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
    if let Some(dev) = linked_device(&state.pool, pid).await? {
        let cmd = WireCommand::SetExercise {
            exercise: b.exercise.trim().to_string(),
            category: b.category,
            target_reps: b.target_reps,
        };
        let _ = state.registry.dispatch(dev, cmd);
    }
    Ok((StatusCode::OK, Html(card_fragment(&state, pid, &code).await)).into_response())
}

/// Set one participant's HR zone; pushes `set_zone`.
pub async fn zone(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(pid): Path<i64>,
    Json(b): Json<ZoneBody>,
) -> Result<Response, AppError> {
    if b.low_bpm >= b.high_bpm || b.low_bpm < 40 || b.high_bpm > 220 {
        return Err(AppError::BadRequest(
            "need 40 <= low < high <= 220".to_string(),
        ));
    }
    let code = participant_code(&state.pool, pid).await?;
    let sid = open_session(&state.pool).await?;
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
    if let Some(dev) = linked_device(&state.pool, pid).await? {
        let _ = state.registry.dispatch(
            dev,
            WireCommand::SetZone {
                low_bpm: b.low_bpm,
                high_bpm: b.high_bpm,
            },
        );
    }
    Ok((StatusCode::OK, Html(card_fragment(&state, pid, &code).await)).into_response())
}

/// Group assign (Product §4.3): one txn, per-device live-or-queued dispatch.
/// Per-device failures never roll back stored rows.
pub async fn bulk(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(sid): Path<i64>,
    Json(b): Json<BulkBody>,
) -> Result<Response, AppError> {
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
        if !exists {
            return Err(AppError::NotFound("unknown session".to_string()));
        }
        return Err(AppError::Conflict("session already ended".to_string()));
    }
    if b.exercise.trim().is_empty() {
        return Err(AppError::BadRequest("exercise required".to_string()));
    }
    if b.participant_ids.is_empty() || b.participant_ids.len() > 30 {
        return Err(AppError::BadRequest(
            "participant_ids must hold 1-30 entries".to_string(),
        ));
    }
    for pid in &b.participant_ids {
        participant_code(&state.pool, *pid).await?;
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
        }
    }
    Ok((
        StatusCode::OK,
        Json(serde_json::json!({
            "session_id": sid,
            "exercise": b.exercise.trim(),
            "assigned": b.participant_ids.len(),
            "delivered": delivered,
            "queued": queued,
        })),
    )
        .into_response())
}
