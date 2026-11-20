use super::extract::EnvelopeQuery;
use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;

use crate::auth::guard::InstructorAuth;
use crate::dashboard;
use crate::error::AppError;
use crate::state::AppState;
use crate::summary;

#[derive(Deserialize)]
pub struct RecordsQuery {
    pub from: Option<i64>,
    pub to: Option<i64>,
    #[serde(rename = "type")]
    pub typ: Option<String>,
    pub limit: Option<i64>,
}

#[derive(Deserialize)]
pub struct ExportQuery {
    pub format: Option<String>,
}

/// Time series for charts (API spec §6). Defaults to the open session
/// window; `limit` defaults to 500 and clamps at 5000.
pub async fn records(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(pid): Path<i64>,
    EnvelopeQuery(q): EnvelopeQuery<RecordsQuery>,
) -> Result<Response, AppError> {
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM participants WHERE id = $1)")
        .bind(pid)
        .fetch_one(&state.pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    if !exists {
        return Err(AppError::NotFound("unknown participant".to_string()));
    }
    if let Some(t) = &q.typ {
        if t != "activity" && t != "location" {
            return Err(AppError::BadRequest("type must be activity|location".to_string()));
        }
    }
    let limit = q.limit.unwrap_or(500).clamp(1, 5000);
    let open_session: Option<(i64, i64)> = if q.from.is_none() {
        open_session_info(&state.pool).await?
    } else {
        None
    };
    let from_ms = match q.from {
        Some(f) => f,
        None => open_session.map(|(_, ms)| ms).unwrap_or(0),
    };
    let to_ms = q.to.unwrap_or_else(crate::state::now_ms);
    let from_ts = chrono::DateTime::from_timestamp_millis(from_ms)
        .ok_or_else(|| AppError::BadRequest("bad from".to_string()))?;
    let to_ts = chrono::DateTime::from_timestamp_millis(to_ms)
        .ok_or_else(|| AppError::BadRequest("bad to".to_string()))?;
    let rows: Vec<(i64, i64, i64, i32, i16, String, serde_json::Value)> = sqlx::query_as(
        "SELECT seq, boot_id, ts_ms, dur_ms, schema_version, type, data
         FROM (
             SELECT seq, boot_id, (extract(epoch from ts) * 1000)::bigint AS ts_ms,
                    dur_ms, schema_version, type, data, ts
             FROM records
             WHERE participant_id = $1 AND ts >= $2 AND ts <= $3
               AND ($4::text IS NULL OR type = $4)
             ORDER BY ts DESC, seq DESC
             LIMIT $5
         ) sub
         ORDER BY ts ASC, seq ASC",
    )
    .bind(pid)
    .bind(from_ts)
    .bind(to_ts)
    .bind(q.typ.clone())
    .bind(limit)
    .fetch_all(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let out: Vec<_> = rows
        .into_iter()
        .map(|(seq, boot_id, ts, dur_ms, v, typ, data)| {
            // The aggregate is computed here, once, with the same definition the
            // card and the attention score use. The chart used to recompute it
            // in the browser with an arithmetic mean, which is how the plotted
            // line could disagree with the card label.
            let quality_avg = data
                .get("quality")
                .and_then(crate::quality::Quality::from_json)
                .map(crate::quality::Quality::average);
            serde_json::json!({"seq": seq, "boot_id": boot_id, "ts": ts,
                "dur": dur_ms, "v": v, "type": typ, "data": data,
                "quality_avg": quality_avg})
        })
        .collect();
    let blocks: Vec<serde_json::Value> = if let Some((sid, _)) = open_session {
        let rows: Vec<(String, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
            "SELECT block, started_at FROM session_blocks
             WHERE session_id = $1 ORDER BY started_at ASC, id ASC",
        )
        .bind(sid)
        .fetch_all(&state.pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
        rows.into_iter()
            .map(|(block, ts)| {
                serde_json::json!({
                    "block": block,
                    "ts": ts.timestamp_millis(),
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    Ok(Json(serde_json::json!({
        "participant_id": pid,
        "records": out,
        "blocks": blocks,
    }))
    .into_response())
}

async fn open_session_info(pool: &sqlx::PgPool) -> Result<Option<(i64, i64)>, AppError> {
    let row: Option<(i64, chrono::DateTime<chrono::Utc>)> =
        sqlx::query_as("SELECT id, started_at FROM sessions WHERE ended_at IS NULL LIMIT 1")
            .fetch_optional(pool)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(row.map(|(id, ts)| (id, ts.timestamp_millis())))
}

/// Current state incl. attention, assignment, and zone (API spec §6).
/// 404 when the participant was never seen live.
pub async fn latest(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(pid): Path<i64>,
) -> Result<Response, AppError> {
    let Some(e) = state.live.get(pid) else {
        return Err(AppError::NotFound("no live state".to_string()));
    };
    let d = dashboard::card_data(&state.pool, &e).await;
    Ok(Json(serde_json::json!({
        "participant_id": pid,
        "code": d.code,
        "last_frame_at": e.last_seen.timestamp_millis(),
        "stale": d.stale_secs >= 15,
        "activity": e.activity,
        "battery": e.battery,
        "battery_low": e.battery.is_some_and(|b| b <= 20),
        "request": d.request,
        "resting": d.resting,
        "rpe": d.rpe,
        "attention": d.attention,
        "assignment": match d.exercise {
            Some(ex) => serde_json::json!({"exercise": ex, "target_reps": d.target_reps}),
            None => serde_json::Value::Null,
        },
        "zone": match (d.zone_low, d.zone_high) {
            (Some(lo), Some(hi)) => serde_json::json!({"low_bpm": lo, "high_bpm": hi}),
            _ => serde_json::Value::Null,
        },
    }))
    .into_response())
}

/// Per-participant session totals, assigned vs. done.
pub async fn summary(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(sid): Path<i64>,
) -> Result<Response, AppError> {
    let sum = summary::session_summary(&state.pool, sid).await?;
    Ok(Json(serde_json::to_value(&sum).unwrap()).into_response())
}

/// Advisory plain-language highlights (advisory only, never a decision).
pub async fn advisory(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(sid): Path<i64>,
) -> Result<Response, AppError> {
    let sum = summary::session_summary(&state.pool, sid).await?;
    Ok(Json(serde_json::json!({
        "session_id": sum.session_id,
        "highlights": summary::advisories(&sum),
    }))
    .into_response())
}

/// Read-only data export (integration seam): JSON (default) or CSV.
pub async fn export(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(sid): Path<i64>,
    EnvelopeQuery(q): EnvelopeQuery<ExportQuery>,
) -> Result<Response, AppError> {
    let sum = summary::session_summary(&state.pool, sid).await?;
    match q.format.as_deref().unwrap_or("json") {
        "json" => Ok(Json(serde_json::to_value(&sum).unwrap()).into_response()),
        "csv" => {
            let mut w = csv::Writer::from_writer(Vec::new());
            w.write_record([
                "participant_id", "code", "frames", "avg_hr", "below_s", "in_s", "above_s",
                "total_reps", "avg_consistency", "avg_rom", "avg_smoothness", "rpe_count",
                "rpe_max", "rpe_last", "battery_low", "calls", "urgents", "resting_windows",
                "assigned_exercise", "assigned_target",
                "done_vs_assigned", "total_timed_s",
                "session_block", "session_notes",
            ])
            .map_err(|e| AppError::Internal(e.to_string()))?;
            let sess_block = sum.block.clone().unwrap_or_default();
            let sess_notes = sum.notes.clone().unwrap_or_default();
            for p in &sum.participants {
                let num = |o: Option<f64>| o.map(|v| v.to_string()).unwrap_or_default();
                w.write_record([
                    p.participant_id.to_string(),
                    p.code.clone(),
                    p.frames.to_string(),
                    num(p.avg_hr),
                    p.time_in_zone_s.below.to_string(),
                    p.time_in_zone_s.in_zone.to_string(),
                    p.time_in_zone_s.above.to_string(),
                    p.total_reps.to_string(),
                    num(p.avg_quality.consistency),
                    num(p.avg_quality.rom),
                    num(p.avg_quality.smoothness),
                    p.rpe.count.to_string(),
                    p.rpe.max.map(|v| v.to_string()).unwrap_or_default(),
                    p.rpe.last.map(|v| v.to_string()).unwrap_or_default(),
                    p.battery_low.to_string(),
                    p.calls.to_string(),
                    p.urgents.to_string(),
                    p.resting_windows.to_string(),
                    p.assigned.as_ref().map(|a| a.exercise.clone()).unwrap_or_default(),
                    p.assigned
                        .as_ref()
                        .and_then(|a| a.target_reps)
                        .map(|v| v.to_string())
                        .unwrap_or_default(),
                    p.done_vs_assigned.clone().unwrap_or_default(),
                    format!("{:.1}", p.total_timed_s),
                    sess_block.clone(),
                    sess_notes.clone(),
                ])
                .map_err(|e| AppError::Internal(e.to_string()))?;
            }
            let body = String::from_utf8(
                w.into_inner().map_err(|e| AppError::Internal(e.to_string()))?,
            )
            .map_err(|e| AppError::Internal(e.to_string()))?;
            let disp = format!("attachment; filename=\"session-{sid}.csv\"");
            Ok((
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
                    (header::CONTENT_DISPOSITION, disp),
                ],
                body,
            )
                .into_response())
        }
        _ => Err(AppError::BadRequest("format must be json|csv".to_string())),
    }
}
