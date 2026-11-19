use crate::error::AppError;
use crate::ingest;
use crate::protocol::{
    validate, Command as WireCommand, DeviceMessage, FramesPacket, ServerMessage,
};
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

/// Post-ingest live-state folding and HR-zone cue dispatch (shared by HTTP and
/// WS ingest).
/// - Skips live updates on duplicate retransmissions (`rows_inserted == 0`)
///   once the participant is already in `LiveState` (hydrating once after a
///   fresh server start still works, without re-firing cues).
/// - Skips both live updates and cues when an offline catch-up batch is older
///   than the participant's newest folded frame timestamp (`max_ts < prev`).
/// - Only evaluates over-zone / ease-off cues when `rows_inserted > 0`.
pub(crate) async fn post_ingest_live_and_cues(
    state: &AppState,
    device_id: i64,
    participant_id: Option<i64>,
    packet: &FramesPacket,
    rows_inserted: u64,
) {
    let existing = participant_id.and_then(|pid| state.live.get(pid));
    if rows_inserted == 0 && existing.is_some() {
        return;
    }
    let packet_max_ts = packet.frames.iter().map(|f| f.ts).max();
    let is_older_catchup = match (
        existing.as_ref().and_then(|e| e.last_frame_ts),
        packet_max_ts,
    ) {
        (Some(prev), Some(max_ts)) => max_ts < prev,
        _ => false,
    };
    if is_older_catchup {
        return;
    }
    let zone_bounds = if let Some(pid) = participant_id {
        crate::live::record_packet(&state.pool, &state.live, pid, packet).await
    } else {
        None
    };
    if rows_inserted == 0 {
        return;
    }
    let latest_zone = packet.frames.iter().rev().find_map(|f| {
        f.activity
            .as_ref()
            .and_then(|a| crate::scorer::effective_activity_zone(a, zone_bounds))
    });
    if let Some(kind) =
        state
            .registry
            .evaluate_zone_cue(device_id, latest_zone, std::time::Instant::now())
    {
        let _ = state.registry.dispatch(
            device_id,
            WireCommand::Cue {
                kind: kind.to_string(),
            },
        );
    }
}

pub async fn ingest(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<serde_json::Value>, AppError> {
    if body.len() > MAX_BODY_BYTES {
        tracing::warn!(bytes = body.len(), "ingest rejected: too_large");
        return Err(AppError::TooLarge(format!(
            "body {} bytes exceeds 64KB limit",
            body.len()
        )));
    }
    let token = bearer_token(&headers).ok_or_else(|| {
        tracing::warn!("ingest rejected: no_bearer");
        AppError::Unauthorized("missing or invalid authorization".to_string())
    })?;
    let device_id: Option<i64> = sqlx::query_scalar("SELECT id FROM devices WHERE token_hash=$1 AND retired_at IS NULL")
        .bind(sha256_hex(token))
        .fetch_optional(&state.pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .flatten()
        .map(|id: i64| id);
    let device_id =
        device_id.ok_or_else(|| {
            tracing::warn!("ingest rejected: unknown_device_token");
            AppError::Unauthorized("unknown device token".to_string())
        })?;
    if !state.limiter.check(device_id) {
        tracing::warn!(device_id, "ingest rejected: rate_limited");
        return Err(AppError::RateLimited("too many requests".to_string()));
    }

    let msg: DeviceMessage =
        serde_json::from_slice(&body).map_err(|e| {
            tracing::warn!(device_id, error = %e.to_string(), "ingest rejected: bad_json");
            AppError::BadRequest(e.to_string())
        })?;
    let (boot_id, frames) = match msg {
        DeviceMessage::Frames { boot_id, frames } => (boot_id, frames),
        _ => {
            tracing::warn!(device_id, "ingest rejected: not_frames");
            return Err(AppError::BadRequest(
                "expected a frames message".to_string(),
            ));
        }
    };
    if frames.is_empty() {
        tracing::warn!(device_id, "ingest rejected: no_frames");
        return Err(AppError::BadRequest("no frames".to_string()));
    }
    let packet = FramesPacket { boot_id, frames };
    let now = now_ms();
    validate(&packet, now).map_err(|reason| {
        tracing::warn!(device_id, reason = %reason, "ingest rejected: invalid_frame");
        AppError::from_validation(reason)
    })?;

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
    // Live update + over-zone / ease-off cues push immediately, without
    // waiting on the display tick. When the band has no live WS (BLE-via-app
    // relay case) the dispatch queues; draining below then piggybacks it plus
    // any earlier queued assign/zone commands onto this ack so the app can
    // write them to the BLE `command` characteristic in one round trip
    // (Protocol §5-§6.2). WS-live bands already got the cue on their socket,
    // so their queue is empty and `commands` is `[]`.
    post_ingest_live_and_cues(&state, device_id, participant_id, &packet, out.rows_inserted).await;
    let commands: Vec<serde_json::Value> = state
        .registry
        .take_pending(device_id)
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
        "type": "ack",
        "boot_id": packet.boot_id,
        "acked_seq": out.max_seq,
        "server_time": now,
        "commands": commands,
    })))
}
