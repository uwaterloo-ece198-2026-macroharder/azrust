use std::collections::HashSet;

use askama::Template;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use serde::{de, Deserialize, Deserializer};

use super::extract::FragmentBody;
use super::htmx::{form_err, is_htmx, with_success_toast};
use crate::auth::guard::InstructorAuth;
use crate::commands::Dispatch;
use crate::dashboard;
use crate::error::AppError;
use crate::live::LiveEntry;
use crate::protocol::Command as WireCommand;
use crate::state::AppState;

/// Accepts JSON integer/null AND HTML form string (`""` -> `None`, `"15"` -> `Some(15)`).
/// Without this, submitting an HTML assign form with `target_reps` left blank
/// sends `target_reps=` which `serde_urlencoded` fails to parse as `Option<i64>`.
fn de_opt_i64<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: Deserializer<'de>,
{
    struct OptI64Visitor;
    impl<'de> de::Visitor<'de> for OptI64Visitor {
        type Value = Option<i64>;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("an optional integer or blank string")
        }

        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D2>(self, d: D2) -> Result<Self::Value, D2::Error>
        where
            D2: Deserializer<'de>,
        {
            d.deserialize_any(self)
        }

        fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
            Ok(Some(v))
        }

        fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            i64::try_from(v)
                .map(Some)
                .map_err(|_| E::custom("integer out of range"))
        }

        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            let s = v.trim();
            if s.is_empty() {
                Ok(None)
            } else {
                s.parse::<i64>()
                    .map(Some)
                    .map_err(|_| E::custom("target_reps must be an integer"))
            }
        }
    }
    deserializer.deserialize_option(OptI64Visitor)
}

#[derive(Deserialize)]
pub struct AssignBody {
    pub exercise: String,
    pub category: Option<String>,
    pub tracking: Option<String>,
    #[serde(default, deserialize_with = "de_opt_i64")]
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
    pub tracking: Option<String>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    pub target_reps: Option<i64>,
    pub target_note: Option<String>,
}

/// Tracking modes the band understands (MacroBand ACTIVITY_SCORING §5.3).
/// Mirrors the CHECK constraint in migrations/05_assignment_tracking.sql.
pub const TRACKING_MODES: [&str; 4] = ["reps", "hold", "timed", "none"];

