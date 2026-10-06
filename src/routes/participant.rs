use super::extract::EnvelopeJson;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use sqlx::Row;

use crate::auth::guard::AppAuth;
use crate::error::AppError;
use crate::routes::sha256_hex;
use crate::state::AppState;

#[derive(Deserialize)]
pub struct LinkBody {
    pub hw_id: String,
    pub device_token: String,
}

async fn participant_id(pool: &sqlx::PgPool, user_id: i64) -> Result<Option<i64>, AppError> {
    sqlx::query_scalar::<_, i64>("SELECT id FROM participants WHERE user_id = $1")
        .bind(user_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))
}

/// Profile + current device link (API spec §7).
pub async fn me(
    State(state): State<AppState>,
    auth: AppAuth,
) -> Result<Response, AppError> {
    let row: Option<(Option<String>, Option<i32>, Option<i32>)> = sqlx::query_as(
        "SELECT code, rest_hr, max_hr FROM participants WHERE user_id = $1",
    )
    .bind(auth.user_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let link: Option<(String, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT d.hw_id, l.linked_at FROM device_links l
         JOIN devices d ON d.id = l.device_id
         JOIN participants p ON p.id = l.participant_id
         WHERE p.user_id = $1 AND l.unlinked_at IS NULL",
    )
    .bind(auth.user_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let (code, rest_hr, max_hr) = row.unwrap_or((None, None, None));
    Ok(Json(serde_json::json!({
        "username": auth.username,
        "code": code,
        "rest_hr": rest_hr,
        "max_hr": max_hr,
        "device": link.map(|(hw_id, linked_at)| serde_json::json!({"hw_id": hw_id, "linked_at": linked_at})),
    }))
    .into_response())
}

/// The participant's current assigned exercise (shown in the app).
pub async fn my_assignment(
    State(state): State<AppState>,
    auth: AppAuth,
) -> Result<Response, AppError> {
    let pid = participant_id(&state.pool, auth.user_id).await?;
    let assignment: Option<(String, Option<String>, Option<i32>, Option<String>, chrono::DateTime<chrono::Utc>)> =
        match pid {
            Some(pid) => sqlx::query_as(
                "SELECT exercise, category, target_reps, target_note, assigned_at
                 FROM assignments WHERE participant_id = $1
                 AND session_id = (SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1)
                 ORDER BY assigned_at DESC LIMIT 1",
            )
            .bind(pid)
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?,
            None => None,
        };
    match assignment {
        Some((exercise, category, target_reps, target_note, assigned_at)) => {
            Ok(Json(serde_json::json!({
                "exercise": exercise,
                "category": category,
                "target_reps": target_reps,
                "target_note": target_note,
                "assigned_at": assigned_at,
            }))
            .into_response())
        }
        None => Ok(Json(serde_json::Value::Null).into_response()),
    }
}

/// Link a device (Backend §6.3): proves possession via the bonded-BLE token.
pub async fn link(
    State(state): State<AppState>,
    auth: AppAuth,
    EnvelopeJson(b): EnvelopeJson<LinkBody>,
) -> Result<Response, AppError> {
    let dev: Option<(i64, String)> =
        sqlx::query_as("SELECT id, token_hash FROM devices WHERE hw_id = $1")
            .bind(b.hw_id.trim())
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
    let Some((device_id, stored)) = dev else {
        tracing::warn!(username = %auth.username, hw_id = %b.hw_id.trim(), "link rejected: unknown_device");
        return Err(AppError::NotFound("unknown device".to_string()));
    };
    if stored != sha256_hex(&b.device_token) {
        tracing::warn!(username = %auth.username, device_id, "link rejected: bad_device_token");
        return Err(AppError::Unauthorized("bad device token".to_string()));
    }
    let Some(pid) = participant_id(&state.pool, auth.user_id).await? else {
        return Err(AppError::BadRequest("no participant profile".to_string()));
    };
    let row = sqlx::query(
        "INSERT INTO device_links (device_id, participant_id) VALUES ($1,$2)
         RETURNING linked_at",
    )
    .bind(device_id)
    .bind(pid)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| {
        if is_unique_violation(&e) {
            AppError::Conflict("device or participant already linked".to_string())
        } else {
            AppError::Internal(e.to_string())
        }
    })?;
    let linked_at: chrono::DateTime<chrono::Utc> =
        row.try_get("linked_at").map_err(|e| AppError::Internal(e.to_string()))?;
    tracing::info!(username = %auth.username, device_id, pid, "device linked");
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "device_id": device_id,
            "participant_id": pid,
            "linked_at": linked_at,
        })),
    )
        .into_response())
}

/// Unlink the caller's current device.
pub async fn unlink(
    State(state): State<AppState>,
    auth: AppAuth,
) -> Result<Response, AppError> {
    let Some(pid) = participant_id(&state.pool, auth.user_id).await? else {
        tracing::warn!(username = %auth.username, "unlink rejected: no_active_link");
        return Err(AppError::NotFound("no active link".to_string()));
    };
    let row = sqlx::query(
        "UPDATE device_links SET unlinked_at = now()
         WHERE participant_id = $1 AND unlinked_at IS NULL
         RETURNING device_id, unlinked_at",
    )
    .bind(pid)
    .fetch_one(&state.pool)
    .await
    .map_err(|_| AppError::NotFound("no active link".to_string()))?;
    let device_id: i64 = row
        .try_get("device_id")
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let unlinked_at: chrono::DateTime<chrono::Utc> = row
        .try_get("unlinked_at")
        .map_err(|e| AppError::Internal(e.to_string()))?;
    tracing::info!(username = %auth.username, device_id, pid, "device unlinked");
    Ok(Json(serde_json::json!({
        "device_id": device_id,
        "participant_id": pid,
        "unlinked_at": unlinked_at,
    }))
    .into_response())
}

/// Delete account: unlink device, drop user (tokens cascade).
pub async fn delete_account(
    State(state): State<AppState>,
    auth: AppAuth,
) -> Result<Response, AppError> {
    if let Some(pid) = participant_id(&state.pool, auth.user_id).await? {
        sqlx::query(
            "UPDATE device_links SET unlinked_at = now()
             WHERE participant_id = $1 AND unlinked_at IS NULL",
        )
        .bind(pid)
        .execute(&state.pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    }
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(auth.user_id)
        .execute(&state.pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    tracing::info!(username = %auth.username, user_id = auth.user_id, "account deleted");
    Ok(StatusCode::NO_CONTENT.into_response())
}

fn is_unique_violation(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .is_some_and(|d| d.code().as_deref() == Some("23505"))
}
