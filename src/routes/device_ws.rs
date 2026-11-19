use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, WebSocket};
use axum::extract::{State, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::response::IntoResponse;

use crate::ingest;
use crate::protocol::{validate, DeviceMessage, FramesPacket, ServerMessage};
use crate::routes::{bearer_token, sha256_hex};
use crate::state::{now_ms, AppState};

pub const CLOSE_UNAUTHORIZED: u16 = 4401;
pub const CLOSE_REPLACED: u16 = 4409;
pub const CLOSE_RATE_LIMITED: u16 = 4429;

pub async fn device_ws(
    ws: WebSocketUpgrade,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let header_token = bearer_token(&headers).map(str::to_string);
    ws.on_upgrade(move |socket| run(socket, state, header_token))
}

async fn close(socket: &mut WebSocket, code: u16, reason: &str) {
    tracing::debug!(code, reason, "device ws close");
    let _ = socket
        .send(Message::Close(Some(CloseFrame {
            code: code.into(),
            reason: reason.into(),
        })))
        .await;
}

async fn send(socket: &mut WebSocket, msg: &ServerMessage) -> bool {
    let text = match serde_json::to_string(msg) {
        Ok(t) => t,
        Err(_) => return false,
    };
    socket.send(Message::Text(text.into())).await.is_ok()
}

async fn lookup_device(pool: &sqlx::PgPool, token: &str) -> Option<i64> {
    // Retired bands stop authenticating (history stays queryable).
    sqlx::query_scalar::<_, i64>("SELECT id FROM devices WHERE token_hash=$1 AND retired_at IS NULL")
        .bind(sha256_hex(token))
        .fetch_optional(pool)
        .await
        .ok()?
}

async fn max_stored_seq(pool: &sqlx::PgPool, device_id: i64, boot_id: i64) -> Option<i64> {
    sqlx::query_scalar::<_, Option<i64>>(
        "SELECT max(seq) FROM records WHERE device_id=$1 AND boot_id=$2",
    )
    .bind(device_id)
    .bind(boot_id)
    .fetch_one(pool)
    .await
    .ok()?
}

async fn run(mut socket: WebSocket, state: AppState, header_token: Option<String>) {
    // 1. hello within timeout (auth via header or hello.token).
    let first = tokio::time::timeout(state.ws.hello_timeout, socket.recv()).await;
    let (boot_id, hello_token) = match first {
        Ok(Some(Ok(Message::Text(t)))) => match serde_json::from_str::<DeviceMessage>(&t) {
            Ok(DeviceMessage::Hello { boot_id, token }) => (boot_id, token),
            _ => (0, None),
        },
        _ => {
            close(&mut socket, CLOSE_UNAUTHORIZED, "hello required").await;
            return;
        }
    };
    let token = header_token.or(hello_token);
    let device_id = match token.as_deref().map(|t| lookup_device(&state.pool, t)) {
        Some(fut) => fut.await,
        None => None,
    };
    let Some(device_id) = device_id else {
        close(&mut socket, CLOSE_UNAUTHORIZED, "unauthorized").await;
        return;
    };

    // 2. single connection per device; older task closes itself on bump.
    let (mut revoked, mut cmd_rx) = state.registry.connect(device_id);

    // 3. welcome with resume point.
    let acked = max_stored_seq(&state.pool, device_id, boot_id).await;
    if !send(
        &mut socket,
        &ServerMessage::Welcome {
            server_time: now_ms(),
            acked_seq: acked,
        },
    )
    .await
    {
        return;
    }

    // 3b. flush commands queued while offline, oldest first.
    for pending in state.registry.take_pending(device_id) {
        if !send(
            &mut socket,
            &ServerMessage::Command {
                cmd_id: pending.cmd_id,
                cmd: pending.cmd,
            },
        )
        .await
        {
            return;
        }
    }

    // 4. frames <-> ack loop with pings, command pushes, and idle close.
    // Track `last_activity` explicitly so the 15 s server ping tick does NOT
    // reset the idle deadline — only inbound client traffic (frames, pong,
    // command_ack, etc.) refreshes it.
    let mut pinger = tokio::time::interval(state.ws.ping_interval);
    let mut last_activity = tokio::time::Instant::now();
    loop {
        tokio::select! {
            _ = pinger.tick() => {
                if socket.send(Message::Ping(Bytes::new())).await.is_err() {
                    break;
                }
            }
            _ = tokio::time::sleep_until(last_activity + state.ws.idle_timeout) => {
                close(&mut socket, 1000, "idle").await;
                break;
            }
            r = revoked.changed() => {
                let _ = r;
                close(&mut socket, CLOSE_REPLACED, "replaced").await;
                break;
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(msg) => {
                        if !send(&mut socket, &msg).await {
                            break;
                        }
                    }
                    // The registry drops the previous command sender when a
                    // new connection replaces this one, so `None` becomes
                    // ready at the same time as the `revoked` watch bump and
                    // `select!` may pick this branch. The peer must still get
                    // Close(4409) when we were revoked.
                    None => {
                        if revoked.has_changed().unwrap_or(false) {
                            close(&mut socket, CLOSE_REPLACED, "replaced").await;
                        }
                        break;
                    }
                }
            }
            res = socket.recv() => {
                match res {
                    None | Some(Err(_)) => break,
                    Some(Ok(msg)) => {
                        last_activity = tokio::time::Instant::now();
                        if !handle_msg(&state, &mut socket, device_id, msg).await {
                            break;
                        }
                    }
                }
            }
        }
    }
    graceful_shutdown(&mut socket).await;
}