/// Trimmed value, or None for missing/blank. HTML forms send "" for an
/// unselected dropdown; storing that would read as a real category.
fn clean(v: &Option<String>) -> Option<String> {
    v.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Rejects a tracking mode the band would not understand. None is valid and
/// means "use the category default".
fn check_tracking(tracking: &Option<String>) -> Result<(), AppError> {
    match tracking.as_deref() {
        Some(t) if !TRACKING_MODES.contains(&t) => Err(AppError::BadRequest(
            "tracking must be reps, hold, timed or none".to_string(),
        )),
        _ => Ok(()),
    }
}

/// Validate optional `target_reps` range (1..=999).
fn check_target_reps(target_reps: Option<i64>) -> Result<(), AppError> {
    if let Some(n) = target_reps {
        if !(1..=999).contains(&n) {
            return Err(AppError::BadRequest(
                "target_reps must be between 1 and 999".to_string(),
            ));
        }
    }
    Ok(())
}

fn hx_target(headers: &HeaderMap) -> Option<String> {
    headers
        .get("hx-target")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

/// Open session id or 409 (assignments are session-scoped).
async fn open_session(pool: &sqlx::PgPool) -> Result<i64, AppError> {
    sqlx::query_scalar::<_, i64>("SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1")
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .ok_or_else(|| AppError::Conflict("no open session".to_string()))
}

pub(crate) async fn participant_code(pool: &sqlx::PgPool, pid: i64) -> Result<String, AppError> {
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

#[derive(askama::Template)]
#[template(path = "detail_panel.html")]
struct DetailPanelTemplate {
    pid: i64,
    assignment: String,
    zone: String,
    zone_low_val: String,
    zone_high_val: String,
    exercise_val: String,
    category_val: String,
    tracking_val: String,
    target_reps_val: String,
    target_note_val: String,
    cmd_status: String,
    cmd_status_class: &'static str,
}

/// Dispatch outcome as plain-language card copy (Dashboard §6).
fn cmd_status(
    dev: Option<i64>,
    outcome: Option<Dispatch>,
    registry: &crate::commands::CmdRegistry,
) -> Option<dashboard::CmdNote> {
    match (dev, outcome) {
        (None, _) => Some(dashboard::CmdNote::pending("Saved — no band linked")),
        (Some(_), Some(Dispatch::Sent)) => Some(dashboard::CmdNote::pending("Sent to band — waiting for reply…")),
        (Some(_), Some(Dispatch::Queued)) => Some(dashboard::CmdNote::warn("Band offline — queued for next connect")),
        (Some(d), None) => registry
            .latest_ack(d)
            .map(|(kind, status)| dashboard::ack_note(kind, status)),
    }
}

/// Updated card or detail-panel fragment for htmx swaps (live entry when
/// seen, else a quiet synthetic entry so the fragment always renders).
async fn response_target(
    state: &AppState,
    pid: i64,
    code: &str,
    headers: &HeaderMap,
    status: Option<dashboard::CmdNote>,
) -> String {
    if hx_target(headers).as_deref() == Some("detail-panel") {
        let entry = state
            .live
            .get(pid)
            .unwrap_or_else(|| LiveEntry::placeholder(pid, code));
        let d = dashboard::card_data(&state.pool, &entry).await;
        return DetailPanelTemplate {
            pid,
            assignment: dashboard::assignment_line(&d.exercise, d.target_reps),
            zone: match (d.zone_low, d.zone_high) {
                (Some(lo), Some(hi)) => format!("{lo}–{hi} bpm"),
                _ => "—".to_string(),
            },
            zone_low_val: d.zone_low.map(|v| v.to_string()).unwrap_or_default(),
            zone_high_val: d.zone_high.map(|v| v.to_string()).unwrap_or_default(),
            exercise_val: d.exercise.unwrap_or_default(),
            category_val: d.category.unwrap_or_default(),
            tracking_val: d.tracking.unwrap_or_default(),
            target_reps_val: d.target_reps.map(|v| v.to_string()).unwrap_or_default(),
            target_note_val: d.target_note.unwrap_or_default(),
            cmd_status: status.map(|n| n.text).unwrap_or_default().to_string(),
            cmd_status_class: status.map(|n| n.class).unwrap_or_default(),
        }
        .render()
        .unwrap_or_else(|_| status.map(|n| n.text).unwrap_or_default().to_string());
    }
    match state.live.get(pid) {
        Some(e) => {
            let d = dashboard::card_data(&state.pool, &e).await;
            dashboard::render_card_with_status(&d, status)
        }
        None => {
            let entry = LiveEntry::placeholder(pid, code);
            let d = dashboard::card_data(&state.pool, &entry).await;
            dashboard::render_card_with_status(&d, status)
        }
    }
}

/// Assign or change one participant's workout; pushes `set_exercise`.
pub async fn assign(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(pid): Path<i64>,
    headers: HeaderMap,
    FragmentBody(b): FragmentBody<AssignBody>,
) -> Result<Response, AppError> {
    if b.exercise.trim().is_empty() {
        return Ok(form_err(&headers, AppError::BadRequest("exercise required".to_string())));
    }
    let category = clean(&b.category);
    let tracking = clean(&b.tracking);
    let target_note = clean(&b.target_note);
    if let Err(e) = check_tracking(&tracking) {
        return Ok(form_err(&headers, e));
    }
    if let Err(e) = check_target_reps(b.target_reps) {
        return Ok(form_err(&headers, e));
    }
    let code = match participant_code(&state.pool, pid).await {
        Ok(c) => c,
        Err(e) => return Ok(form_err(&headers, e)),
    };
    let sid = match open_session(&state.pool).await {
        Ok(s) => s,
        Err(e) => return Ok(form_err(&headers, e)),
    };
    let instructor = _auth.0.user_id;
    sqlx::query(
        "INSERT INTO assignments
         (session_id, participant_id, exercise, category, tracking, target_reps, target_note, assigned_by)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
    )
    .bind(sid)
    .bind(pid)
    .bind(b.exercise.trim())
    .bind(category.clone())
    .bind(tracking.clone())
    .bind(b.target_reps)
    .bind(target_note)
    .bind(instructor)
    .execute(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    // Reset cumulative assignment reps and notify other open SSE grids immediately.
    state.live.reset_assignment_reps(pid);
    let dev = linked_device(&state.pool, pid).await?;
    let outcome = if let Some(d) = dev {
        let cmd = WireCommand::SetExercise {
            exercise: b.exercise.trim().to_string(),
            category,
            tracking,
            target_reps: b.target_reps,
        };
        Some(state.registry.dispatch(d, cmd).1)
    } else {
        None
    };
    let status = cmd_status(dev, outcome, &state.registry);
    tracing::info!(pid, exercise = %b.exercise.trim(), by = %_auth.0.username, "assigned");
    let toast = match status {
        None => format!("Assigned {}", b.exercise.trim()),
        Some(note) => format!("Assigned {} · {}", b.exercise.trim(), note.text),
    };
    let resp = (
        StatusCode::OK,
        Html(response_target(&state, pid, &code, &headers, status).await),
    )
        .into_response();
    Ok(with_success_toast(resp, &headers, &toast))
}

/// Set one participant's HR zone; pushes `set_zone`.
pub async fn zone(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(pid): Path<i64>,
    headers: HeaderMap,
    FragmentBody(b): FragmentBody<ZoneBody>,
) -> Result<Response, AppError> {
    if b.low_bpm >= b.high_bpm || b.low_bpm < 40 || b.high_bpm > 220 {
        return Ok(form_err(
            &headers,
            AppError::BadRequest("need 40 <= low < high <= 220".to_string()),
        ));
    }
    let code = match participant_code(&state.pool, pid).await {
        Ok(c) => c,
        Err(e) => return Ok(form_err(&headers, e)),
    };
    let sid = match open_session(&state.pool).await {
        Ok(s) => s,
        Err(e) => return Ok(form_err(&headers, e)),
    };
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
    // Make the new bounds visible immediately: the card derives the zone word
    // from them when the band has not echoed `set_zone` back yet.
    state
        .live
        .set_zone_bounds(pid, Some((b.low_bpm, b.high_bpm)));
    let dev = linked_device(&state.pool, pid).await?;
    let outcome = if let Some(d) = dev {
        let (_, dispatch) = state.registry.dispatch(
            d,
            WireCommand::SetZone {
                low_bpm: b.low_bpm,
                high_bpm: b.high_bpm,
            },
        );
        Some(dispatch)
    } else {
        None
    };
    let status = cmd_status(dev, outcome, &state.registry);
    tracing::info!(pid, low = b.low_bpm, high = b.high_bpm, by = %_auth.0.username, "zone set");
    let toast = match status {
        None => format!("Zone {}–{} bpm saved", b.low_bpm, b.high_bpm),
        Some(note) => format!("Zone {}–{} bpm · {}", b.low_bpm, b.high_bpm, note.text),
    };
    let resp = (
        StatusCode::OK,
        Html(response_target(&state, pid, &code, &headers, status).await),
    )
        .into_response();
    Ok(with_success_toast(resp, &headers, &toast))
}

/// Group assign (Product §4.3): one txn, per-device live-or-queued dispatch.
/// Per-device failures never roll back stored rows.
pub async fn bulk(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(sid): Path<i64>,
    headers: HeaderMap,
    FragmentBody(b): FragmentBody<BulkBody>,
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
        let e = if exists {
            AppError::Conflict("session already ended".to_string())
        } else {
            AppError::NotFound("unknown session".to_string())
        };
        return Ok(form_err(&headers, e));
    }
    if b.exercise.trim().is_empty() {
        return Ok(form_err(&headers, AppError::BadRequest("exercise required".to_string())));
    }
    let mut seen = HashSet::new();
    let participant_ids: Vec<i64> = b
        .participant_ids
        .into_iter()
        .filter(|id| seen.insert(*id))
        .collect();
    if participant_ids.is_empty() || participant_ids.len() > 30 {
        return Ok(form_err(
            &headers,
            AppError::BadRequest("participant_ids must hold 1-30 entries".to_string()),
        ));
    }
    let category = clean(&b.category);
    let tracking = clean(&b.tracking);
    let target_note = clean(&b.target_note);
    if let Err(e) = check_tracking(&tracking) {
        return Ok(form_err(&headers, e));
    }
    if let Err(e) = check_target_reps(b.target_reps) {
        return Ok(form_err(&headers, e));
    }
    for pid in &participant_ids {
        if let Err(e) = participant_code(&state.pool, *pid).await {
            return Ok(form_err(&headers, e));
        }
    }
    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    for pid in &participant_ids {
        sqlx::query(
            "INSERT INTO assignments
             (session_id, participant_id, exercise, category, tracking, target_reps, target_note, assigned_by)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
        )
        .bind(sid)
        .bind(pid)
        .bind(b.exercise.trim())
        .bind(category.clone())
        .bind(tracking.clone())
        .bind(b.target_reps)
        .bind(target_note.clone())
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
    let mut stored = 0;
    let mut per_pid_status: Vec<(i64, Option<dashboard::CmdNote>)> =
        Vec::with_capacity(participant_ids.len());
    for pid in &participant_ids {
        state.live.reset_assignment_reps(*pid);
        let dev = linked_device(&state.pool, *pid).await?;
        let outcome = if let Some(d) = dev {
            let (_, outcome) = state.registry.dispatch(
                d,
                WireCommand::SetExercise {
                    exercise: b.exercise.trim().to_string(),
                    category: category.clone(),
                    tracking: tracking.clone(),
                    target_reps: b.target_reps,
                },
            );
            match outcome {
                Dispatch::Sent => delivered += 1,
                Dispatch::Queued => queued += 1,
            }
            Some(outcome)
        } else {
            // No band linked: assignment stored, nothing to dispatch.
            stored += 1;
            None
        };
        per_pid_status.push((*pid, cmd_status(dev, outcome, &state.registry)));
    }
    if is_htmx(&headers) {
        // Refresh affected cards OOB-style: one card fragment per id with its
        // actual per-participant dispatch status.
        let mut out = String::new();
        for (pid, status) in &per_pid_status {
            match state.live.get(*pid) {
                Some(e) => {
                    let d = dashboard::card_data(&state.pool, &e).await;
                    out.push_str(&dashboard::render_card_with_status(&d, *status));
                }
                None => {
                    let code = participant_code(&state.pool, *pid).await.unwrap_or_default();
                    let entry = LiveEntry::placeholder(*pid, &code);
                    let d = dashboard::card_data(&state.pool, &entry).await;
                    out.push_str(&dashboard::render_card_with_status(&d, *status));
                }
            }
        }
        out.push_str(&format!(
            "<div id=\"bulk-result\" hx-swap-oob=\"true\">assigned {} · delivered {} · queued {} · stored {}</div>",
            participant_ids.len(),
            delivered,
            queued,
            stored
        ));
        tracing::info!(sid, n = participant_ids.len(), delivered, queued, stored, exercise = %b.exercise.trim(), by = %_auth.0.username, "bulk assigned");
        let toast = format!(
            "Assigned {} · delivered {} · queued {} · stored {}",
            participant_ids.len(),
            delivered,
            queued,
            stored
        );
        let resp = (StatusCode::OK, Html(out)).into_response();
        return Ok(with_success_toast(resp, &headers, &toast));
    }
    Ok((
        StatusCode::OK,
        axum::Json(serde_json::json!({
            "session_id": sid,
            "exercise": b.exercise.trim(),
            "assigned": participant_ids.len(),
            "delivered": delivered,
            "queued": queued,
            "stored": stored,
        })),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assign_body_accepts_blank_form_target_reps_and_json_ints() {
        let form: AssignBody = serde_urlencoded::from_str(
            "exercise=Plank&category=core&tracking=hold&target_reps=&target_note=",
        )
        .expect("blank target_reps in HTML form must deserialize");
        assert_eq!(form.exercise, "Plank");
        assert_eq!(form.target_reps, None);

        let form_num: AssignBody =
            serde_urlencoded::from_str("exercise=Squat&target_reps=15").unwrap();
        assert_eq!(form_num.target_reps, Some(15));

        let json_num: AssignBody =
            serde_json::from_str(r#"{"exercise":"Squat","target_reps":12}"#).unwrap();
        assert_eq!(json_num.target_reps, Some(12));

        let json_null: AssignBody =
            serde_json::from_str(r#"{"exercise":"Plank","target_reps":null}"#).unwrap();
        assert_eq!(json_null.target_reps, None);

        let json_blank: AssignBody =
            serde_json::from_str(r#"{"exercise":"Plank","target_reps":""}"#).unwrap();
        assert_eq!(json_blank.target_reps, None);
    }

    #[test]
    fn target_reps_range_validation_enforces_1_to_999() {
        assert!(check_target_reps(None).is_ok());
        assert!(check_target_reps(Some(1)).is_ok());
        assert!(check_target_reps(Some(999)).is_ok());
        assert!(check_target_reps(Some(0)).is_err());
        assert!(check_target_reps(Some(-5)).is_err());
        assert!(check_target_reps(Some(1000)).is_err());
    }
}
