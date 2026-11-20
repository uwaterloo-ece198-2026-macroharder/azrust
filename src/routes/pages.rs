use askama::Template;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use serde::Deserialize;

use super::assign::participant_code;
use super::extract::{EnvelopeForm, FragmentForm};
use super::htmx::{form_err, is_htmx, with_success_toast};
use crate::auth::guard::{
    session_cookie, InstructorAuth, InstructorPageAuth, StaffAuth, StaffPageAuth,
};
use crate::dashboard;
use crate::error::AppError;
use crate::live::LiveEntry;
use crate::state::AppState;

/// Production Turnstile sitekey for the existing widget. Override with
/// `TURNSTILE_SITEKEY` for local dev (e.g. Cloudflare's public test key
/// `1x00000000000000000000BB` paired with its test secret). The secret's
/// widget and this sitekey must belong to the same Turnstile widget.
pub(crate) fn sitekey() -> String {
    std::env::var("TURNSTILE_SITEKEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "1x00000000000000000000BB".to_string())
}

#[derive(Template)]
#[template(path = "login.html")]
pub struct LoginTemplate {
    pub sitekey: String,
    /// False when the Turnstile verifier is disabled: the page then omits
    /// the Cloudflare SDK + widget entirely (offline-demo safe).
    pub turnstile_enabled: bool,
    pub has_error: bool,
    pub error: String,
}

pub async fn login_page(State(state): State<AppState>) -> Html<String> {
    Html(
        LoginTemplate {
            sitekey: sitekey(),
            turnstile_enabled: state.turnstile.is_enabled(),
            has_error: false,
            error: String::new(),
        }
        .render()
        .unwrap_or_else(|_| "login unavailable".to_string()),
    )
}

#[derive(Template)]
#[template(path = "grid.html")]
struct GridTemplate {
    is_instructor: bool,
    sid: i64,
    /// Short display time ("2026-10-03 05:09"); full precision lives in
    /// `started_iso` for the elapsed-ticker script.
    started: String,
    started_iso: String,
    block: String,
    live_count: usize,
    cards: String,
}

/// Session control bar alone (see _session_header.html).
#[derive(Template)]
#[template(path = "_session_header.html")]
struct SessionHeaderTemplate {
    sid: i64,
    started: String,
    started_iso: String,
    block: String,
    live_count: usize,
}

/// Instructor live grid (Dashboard Design §3.2).
/// Logged-out browsers 303 to `/login` via [`InstructorPageAuth`].
pub async fn grid(
    State(state): State<AppState>,
    _auth: InstructorPageAuth,
) -> Result<Html<String>, AppError> {
    let session: Option<(i64, chrono::DateTime<chrono::Utc>, Option<String>)> = sqlx::query_as(
        "SELECT id, started_at, block FROM sessions WHERE ended_at IS NULL LIMIT 1",
    )
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let Some((sid, started_at, block)) = session else {
        return Ok(Html(dashboard::page_shell(
            "Live grid",
            "<section class=\"card\"><h2 class=\"mt-0\">No active session</h2>\
             <p class=\"subtle\">Start a session to see live heart rate, zones, and rep counts from connected bands.</p>\
             <form class=\"session-start-form\" method=\"post\" action=\"/sessions\">\
             <select name=\"block\" class=\"field\" aria-label=\"Block\">\
             <option value=\"warmup\">Warm-up</option><option value=\"cardio\">Cardio</option>\
             <option value=\"strength\">Strength</option><option value=\"cooldown\">Cool-down</option></select>\
             <input name=\"notes\" class=\"field\" placeholder=\"Session notes (optional)\" aria-label=\"Session notes\"/>\
             <button class=\"btn btn-primary\">Start session</button></form></section>",
        )));
    };
    let cards = dashboard::snapshot_html(&state.pool, &state.live).await;
    let live_count = state.live.snapshot().len();
    Ok(Html(
        GridTemplate {
            is_instructor: true,
            sid,
            started: started_at.format("%Y-%m-%d %H:%M").to_string(),
            started_iso: started_at.to_rfc3339(),
            block: block.unwrap_or_else(|| "—".to_string()),
            live_count,
            cards,
        }
        .render()
        .map_err(|e| AppError::Internal(e.to_string()))?,
    ))
}

#[derive(Template)]
#[template(path = "detail.html")]
struct DetailTemplate {
    is_instructor: bool,
    pid: i64,
    code: String,
    rest: String,
    max: String,
    assignment: String,
    zone: String,
    zone_low_val: String,
    zone_high_val: String,
    exercise_val: String,
    category_val: String,
    tracking_val: String,
    target_reps_val: String,
    target_note_val: String,
    /// Quality good/check cutoff (scorer::QUALITY_CHECK_BELOW) for the
    /// petite-vue + Chart.js island (single source of truth, §3.4).
    quality_cutoff: f64,
    /// Used by the shared detail_panel.html include (shows latest ack if any).
    cmd_status: String,
    cmd_status_class: &'static str,
}

pub async fn detail(
    State(state): State<AppState>,
    _auth: InstructorPageAuth,
    Path(pid): Path<i64>,
) -> Result<Html<String>, AppError> {
    let row: Option<(String, Option<i32>, Option<i32>)> = sqlx::query_as(
        "SELECT code, rest_hr, max_hr FROM participants WHERE id = $1",
    )
    .bind(pid)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let Some((code, rest_hr, max_hr)) = row else {
        return Err(AppError::NotFound("unknown participant".to_string()));
    };
    let entry = state
        .live
        .get(pid)
        .unwrap_or_else(|| LiveEntry::placeholder(pid, &code));
    let d = dashboard::card_data(&state.pool, &entry).await;
    let ack_note = dashboard::latest_ack_note(&state.pool, &state.registry, pid).await;
    let opt = |o: Option<i64>| o.map(|v| v.to_string()).unwrap_or_else(|| "—".to_string());
    Ok(Html(
        DetailTemplate {
            is_instructor: true,
            pid,
            code,
            rest: opt(rest_hr.map(i64::from)),
            max: opt(max_hr.map(i64::from)),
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
            quality_cutoff: crate::scorer::QUALITY_CHECK_BELOW,
            cmd_status: ack_note.map(|n| n.text).unwrap_or_default().to_string(),
            cmd_status_class: ack_note.map(|n| n.class).unwrap_or_default(),
        }
        .render()
        .map_err(|e| AppError::Internal(e.to_string()))?,
    ))
}

/// One row of the detail page's metrics table. Built in Rust so the template
/// stays a loop: the interesting part is which numbers exist and what they
/// mean, not markup.
struct MetricRow {
    label: &'static str,
    value: String,
}

#[derive(Template)]
#[template(path = "metrics.html")]
struct MetricsTemplate {
    pid: i64,
    has_request: bool,
    request_class: &'static str,
    request_banner: String,
    is_resting: bool,
    attention_class: &'static str,
    attention_line: String,
    rows: Vec<MetricRow>,
}

fn dur_s(secs: i64) -> String {
    if secs <= 0 {
        return "0s".to_string();
    }
    let (m, s) = (secs / 60, secs % 60);
    if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

fn dec(o: Option<f64>) -> String {
    o.map(|v| format!("{v:.2}"))
        .unwrap_or_else(|| "—".to_string())
}

fn rpe_line(r: &crate::summary::RpeInfo) -> String {
    match (r.max, r.last) {
        (Some(max), last) => {
            let last = last.map(|l| format!(" · last {l}")).unwrap_or_default();
            format!("max {max}{last} · n={}", r.count)
        }
        (None, _) => "—".to_string(),
    }
}

/// Live metrics panel for the detail page. Server-rendered and polled by htmx
/// so the page keeps working without JavaScript, and so every number comes from
/// the same aggregates the card and the review table use.
pub async fn metrics(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(pid): Path<i64>,
) -> Result<Html<String>, AppError> {
    let code = participant_code(&state.pool, pid).await?;
    Ok(Html(metrics_html(&state, pid, &code).await?))
}

/// The panel itself, so the acknowledge handler can return it after clearing a
/// request (the detail page shows the call but has no card to swap).
pub(crate) async fn metrics_html(
    state: &AppState,
    pid: i64,
    code: &str,
) -> Result<String, AppError> {
    let entry = state
        .live
        .get(pid)
        .unwrap_or_else(|| LiveEntry::placeholder(pid, code));
    let d = dashboard::card_data(&state.pool, &entry).await;
    let stale_secs = std::time::Instant::now()
        .duration_since(entry.last_frame_at)
        .as_secs();

    // Same merged view the scorer sees: the latched request outlives the frame
    // that carried it, resting separates rest from idleness, and the zone is
    // derived from session_zones when the band omitted it (C13).
    let mut input = crate::scorer::from_activity(&entry.activity, stale_secs);
    input.request = entry.request.as_deref().or(input.request);
    input.resting = entry.resting.or(input.resting);
    input.zone = crate::scorer::effective_zone(
        &entry.activity,
        d.zone_low.zip(d.zone_high).or(entry.zone_bounds),
    );
    let block = state.live.session_block();
    let attention = crate::scorer::score_in_block(&input, block.as_deref());
    let reasons = crate::scorer::reasons_in_block(&input, block.as_deref()).join(" · ");
    let attention_class = if attention >= 0.5 {
        "attention-high"
    } else {
        "attention-low"
    };
    // The detail page shows the latched call too: an instructor who opened the
    // page to look closer should not have to go back to the grid to resolve it.
    let (request_class, request_banner) = dashboard::request_banner(d.request.as_deref());

    let attention_line = if reasons.is_empty() {
        format!("{attention:.2} · nothing flagged")
    } else {
        format!("{attention:.2} · {reasons}")
    };

    // Session aggregates. Absent when no session is open, or when this
    // participant has no frames in it yet.
    let sid: Option<i64> =
        sqlx::query_scalar("SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1")
            .fetch_optional(&state.pool)
            .await
            .ok()
            .flatten();
    let summary = match sid {
        Some(sid) => crate::summary::session_summary(&state.pool, sid)
            .await
            .ok()
            .and_then(|s| s.participants.into_iter().find(|p| p.participant_id == pid)),
        None => None,
    };

    let mut rows = Vec::new();
    let hr_status = match (d.hr, d.zone.as_deref()) {
        (Some(hr), Some("below")) => format!("{hr} bpm · below zone"),
        (Some(hr), Some("in")) => format!("{hr} bpm · in zone"),
        (Some(hr), Some("above")) => format!("{hr} bpm · above zone"),
        (Some(hr), _) => format!("{hr} bpm · no zone"),
        (None, _) if !d.has_motion_or_alg => "— (off-body)".to_string(),
        (None, _) => "— (signal weak)".to_string(),
    };
    rows.push(MetricRow {
        label: "Heart rate",
        value: hr_status,
    });
    if let Some(s) = &summary {
        rows.push(MetricRow {
            label: "Reps this session",
            value: s
                .done_vs_assigned
                .clone()
                .unwrap_or_else(|| s.total_reps.to_string()),
        });
        if s.total_timed_s > 0.0 {
            rows.push(MetricRow {
                label: "Timed (session)",
                value: dashboard::mmss(s.total_timed_s),
            });
        }
        rows.push(MetricRow {
            label: "Time in zone",
            value: dur_s(s.time_in_zone_s.in_zone),
        });
        rows.push(MetricRow {
            label: "Below zone",
            value: dur_s(s.time_in_zone_s.below),
        });
        rows.push(MetricRow {
            label: "Above zone",
            value: dur_s(s.time_in_zone_s.above),
        });
        rows.push(MetricRow {
            label: "Quality (session)",
            value: dec(s.avg_quality.overall),
        });
        rows.push(MetricRow {
            label: "cons / rom / smooth",
            value: format!(
                "{} / {} / {}",
                dec(s.avg_quality.consistency),
                dec(s.avg_quality.rom),
                dec(s.avg_quality.smoothness)
            ),
        });
        rows.push(MetricRow {
            label: "RPE",
            value: rpe_line(&s.rpe),
        });
        if s.calls + s.urgents > 0 {
            rows.push(MetricRow {
                label: "Help requests",
                value: format!("{} call · {} urgent", s.calls, s.urgents),
            });
        }
        rows.push(MetricRow {
            label: "Frames",
            value: s.frames.to_string(),
        });
    }
    if let Some(t) = d.timed_s {
        rows.push(MetricRow {
            label: "Timed (current)",
            value: dashboard::mmss(t),
        });
    }
    rows.push(MetricRow {
        label: "Reps (last window)",
        value: d
            .reps
            .map(|r| r.to_string())
            .unwrap_or_else(|| "—".to_string()),
    });
    rows.push(MetricRow {
        label: "Quality (last window)",
        value: dec(d.quality.map(crate::quality::Quality::average)),
    });
    rows.push(MetricRow {
        label: "Activity (last window)",
        value: dec(d.intensity),
    });
    if let Some(b) = d.battery {
        rows.push(MetricRow {
            label: "Battery",
            value: format!("{b}%"),
        });
    }
    rows.push(MetricRow {
        label: "Last frame",
        value: if stale_secs < 2 {
            "just now".to_string()
        } else {
            format!("{stale_secs}s ago")
        },
    });

    MetricsTemplate {
        pid,
        has_request: d.request.is_some(),
        request_class,
        request_banner,
        is_resting: d.resting == Some(true),
        attention_class,
        attention_line,
        rows,
    }
    .render()
    .map_err(|e| AppError::Internal(e.to_string()))
}

#[derive(Template)]
#[template(path = "location.html")]
struct LocationTemplate {
    is_instructor: bool,
    pid: i64,
    code: String,
    rows: Vec<LocationRow>,
}

struct LocationRow {
    ts: String,
    lat: String,
    lon: String,
    acc: String,
    src: String,
}

/// Location history as a plain table (Dashboard §3.4: no map in v1).
pub async fn location(
    State(state): State<AppState>,
    _auth: InstructorPageAuth,
    Path(pid): Path<i64>,
) -> Result<Html<String>, AppError> {
    let code: Option<String> =
        sqlx::query_scalar("SELECT code FROM participants WHERE id = $1")
            .bind(pid)
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?
            .flatten();
    let Some(code) = code else {
        return Err(AppError::NotFound("unknown participant".to_string()));
    };
    let rows: Vec<(chrono::DateTime<chrono::Utc>, serde_json::Value)> = sqlx::query_as(
        "SELECT ts, data FROM records
         WHERE participant_id = $1 AND type = 'location'
         ORDER BY ts DESC LIMIT 500",
    )
    .bind(pid)
    .fetch_all(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let rows = rows
        .into_iter()
        .flat_map(|(ts, data)| {
            let fixes = data
                .get("fixes")
                .and_then(|f| f.as_array().cloned())
                .unwrap_or_default();
            let ts = ts.format("%Y-%m-%d %H:%M:%S").to_string();
            if fixes.is_empty() {
                return vec![LocationRow {
                    ts,
                    lat: "—".to_string(),
                    lon: "—".to_string(),
                    acc: "—".to_string(),
                    src: "—".to_string(),
                }];
            }
            fixes
                .into_iter()
                .map(|f| LocationRow {
                    ts: ts.clone(),
                    lat: f.get("lat").map(|v| v.to_string()).unwrap_or_else(|| "—".into()),
                    lon: f.get("lon").map(|v| v.to_string()).unwrap_or_else(|| "—".into()),
                    acc: f.get("acc").map(|v| format!("{v} m")).unwrap_or_else(|| "—".into()),
                    src: f
                        .get("src")
                        .and_then(|v| v.as_str())
                        .unwrap_or("—")
                        .to_string(),
                })
                .collect::<Vec<_>>()
        })
        .collect();
    LocationTemplate {
        is_instructor: true,
        pid,
        code,
        rows,
    }
    .render()
    .map(Html)
    .map_err(|e| AppError::Internal(e.to_string()))
}

#[derive(Template)]
#[template(path = "sessions.html")]
struct SessionsTemplate {
    is_instructor: bool,
    sessions: Vec<SessionRow>,
    /// The still-open session, if any: the start form renders disabled while
    /// set, so the 409 "already open" rejection is unreachable by clicking.
    open_sid: Option<i64>,
}

struct SessionRow {
    id: i64,
    started: String,
    ended: String,
    duration: String,
    block: String,
    notes: String,
    participants: i64,
    frames: i64,
    /// Drives the per-row Cancel button: only the open session offers it.
    is_open: bool,
}

pub async fn sessions(
    State(state): State<AppState>,
    _auth: InstructorPageAuth,
) -> Result<Html<String>, AppError> {
    let rows: Vec<(
        i64,
        chrono::DateTime<chrono::Utc>,
        Option<chrono::DateTime<chrono::Utc>>,
        Option<String>,
        Option<String>,
        Option<i64>,
        Option<i64>,
    )> = sqlx::query_as(
        "SELECT s.id, s.started_at, s.ended_at, s.block, s.notes,
                COUNT(DISTINCT r.participant_id) AS participants,
                COUNT(r.id) AS frames
         FROM sessions s
         LEFT JOIN records r ON r.session_id = s.id
         GROUP BY s.id, s.started_at, s.ended_at, s.block, s.notes
         ORDER BY s.started_at DESC",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let open_sid = rows
        .iter()
        .find(|r| r.2.is_none())
        .map(|r| r.0);
    let now = chrono::Utc::now();
    Ok(Html(
        SessionsTemplate {
            is_instructor: true,
            open_sid,
            sessions: rows
                .into_iter()
                .map(|(id, started, ended, block, notes, participants, frames)| {
                    let is_open = ended.is_none();
                    let dur_secs = (ended.unwrap_or(now) - started).num_seconds();
                    SessionRow {
                        id,
                        started: started.format("%Y-%m-%d %H:%M").to_string(),
                        ended: ended
                            .map(|e| e.format("%Y-%m-%d %H:%M").to_string())
                            .unwrap_or_else(|| "open".to_string()),
                        duration: fmt_session_dur(dur_secs),
                        block: block.unwrap_or_else(|| "—".to_string()),
                        notes: notes.unwrap_or_default().trim().to_string(),
                        participants: participants.unwrap_or(0),
                        frames: frames.unwrap_or(0),
                        is_open,
                    }
                })
                .collect(),
        }
        .render()
        .map_err(|e| AppError::Internal(e.to_string()))?,
    ))
}

#[derive(Template)]
#[template(path = "session.html")]
struct SessionTemplate {
    is_instructor: bool,
    sid: i64,
    is_open: bool,
    started: String,
    ended: String,
    duration: String,
    block: String,
    notes: String,
    participant_count: usize,
    total_frames: usize,
    has_zone_totals: bool,
    below_pct: u32,
    in_zone_pct: u32,
    above_pct: u32,
    total_below: String,
    total_in: String,
    total_above: String,
    class_avg_hr: String,
    total_reps: i64,
    total_timed: String,
    total_urgents: usize,
    total_calls: usize,
    total_help: usize,
    quality_checks: usize,
    low_batteries: usize,
    block_timeline: Vec<BlockTimelineRow>,
    rows: Vec<SummaryRow>,
    highlights: Vec<AdvisoryItem>,
}

struct BlockTimelineRow {
    label: &'static str,
    cls: &'static str,
    started: String,
    duration: String,
    pct: u32,
}

fn block_display(block: &str) -> (&'static str, &'static str) {
    match block {
        "warmup" => ("Warm-up", "phase-warmup"),
        "cardio" => ("Cardio", "phase-cardio"),
        "strength" => ("Strength", "phase-strength"),
        "cooldown" => ("Cool-down", "phase-cooldown"),
        _ => ("Phase", "phase-warmup"),
    }
}

struct AdvisoryItem {
    level: &'static str,
    icon: &'static str,
    text: String,
}

struct SummaryRow {
    pid: i64,
    code: String,
    frames: usize,
    avg_hr: String,
    has_zone_time: bool,
    below_str: String,
    in_str: String,
    above_str: String,
    below_pct: u32,
    in_pct: u32,
    above_pct: u32,
    assigned: String,
    completed: String,
    quality_overall: String,
    quality_class: &'static str,
    quality_label: &'static str,
    quality_parts: String,
    rpe: String,
    urgents: usize,
    calls: usize,
    resting_windows: usize,
    battery_low: bool,
}

/// Three integer percentages that sum cleanly to 100 when total > 0.
fn zone_pcts(below: i64, in_z: i64, above: i64) -> (u32, u32, u32) {
    let total = (below.max(0) + in_z.max(0) + above.max(0)) as f64;
    if total <= 0.0 {
        return (0, 0, 0);
    }
    let b = ((below.max(0) as f64 / total) * 100.0).round() as u32;
    let a = ((above.max(0) as f64 / total) * 100.0).round() as u32;
    let i = 100u32.saturating_sub(b + a);
    (b, i, a)
}

fn fmt_session_dur(secs: i64) -> String {
    let s = secs.max(0);
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m", s / 60)
    } else {
        let h = s / 3600;
        let m = (s % 3600) / 60;
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h {m}m")
        }
    }
}

pub async fn session_detail(
    State(state): State<AppState>,
    _auth: InstructorPageAuth,
    Path(sid): Path<i64>,
) -> Result<Html<String>, AppError> {
    let sum = crate::summary::session_summary(&state.pool, sid).await?;
    let meta: (
        chrono::DateTime<chrono::Utc>,
        Option<chrono::DateTime<chrono::Utc>>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as("SELECT started_at, ended_at, block, notes FROM sessions WHERE id = $1")
        .bind(sid)
        .fetch_one(&state.pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let (started_at, ended_at, block, notes) = meta;
    let is_open = ended_at.is_none();
    let dur_secs = (ended_at.unwrap_or_else(chrono::Utc::now) - started_at).num_seconds();

    let mut total_frames = 0usize;
    let mut total_below_s = 0i64;
    let mut total_in_s = 0i64;
    let mut total_above_s = 0i64;
    let mut total_reps = 0i64;
    let mut total_timed_s = 0.0f64;
    let mut total_urgents = 0usize;
    let mut total_calls = 0usize;
    let mut quality_checks = 0usize;
    let mut low_batteries = 0usize;
    let mut hr_vals = Vec::new();

    let rows = sum
        .participants
        .iter()
        .map(|p| {
            total_frames += p.frames;
            total_below_s += p.time_in_zone_s.below;
            total_in_s += p.time_in_zone_s.in_zone;
            total_above_s += p.time_in_zone_s.above;
            total_reps += p.total_reps;
            total_timed_s += p.total_timed_s;
            total_urgents += p.urgents;
            total_calls += p.calls;
            if p.battery_low {
                low_batteries += 1;
            }
            if let Some(h) = p.avg_hr {
                hr_vals.push(h);
            }
            let zone_total = p.time_in_zone_s.below + p.time_in_zone_s.in_zone + p.time_in_zone_s.above;
            let (below_pct, in_pct, above_pct) =
                zone_pcts(p.time_in_zone_s.below, p.time_in_zone_s.in_zone, p.time_in_zone_s.above);
            let mut comp_parts = Vec::new();
            if let Some(d) = &p.done_vs_assigned {
                comp_parts.push(d.clone());
            } else if p.total_reps > 0 {
                comp_parts.push(format!("{} reps", p.total_reps));
            }
            if p.total_timed_s > 0.0 {
                comp_parts.push(format!("time {}", dashboard::mmss(p.total_timed_s)));
            }
            let completed = if comp_parts.is_empty() {
                "—".to_string()
            } else {
                comp_parts.join(" · ")
            };
            let (quality_overall, quality_class, quality_label, quality_parts) =
                match p.avg_quality.overall {
                    Some(overall) => {
                        let good = overall >= crate::scorer::QUALITY_CHECK_BELOW;
                        if !good {
                            quality_checks += 1;
                        }
                        let parts = format!(
                            "Consistency {} · ROM {} · Smooth {}",
                            dec(p.avg_quality.consistency),
                            dec(p.avg_quality.rom),
                            dec(p.avg_quality.smoothness),
                        );
                        (
                            format!("{overall:.2}"),
                            if good { "pill-ok" } else { "pill-warn" },
                            if good { "✓ Good" } else { "! Check form" },
                            parts,
                        )
                    }
                    None => (String::new(), "", "", String::new()),
                };
            SummaryRow {
                pid: p.participant_id,
                code: p.code.clone(),
                frames: p.frames,
                avg_hr: p
                    .avg_hr
                    .map(|v| format!("{v:.0} bpm"))
                    .unwrap_or_else(|| "—".to_string()),
                has_zone_time: zone_total > 0,
                below_str: dur_s(p.time_in_zone_s.below),
                in_str: dur_s(p.time_in_zone_s.in_zone),
                above_str: dur_s(p.time_in_zone_s.above),
                below_pct,
                in_pct,
                above_pct,
                assigned: dashboard::assignment_line(
                    &p.assigned.as_ref().map(|a| a.exercise.clone()),
                    p.assigned.as_ref().and_then(|a| a.target_reps),
                ),
                completed,
                quality_overall,
                quality_class,
                quality_label,
                quality_parts,
                rpe: rpe_line(&p.rpe),
                urgents: p.urgents,
                calls: p.calls,
                resting_windows: p.resting_windows,
                battery_low: p.battery_low,
            }
        })
        .collect();

    let (below_pct, in_zone_pct, above_pct) =
        zone_pcts(total_below_s, total_in_s, total_above_s);
    let class_avg_hr = if hr_vals.is_empty() {
        "—".to_string()
    } else {
        let avg = hr_vals.iter().sum::<f64>() / hr_vals.len() as f64;
        format!("{avg:.0} bpm")
    };
    let highlights = crate::summary::advisories(&sum)
        .into_iter()
        .map(|text| {
            let (level, icon) = if text.contains("urgent") {
                ("danger", "🆘")
            } else if text.contains("called for help") {
                ("warn", "📞")
            } else if text.contains("above zone") {
                ("danger", "▲")
            } else if text.contains("quality") {
                ("warn", "!")
            } else {
                ("info", "•")
            };
            AdvisoryItem { level, icon, text }
        })
        .collect();

    let total_block_s: i64 = sum.blocks.iter().map(|b| b.duration_s.max(0)).sum();
    let block_timeline: Vec<BlockTimelineRow> = sum
        .blocks
        .iter()
        .map(|b| {
            let (label, cls) = block_display(&b.block);
            let started = chrono::DateTime::parse_from_rfc3339(&b.started_at)
                .map(|dt| dt.format("%H:%M").to_string())
                .unwrap_or_default();
            let pct = if total_block_s > 0 {
                (((b.duration_s.max(0) as f64) / (total_block_s as f64)) * 100.0)
                    .round()
                    .clamp(4.0, 100.0) as u32
            } else if !sum.blocks.is_empty() {
                (100 / sum.blocks.len().max(1)) as u32
            } else {
                0
            };
            BlockTimelineRow {
                label,
                cls,
                started,
                duration: fmt_session_dur(b.duration_s),
                pct,
            }
        })
        .collect();

    Ok(Html(
        SessionTemplate {
            is_instructor: true,
            sid,
            is_open,
            started: started_at.format("%Y-%m-%d %H:%M").to_string(),
            ended: ended_at
                .map(|e| e.format("%Y-%m-%d %H:%M").to_string())
                .unwrap_or_else(|| "In progress".to_string()),
            duration: fmt_session_dur(dur_secs),
            block: block.unwrap_or_default(),
            notes: notes.unwrap_or_default(),
            participant_count: sum.participants.len(),
            total_frames,
            has_zone_totals: total_below_s + total_in_s + total_above_s > 0,
            below_pct,
            in_zone_pct,
            above_pct,
            total_below: dur_s(total_below_s),
            total_in: dur_s(total_in_s),
            total_above: dur_s(total_above_s),
            class_avg_hr,
            total_reps,
            total_timed: if total_timed_s > 0.0 {
                dashboard::mmss(total_timed_s)
            } else {
                "—".to_string()
            },
            total_urgents,
            total_calls,
            total_help: total_urgents + total_calls,
            quality_checks,
            low_batteries,
            block_timeline,
            rows,
            highlights,
        }
        .render()
        .map_err(|e| AppError::Internal(e.to_string()))?,
    ))
}

#[derive(Deserialize)]
pub struct SessionForm {
    pub block: Option<String>,
    pub notes: Option<String>,
}

const BLOCKS: [&str; 4] = ["warmup", "cardio", "strength", "cooldown"];

/// Start a session; 409 when one is already open.
pub async fn start_session(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    EnvelopeForm(f): EnvelopeForm<SessionForm>,
) -> Result<Response, AppError> {
    if let Some(b) = &f.block {
        if !BLOCKS.contains(&b.as_str()) {
            tracing::warn!(block = %b, by = %_auth.0.username, "start_session rejected: bad_block");
            return Err(AppError::BadRequest("bad block".to_string()));
        }
    }
    let r: Result<i64, sqlx::Error> = sqlx::query_scalar(
        "INSERT INTO sessions (started_at, created_by, block, notes)
         VALUES (now(), $1, $2, $3) RETURNING id",
    )
    .bind(_auth.0.user_id)
    .bind(f.block.clone())
    .bind(f.notes.clone())
    .fetch_one(&state.pool)
    .await;
    match r {
        Ok(sid) => {
            if let Some(b) = &f.block {
                let _ = sqlx::query(
                    "INSERT INTO session_blocks (session_id, block, started_at, set_by)
                     VALUES ($1, $2, now(), $3)",
                )
                .bind(sid)
                .bind(b)
                .bind(_auth.0.user_id)
                .execute(&state.pool)
                .await;
            }
            state.live.reset_session_state();
            state.live.set_session_block(f.block.clone());
            tracing::info!(sid, by = %_auth.0.username, block = ?f.block, "session started");
            Ok((StatusCode::SEE_OTHER, [("location", "/sessions")], "").into_response())
        }
        Err(e) if is_unique_violation(&e) => {
            tracing::warn!(by = %_auth.0.username, "start_session rejected: already_open");
            Err(AppError::Conflict("a session is already open".to_string()))
        }
        Err(e) => Err(AppError::Internal(e.to_string())),
    }
}

/// Cancel a session: hard delete, scoped to open sessions with no recorded
/// data (no records, assignments, or zones). One atomic statement, so a
/// concurrent ingest/assign either lands first (→ 409) or never sees the
/// row. Ended sessions and sessions with data can only be ended, never
/// erased — history stays trustworthy.
pub async fn cancel_session(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(sid): Path<i64>,
) -> Result<Response, AppError> {
    let deleted: Option<bool> = sqlx::query_scalar(
        "DELETE FROM sessions WHERE id = $1 AND ended_at IS NULL
         AND NOT EXISTS (SELECT 1 FROM records WHERE session_id = $1)
         AND NOT EXISTS (SELECT 1 FROM assignments WHERE session_id = $1)
         AND NOT EXISTS (SELECT 1 FROM session_zones WHERE session_id = $1)
         RETURNING true",
    )
    .bind(sid)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
    .flatten();
    if deleted == Some(true) {
        state.live.reset_session_state();
        tracing::info!(sid, by = %_auth.0.username, "session cancelled");
        return Ok((StatusCode::SEE_OTHER, [("location", "/sessions")], "").into_response());
    }
    // Distinguish unknown / ended / has-data for a useful message.
    let row: Option<(bool, i64)> = sqlx::query_as(
        "SELECT ended_at IS NOT NULL,
            (SELECT COUNT(*) FROM records WHERE session_id = $1) +
            (SELECT COUNT(*) FROM assignments WHERE session_id = $1) +
            (SELECT COUNT(*) FROM session_zones WHERE session_id = $1)
         FROM sessions WHERE id = $1",
    )
    .bind(sid)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    match row {
        None => {
            tracing::warn!(sid, by = %_auth.0.username, "cancel rejected: unknown_session");
            Err(AppError::NotFound("unknown session".to_string()))
        }
        Some((true, _)) => {
            tracing::warn!(sid, by = %_auth.0.username, "cancel rejected: already_ended");
            Err(AppError::Conflict("session already ended".to_string()))
        }
        Some((false, _)) => {
            tracing::warn!(sid, by = %_auth.0.username, "cancel rejected: has_data");
            Err(AppError::Conflict("session already has data — end it instead".to_string()))
        }
    }
}

/// End a session.
pub async fn end_session(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(sid): Path<i64>,
) -> Result<Response, AppError> {
    let r: Option<bool> = sqlx::query_scalar(
        "UPDATE sessions SET ended_at = now() WHERE id = $1 AND ended_at IS NULL
         RETURNING true",
    )
    .bind(sid)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
    .flatten();
    match r {
        Some(true) => {
            state.live.reset_session_state();
            tracing::info!(sid, by = %_auth.0.username, "session ended");
            Ok((StatusCode::SEE_OTHER, [("location", "/sessions")], "").into_response())
        }
        _ => {
            let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sessions WHERE id = $1)")
                .bind(sid)
                .fetch_one(&state.pool)
                .await
                .map_err(|e| AppError::Internal(e.to_string()))?;
            if exists {
                tracing::warn!(sid, by = %_auth.0.username, "end_session rejected: already_ended");
                Err(AppError::Conflict("session already ended".to_string()))
            } else {
                tracing::warn!(sid, by = %_auth.0.username, "end_session rejected: unknown_session");
                Err(AppError::NotFound("unknown session".to_string()))
            }
        }
    }
}

#[derive(Deserialize)]
pub struct BlockForm {
    pub block: String,
}

/// Set the current block. htmx requests (HX-Request) get just the session
/// header fragment for the outerHTML swap; plain posts redirect to `/`.
/// Returning a full page here would nest a duplicate header + bulk bar
/// inside #session-header.
pub async fn set_block(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    Path(sid): Path<i64>,
    headers: HeaderMap,
    FragmentForm(f): FragmentForm<BlockForm>,
) -> Result<Response, AppError> {
    if !BLOCKS.contains(&f.block.as_str()) {
        tracing::warn!(sid, block = %f.block, by = %_auth.0.username, "set_block rejected: bad_block");
        return Ok(form_err(&headers, AppError::BadRequest("bad block".to_string())));
    }
    let prev_block: Option<Option<String>> = sqlx::query_scalar(
        "SELECT block FROM sessions WHERE id = $1 AND ended_at IS NULL",
    )
    .bind(sid)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let Some(prev_block) = prev_block else {
        // Realistic race: the session ended between page render and click.
        // htmx swaps only 2xx, so route through the toast contract.
        tracing::warn!(sid, by = %_auth.0.username, "set_block rejected: no_open_session");
        return Ok(form_err(&headers, AppError::NotFound("no open session".to_string())));
    };
    sqlx::query("UPDATE sessions SET block = $1 WHERE id = $2 AND ended_at IS NULL")
        .bind(&f.block)
        .bind(sid)
        .execute(&state.pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    // Record phase transition whenever the phase changed (or on first phase).
    if prev_block.as_deref() != Some(f.block.as_str()) {
        let _ = sqlx::query(
            "INSERT INTO session_blocks (session_id, block, started_at, set_by)
             VALUES ($1, $2, now(), $3)",
        )
        .bind(sid)
        .bind(&f.block)
        .bind(_auth.0.user_id)
        .execute(&state.pool)
        .await;
    }
    state.live.set_session_block(Some(f.block.clone()));
    // Push the phase to every linked band: live sockets get it now, offline
    // bands (and the BLE-relay path, which has no socket at all) pick it up
    // from their command queue on next connect/poll.
    let linked: Vec<i64> = sqlx::query_scalar(
        "SELECT device_id FROM device_links WHERE unlinked_at IS NULL",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let mut sent = 0usize;
    let mut queued = 0usize;
    for dev in &linked {
        match state
            .registry
            .dispatch(
                *dev,
                crate::protocol::Command::SetBlock {
                    block: f.block.clone(),
                },
            )
            .1
        {
            crate::commands::Dispatch::Sent => sent += 1,
            crate::commands::Dispatch::Queued => queued += 1,
        }
    }
    let push_note = if linked.is_empty() {
        "no linked bands".to_string()
    } else {
        format!("pushed to {sent}, queued for {queued}")
    };
    if headers.contains_key("hx-request") {
        let session: Option<(chrono::DateTime<chrono::Utc>,)> =
            sqlx::query_as("SELECT started_at FROM sessions WHERE id = $1")
                .bind(sid)
                .fetch_optional(&state.pool)
                .await
                .map_err(|e| AppError::Internal(e.to_string()))?;
        let Some((started_at,)) = session else {
            return Ok(form_err(&headers, AppError::NotFound("no open session".to_string())));
        };
        let html = SessionHeaderTemplate {
            sid,
            started: started_at.format("%Y-%m-%d %H:%M").to_string(),
            started_iso: started_at.to_rfc3339(),
            block: f.block.clone(),
            live_count: state.live.snapshot().len(),
        }
        .render()
        .map_err(|e| AppError::Internal(e.to_string()))?;
        tracing::info!(sid, block = %f.block, by = %_auth.0.username, push = %push_note, "block set");
        let resp = (StatusCode::OK, Html(html)).into_response();
        return Ok(with_success_toast(
            resp,
            &headers,
            &format!("Block {} · {push_note}", f.block),
        ));
    }
    tracing::info!(sid, block = %f.block, by = %_auth.0.username, push = %push_note, "block set");
    Ok((StatusCode::SEE_OTHER, [("location", "/")], "").into_response())
}

#[derive(Deserialize)]
pub struct SessionNotesForm {
    pub notes: String,
}

/// Save instructor review notes on a session (stored in Postgres `sessions.notes`
/// so notes persist across tablets and appear in CSV/JSON exports).
pub async fn save_session_notes(
    State(state): State<AppState>,
    auth: InstructorAuth,
    Path(sid): Path<i64>,
    headers: HeaderMap,
    FragmentForm(f): FragmentForm<SessionNotesForm>,
) -> Result<Response, AppError> {
    let trimmed = f.notes.trim();
    if trimmed.len() > 4000 {
        return Ok(form_err(
            &headers,
            AppError::BadRequest("notes must be 4000 characters or fewer".to_string()),
        ));
    }
    let val: Option<&str> = (!trimmed.is_empty()).then_some(trimmed);
    let n = sqlx::query("UPDATE sessions SET notes = $1 WHERE id = $2")
        .bind(val)
        .bind(sid)
        .execute(&state.pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .rows_affected();
    if n == 0 {
        return Ok(form_err(
            &headers,
            AppError::NotFound("unknown session".to_string()),
        ));
    }
    tracing::info!(sid, by = %auth.0.username, len = trimmed.len(), "session notes saved");
    if is_htmx(&headers) {
        let resp = (StatusCode::OK, "").into_response();
        return Ok(with_success_toast(resp, &headers, "Session notes saved"));
    }
    Ok((StatusCode::SEE_OTHER, [("location", format!("/sessions/{sid}"))], "").into_response())
}

#[derive(Template)]
#[template(path = "admin_participants.html")]
struct AdminParticipantsTemplate {
    is_instructor: bool,
    rows: Vec<AdminParticipantRow>,
    archived: Vec<ArchivedParticipantRow>,
}

struct AdminParticipantRow {
    id: i64,
    code: String,
    rest: String,
    max: String,
    rest_val: String,
    max_val: String,
    device: String,
    linked: bool,
}

struct ArchivedParticipantRow {
    id: i64,
    code: String,
    rest: String,
    max: String,
}

/// Canonical active-participant row: every table render and every htmx
/// fragment shares it, so swapped-in rows keep working controls. `oob`
/// appends the row to another table instead (restore/unarchive flows).
fn participant_row_html(
    id: i64,
    code: &str,
    rest: &str,
    max: &str,
    device: &str,
    linked: bool,
    oob: Option<&str>,
) -> String {
    let oob_attr = oob
        .map(|t| format!(" hx-swap-oob=\"{t}\""))
        .unwrap_or_default();
    let esc_code = dashboard::html_escape(code);
    let rest_val = if rest == "—" { "" } else { rest };
    let max_val = if max == "—" { "" } else { max };
    let unlink = linked
        .then(|| {
            format!(
                "<form method=\"post\" action=\"/admin/participants/{id}/unlink\" \
                 hx-post=\"/admin/participants/{id}/unlink\" hx-confirm=\"Unlink band from {esc_code}?\" \
                 hx-target=\"closest tr\" hx-swap=\"outerHTML\">\
                 <button class=\"btn btn-ghost btn-sm\">Unlink</button></form>"
            )
        })
        .unwrap_or_default();
    format!(
        "<tr{oob_attr}><td class=\"font-mono td-primary\"><a href=\"/participants/{id}\">{esc_code}</a></td><td data-label=\"Rest\">{rest}</td><td data-label=\"Max\">{max}</td><td class=\"font-mono\" data-label=\"Band\">{device}</td><td class=\"td-actions\">\
         <div class=\"row-actions\">\
         <button class=\"btn btn-ghost btn-sm\" type=\"button\" \
         onclick=\"var e=document.getElementById('edit-p-{id}'),l=document.getElementById('link-p-{id}');if(l)l.classList.add('hidden');e.classList.toggle('hidden');\">Edit</button>\
         <button class=\"btn btn-ghost btn-sm\" type=\"button\" \
         onclick=\"var l=document.getElementById('link-p-{id}'),e=document.getElementById('edit-p-{id}');if(e)e.classList.add('hidden');l.classList.toggle('hidden');\">Link</button>\
         {unlink}\
         <form method=\"post\" action=\"/admin/participants/{id}/archive\" \
         hx-post=\"/admin/participants/{id}/archive\" hx-confirm=\"Archive {esc_code}? Any linked band will be unlinked.\" \
         hx-target=\"closest tr\" hx-swap=\"outerHTML\">\
         <button class=\"btn btn-ghost btn-sm btn-subtle-danger\">Archive</button></form>\
         </div>\
         <form id=\"edit-p-{id}\" class=\"row-inline-form hidden\" method=\"post\" action=\"/admin/participants/{id}/update\" \
         hx-post=\"/admin/participants/{id}/update\" hx-target=\"closest tr\" hx-swap=\"outerHTML\">\
         <input class=\"field\" name=\"rest_hr\" type=\"number\" value=\"{rest_val}\" placeholder=\"rest HR\" aria-label=\"Rest HR\"/>\
         <input class=\"field\" name=\"max_hr\" type=\"number\" value=\"{max_val}\" placeholder=\"max HR\" aria-label=\"Max HR\"/>\
         <button class=\"btn btn-primary btn-sm\">Save</button>\
         <button class=\"btn btn-ghost btn-sm\" type=\"button\" onclick=\"this.form.classList.add('hidden')\">Cancel</button></form>\
         <form id=\"link-p-{id}\" class=\"row-inline-form hidden\" method=\"post\" action=\"/admin/participants/{id}/link\" \
         hx-post=\"/admin/participants/{id}/link\" hx-target=\"closest tr\" hx-swap=\"outerHTML\">\
         <input class=\"field\" name=\"hw_id\" placeholder=\"hardware ID\" aria-label=\"Hardware ID\" required/>\
         <input class=\"field\" name=\"device_token\" placeholder=\"device token\" aria-label=\"Device token\" required/>\
         <button class=\"btn btn-primary btn-sm\">Link</button>\
         <button class=\"btn btn-ghost btn-sm\" type=\"button\" onclick=\"this.form.classList.add('hidden')\">Cancel</button></form>\
         </td></tr>",
        rest = dashboard::html_escape(rest),
        max = dashboard::html_escape(max),
        rest_val = dashboard::html_escape(rest_val),
        max_val = dashboard::html_escape(max_val),
        device = dashboard::html_escape(device),
    )
}

/// Archived-participant row: Restore only (appended OOB on archive).
fn archived_participant_row_html(
    id: i64,
    code: &str,
    rest: &str,
    max: &str,
    oob: Option<&str>,
) -> String {
    let oob_attr = oob
        .map(|t| format!(" hx-swap-oob=\"{t}\""))
        .unwrap_or_default();
    format!(
        "<tr{oob_attr}><td class=\"font-mono td-primary\">{code}</td><td data-label=\"Rest\">{rest}</td><td data-label=\"Max\">{max}</td><td class=\"td-actions\">\
         <div class=\"row-actions\">\
         <form method=\"post\" action=\"/admin/participants/{id}/unarchive\" \
         hx-post=\"/admin/participants/{id}/unarchive\" hx-target=\"closest tr\" hx-swap=\"outerHTML\">\
         <button class=\"btn btn-ghost btn-sm\">Restore</button></form>\
         </div>\
         </td></tr>",
        code = dashboard::html_escape(code),
        rest = dashboard::html_escape(rest),
        max = dashboard::html_escape(max),
    )
}

pub async fn admin_participants(
    State(state): State<AppState>,
    _auth: InstructorPageAuth,
) -> Result<Html<String>, AppError> {
    let rows: Vec<(i64, String, Option<i32>, Option<i32>, Option<String>)> = sqlx::query_as(
        "SELECT p.id, p.code, p.rest_hr, p.max_hr, d.hw_id FROM participants p
         LEFT JOIN device_links l ON l.participant_id = p.id AND l.unlinked_at IS NULL
         LEFT JOIN devices d ON d.id = l.device_id
         WHERE p.archived_at IS NULL ORDER BY p.code",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let archived: Vec<(i64, String, Option<i32>, Option<i32>)> = sqlx::query_as(
        "SELECT id, code, rest_hr, max_hr FROM participants
         WHERE archived_at IS NOT NULL ORDER BY code",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let opt = |o: Option<i32>| o.map(|v| v.to_string()).unwrap_or_else(|| "—".to_string());
    let val = |o: Option<i32>| o.map(|v| v.to_string()).unwrap_or_default();
    Ok(Html(
        AdminParticipantsTemplate {
            is_instructor: true,
            rows: rows
                .into_iter()
                .map(|(id, code, rest, max, device)| AdminParticipantRow {
                    id,
                    code,
                    rest: opt(rest),
                    max: opt(max),
                    rest_val: val(rest),
                    max_val: val(max),
                    linked: device.is_some(),
                    device: device.unwrap_or_else(|| "—".to_string()),
                })
                .collect(),
            archived: archived
                .into_iter()
                .map(|(id, code, rest, max)| ArchivedParticipantRow {
                    id,
                    code,
                    rest: opt(rest),
                    max: opt(max),
                })
                .collect(),
        }
        .render()
        .map_err(|e| AppError::Internal(e.to_string()))?,
    ))
}

#[derive(Deserialize)]
pub struct ParticipantForm {
    pub code: String,
    pub rest_hr: Option<String>,
    pub max_hr: Option<String>,
}

fn opt_int(s: Option<String>) -> Result<Option<i32>, AppError> {
    match s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
        Some(v) => v
            .parse::<i32>()
            .map(Some)
            .map_err(|_| AppError::BadRequest("bad integer".to_string())),
        None => Ok(None),
    }
}

fn validate_hr_vitals(rest_hr: Option<i32>, max_hr: Option<i32>) -> Result<(), AppError> {
    if let Some(r) = rest_hr {
        if !(30..=150).contains(&r) {
            return Err(AppError::BadRequest(
                "rest HR must be between 30 and 150 bpm".to_string(),
            ));
        }
    }
    if let Some(m) = max_hr {
        if !(100..=230).contains(&m) {
            return Err(AppError::BadRequest(
                "max HR must be between 100 and 230 bpm".to_string(),
            ));
        }
    }
    if let (Some(r), Some(m)) = (rest_hr, max_hr) {
        if r >= m {
            return Err(AppError::BadRequest(
                "rest HR must be lower than max HR".to_string(),
            ));
        }
    }
    Ok(())
}

pub async fn admin_create_participant(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    headers: HeaderMap,
    FragmentForm(f): FragmentForm<ParticipantForm>,
) -> Result<Response, AppError> {
    if f.code.trim().is_empty() {
        return Ok(form_err(&headers, AppError::BadRequest("code required".to_string())));
    }
    let rest_hr = match opt_int(f.rest_hr) {
        Ok(v) => v,
        Err(e) => return Ok(form_err(&headers, e)),
    };
    let max_hr = match opt_int(f.max_hr) {
        Ok(v) => v,
        Err(e) => return Ok(form_err(&headers, e)),
    };
    if let Err(e) = validate_hr_vitals(rest_hr, max_hr) {
        return Ok(form_err(&headers, e));
    }
    let rest_txt = rest_hr.map(|v| v.to_string()).unwrap_or_else(|| "—".to_string());
    let max_txt = max_hr.map(|v| v.to_string()).unwrap_or_else(|| "—".to_string());
    let r = sqlx::query_scalar::<_, i64>(
        "INSERT INTO participants (code, rest_hr, max_hr) VALUES ($1,$2,$3) RETURNING id",
    )
    .bind(f.code.trim())
    .bind(rest_hr)
    .bind(max_hr)
    .fetch_one(&state.pool)
    .await;
    match r {
        Ok(id) if headers.contains_key("hx-request") => {
            let code = f.code.trim();
            tracing::info!(code = %code, id, by = %_auth.0.username, "participant created");
            let resp = Html(participant_row_html(
                id,
                code,
                &rest_txt,
                &max_txt,
                "—",
                false,
                None,
            ))
            .into_response();
            Ok(with_success_toast(resp, &headers, &format!("Created {code}")))
        }
        Ok(_) => {
            tracing::info!(code = %f.code.trim(), by = %_auth.0.username, "participant created");
            Ok((
                StatusCode::SEE_OTHER,
                [("location", "/admin/participants")],
                "",
            )
                .into_response())
        }
        Err(e) if is_unique_violation(&e) => {
            tracing::warn!(code = %f.code.trim(), by = %_auth.0.username, "admin_create_participant rejected: code_taken");
            Ok(form_err(&headers, AppError::Conflict("code taken".to_string())))
        }
        Err(e) => Err(AppError::Internal(e.to_string())),
    }
}

/// Archive a participant (soft delete). htmx moves the row to `#p-archived`
/// via OOB + fires a success toast; plain posts redirect back to the list.
pub async fn admin_archive_participant(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    headers: HeaderMap,
    Path(pid): Path<i64>,
) -> Result<Response, AppError> {
    let row: Option<(String, Option<i32>, Option<i32>)> = sqlx::query_as(
        "UPDATE participants SET archived_at = now()
         WHERE id = $1 AND archived_at IS NULL
         RETURNING code, rest_hr, max_hr",
    )
    .bind(pid)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let Some((code, rest_hr, max_hr)) = row else {
        tracing::warn!(pid, by = %_auth.0.username, "archive rejected: unknown_participant");
        return Ok(form_err(&headers, AppError::NotFound("unknown participant".to_string())));
    };
    // Close any active band link so the device returns to the free pool
    // instead of staying stuck linked to an archived participant.
    let unlinked = sqlx::query(
        "UPDATE device_links SET unlinked_at = now() WHERE participant_id = $1 AND unlinked_at IS NULL",
    )
    .bind(pid)
    .execute(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
    .rows_affected();
    tracing::info!(pid, code = %code, unlinked, by = %_auth.0.username, "participant archived");
    if headers.contains_key("hx-request") {
        let txt = |o: Option<i32>| o.map(|v| v.to_string()).unwrap_or_else(|| "—".to_string());
        let body = archived_participant_row_html(
            pid,
            &code,
            &txt(rest_hr),
            &txt(max_hr),
            Some("beforeend:#p-archived"),
        );
        let toast = if unlinked > 0 {
            format!("Archived {code} (band unlinked)")
        } else {
            format!("Archived {code}")
        };
        let resp = (StatusCode::OK, Html(body)).into_response();
        return Ok(with_success_toast(resp, &headers, &toast));
    }
    Ok((StatusCode::SEE_OTHER, [("location", "/admin/participants")], "").into_response())
}

#[derive(Deserialize)]
pub struct ParticipantUpdateForm {
    pub rest_hr: Option<String>,
    pub max_hr: Option<String>,
}

/// Edit rest/max HR (codes are identity and never renamed; blank means
/// "no change", so a half-filled save can't wipe the other value).
pub async fn admin_update_participant(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    headers: HeaderMap,
    Path(pid): Path<i64>,
    FragmentForm(f): FragmentForm<ParticipantUpdateForm>,
) -> Result<Response, AppError> {
    let cur: Option<(String, Option<i32>, Option<i32>)> = sqlx::query_as(
        "SELECT code, rest_hr, max_hr FROM participants WHERE id = $1 AND archived_at IS NULL",
    )
    .bind(pid)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let Some((code, cur_rest, cur_max)) = cur else {
        return Ok(form_err(&headers, AppError::NotFound("unknown participant".to_string())));
    };
    let rest_hr = match f.rest_hr.map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
        None => cur_rest,
        Some(v) => match v.parse::<i32>() {
            Ok(n) => Some(n),
            Err(_) => return Ok(form_err(&headers, AppError::BadRequest("bad integer".to_string()))),
        },
    };
    let max_hr = match f.max_hr.map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
        None => cur_max,
        Some(v) => match v.parse::<i32>() {
            Ok(n) => Some(n),
            Err(_) => return Ok(form_err(&headers, AppError::BadRequest("bad integer".to_string()))),
        },
    };
    if let Err(e) = validate_hr_vitals(rest_hr, max_hr) {
        return Ok(form_err(&headers, e));
    }
    sqlx::query("UPDATE participants SET rest_hr = $1, max_hr = $2 WHERE id = $3")
        .bind(rest_hr)
        .bind(max_hr)
        .bind(pid)
        .execute(&state.pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let txt = |o: Option<i32>| o.map(|v| v.to_string()).unwrap_or_else(|| "—".to_string());
    let device: Option<String> = sqlx::query_scalar(
        "SELECT d.hw_id FROM device_links l JOIN devices d ON d.id = l.device_id
         WHERE l.participant_id = $1 AND l.unlinked_at IS NULL",
    )
    .bind(pid)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
    .flatten();
    tracing::info!(pid, by = %_auth.0.username, "participant updated");
    if !is_htmx(&headers) {
        return Ok((StatusCode::SEE_OTHER, [("location", "/admin/participants")], "").into_response());
    }
    let toast = format!("Updated {code}");
    let resp = (
        StatusCode::OK,
        Html(participant_row_html(
            pid,
            &code,
            &txt(rest_hr),
            &txt(max_hr),
            device.as_deref().unwrap_or("—"),
            device.is_some(),
            None,
        )),
    )
        .into_response();
    Ok(with_success_toast(resp, &headers, &toast))
}

/// Restore an archived participant. htmx moves the row back to the active
/// table (empty main swap removes the archived row, OOB appends the active
/// one); plain posts redirect.
pub async fn admin_unarchive_participant(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    headers: HeaderMap,
    Path(pid): Path<i64>,
) -> Result<Response, AppError> {
    let row: Option<(String, Option<i32>, Option<i32>)> = sqlx::query_as(
        "UPDATE participants SET archived_at = NULL
         WHERE id = $1 AND archived_at IS NOT NULL
         RETURNING code, rest_hr, max_hr",
    )
    .bind(pid)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let Some((code, rest_hr, max_hr)) = row else {
        tracing::warn!(pid, by = %_auth.0.username, "unarchive rejected: unknown_participant");
        return Ok(form_err(&headers, AppError::NotFound("unknown participant".to_string())));
    };
    tracing::info!(pid, code = %code, by = %_auth.0.username, "participant restored");
    if !is_htmx(&headers) {
        return Ok((StatusCode::SEE_OTHER, [("location", "/admin/participants")], "").into_response());
    }
    let txt = |o: Option<i32>| o.map(|v| v.to_string()).unwrap_or_else(|| "—".to_string());
    let device: Option<String> = sqlx::query_scalar(
        "SELECT d.hw_id FROM device_links l JOIN devices d ON d.id = l.device_id
         WHERE l.participant_id = $1 AND l.unlinked_at IS NULL",
    )
    .bind(pid)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
    .flatten();
    let body = participant_row_html(
        pid,
        &code,
        &txt(rest_hr),
        &txt(max_hr),
        device.as_deref().unwrap_or("—"),
        device.is_some(),
        Some("beforeend:#p-rows"),
    );
    let resp = (StatusCode::OK, Html(body)).into_response();
    Ok(with_success_toast(resp, &headers, &format!("Restored {code}")))
}

#[derive(Deserialize)]
pub struct ParticipantLinkForm {
    pub hw_id: String,
    pub device_token: String,
}

/// Link a band to this participant from the admin UI (band swaps mid-class
/// for passive users). Same core + messages as the JSON admin endpoint.
pub async fn admin_link_participant(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    headers: HeaderMap,
    Path(pid): Path<i64>,
    FragmentForm(f): FragmentForm<ParticipantLinkForm>,
) -> Result<Response, AppError> {
    let row: Option<(String, Option<i32>, Option<i32>)> = sqlx::query_as(
        "SELECT code, rest_hr, max_hr FROM participants WHERE id = $1 AND archived_at IS NULL",
    )
    .bind(pid)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let Some((code, rest_hr, max_hr)) = row else {
        return Ok(form_err(&headers, AppError::NotFound("unknown participant".to_string())));
    };
    let device_id = match super::admin::resolve_device(&state.pool, &f.hw_id, &f.device_token).await {
        Ok(d) => d,
        Err(e) => return Ok(form_err(&headers, e)),
    };
    if let Err(e) = super::admin::insert_link(&state.pool, device_id, pid).await {
        return Ok(form_err(&headers, e));
    }
    super::admin::queue_current_block(&state.pool, &state.registry, device_id, pid).await;
    let txt = |o: Option<i32>| o.map(|v| v.to_string()).unwrap_or_else(|| "—".to_string());
    tracing::info!(by = %_auth.0.username, device_id, pid, "admin linked device (fragment)");
    if !is_htmx(&headers) {
        return Ok((StatusCode::SEE_OTHER, [("location", "/admin/participants")], "").into_response());
    }
    let toast = format!("Linked {} to {code}", f.hw_id.trim());
    let resp = (
        StatusCode::OK,
        Html(participant_row_html(
            pid,
            &code,
            &txt(rest_hr),
            &txt(max_hr),
            f.hw_id.trim(),
            true,
            None,
        )),
    )
        .into_response();
    Ok(with_success_toast(resp, &headers, &toast))
}

/// Unlink this participant's band (fragment twin of the device-page unlink).
pub async fn admin_unlink_participant(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    headers: HeaderMap,
    Path(pid): Path<i64>,
) -> Result<Response, AppError> {
    let row: Option<(String, Option<i32>, Option<i32>)> = sqlx::query_as(
        "SELECT code, rest_hr, max_hr FROM participants WHERE id = $1 AND archived_at IS NULL",
    )
    .bind(pid)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let Some((code, rest_hr, max_hr)) = row else {
        return Ok(form_err(&headers, AppError::NotFound("unknown participant".to_string())));
    };
    let (device_id, _) = match super::admin::unlink_by_participant(&state.pool, pid).await {
        Ok(v) => v,
        Err(e) => return Ok(form_err(&headers, e)),
    };
    let txt = |o: Option<i32>| o.map(|v| v.to_string()).unwrap_or_else(|| "—".to_string());
    tracing::info!(by = %_auth.0.username, device_id, pid, "admin unlinked participant (fragment)");
    if !is_htmx(&headers) {
        return Ok((StatusCode::SEE_OTHER, [("location", "/admin/participants")], "").into_response());
    }
    let resp = (
        StatusCode::OK,
        Html(participant_row_html(pid, &code, &txt(rest_hr), &txt(max_hr), "—", false, None)),
    )
        .into_response();
    Ok(with_success_toast(resp, &headers, &format!("Unlinked {code}")))
}

#[derive(Template)]
#[template(path = "admin_devices.html")]
struct AdminDevicesTemplate {
    is_instructor: bool,
    rows: Vec<AdminDeviceRow>,
    retired: Vec<RetiredDeviceRow>,
}

struct AdminDeviceRow {
    id: i64,
    hw: String,
    linked: String,
    is_linked: bool,
}

struct RetiredDeviceRow {
    id: i64,
    hw: String,
}

/// Canonical active-device row (table + fragments share it). `oob` appends
/// elsewhere instead (restore flow).
fn device_row_html(id: i64, hw: &str, linked: &str, is_linked: bool, oob: Option<&str>) -> String {
    let oob_attr = oob
        .map(|t| format!(" hx-swap-oob=\"{t}\""))
        .unwrap_or_default();
    let esc_hw = dashboard::html_escape(hw);
    let unlink = is_linked
        .then(|| {
            format!(
                "<form method=\"post\" action=\"/admin/devices/{id}/unlink\" \
                 hx-post=\"/admin/devices/{id}/unlink\" hx-confirm=\"Unlink {esc_hw}?\" \
                 hx-target=\"closest tr\" hx-swap=\"outerHTML\">\
                 <button class=\"btn btn-ghost btn-sm\">Unlink</button></form>"
            )
        })
        .unwrap_or_default();
    format!(
        "<tr{oob_attr}><td class=\"font-mono td-primary\">{esc_hw}</td><td class=\"font-mono\" data-label=\"Linked\">{linked}</td><td class=\"td-actions\">\
         <div class=\"row-actions\">\
         {unlink}\
         <button class=\"btn btn-ghost btn-sm\" type=\"button\" \
         onclick=\"document.getElementById('rotate-d-{id}').classList.toggle('hidden')\">Rotate token</button>\
         <form method=\"post\" action=\"/admin/devices/{id}/retire\" \
         hx-post=\"/admin/devices/{id}/retire\" hx-confirm=\"Retire {esc_hw}? It will stop authenticating immediately.\" \
         hx-target=\"closest tr\" hx-swap=\"outerHTML\">\
         <button class=\"btn btn-ghost btn-sm btn-subtle-danger\">Retire</button></form>\
         </div>\
         <form id=\"rotate-d-{id}\" class=\"row-inline-form hidden\" method=\"post\" action=\"/admin/devices/{id}/rotate\" \
         hx-post=\"/admin/devices/{id}/rotate\" hx-target=\"closest tr\" hx-swap=\"outerHTML\" \
         hx-on::after-request=\"if(event.detail.successful && event.detail.xhr.responseText.indexOf('token-banner') !== -1){{this.reset();this.classList.add('hidden');}}\">\
         <input class=\"field\" name=\"token\" placeholder=\"new token\" aria-label=\"New device token\" required/>\
         <button class=\"btn btn-primary btn-sm\">Save</button>\
         <button class=\"btn btn-ghost btn-sm\" type=\"button\" onclick=\"this.form.classList.add('hidden')\">Cancel</button></form>\
         </td></tr>",
        linked = dashboard::html_escape(linked),
    )
}

/// Retired-device row: Restore only.
fn retired_device_row_html(id: i64, hw: &str, oob: Option<&str>) -> String {
    let oob_attr = oob
        .map(|t| format!(" hx-swap-oob=\"{t}\""))
        .unwrap_or_default();
    format!(
        "<tr{oob_attr}><td class=\"font-mono td-primary\">{hw}</td><td class=\"td-actions\">\
         <div class=\"row-actions\">\
         <form method=\"post\" action=\"/admin/devices/{id}/restore\" \
         hx-post=\"/admin/devices/{id}/restore\" hx-target=\"closest tr\" hx-swap=\"outerHTML\">\
         <button class=\"btn btn-ghost btn-sm\">Restore</button></form>\
         </div>\
         </td></tr>",
        hw = dashboard::html_escape(hw),
    )
}

pub async fn admin_devices(
    State(state): State<AppState>,
    _auth: InstructorPageAuth,
) -> Result<Html<String>, AppError> {
    let rows: Vec<(i64, String, Option<String>)> = sqlx::query_as(
        "SELECT d.id, d.hw_id, p.code FROM devices d
         LEFT JOIN device_links l ON l.device_id = d.id AND l.unlinked_at IS NULL
         LEFT JOIN participants p ON p.id = l.participant_id
         WHERE d.retired_at IS NULL ORDER BY d.hw_id",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let retired: Vec<(i64, String)> = sqlx::query_as(
        "SELECT id, hw_id FROM devices WHERE retired_at IS NOT NULL ORDER BY hw_id",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(Html(
        AdminDevicesTemplate {
            is_instructor: true,
            rows: rows
                .into_iter()
                .map(|(id, hw, linked)| AdminDeviceRow {
                    id,
                    hw,
                    is_linked: linked.is_some(),
                    linked: linked.unwrap_or_else(|| "—".to_string()),
                })
                .collect(),
            retired: retired
                .into_iter()
                .map(|(id, hw)| RetiredDeviceRow { id, hw })
                .collect(),
        }
        .render()
        .map_err(|e| AppError::Internal(e.to_string()))?,
    ))
}

#[derive(Deserialize)]
pub struct DeviceForm {
    pub hw_id: String,
    pub token: String,
}

/// One-time device token banner (registration and rotation) with one-click Copy
/// and Dismiss buttons. Reads the token directly from the `<code>` node so no
/// inline JS escaping of arbitrary token characters is needed.
fn token_banner_html(prefix: &str, hw: &str, token: &str) -> String {
    format!(
        "<div id=\"token-banner\" hx-swap-oob=\"true\" class=\"advisory token-banner\">\
         <span>{prefix} <strong>{}</strong> (shown once — copy it now): <code>{}</code></span>\
         <span class=\"row-actions\">\
         <button type=\"button\" class=\"btn btn-primary btn-sm\" onclick=\"var b=this,c=b.closest('#token-banner').querySelector('code');if(c&&navigator.clipboard){{navigator.clipboard.writeText(c.textContent).then(function(){{b.textContent='Copied!';setTimeout(function(){{b.textContent='Copy';}},1800);}});}}\">Copy</button>\
         <button type=\"button\" class=\"btn btn-ghost btn-sm\" onclick=\"var b=document.getElementById('token-banner');b.innerHTML='';b.className='hidden';\" aria-label=\"Dismiss\">Dismiss</button>\
         </span></div>",
        dashboard::html_escape(hw),
        dashboard::html_escape(token),
    )
}

/// Register a device; the token is shown once (never stored in clear).
pub async fn admin_create_device(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    headers: HeaderMap,
    FragmentForm(f): FragmentForm<DeviceForm>,
) -> Result<Response, AppError> {
    if f.hw_id.trim().is_empty() || f.token.is_empty() {
        return Ok(form_err(&headers, AppError::BadRequest("hw_id and token required".to_string())));
    }
    let r = sqlx::query("INSERT INTO devices (hw_id, token_hash) VALUES ($1,$2)")
        .bind(f.hw_id.trim())
        .bind(crate::routes::sha256_hex(&f.token))
        .execute(&state.pool)
        .await;
    match r {
        Ok(_) if headers.contains_key("hx-request") => {
            let hw = f.hw_id.trim();
            tracing::info!(hw_id = %hw, by = %_auth.0.username, "device registered");
            let id: i64 = sqlx::query_scalar("SELECT id FROM devices WHERE hw_id = $1")
                .bind(hw)
                .fetch_one(&state.pool)
                .await
                .map_err(|e| AppError::Internal(e.to_string()))?;
            let resp = Html(format!(
                "{}{}",
                device_row_html(id, hw, "—", false, None),
                token_banner_html("Token for", hw, &f.token),
            ))
            .into_response();
            Ok(with_success_toast(resp, &headers, &format!("Registered {hw}")))
        }
        Ok(_) => {
            tracing::info!(hw_id = %f.hw_id.trim(), by = %_auth.0.username, "device registered");
            Ok(Html(dashboard::page_shell(
                "Device registered",
            &format!(
                "<div class=\"advisory\">Token for {} (shown once — copy it now): <code>{}</code></div>\
                 <p><a href=\"/admin/devices\">Back to devices</a></p>",
                dashboard::html_escape(f.hw_id.trim()),
                dashboard::html_escape(&f.token),
            ),
        ))
        .into_response())
        }
        Err(e) if is_unique_violation(&e) => {
            tracing::warn!(hw_id = %f.hw_id.trim(), by = %_auth.0.username, "admin_create_device rejected: already_registered");
            Ok(form_err(&headers, AppError::Conflict("device already registered".to_string())))
        }
        Err(e) => Err(AppError::Internal(e.to_string())),
    }
}

/// Unlink a device from the devices page (fragment twin of the JSON admin
/// endpoint): the row re-renders unlinked.
pub async fn admin_unlink_device(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    headers: HeaderMap,
    Path(dev): Path<i64>,
) -> Result<Response, AppError> {
    let hw: Option<String> =
        sqlx::query_scalar("SELECT hw_id FROM devices WHERE id = $1 AND retired_at IS NULL")
            .bind(dev)
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?
            .flatten();
    let Some(hw) = hw else {
        return Ok(form_err(&headers, AppError::NotFound("unknown device".to_string())));
    };
    if let Err(e) = super::admin::unlink_by_device(&state.pool, dev).await {
        return Ok(form_err(&headers, e));
    }
    tracing::info!(by = %_auth.0.username, device_id = dev, "admin unlinked device (fragment)");
    if !is_htmx(&headers) {
        return Ok((StatusCode::SEE_OTHER, [("location", "/admin/devices")], "").into_response());
    }
    let resp = (
        StatusCode::OK,
        Html(device_row_html(dev, &hw, "—", false, None)),
    )
        .into_response();
    Ok(with_success_toast(resp, &headers, &format!("Unlinked {hw}")))
}

/// Retire a lost/broken band: it stops authenticating everywhere, history
/// stays. The active link (if any) is closed — a retired band must not hold
/// one. htmx moves the row to the retired table; plain posts redirect.
pub async fn admin_retire_device(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    headers: HeaderMap,
    Path(dev): Path<i64>,
) -> Result<Response, AppError> {
    let hw: Option<String> = sqlx::query_scalar(
        "UPDATE devices SET retired_at = now() WHERE id = $1 AND retired_at IS NULL RETURNING hw_id",
    )
    .bind(dev)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
    .flatten();
    let Some(hw) = hw else {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM devices WHERE id = $1)")
            .bind(dev)
            .fetch_one(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        let e = if exists {
            AppError::Conflict("device already retired".to_string())
        } else {
            AppError::NotFound("unknown device".to_string())
        };
        tracing::warn!(by = %_auth.0.username, device_id = dev, "retire rejected");
        return Ok(form_err(&headers, e));
    };
    let unlinked: u64 = sqlx::query(
        "UPDATE device_links SET unlinked_at = now() WHERE device_id = $1 AND unlinked_at IS NULL",
    )
    .bind(dev)
    .execute(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
    .rows_affected();
    tracing::info!(by = %_auth.0.username, device_id = dev, unlinked, "device retired");
    if !is_htmx(&headers) {
        return Ok((StatusCode::SEE_OTHER, [("location", "/admin/devices")], "").into_response());
    }
    let toast = if unlinked > 0 {
        format!("Retired {hw} (link removed)")
    } else {
        format!("Retired {hw}")
    };
    let resp = (
        StatusCode::OK,
        Html(retired_device_row_html(dev, &hw, Some("beforeend:#d-retired"))),
    )
        .into_response();
    Ok(with_success_toast(resp, &headers, &toast))
}

/// Restore a retired band (re-authenticates with its stored token).
pub async fn admin_restore_device(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    headers: HeaderMap,
    Path(dev): Path<i64>,
) -> Result<Response, AppError> {
    let hw: Option<String> = sqlx::query_scalar(
        "UPDATE devices SET retired_at = NULL WHERE id = $1 AND retired_at IS NOT NULL RETURNING hw_id",
    )
    .bind(dev)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
    .flatten();
    let Some(hw) = hw else {
        tracing::warn!(by = %_auth.0.username, device_id = dev, "restore rejected: unknown_device");
        return Ok(form_err(&headers, AppError::NotFound("unknown device".to_string())));
    };
    tracing::info!(by = %_auth.0.username, device_id = dev, "device restored");
    if !is_htmx(&headers) {
        return Ok((StatusCode::SEE_OTHER, [("location", "/admin/devices")], "").into_response());
    }
    let resp = (
        StatusCode::OK,
        Html(device_row_html(dev, &hw, "—", false, Some("beforeend:#d-rows"))),
    )
        .into_response();
    Ok(with_success_toast(resp, &headers, &format!("Restored {hw}")))
}

#[derive(Deserialize)]
pub struct RotateTokenForm {
    pub token: String,
}

/// Rotate a band's token (compromise/reset): the old token stops working
/// immediately for new connections. Shown once, like registration.
/// A live WS on the old token stays up until it reconnects.
pub async fn admin_rotate_token(
    State(state): State<AppState>,
    _auth: InstructorAuth,
    headers: HeaderMap,
    Path(dev): Path<i64>,
    FragmentForm(f): FragmentForm<RotateTokenForm>,
) -> Result<Response, AppError> {
    if f.token.is_empty() {
        return Ok(form_err(&headers, AppError::BadRequest("token required".to_string())));
    }
    let hw: Option<String> = sqlx::query_scalar(
        "UPDATE devices SET token_hash = $1 WHERE id = $2 AND retired_at IS NULL RETURNING hw_id",
    )
    .bind(crate::routes::sha256_hex(&f.token))
    .bind(dev)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
    .flatten();
    let Some(hw) = hw else {
        tracing::warn!(by = %_auth.0.username, device_id = dev, "rotate rejected: unknown_device");
        return Ok(form_err(&headers, AppError::NotFound("unknown device".to_string())));
    };
    tracing::info!(by = %_auth.0.username, device_id = dev, "device token rotated");
    let toast = format!("Token rotated for {hw}");
    if !is_htmx(&headers) {
        return Ok(Html(dashboard::page_shell(
            "Token rotated",
            &format!(
                "<div class=\"advisory\">New token for {} (shown once — copy it now): <code>{}</code></div>\
                 <p><a href=\"/admin/devices\">Back to devices</a></p>",
                dashboard::html_escape(&hw),
                dashboard::html_escape(&f.token),
            ),
        ))
        .into_response());
    }
    let mut h = HeaderMap::new();
    h.insert("hx-trigger", super::htmx::toast_trigger(&toast, "success"));
    h.insert("hx-reswap", axum::http::HeaderValue::from_static("none"));
    Ok((
        StatusCode::OK,
        h,
        Html(format!(
            "{}{}",
            token_banner_html("New token for", &hw, &f.token),
            super::htmx::toast_oob(&toast, "success"),
        )),
    )
        .into_response())
}

fn role_badge_class(role: &str) -> &'static str {
    match role {
        "admin" => "pill-admin",
        "instructor" => "pill-accent",
        _ => "pill-neutral",
    }
}

fn role_summary(role: &str) -> &'static str {
    match role {
        "admin" => "Full control — you can manage staff roles, reset passwords, and run all sessions, participants, and devices.",
        "instructor" => "Class control — you can run the live dashboard, assign exercises and HR zones, manage sessions, participants, and devices, and export reviews.",
        _ => "Floor support — read-only live priority queue showing who needs help and any active urgent/help calls.",
    }
}

async fn has_admin_account(pool: &sqlx::PgPool) -> Result<bool, AppError> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE role = 'admin')")
        .fetch_one(pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))
}

#[derive(Template)]
#[template(path = "account.html")]
struct AccountTemplate {
    is_instructor: bool,
    username: String,
    role: String,
    role_class: &'static str,
    role_summary: &'static str,
    flash_ok: String,
}

#[derive(Deserialize)]
pub struct AccountQuery {
    pub updated: Option<String>,
}

/// Self-service account & password-change page for any signed-in staff user
/// (admin, instructor, or volunteer).
pub async fn account_page(
    auth: StaffPageAuth,
    axum::extract::Query(q): axum::extract::Query<AccountQuery>,
) -> Result<Html<String>, AppError> {
    let flash_ok = if q.updated.as_deref() == Some("1") {
        "Password updated. Other sessions have been signed out.".to_string()
    } else {
        String::new()
    };
    Ok(Html(
        AccountTemplate {
            is_instructor: auth.0.is_instructor_or_admin(),
            username: auth.0.username.clone(),
            role_class: role_badge_class(&auth.0.role),
            role_summary: role_summary(&auth.0.role),
            role: auth.0.role,
            flash_ok,
        }
        .render()
        .map_err(|e| AppError::Internal(e.to_string()))?,
    ))
}

#[derive(Deserialize)]
pub struct ChangeOwnPasswordForm {
    pub current_password: String,
    pub new_password: String,
    pub confirm_password: String,
}

/// Self-service password change: verifies current password, enforces min
/// length, updates Argon2 hash, and revokes all other sessions for this user.
pub async fn change_own_password(
    State(state): State<AppState>,
    auth: StaffAuth,
    headers: HeaderMap,
    FragmentForm(f): FragmentForm<ChangeOwnPasswordForm>,
) -> Result<Response, AppError> {
    if f.new_password.len() < 6 {
        return Ok(form_err(
            &headers,
            AppError::BadRequest("new password must be at least 6 characters".to_string()),
        ));
    }
    if f.new_password != f.confirm_password {
        return Ok(form_err(
            &headers,
            AppError::BadRequest("new passwords do not match".to_string()),
        ));
    }
    let stored_hash: Option<String> =
        sqlx::query_scalar("SELECT password_hash FROM users WHERE id = $1")
            .bind(auth.user_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
    let Some(stored_hash) = stored_hash else {
        return Ok(form_err(&headers, AppError::Unauthorized("unknown user".to_string())));
    };
    let cur_pw = f.current_password.clone();
    let ok = tokio::task::spawn_blocking(move || crate::auth::password::verify(&stored_hash, &cur_pw))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    if !ok {
        tracing::warn!(username = %auth.username, "password change rejected: bad_current_password");
        return Ok(form_err(
            &headers,
            AppError::Unauthorized("current password is incorrect".to_string()),
        ));
    }
    let new_pw = f.new_password.clone();
    let new_hash = tokio::task::spawn_blocking(move || crate::auth::password::hash(&new_pw))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .map_err(AppError::Internal)?;
    sqlx::query("UPDATE users SET password_hash = $1 WHERE id = $2")
        .bind(&new_hash)
        .bind(auth.user_id)
        .execute(&state.pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    if let Some(tok) = session_cookie(&headers) {
        let keep = crate::routes::sha256_hex(&tok);
        let _ = crate::auth::tokens::revoke_others_for_user(&state.pool, auth.user_id, &keep).await;
    }
    tracing::info!(username = %auth.username, "self password changed");
    if is_htmx(&headers) {
        let resp = (StatusCode::OK, "").into_response();
        return Ok(with_success_toast(resp, &headers, "Password updated"));
    }
    Ok((StatusCode::SEE_OTHER, [("location", "/account?updated=1")], "").into_response())
}

#[derive(Template)]
#[template(path = "admin_staff.html")]
struct AdminStaffTemplate {
    is_instructor: bool,
    has_admin: bool,
    can_manage_all: bool,
    rows: Vec<AdminStaffRow>,
}

struct AdminStaffRow {
    id: i64,
    username: String,
    role: String,
    role_class: &'static str,
    created: String,
    is_self: bool,
}

fn staff_row_html(
    id: i64,
    username: &str,
    role: &str,
    created: &str,
    is_self: bool,
    can_manage_all: bool,
) -> String {
    let esc_u = dashboard::html_escape(username);
    let esc_r = dashboard::html_escape(role);
    let esc_c = dashboard::html_escape(created);
    let rcls = role_badge_class(role);
    let you_pill = if is_self {
        " <span class=\"pill pill-neutral ml-1\">you</span>"
    } else {
        ""
    };
    let actions = if can_manage_all {
        let remove = if !is_self {
            format!(
                "<form method=\"post\" action=\"/admin/staff/{id}/delete\" \
                 hx-post=\"/admin/staff/{id}/delete\" \
                 hx-confirm=\"Remove staff account {esc_u}? This signs them out immediately.\" \
                 hx-target=\"closest tr\" hx-swap=\"outerHTML\">\
                 <button class=\"btn btn-ghost btn-sm btn-subtle-danger\">Remove</button></form>"
            )
        } else {
            String::new()
        };
        let sel = |opt: &str| if role == opt { " selected" } else { "" };
        format!(
            "<div class=\"row-actions\">\
             <button class=\"btn btn-ghost btn-sm\" type=\"button\" \
             onclick=\"var r=document.getElementById('role-s-{id}'),p=document.getElementById('pw-s-{id}');if(p)p.classList.add('hidden');r.classList.toggle('hidden');\">Role</button>\
             <button class=\"btn btn-ghost btn-sm\" type=\"button\" \
             onclick=\"var p=document.getElementById('pw-s-{id}'),r=document.getElementById('role-s-{id}');if(r)r.classList.add('hidden');p.classList.toggle('hidden');\">Reset password</button>\
             {remove}\
             </div>\
             <form id=\"role-s-{id}\" class=\"row-inline-form hidden\" method=\"post\" action=\"/admin/staff/{id}/role\" \
             hx-post=\"/admin/staff/{id}/role\" hx-target=\"closest tr\" hx-swap=\"outerHTML\">\
             <select class=\"field\" name=\"role\" aria-label=\"Role for {esc_u}\">\
             <option value=\"admin\"{sel_a}>Admin</option>\
             <option value=\"instructor\"{sel_i}>Instructor</option>\
             <option value=\"volunteer\"{sel_v}>Volunteer</option>\
             </select>\
             <button class=\"btn btn-primary btn-sm\">Save role</button>\
             <button class=\"btn btn-ghost btn-sm\" type=\"button\" onclick=\"this.form.classList.add('hidden')\">Cancel</button></form>\
             <form id=\"pw-s-{id}\" class=\"row-inline-form hidden\" method=\"post\" action=\"/admin/staff/{id}/password\" \
             hx-post=\"/admin/staff/{id}/password\" hx-swap=\"none\" \
             hx-on::after-request=\"if(event.detail.successful && event.detail.xhr.getResponseHeader('HX-Reswap') !== 'none'){{this.reset();this.classList.add('hidden');}}\">\
             <input class=\"field\" name=\"password\" type=\"password\" placeholder=\"new password (min 6 chars)\" aria-label=\"New password for {esc_u}\" minlength=\"6\" required/>\
             <button class=\"btn btn-primary btn-sm\">Set password</button>\
             <button class=\"btn btn-ghost btn-sm\" type=\"button\" onclick=\"this.form.classList.add('hidden')\">Cancel</button></form>",
            sel_a = sel("admin"),
            sel_i = sel("instructor"),
            sel_v = sel("volunteer"),
        )
    } else if is_self {
        "<div class=\"row-actions\"><a class=\"btn btn-ghost btn-sm\" href=\"/account\">Change password</a></div>".to_string()
    } else {
        "<div class=\"row-actions\"><span class=\"text-sm muted\">Admin only</span></div>".to_string()
    };
    format!(
        "<tr><td class=\"td-primary\"><span class=\"font-mono\">{esc_u}</span>{you_pill}</td>\
         <td class=\"td-badge\"><span class=\"pill {rcls} capitalize\">{esc_r}</span></td>\
         <td class=\"text-sm muted\" data-label=\"Added\">{esc_c}</td>\
         <td class=\"td-actions\">{actions}</td></tr>"
    )
}

pub async fn admin_staff(
    State(state): State<AppState>,
    auth: InstructorPageAuth,
) -> Result<Html<String>, AppError> {
    let rows: Vec<(i64, String, String, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT id, username, role, created_at FROM users
         WHERE role <> 'participant'
         ORDER BY CASE role WHEN 'admin' THEN 0 WHEN 'instructor' THEN 1 ELSE 2 END, username",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let has_admin = rows.iter().any(|(_, _, r, _)| r == "admin");
    let can_manage_all = auth.0.is_admin() || !has_admin;
    Ok(Html(
        AdminStaffTemplate {
            is_instructor: true,
            has_admin,
            can_manage_all,
            rows: rows
                .into_iter()
                .map(|(id, username, role, created)| AdminStaffRow {
                    id,
                    username,
                    role_class: role_badge_class(&role),
                    role,
                    created: created.format("%Y-%m-%d").to_string(),
                    is_self: id == auth.0.user_id,
                })
                .collect(),
        }
        .render()
        .map_err(|e| AppError::Internal(e.to_string()))?,
    ))
}

#[derive(Deserialize)]
pub struct StaffForm {
    pub username: String,
    pub password: String,
    pub role: String,
}

pub async fn admin_create_staff(
    State(state): State<AppState>,
    auth: InstructorAuth,
    headers: HeaderMap,
    FragmentForm(f): FragmentForm<StaffForm>,
) -> Result<Response, AppError> {
    if f.role != "admin" && f.role != "instructor" && f.role != "volunteer" {
        tracing::warn!(username = %f.username.trim(), role = %f.role, by = %auth.0.username, "admin_create_staff rejected: bad_role");
        return Ok(form_err(
            &headers,
            AppError::BadRequest("role must be admin|instructor|volunteer".to_string()),
        ));
    }
    let has_admin = has_admin_account(&state.pool).await?;
    let can_manage_all = auth.0.is_admin() || !has_admin;
    if f.role == "admin" && !can_manage_all {
        tracing::warn!(username = %f.username.trim(), by = %auth.0.username, "admin_create_staff rejected: admins_only");
        return Ok(form_err(
            &headers,
            AppError::Forbidden("only admins can create admin accounts".to_string()),
        ));
    }
    if f.username.trim().is_empty() || f.password.is_empty() {
        return Ok(form_err(&headers, AppError::BadRequest("username and password required".to_string())));
    }
    let hash = tokio::task::spawn_blocking(move || crate::auth::password::hash(&f.password))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .map_err(AppError::Internal)?;
    let r: Result<(i64, chrono::DateTime<chrono::Utc>), sqlx::Error> = sqlx::query_as(
        "INSERT INTO users (username, password_hash, role) VALUES ($1,$2,$3) RETURNING id, created_at",
    )
    .bind(f.username.trim())
    .bind(&hash)
    .bind(&f.role)
    .fetch_one(&state.pool)
    .await;
    match r {
        Ok((id, created)) if headers.contains_key("hx-request") => {
            let uname = f.username.trim();
            let now_can_manage = auth.0.is_admin() || (!has_admin && f.role != "admin");
            tracing::info!(username = %uname, role = %f.role, by = %auth.0.username, "staff created");
            let mut resp = Html(staff_row_html(
                id,
                uname,
                &f.role,
                &created.format("%Y-%m-%d").to_string(),
                false,
                now_can_manage,
            ))
            .into_response();
            if !has_admin && f.role == "admin" {
                resp.headers_mut().insert(
                    "hx-refresh",
                    axum::http::HeaderValue::from_static("true"),
                );
            }
            Ok(with_success_toast(resp, &headers, &format!("Created {uname} ({})", f.role)))
        }
        Ok(_) => {
            tracing::info!(username = %f.username.trim(), role = %f.role, by = %auth.0.username, "staff created");
            Ok((
            StatusCode::SEE_OTHER,
            [("location", "/admin/staff")],
            "",
        )
        .into_response())
        }
        Err(e) if is_unique_violation(&e) => {
            tracing::warn!(username = %f.username.trim(), by = %auth.0.username, "admin_create_staff rejected: username_taken");
            Ok(form_err(&headers, AppError::Conflict("username taken".to_string())))
        }
        Err(e) => Err(AppError::Internal(e.to_string())),
    }
}

#[derive(Deserialize)]
pub struct StaffRoleForm {
    pub role: String,
}

/// Update a staff member's role (admin-only once an admin exists).
pub async fn admin_update_staff_role(
    State(state): State<AppState>,
    auth: InstructorAuth,
    headers: HeaderMap,
    Path(uid): Path<i64>,
    FragmentForm(f): FragmentForm<StaffRoleForm>,
) -> Result<Response, AppError> {
    if f.role != "admin" && f.role != "instructor" && f.role != "volunteer" {
        return Ok(form_err(
            &headers,
            AppError::BadRequest("role must be admin|instructor|volunteer".to_string()),
        ));
    }
    let has_admin = has_admin_account(&state.pool).await?;
    if !auth.0.is_admin() && has_admin {
        return Ok(form_err(
            &headers,
            AppError::Forbidden("only admins can change staff roles".to_string()),
        ));
    }
    let target: Option<(String, String, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT username, role, created_at FROM users WHERE id = $1 AND role <> 'participant'",
    )
    .bind(uid)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let Some((username, old_role, created)) = target else {
        return Ok(form_err(&headers, AppError::NotFound("unknown staff user".to_string())));
    };
    if old_role == "admin" && f.role != "admin" {
        let admin_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE role = 'admin'")
            .fetch_one(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        if admin_count <= 1 {
            return Ok(form_err(
                &headers,
                AppError::Conflict("cannot demote the last admin".to_string()),
            ));
        }
    }
    sqlx::query("UPDATE users SET role = $1 WHERE id = $2")
        .bind(&f.role)
        .bind(uid)
        .execute(&state.pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    tracing::info!(target = %username, old_role = %old_role, new_role = %f.role, by = %auth.0.username, "staff role updated");
    if !is_htmx(&headers) {
        return Ok((StatusCode::SEE_OTHER, [("location", "/admin/staff")], "").into_response());
    }
    let is_self = uid == auth.0.user_id;
    let can_manage_after = if is_self {
        f.role == "admin"
    } else {
        auth.0.is_admin()
    };
    let mut resp = (
        StatusCode::OK,
        Html(staff_row_html(
            uid,
            &username,
            &f.role,
            &created.format("%Y-%m-%d").to_string(),
            is_self,
            can_manage_after,
        )),
    )
        .into_response();
    if (!has_admin && f.role == "admin") || (is_self && old_role != f.role) {
        resp.headers_mut().insert(
            "hx-refresh",
            axum::http::HeaderValue::from_static("true"),
        );
    }
    Ok(with_success_toast(
        resp,
        &headers,
        &format!("Updated {username} to {}", f.role),
    ))
}

#[derive(Deserialize)]
pub struct StaffResetPasswordForm {
    pub password: String,
}

/// Admin password reset for any staff user; revokes their existing sessions.
pub async fn admin_reset_staff_password(
    State(state): State<AppState>,
    auth: InstructorAuth,
    headers: HeaderMap,
    Path(uid): Path<i64>,
    FragmentForm(f): FragmentForm<StaffResetPasswordForm>,
) -> Result<Response, AppError> {
    let has_admin = has_admin_account(&state.pool).await?;
    if !auth.0.is_admin() && has_admin {
        return Ok(form_err(
            &headers,
            AppError::Forbidden("only admins can reset staff passwords".to_string()),
        ));
    }
    if f.password.len() < 6 {
        return Ok(form_err(
            &headers,
            AppError::BadRequest("password must be at least 6 characters".to_string()),
        ));
    }
    let username: Option<String> =
        sqlx::query_scalar("SELECT username FROM users WHERE id = $1 AND role <> 'participant'")
            .bind(uid)
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
    let Some(username) = username else {
        return Ok(form_err(&headers, AppError::NotFound("unknown staff user".to_string())));
    };
    let pw = f.password.clone();
    let hash = tokio::task::spawn_blocking(move || crate::auth::password::hash(&pw))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .map_err(AppError::Internal)?;
    sqlx::query("UPDATE users SET password_hash = $1 WHERE id = $2")
        .bind(&hash)
        .bind(uid)
        .execute(&state.pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    if uid == auth.0.user_id {
        if let Some(tok) = session_cookie(&headers) {
            let keep = crate::routes::sha256_hex(&tok);
            let _ = crate::auth::tokens::revoke_others_for_user(&state.pool, uid, &keep).await;
        }
    } else {
        let _ = crate::auth::tokens::revoke_all_for_user(&state.pool, uid).await;
    }
    tracing::info!(target = %username, by = %auth.0.username, "staff password reset");
    if !is_htmx(&headers) {
        return Ok((StatusCode::SEE_OTHER, [("location", "/admin/staff")], "").into_response());
    }
    let resp = (StatusCode::OK, "").into_response();
    Ok(with_success_toast(
        resp,
        &headers,
        &format!("Password reset for {username}"),
    ))
}

/// Remove a staff account (admin-only; refuses self, last admin, or accounts
/// referenced by session/assignment history).
pub async fn admin_delete_staff(
    State(state): State<AppState>,
    auth: InstructorAuth,
    headers: HeaderMap,
    Path(uid): Path<i64>,
) -> Result<Response, AppError> {
    let has_admin = has_admin_account(&state.pool).await?;
    if !auth.0.is_admin() && has_admin {
        return Ok(form_err(
            &headers,
            AppError::Forbidden("only admins can remove staff accounts".to_string()),
        ));
    }
    if uid == auth.0.user_id {
        return Ok(form_err(
            &headers,
            AppError::BadRequest("cannot remove your own account".to_string()),
        ));
    }
    let target: Option<(String, String)> = sqlx::query_as(
        "SELECT username, role FROM users WHERE id = $1 AND role <> 'participant'",
    )
    .bind(uid)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let Some((username, role)) = target else {
        return Ok(form_err(&headers, AppError::NotFound("unknown staff user".to_string())));
    };
    if role == "admin" {
        let admin_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE role = 'admin'")
            .fetch_one(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        if admin_count <= 1 {
            return Ok(form_err(
                &headers,
                AppError::Conflict("cannot remove the last admin".to_string()),
            ));
        }
    }
    let res = sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(uid)
        .execute(&state.pool)
        .await;
    match res {
        Ok(_) => {
            tracing::info!(target = %username, role = %role, by = %auth.0.username, "staff removed");
            if !is_htmx(&headers) {
                return Ok((StatusCode::SEE_OTHER, [("location", "/admin/staff")], "").into_response());
            }
            let resp = (StatusCode::OK, "").into_response();
            Ok(with_success_toast(resp, &headers, &format!("Removed {username}")))
        }
        Err(e) if is_fk_violation(&e) => Ok(form_err(
            &headers,
            AppError::Conflict(
                "cannot remove staff with session or assignment history — reset password or change role instead"
                    .to_string(),
            ),
        )),
        Err(e) => Err(AppError::Internal(e.to_string())),
    }
}

fn is_unique_violation(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .is_some_and(|d| d.code().as_deref() == Some("23505"))
}

fn is_fk_violation(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .is_some_and(|d| d.code().as_deref() == Some("23503"))
}

#[cfg(test)]
mod metrics_format_tests {
    use super::*;
    use crate::summary::{QualityAvg, RpeInfo};

    #[test]
    fn durations_read_as_instructors_say_them() {
        assert_eq!(dur_s(0), "0s");
        assert_eq!(dur_s(45), "45s");
        assert_eq!(dur_s(60), "1m 00s");
        assert_eq!(dur_s(125), "2m 05s");
        assert_eq!(dur_s(-3), "0s");
    }

    #[test]
    fn unknown_numbers_are_dashes_not_zeros() {
        assert_eq!(dec(None), "—");
        assert_eq!(dec(Some(0.0)), "0.00");
        assert_eq!(dec(Some(0.916)), "0.92");
    }

    #[test]
    fn rpe_line_shows_max_last_and_count() {
        let rpe = |max, last| RpeInfo {
            count: 3,
            max,
            last,
        };
        assert_eq!(rpe_line(&rpe(Some(7), Some(5))), "max 7 · last 5 · n=3");
        assert_eq!(rpe_line(&rpe(Some(7), None)), "max 7 · n=3");
        assert_eq!(rpe_line(&rpe(None, None)), "—", "no presses is not 'max 0'");
    }

    #[test]
    fn session_quality_line_keeps_parts_when_the_aggregate_is_zero() {
        // The shape the review table and the metrics panel share: headline
        // first, parts after, so a collapsed aggregate still shows which
        // dimension collapsed.
        let q = QualityAvg {
            consistency: Some(0.9),
            rom: Some(0.0),
            smoothness: Some(0.9),
            overall: Some(0.0),
        };
        let line = format!(
            "{} / {} / {}",
            dec(q.consistency),
            dec(q.rom),
            dec(q.smoothness)
        );
        assert_eq!(line, "0.90 / 0.00 / 0.90");
        assert_eq!(dec(q.overall), "0.00");
    }

    #[test]
    fn zone_pcts_and_duration_formatting_handle_edge_cases() {
        assert_eq!(zone_pcts(0, 0, 0), (0, 0, 0));
        let (b, i, a) = zone_pcts(10, 80, 10);
        assert_eq!((b, i, a), (10, 80, 10));
        assert_eq!(b + i + a, 100);
        let (b2, i2, a2) = zone_pcts(1, 1, 1);
        assert_eq!(b2 + i2 + a2, 100);
        assert_eq!(fmt_session_dur(0), "0s");
        assert_eq!(fmt_session_dur(45), "45s");
        assert_eq!(fmt_session_dur(600), "10m");
        assert_eq!(fmt_session_dur(3600), "1h");
        assert_eq!(fmt_session_dur(5400), "1h 30m");
    }

    #[test]
    fn validate_hr_vitals_enforces_sane_bounds() {
        assert!(validate_hr_vitals(None, None).is_ok());
        assert!(validate_hr_vitals(Some(60), Some(180)).is_ok());
        assert!(validate_hr_vitals(Some(60), None).is_ok());
        assert!(validate_hr_vitals(None, Some(190)).is_ok());
        assert!(validate_hr_vitals(Some(20), Some(180)).is_err());
        assert!(validate_hr_vitals(Some(60), Some(300)).is_err());
        assert!(validate_hr_vitals(Some(140), Some(120)).is_err());
        assert!(validate_hr_vitals(Some(120), Some(120)).is_err());
    }

    #[test]
    fn staff_row_html_respects_permissions_and_escapes() {
        let admin_view = staff_row_html(5, "boss\"1", "admin", "2026-11-19", false, true);
        assert!(admin_view.contains("boss&quot;1"));
        assert!(admin_view.contains("/admin/staff/5/role"));
        assert!(admin_view.contains("/admin/staff/5/password"));
        assert!(admin_view.contains("/admin/staff/5/delete"));

        let self_row = staff_row_html(5, "boss", "admin", "2026-11-19", true, true);
        assert!(self_row.contains(">you<"));
        assert!(!self_row.contains("/admin/staff/5/delete"), "cannot remove self");

        let restricted = staff_row_html(6, "coach", "instructor", "2026-11-19", false, false);
        assert!(restricted.contains("Admin only"));
        assert!(!restricted.contains("/admin/staff/6/password"));
    }
}
