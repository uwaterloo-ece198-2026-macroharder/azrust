use super::extract::EnvelopeJson;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use sqlx::Row;

use crate::auth::guard::InstructorAuth;
use crate::error::AppError;
use crate::routes::sha256_hex;
use crate::state::AppState;

#[derive(Deserialize)]
pub struct AdminLinkBody {
    pub participant_id: i64,
    pub hw_id: String,
    pub device_token: String,
}

#[derive(Deserialize)]
pub struct AdminUnlinkBody {
    pub device_id: i64,
}

/// Shared device-link core: JSON admin endpoints below, the admin fragment
/// UI in `pages.rs`, and participant self-service in `participant.rs`.
/// Retired bands never resolve (they 404 as unknown devices everywhere).
/// Participant-existence wording stays caller-side (admin 404s, the app
/// 400s on a missing profile).

/// Resolve an active device by hardware id + token proof.
pub(crate) async fn resolve_device(
    pool: &sqlx::PgPool,
    hw_id: &str,
    device_token: &str,
) -> Result<i64, AppError> {
    let dev: Option<(i64, String)> = sqlx::query_as(
        "SELECT id, token_hash FROM devices WHERE hw_id = $1 AND retired_at IS NULL",
    )
    .bind(hw_id.trim())
    .fetch_optional(pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let Some((device_id, stored)) = dev else {
        return Err(AppError::NotFound("unknown device".to_string()));
    };
    if stored != sha256_hex(device_token) {
        return Err(AppError::Unauthorized("bad device token".to_string()));
    }
    Ok(device_id)
}

/// Insert the active link (unique index guards double-linking).
pub(crate) async fn insert_link(
    pool: &sqlx::PgPool,
    device_id: i64,
    participant_id: i64,
) -> Result<chrono::DateTime<chrono::Utc>, AppError> {
    let row = sqlx::query(
        "INSERT INTO device_links (device_id, participant_id) VALUES ($1,$2)
         RETURNING linked_at",
    )
    .bind(device_id)
    .bind(participant_id)
    .fetch_one(pool)
    .await
    .map_err(|e| {
        if is_unique_violation(&e) {
            AppError::Conflict("device or participant already linked".to_string())
        } else {
            AppError::Internal(e.to_string())
        }
    })?;
    row.try_get("linked_at")
        .map_err(|e| AppError::Internal(e.to_string()))
}

/// Queue the open session's current phase, target zone, and active assignment
/// for a freshly linked band, so a mid-session band swap learns the full state
/// without waiting for the instructor to re-send each one.
/// No-op when no session is open; never fails the link itself.
pub(crate) async fn queue_current_block(
    pool: &sqlx::PgPool,
    registry: &crate::commands::CmdRegistry,
    device_id: i64,
    participant_id: i64,
) {
    let session: Option<(i64, Option<String>)> =
        sqlx::query_as("SELECT id, block FROM sessions WHERE ended_at IS NULL LIMIT 1")
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
    let Some((sid, block)) = session else {
        return;
    };
    if let Some(block) = block {
        registry.dispatch(device_id, crate::protocol::Command::SetBlock { block });
    }
    let zone: Option<(i32, i32)> = sqlx::query_as(
        "SELECT low_bpm, high_bpm FROM session_zones
          WHERE session_id = $1 AND participant_id = $2",
    )
    .bind(sid)
    .bind(participant_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    if let Some((low_bpm, high_bpm)) = zone {
        registry.dispatch(
            device_id,
            crate::protocol::Command::SetZone {
                low_bpm: i64::from(low_bpm),
                high_bpm: i64::from(high_bpm),
            },
        );
    }
    #[allow(clippy::type_complexity)]
    let assign: Option<(String, Option<String>, Option<String>, Option<i32>)> = sqlx::query_as(
        "SELECT exercise, category, tracking, target_reps FROM assignments
          WHERE session_id = $1 AND participant_id = $2
          ORDER BY assigned_at DESC LIMIT 1",
    )
    .bind(sid)
    .bind(participant_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    if let Some((exercise, category, tracking, target_reps)) = assign {
        registry.dispatch(
            device_id,
            crate::protocol::Command::SetExercise {
                exercise,
                category,
                tracking,
                target_reps: target_reps.map(i64::from),
            },
        );
    }
}

/// Close the active link for one device.
pub(crate) async fn unlink_by_device(
    pool: &sqlx::PgPool,
    device_id: i64,
) -> Result<(i64, chrono::DateTime<chrono::Utc>), AppError> {
    let row = sqlx::query(
        "UPDATE device_links SET unlinked_at = now()
         WHERE device_id = $1 AND unlinked_at IS NULL
         RETURNING participant_id, unlinked_at",
    )
    .bind(device_id)
    .fetch_one(pool)
    .await
    .map_err(|_| AppError::NotFound("no active link".to_string()))?;
    let participant_id: i64 = row
        .try_get("participant_id")
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let unlinked_at: chrono::DateTime<chrono::Utc> = row
        .try_get("unlinked_at")
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok((participant_id, unlinked_at))
}

/// Close the caller's active link (participant self-service + fragment UI).
pub(crate) async fn unlink_by_participant(
    pool: &sqlx::PgPool,
    participant_id: i64,
) -> Result<(i64, chrono::DateTime<chrono::Utc>), AppError> {
    let row = sqlx::query(
        "UPDATE device_links SET unlinked_at = now()
         WHERE participant_id = $1 AND unlinked_at IS NULL
         RETURNING device_id, unlinked_at",
    )
    .bind(participant_id)
    .fetch_one(pool)
    .await
    .map_err(|_| AppError::NotFound("no active link".to_string()))?;
    let device_id: i64 = row
        .try_get("device_id")
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let unlinked_at: chrono::DateTime<chrono::Utc> = row
        .try_get("unlinked_at")
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok((device_id, unlinked_at))
}

/// Instructor-only link override for participants who cannot manage the app
/// (Product §4.10 passive users; volunteers stay read-only).
pub async fn links(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    EnvelopeJson(b): EnvelopeJson<AdminLinkBody>,
) -> Result<Response, AppError> {
    let device_id = match resolve_device(&state.pool, &b.hw_id, &b.device_token).await {
        Ok(d) => d,
        Err(e @ AppError::NotFound(_)) => {
            tracing::warn!(by = %_auth.0.username, hw_id = %b.hw_id.trim(), "admin_links rejected: unknown_device");
            return Err(e);
        }
        Err(e @ AppError::Unauthorized(_)) => {
            tracing::warn!(by = %_auth.0.username, hw_id = %b.hw_id.trim(), "admin_links rejected: bad_device_token");
            return Err(e);
        }
        Err(e) => return Err(e),
    };
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM participants WHERE id = $1 AND archived_at IS NULL)")
            .bind(b.participant_id)
            .fetch_one(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
    if !exists {
        tracing::warn!(by = %_auth.0.username, participant_id = b.participant_id, "admin_links rejected: unknown_participant");
        return Err(AppError::NotFound("unknown participant".to_string()));
    }
    let linked_at = insert_link(&state.pool, device_id, b.participant_id).await?;
    queue_current_block(&state.pool, &state.registry, device_id, b.participant_id).await;
    tracing::info!(by = %_auth.0.username, device_id, participant_id = b.participant_id, "admin linked device");
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "device_id": device_id,
            "participant_id": b.participant_id,
            "linked_at": linked_at,
        })),
    )
        .into_response())
}

/// Instructor-only unlink by device.
pub async fn unlink(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    EnvelopeJson(b): EnvelopeJson<AdminUnlinkBody>,
) -> Result<Response, AppError> {
    let (participant_id, unlinked_at) = match unlink_by_device(&state.pool, b.device_id).await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(by = %_auth.0.username, device_id = b.device_id, "admin_unlink rejected: no_active_link");
            return Err(e);
        }
    };
    tracing::info!(by = %_auth.0.username, device_id = b.device_id, participant_id, "admin unlinked device");
    Ok(Json(serde_json::json!({
        "device_id": b.device_id,
        "participant_id": participant_id,
        "unlinked_at": unlinked_at,
    }))
    .into_response())
}

fn is_unique_violation(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .is_some_and(|d| d.code().as_deref() == Some("23505"))
}