/// Complete the closing handshake: drain unread inbound (a drop with pending
/// inbound data transmits RST, which can discard already-queued outbound
/// messages on the peer) and wait briefly for the peer's Close echo.
async fn graceful_shutdown(socket: &mut WebSocket) {
    let _ = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while let Some(Ok(msg)) = socket.recv().await {
            if matches!(msg, Message::Close(_)) {
                break;
            }
        }
    })
    .await;
}

/// Returns false when the connection should terminate.
async fn handle_msg(
    state: &AppState,
    socket: &mut WebSocket,
    device_id: i64,
    msg: Message,
) -> bool {
    match msg {
        Message::Text(t) => {
            let parsed: DeviceMessage = match serde_json::from_str(&t) {
                Ok(m) => m,
                Err(e) => {
                    return send(
                        socket,
                        &ServerMessage::Error {
                            code: "bad_request".to_string(),
                            message: e.to_string(),
                        },
                    )
                    .await;
                }
            };
            match parsed {
                DeviceMessage::Hello { .. } => true,
                DeviceMessage::Ignored => {
                    tracing::warn!(device_id, "unknown device message type, ignored");
                    true
                }
                DeviceMessage::CommandAck { cmd_id, status } => {
                    if status == crate::protocol::CommandAckStatus::Ignored {
                        tracing::warn!(device_id, cmd_id, "band ignored command (unknown cmd?)");
                    }
                    state.registry.record_ack(device_id, cmd_id, status);
                    if let Ok(Some(pid)) = sqlx::query_scalar::<_, i64>(
                        "SELECT participant_id FROM device_links WHERE device_id=$1 AND unlinked_at IS NULL",
                    )
                    .bind(device_id)
                    .fetch_optional(&state.pool)
                    .await
                    {
                        state.live.mark_dirty(pid);
                    }
                    true
                }
                DeviceMessage::Frames { boot_id, frames } => {
                    if !state.limiter.check(device_id) {
                        close(socket, CLOSE_RATE_LIMITED, "rate limited").await;
                        return false;
                    }
                    if frames.is_empty() {
                        return send(
                            socket,
                            &ServerMessage::Error {
                                code: "bad_request".to_string(),
                                message: "no frames".to_string(),
                            },
                        )
                        .await;
                    }
                    let packet = FramesPacket { boot_id, frames };
                    let now = now_ms();
                    if let Err(reason) = validate(&packet, now) {
                        return send(
                            socket,
                            &ServerMessage::Error {
                                code: "invalid_frame".to_string(),
                                message: reason,
                            },
                        )
                        .await;
                    }
                    let participant_id: Option<i64> = sqlx::query_scalar(
                        "SELECT participant_id FROM device_links WHERE device_id=$1 AND unlinked_at IS NULL",
                    )
                    .bind(device_id)
                    .fetch_optional(&state.pool)
                    .await
                    .ok()
                    .flatten()
                    .flatten();
                    let session_id: Option<i64> =
                        sqlx::query_scalar("SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1")
                            .fetch_optional(&state.pool)
                            .await
                            .ok()
                            .flatten()
                            .flatten();
                    match ingest::store_packet(
                        &state.pool,
                        device_id,
                        participant_id,
                        session_id,
                        &packet,
                    )
                    .await
                    {
                        Ok(out) => {
                            super::ingest_http::post_ingest_live_and_cues(
                                state,
                                device_id,
                                participant_id,
                                &packet,
                                out.rows_inserted,
                            )
                            .await;
                            send(
                                socket,
                                &ServerMessage::Ack {
                                    boot_id: packet.boot_id,
                                    acked_seq: out.max_seq.unwrap_or(0),
                                    server_time: now,
                                },
                            )
                            .await
                        }
                        Err(e) => {
                            tracing::error!(device_id, error = %e, "ws store_packet failed");
                            send(
                                socket,
                                &ServerMessage::Error {
                                    code: "internal".to_string(),
                                    message: "internal server error".to_string(),
                                },
                            )
                            .await
                        }
                    }
                }
            }
        }
        Message::Binary(_) => true,
        Message::Ping(p) => socket.send(Message::Pong(p)).await.is_ok(),
        Message::Pong(_) => true,
        Message::Close(_) => {
            close(socket, 1000, "bye").await;
            false
        }
    }
}
