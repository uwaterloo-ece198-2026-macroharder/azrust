use crate::error::AppError;
use crate::ingest;
use crate::protocol::{validate, Command as WireCommand, DeviceMessage, FramesPacket};
use crate::routes::{bearer_token, sha256_hex};
use crate::state::{now_ms, AppState};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::Json;

/// Wire cap per API spec §1: enforced before parsing so oversized
/// requests are rejected cheaply. (The `Bytes` extractor caps at axum's
/// 2MB default first; anything above that still yields a 413 status.)
pub const MAX_BODY_BYTES: usize = 64 * 1024;

pub async fn ingest(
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
    let device_id: Option<i64> = sqlx::query_scalar("SELECT id FROM devices WHERE token_hash=$1")
        .bind(sha256_hex(token))
        .fetch_optional(&state.pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .flatten()
        .map(|id: i64| id);
    let device_id =
        device_id.ok_or_else(|| AppError::Unauthorized("unknown device token".to_string()))?;
    if !state.limiter.check(device_id) {
        return Err(AppError::RateLimited("too many requests".to_string()));
    }

    let msg: DeviceMessage =
        serde_json::from_slice(&body).map_err(|e| AppError::BadRequest(e.to_string()))?;
    let (boot_id, frames) = match msg {
        DeviceMessage::Frames { boot_id, frames } => (boot_id, frames),
        _ => {
            return Err(AppError::BadRequest(
                "expected a frames message".to_string(),
            ));
        }
    };
    if frames.is_empty() {
        return Err(AppError::BadRequest("no frames".to_string()));
    }
    let packet = FramesPacket { boot_id, frames };
    let now = now_ms();
    validate(&packet, now).map_err(AppError::from_validation)?;

    let participant_id: Option<i64> = sqlx::query_scalar(
        "SELECT participant_id FROM device_links WHERE device_id=$1 AND unlinked_at IS NULL",
    )
    .bind(device_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
    .flatten();
    let session_id: Option<i64> =
        sqlx::query_scalar("SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1")
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?
            .flatten();

    let out = ingest::store_packet(&state.pool, device_id, participant_id, session_id, &packet)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    if let Some(pid) = participant_id {
        crate::live::record_packet(&state.pool, &state.live, pid, &packet).await;
    }
    // Over-zone cue pushes immediately, without waiting on the display tick.
    if packet.frames.iter().any(|f| {
        f.activity.as_ref().and_then(|a| a.zone.as_deref()) == Some("above")
    }) {
        let _ = state.registry.dispatch(
            device_id,
            WireCommand::Cue {
                kind: "over_zone".to_string(),
            },
        );
    }
    Ok(Json(serde_json::json!({
        "type": "ack",
        "boot_id": packet.boot_id,
        "acked_seq": out.max_seq,
        "server_time": now,
    })))
}
