use super::admin::{insert_link, resolve_device, unlink_by_participant};
use super::extract::EnvelopeJson;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;

use crate::auth::guard::AppAuth;
use crate::error::AppError;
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
    #[allow(clippy::type_complexity)]
    let assignment: Option<(
        String,
        Option<String>,
        Option<String>,
        Option<i32>,
        Option<String>,
        chrono::DateTime<chrono::Utc>,
    )> =
        match pid {
            Some(pid) => sqlx::query_as(
                "SELECT exercise, category, tracking, target_reps, target_note, assigned_at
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
        Some((exercise, category, tracking, target_reps, target_note, assigned_at)) => {
            Ok(Json(serde_json::json!({
                "exercise": exercise,
                "category": category,
                "tracking": tracking,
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
    let device_id = match resolve_device(&state.pool, &b.hw_id, &b.device_token).await {
        Ok(d) => d,
        Err(e @ AppError::NotFound(_)) => {
            tracing::warn!(username = %auth.username, hw_id = %b.hw_id.trim(), "link rejected: unknown_device");
            return Err(e);
        }
        Err(e @ AppError::Unauthorized(_)) => {
            tracing::warn!(username = %auth.username, hw_id = %b.hw_id.trim(), "link rejected: bad_device_token");
            return Err(e);
        }
        Err(e) => return Err(e),
    };
    let Some(pid) = participant_id(&state.pool, auth.user_id).await? else {
        return Err(AppError::BadRequest("no participant profile".to_string()));
    };
    let linked_at = insert_link(&state.pool, device_id, pid).await?;
    super::admin::queue_current_block(&state.pool, &state.registry, device_id, pid).await;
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
    let (device_id, unlinked_at) = unlink_by_participant(&state.pool, pid).await?;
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
