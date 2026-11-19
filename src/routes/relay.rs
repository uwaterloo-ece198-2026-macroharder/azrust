use axum::body::Bytes;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::Json;

use crate::error::AppError;
use crate::protocol::{CommandAckStatus, DeviceMessage, ServerMessage};
use crate::routes::{bearer_token, sha256_hex};
use crate::state::{now_ms, AppState};

use super::ingest_http::MAX_BODY_BYTES;

async fn device_id(pool: &sqlx::PgPool, token: &str) -> Result<i64, AppError> {
    sqlx::query_scalar::<_, i64>("SELECT id FROM devices WHERE token_hash=$1 AND retired_at IS NULL")
        .bind(sha256_hex(token))
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .ok_or_else(|| AppError::Unauthorized("unknown device token".to_string()))
}

/// App poll for queued commands (BLE-via-app downlink, Protocol §5-§6.2).
///
/// Auth: device-token (`Authorization: Bearer`), same token the app uses for
/// relay ingest (Spec §8.2) — the app holds it from the bonded BLE `info`
/// read (§5.3) in platform secure storage.
///
/// Drains the pending queue (oldest first, like the WS flush on connect).
/// The app writes each entry unchanged to the band's BLE `command`
/// characteristic, framed per §5.2 (2-byte BE length prefix, MTU slices).
/// Empty array when nothing is queued; poll again after relaying frames or
/// when the UI hints at a new assignment/zone.
pub async fn commands(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, AppError> {
    let token = bearer_token(&headers)
        .ok_or_else(|| AppError::Unauthorized("missing or invalid authorization".to_string()))?;
    let device_id = device_id(&state.pool, token).await?;
    if !state.limiter.check(device_id) {
        return Err(AppError::RateLimited("too many requests".to_string()));
    }
    let pending = state.registry.take_pending(device_id);
    let out: Vec<serde_json::Value> = pending
        .into_iter()
        .map(|p| {
            serde_json::to_value(&ServerMessage::Command {
                cmd_id: p.cmd_id,
                cmd: p.cmd,
            })
            .unwrap_or(serde_json::Value::Null)
        })
        .collect();
    Ok(Json(serde_json::json!({
        "server_time": now_ms(),
        "commands": out,
    })))
}

/// App-forwarded `command_ack` from the band (BLE-via-app downlink).
///
/// The band has no direct server path here, so it sends `command_ack` over
/// BLE (e.g. via the `frames` notify as JSON), the app forwards it here with
/// the device token, and the server records it like a WS `command_ack`
/// (drives the assign-response UX via `last_ack`).
///
/// Accepts both the full device message
/// `{"type":"command_ack","cmd_id":1,"status":"applied"}` and the bare
/// `{"cmd_id":1,"status":"applied"}` for convenience.
pub async fn ack(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<serde_json::Value>, AppError> {
    if body.len() > MAX_BODY_BYTES {
        return Err(AppError::TooLarge(format!(
            "body {} bytes exceeds 64KB limit",
            body.len()
        )));
    }
    let token = bearer_token(&headers)
        .ok_or_else(|| AppError::Unauthorized("missing or invalid authorization".to_string()))?;
    let device_id = device_id(&state.pool, token).await?;
    if !state.limiter.check(device_id) {
        return Err(AppError::RateLimited("too many requests".to_string()));
    }
    // Prefer the typed device message; fall back to the bare shape.
    let (cmd_id, status) = match serde_json::from_slice::<DeviceMessage>(&body) {
        Ok(DeviceMessage::CommandAck { cmd_id, status }) => (cmd_id, status),
        Ok(_) => {
            return Err(AppError::BadRequest(
                "expected a command_ack message".to_string(),
            ));
        }
        Err(_) => {
            #[derive(serde::Deserialize)]
            struct Bare {
                cmd_id: i64,
                status: CommandAckStatus,
            }
            match serde_json::from_slice::<Bare>(&body) {
                Ok(b) => (b.cmd_id, b.status),
                Err(e) => return Err(AppError::BadRequest(e.to_string())),
            }
        }
    };
    state.registry.record_ack(device_id, cmd_id, status);
    if status == crate::protocol::CommandAckStatus::Ignored {
        tracing::warn!(device_id, cmd_id, "band ignored command via app relay");
    }
    if let Ok(Some(pid)) = sqlx::query_scalar::<_, i64>(
        "SELECT participant_id FROM device_links WHERE device_id=$1 AND unlinked_at IS NULL",
    )
    .bind(device_id)
    .fetch_optional(&state.pool)
    .await
    {
        state.live.mark_dirty(pid);
    }
    Ok(Json(serde_json::json!({"ok": true, "cmd_id": cmd_id})))
}
