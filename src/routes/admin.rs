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

/// Instructor-only link override for participants who cannot manage the app
/// (Product §4.10 passive users; volunteers stay read-only).
pub async fn links(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    EnvelopeJson(b): EnvelopeJson<AdminLinkBody>,
) -> Result<Response, AppError> {
    let dev: Option<(i64, String)> =
        sqlx::query_as("SELECT id, token_hash FROM devices WHERE hw_id = $1")
            .bind(b.hw_id.trim())
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
    let Some((device_id, stored)) = dev else {
        tracing::warn!(by = %_auth.0.username, hw_id = %b.hw_id.trim(), "admin_links rejected: unknown_device");
        return Err(AppError::NotFound("unknown device".to_string()));
    };
    if stored != sha256_hex(&b.device_token) {
        tracing::warn!(by = %_auth.0.username, device_id, "admin_links rejected: bad_device_token");
        return Err(AppError::Unauthorized("bad device token".to_string()));
    }
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM participants WHERE id = $1)")
            .bind(b.participant_id)
            .fetch_one(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
    if !exists {
        tracing::warn!(by = %_auth.0.username, participant_id = b.participant_id, "admin_links rejected: unknown_participant");
        return Err(AppError::NotFound("unknown participant".to_string()));
    }
    let row = sqlx::query(
        "INSERT INTO device_links (device_id, participant_id) VALUES ($1,$2)
         RETURNING linked_at",
    )
    .bind(device_id)
    .bind(b.participant_id)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| {
        if is_unique_violation(&e) {
            AppError::Conflict("device or participant already linked".to_string())
        } else {
            AppError::Internal(e.to_string())
        }
    })?;
    let linked_at: chrono::DateTime<chrono::Utc> = row
        .try_get("linked_at")
        .map_err(|e| AppError::Internal(e.to_string()))?;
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
    let row = sqlx::query(
        "UPDATE device_links SET unlinked_at = now()
         WHERE device_id = $1 AND unlinked_at IS NULL
         RETURNING participant_id, unlinked_at",
    )
    .bind(b.device_id)
    .fetch_one(&state.pool)
    .await
    .map_err(|_| {
        tracing::warn!(by = %_auth.0.username, device_id = b.device_id, "admin_unlink rejected: no_active_link");
        AppError::NotFound("no active link".to_string())
    })?;
    let participant_id: i64 = row
        .try_get("participant_id")
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let unlinked_at: chrono::DateTime<chrono::Utc> = row
        .try_get("unlinked_at")
        .map_err(|e| AppError::Internal(e.to_string()))?;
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
