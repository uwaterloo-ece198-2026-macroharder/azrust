use askama::Template;

use crate::live::LiveEntry;

/// Assembled dashboard card (Dashboard Design §3.3).
pub struct CardData {
    pub pid: i64,
    pub code: String,
    pub attention: f32,
    pub hr: Option<i64>,
    pub zone: Option<String>,
    pub reps: Option<i64>,
    /// Cumulative reps since the active assignment (or live-accumulated reps).
    pub cum_reps: Option<i64>,
    pub intensity: Option<f64>,
    /// True when the latest activity carried `intensity` or `alg` (band worn,
    /// IMU active). When `hr` is missing and this is false, the band is likely
    /// off-body rather than suffering weak PPG skin contact.
    pub has_motion_or_alg: bool,
    /// All three subscores, or none. The aggregate is derived here rather than
    /// stored, so no caller can hold a differently-computed one.
    pub quality: Option<crate::quality::Quality>,
    pub battery: Option<i64>,
    pub rpe: Option<i64>,
    pub request: Option<String>,
    pub resting: Option<bool>,
    pub stale_secs: u64,
    pub exercise: Option<String>,
    pub category: Option<String>,
    pub tracking: Option<String>,
    pub target_reps: Option<i64>,
    pub target_note: Option<String>,
    /// Hold/carry seconds summed over the current assignment (band
    /// `activity.timed_s`). None when the band sent none.
    pub timed_s: Option<f64>,
    pub zone_low: Option<i64>,
    pub zone_high: Option<i64>,
}

/// Latest assignment + zone for one participant in the open session.
/// Degrades gracefully (Nones) when there is no open session or no rows.
pub async fn card_data(pool: &sqlx::PgPool, e: &LiveEntry) -> CardData {
    let session: Option<i64> =
        sqlx::query_scalar("SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1")
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .flatten();
    #[allow(clippy::type_complexity)]
    let (
        exercise,
        category,
        tracking,
        target_reps,
        target_note,
        timed_s,
        db_cum_reps,
        zone_low,
        zone_high,
    ) = match session {
        Some(sid) => {
            // NOTE: INTEGER columns decode to i32, never i64.
            // timed_s and cum_reps sum the windows received since this
            // assignment was made. received_at is server time, like
            // assigned_at, so band clock skew cannot pull old windows in.
            #[allow(clippy::type_complexity)]
            let a: Option<(
                String,
                Option<String>,
                Option<String>,
                Option<i32>,
                Option<String>,
                Option<f64>,
                Option<i64>,
            )> = sqlx::query_as(
                "SELECT a.exercise, a.category, a.tracking, a.target_reps, a.target_note,
                        (SELECT SUM((r.data->>'timed_s')::float8) FROM records r
                          WHERE r.participant_id = a.participant_id
                            AND r.session_id = a.session_id
                            AND r.type = 'activity'
                            AND r.received_at >= a.assigned_at),
                        (SELECT SUM((r.data->>'reps')::bigint) FROM records r
                          WHERE r.participant_id = a.participant_id
                            AND r.session_id = a.session_id
                            AND r.type = 'activity'
                            AND r.received_at >= a.assigned_at)
                 FROM assignments a
                 WHERE a.session_id = $1 AND a.participant_id = $2
                 ORDER BY a.assigned_at DESC LIMIT 1",
            )
            .bind(sid)
            .bind(e.participant_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
            let z: Option<(i32, i32)> = sqlx::query_as(
                "SELECT low_bpm, high_bpm FROM session_zones
                 WHERE session_id = $1 AND participant_id = $2",
            )
            .bind(sid)
            .bind(e.participant_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
            let (exercise, category, tracking, target_reps, target_note, timed_s, db_cum_reps) = a
                .map(|(ex, cat, trk, tr, note, ts, reps)| {
                    (Some(ex), cat, trk, tr.map(i64::from), note, ts, reps)
                })
                .unwrap_or((None, None, None, None, None, None, None));
            let (zone_low, zone_high) = z
                .map(|(lo, hi)| (Some(i64::from(lo)), Some(i64::from(hi))))
                .unwrap_or((None, None));
            (
                exercise,
                category,
                tracking,
                target_reps,
                target_note,
                timed_s,
                db_cum_reps,
                zone_low,
                zone_high,
            )
        }
        None => (None, None, None, None, None, None, None, None, None),
    };
    let a = e.activity.as_ref();
    // Straight from the one parser, never a local mean: a second aggregation
    // here is how the card once said "quality good" while the badge on the same
    // card said "needs help".
    let quality = a
        .and_then(|v| v.get("quality"))
        .and_then(crate::quality::Quality::from_json);
    let hr = a.and_then(|v| v.get("hr")).and_then(|v| v.as_i64());
    let intensity = a.and_then(|v| v.get("intensity")).and_then(|v| v.as_f64());
    let has_motion_or_alg = intensity.is_some()
        || a.and_then(|v| v.get("alg"))
            .is_some_and(|v| !v.is_null());
    let bounds = zone_low.zip(zone_high).or(e.zone_bounds);
    // The band omits `zone` until it has received `set_zone`; derive it from
    // the HR and the bounds we already hold rather than telling the instructor
    // "no zone" next to a zone range we just printed (protocol §2.2).
    let zone = crate::scorer::effective_zone(&e.activity, bounds).map(str::to_string);
    let cum_reps = db_cum_reps.or(e.assignment_reps);
    CardData {
        pid: e.participant_id,
        code: e.code.clone(),
        attention: e.attention,
        hr,
        zone,
        reps: a.and_then(|v| v.get("reps")).and_then(|v| v.as_i64()),
        cum_reps,
        intensity,
        has_motion_or_alg,
        quality,
        battery: e.battery,
        rpe: e.rpe,
        request: e.request.clone().or_else(|| {
            a.and_then(|v| v.get("request"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        }),
        resting: e.resting.or_else(|| {
            a.and_then(|v| v.get("resting"))
                .and_then(|v| v.as_bool())
        }),
        stale_secs: std::time::Instant::now()
            .duration_since(e.last_frame_at)
            .as_secs(),
        exercise,
        category,
        tracking,
        target_reps,
        target_note,
        timed_s,
        zone_low,
        zone_high,
    }
}

/// Latest `command_ack` copy for a participant's linked band, if the ack
/// matches the most recent command dispatched to it.
pub async fn latest_ack_note(
    pool: &sqlx::PgPool,
    registry: &crate::commands::CmdRegistry,
    participant_id: i64,
) -> Option<&'static str> {
    let dev: i64 = sqlx::query_scalar(
        "SELECT device_id FROM device_links WHERE participant_id = $1 AND unlinked_at IS NULL",
    )
    .bind(participant_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()?;
    match registry.latest_ack_status(dev)? {
        crate::protocol::CommandAckStatus::Applied => Some("acked applied"),
        crate::protocol::CommandAckStatus::Ignored => Some("command ignored"),
        crate::protocol::CommandAckStatus::Error => Some("command error"),
    }
}

/// Whole seconds as m:ss, e.g. 65 -> "1:05".
pub fn mmss(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

#[derive(Template)]
#[template(path = "card.html")]
struct CardTemplate {
    pid: i64,
    code: String,
    attention_value: String,
    attention_icon: &'static str,
    attention_text: String,
    hr: String,
    zone_class: &'static str,
    zone_icon: &'static str,
    zone_label: String,
    zone_key: String,
    is_resting: bool,
    is_stale: bool,
    request_kind: String,
    request_class: &'static str,
    request_banner: String,
    /// A latched call/urgent is the only state that renders the "handled"
    /// action: there is nothing to acknowledge otherwise.
    has_request: bool,
    detail: String,
    show_activity: bool,
    activity_class: &'static str,
    activity_pct: u32,
    activity_text: String,
    show_quality: bool,
    quality_class: &'static str,
    quality_pct: u32,
    quality_text: String,
    quality_title: String,
    assign: String,
    zone_range: String,
    zone_low_val: String,
    zone_high_val: String,
    exercise_val: String,
    category_val: String,
    tracking_val: String,
    target_reps_val: String,
    target_note_val: String,
    battery_class: &'static str,
    battery: String,
    stale_class: &'static str,
    stale_note: String,
    cmd_status: String,
    oob: bool,
}

/// Quality cutoff for the ✓ good / ! check indicator (Product §6.3).
/// Single source of truth: [`crate::scorer::QUALITY_CHECK_BELOW`].
fn quality_good_cutoff() -> f64 {
    crate::scorer::QUALITY_CHECK_BELOW
}

/// Banner copy for a latched help request, shared by the grid card and the
/// detail panel so the two cannot describe the same request differently.
pub fn request_banner(request: Option<&str>) -> (&'static str, String) {
    match request {
        Some("urgent") => ("request-urgent", "🆘 URGENT — needs help now".to_string()),
        Some("call") => ("request-call", "📞 CALL — needs help".to_string()),
        _ => ("", String::new()),
    }
}

/// One-line assignment display shared by cards and the volunteer view.
pub fn assignment_line(exercise: &Option<String>, target_reps: Option<i64>) -> String {
    match (exercise, target_reps) {
        (Some(ex), Some(t)) => format!("{ex} · {t} reps"),
        (Some(ex), None) => ex.clone(),
        _ => "—".to_string(),
    }
}

/// Plain card fragment (no OOB marker) for full-grid `snapshot` innerHTML
/// swaps and for `hx-target` form responses.
pub fn render_card(d: &CardData) -> String {
    render_card_with_status(d, None)
}

/// OOB card fragment for SSE `card` events, swapped `hx-swap="none"`
/// so only the out-of-band patch applies and the grid is never cleared.
pub fn render_card_oob(d: &CardData) -> String {
    render_card_oob_with_status(d, None)
}

/// Render a card fragment; `cmd_status` feeds the inline command-feedback
/// line (e.g. "command sent", "queued for next connect").
pub fn render_card_with_status(d: &CardData, cmd_status: Option<&str>) -> String {
    render_inner(d, cmd_status, false)
}

/// OOB variant of [`render_card_with_status`] for SSE `card` events.
pub fn render_card_oob_with_status(d: &CardData, cmd_status: Option<&str>) -> String {
    render_inner(d, cmd_status, true)
}

fn render_inner(d: &CardData, cmd_status: Option<&str>, oob: bool) -> String {
    // The badge tracks zone knowledge, not signal: the band only sends `zone`
    // after receiving `set_zone`, so crying "signal weak" for a missing zone
    // sticks the badge on participants whose HR is streaming fine — and no
    // amount of re-seating clears it. Only a missing HR reading is weak
    // signal; HR without a zone is reported as such (the band does the same:
    // value shown, zone slot `--`).
    let (zone_class, zone_icon, zone_label) = match d.zone.as_deref() {
        Some("below") => ("zone-below", "▼", "below zone".to_string()),
        Some("in") => ("zone-in", "●", "in zone".to_string()),
        Some("above") => ("zone-above", "▲", "above zone".to_string()),
        _ if d.hr.is_some() => ("zone-weak", "○", "no zone".to_string()),
        _ if !d.has_motion_or_alg => ("zone-weak", "○", "off-body".to_string()),
        _ => ("zone-weak", "○", "signal weak".to_string()),
    };
    let hr = d.hr.map(|h| h.to_string()).unwrap_or_else(|| "—".to_string());
    let (attention_icon, attention_text) = if d.attention >= 0.5 {
        ("▲", format!("{:.2} needs help", d.attention))
    } else {
        ("·", format!("{:.2}", d.attention))
    };
    let (request_class, request_banner) = request_banner(d.request.as_deref());
    let mut parts = Vec::new();
    if let Some(r) = d.cum_reps.or(d.reps) {
        if let Some(t) = d.target_reps {
            parts.push(format!("{r}/{t} reps"));
        } else {
            parts.push(format!("{r} reps"));
        }
    }
    if let Some(t) = d.timed_s {
        parts.push(format!("time {}", mmss(t)));
    }

    // Activity: 0-1 motion volume. Below the idle threshold it is not just
    // quiet, it is the thing the attention badge is reacting to, so it turns
    // amber.
    let show_activity = d.intensity.is_some();
    let activity_value = d.intensity.unwrap_or(0.0).clamp(0.0, 1.0);
    let activity_class = if activity_value < 0.05 { "metric-idle" } else { "" };
    let activity_pct = (activity_value * 100.0).round() as u32;
    let activity_text = format!("{activity_value:.2}");

    // Quality: the same aggregate the badge scores, from crate::quality.
    let show_quality = d.quality.is_some();
    let (quality_class, quality_pct, quality_text, quality_title) = match d.quality {
        Some(q) => {
            let avg = q.average();
            let class = if avg >= quality_good_cutoff() {
                "metric-good"
            } else {
                "metric-check"
            };
            let word = if avg >= quality_good_cutoff() {
                "✓ good"
            } else {
                "! check form"
            };
            let title = q
                .parts()
                .iter()
                .map(|(name, v)| format!("{name} {v:.2}"))
                .collect::<Vec<_>>()
                .join(" · ");
            (
                class,
                (avg * 100.0).round() as u32,
                format!("{word} {avg:.2}"),
                title,
            )
        }
        None => ("", 0, String::new(), String::new()),
    };
    if let Some(rpe) = d.rpe {
        parts.push(format!("RPE {rpe}"));
    }
    let detail = if parts.is_empty() {
        "—".to_string()
    } else {
        parts.join(" · ")
    };
    let assign = assignment_line(&d.exercise, d.target_reps);
    let zone_range = match (d.zone_low, d.zone_high) {
        (Some(lo), Some(hi)) => format!("{lo}–{hi} bpm"),
        _ => String::new(),
    };
    let (battery_class, battery) = match d.battery {
        Some(b) if b <= 20 => ("battery-low", "⚠ low battery".to_string()),
        Some(b) => ("", format!("🔋 {b}%", )),
        None => ("", String::new()),
    };
    let (stale_class, stale_note) = if d.stale_secs >= 15 {
        ("stale", format!("stale · {}s ago", d.stale_secs))
    } else {
        ("", String::new())
    };
    CardTemplate {
        pid: d.pid,
        code: d.code.clone(),
        attention_value: format!("{:.2}", d.attention),
        attention_icon,
        attention_text,
        hr,
        zone_class,
        zone_icon,
        zone_label,
        zone_key: d.zone.clone().unwrap_or_default(),
        is_resting: d.resting == Some(true),
        is_stale: d.stale_secs >= crate::scorer::STALE_AFTER_SECS,
        request_kind: d.request.clone().unwrap_or_default(),
        request_class,
        request_banner,
        has_request: d.request.is_some(),
        detail,
        show_activity,
        activity_class,
        activity_pct,
        activity_text,
        show_quality,
        quality_class,
        quality_pct,
        quality_text,
        quality_title,
        assign,
        zone_range,
        zone_low_val: d.zone_low.map(|v| v.to_string()).unwrap_or_default(),
        zone_high_val: d.zone_high.map(|v| v.to_string()).unwrap_or_default(),
        exercise_val: d.exercise.clone().unwrap_or_default(),
        category_val: d.category.clone().unwrap_or_default(),
        tracking_val: d.tracking.clone().unwrap_or_default(),
        target_reps_val: d.target_reps.map(|v| v.to_string()).unwrap_or_default(),
        target_note_val: d.target_note.clone().unwrap_or_default(),
        battery_class,
        battery,
        stale_class,
        stale_note,
        cmd_status: cmd_status.unwrap_or_default().to_string(),
        oob,
    }
    .render()
    .unwrap_or_else(|_| format!("<div id=\"card-{}\">{}</div>", d.pid, d.code))
}

/// Full-grid snapshot: concatenated card fragments (SSE `snapshot` event).
pub async fn snapshot_html(pool: &sqlx::PgPool, live: &crate::live::LiveState) -> String {
    let mut entries = live.snapshot();
    entries.sort_by_key(|e| e.participant_id);
    let mut out = String::new();
    for e in &entries {
        out.push_str(&render_card(&card_data(pool, e).await));
    }
    out
}

/// One entry of the volunteer "who needs help now" ranking (Product §5.4).
pub struct RankedEntry {
    pub pid: i64,
    pub code: String,
    pub attention: f32,
    pub reasons: Vec<String>,
    pub assignment: String,
    pub last_seen_secs_ago: u64,
}

/// Live participants sorted by attention score, highest need first.
/// Battery-low is a flag reason, never ranked (ARCHITECTURE §4).
pub async fn ranked_list(pool: &sqlx::PgPool, live: &crate::live::LiveState) -> Vec<RankedEntry> {
    let now = std::time::Instant::now();
    let mut entries = live.snapshot();
    entries.sort_by(|a, b| {
        b.attention
            .partial_cmp(&a.attention)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut out = Vec::with_capacity(entries.len());
    for e in &entries {
        let stale_secs = now.duration_since(e.last_frame_at).as_secs();
        let d = card_data(pool, e).await;
        let mut input = crate::scorer::from_activity(&e.activity, stale_secs);
        // The latched request outlives its single activity object.
        input.request = e.request.as_deref().or(input.request);
        input.resting = e.resting.or(input.resting);
        // Derive zone from session_zones when the band omitted `zone` (C13).
        input.zone = crate::scorer::effective_zone(
            &e.activity,
            d.zone_low.zip(d.zone_high).or(e.zone_bounds),
        );
        let mut reasons: Vec<String> = crate::scorer::reasons(&input)
            .iter()
            .map(|s| s.to_string())
            .collect();
        if e.battery.is_some_and(|b| b <= 20) {
            reasons.push("low battery".to_string());
        }
        out.push(RankedEntry {
            pid: e.participant_id,
            code: e.code.clone(),
            attention: e.attention,
            reasons,
            assignment: assignment_line(&d.exercise, d.target_reps),
            last_seen_secs_ago: stale_secs,
        });
    }
    out
}

#[derive(Template)]
#[template(path = "_header.html")]
struct HeaderTemplate {
    is_instructor: bool,
}

/// Minimal page shell (Dashboard Design pages get the full base.html later).
/// Styling head is the shared templates/_tw.html partial and the nav bar
/// the shared templates/_header.html partial (single source of truth with
/// the Askama pages).
pub fn page_shell(title: &str, body: &str) -> String {
    const CSS_MARKER: &str = "{{ crate::assets::css_hash() }}";
    const TW_HEAD: &str = include_str!("../templates/_tw.html");
    debug_assert!(
        TW_HEAD.contains(CSS_MARKER),
        "page_shell css marker out of sync with templates/_tw.html"
    );
    let tw_head = TW_HEAD.replace(CSS_MARKER, crate::assets::css_hash());
    let app_header = HeaderTemplate {
        is_instructor: true,
    }
    .render()
    .unwrap_or_default();
    format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"/>\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"/>\
         {tw_head}\
         <title>{title}</title></head>\
         <body>{app_header}<main class=\"max-w-3xl mx-auto p-4\">{body}</main></body></html>"
    )
}

/// Ranked volunteer list fragment + page (read-only: links only, no forms).
pub fn render_vol_list(entries: &[RankedEntry]) -> String {
    let mut items = String::new();
    for (rank, e) in entries.iter().enumerate() {
        let pct = (e.attention * 100.0).round() as u8;
        let reasons = if e.reasons.is_empty() {
            "doing fine".to_string()
        } else {
            e.reasons.join(" · ")
        };
        items.push_str(&format!(
            "<li id=\"vol-{pid}\"><a href=\"/volunteer/{pid}\">\
             <span class=\"rank\">#{rank}</span> \
             <span class=\"code\">{code}</span> \
             <span class=\"reason\">{reasons}</span> \
             <span class=\"assign\">{assign}</span> \
             <span class=\"attention-bar\" role=\"progressbar\" aria-valuenow=\"{pct}\" aria-valuemin=\"0\" aria-valuemax=\"100\" aria-label=\"Attention {pct} percent\" style=\"width:{pct}%\"></span>\
             </a></li>",
            pid = e.pid,
            rank = rank + 1,
            code = html_escape(&e.code),
            reasons = html_escape(&reasons),
            assign = html_escape(&e.assignment),
            pct = pct,
        ));
    }
    if items.is_empty() {
        items.push_str("<li class=\"empty\">No live participants right now.</li>");
    }
    format!("<ol id=\"vol-list\">{items}</ol>")
}

/// Volunteer tap-through detail (Product §5.4): code, assignment, reason.
pub fn render_vol_detail(e: &RankedEntry) -> String {
    let reasons = if e.reasons.is_empty() {
        "doing fine".to_string()
    } else {
        e.reasons.join(" · ")
    };
    let body = format!(
        "<h1>{code}</h1><dl>\
         <dt>Assigned</dt><dd>{assign}</dd>\
         <dt>Why flagged</dt><dd>{reasons}</dd>\
         <dt>Attention</dt><dd>{att:.2}</dd>\
         <dt>Last seen</dt><dd>{ago}s ago</dd>\
         </dl>",
        code = html_escape(&e.code),
        assign = html_escape(&e.assignment),
        reasons = html_escape(&reasons),
        att = e.attention,
        ago = e.last_seen_secs_ago,
    );
    page_shell(&e.code, &body)
}

pub(crate) fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mmss_formats_hold_time() {
        assert_eq!(super::mmss(0.0), "0:00");
        assert_eq!(super::mmss(4.6), "0:05");
        assert_eq!(super::mmss(65.0), "1:05");
        assert_eq!(super::mmss(-3.0), "0:00");
    }

    #[test]
    fn card_shows_hold_time_when_present() {
        let mut d = card_with(Some(110), Some("in"));
        d.timed_s = Some(42.0);
        assert!(super::render_card(&d).contains("time 0:42"));
        d.timed_s = None;
        assert!(!super::render_card(&d).contains("time 0:"));
    }

    #[test]
    fn page_shell_links_compiled_css() {
        let html = page_shell("t", "<p>hi</p>");
        assert!(!html.contains("{{"), "unrendered template marker in page_shell");
        assert!(
            html.contains("/static/app.css"),
            "page_shell links the compiled bundle"
        );
    }

    fn card_with(hr: Option<i64>, zone: Option<&str>) -> CardData {
        CardData {
            pid: 7,
            code: "P-0007".to_string(),
            attention: 0.0,
            hr,
            zone: zone.map(str::to_string),
            reps: None,
            cum_reps: None,
            intensity: None,
            has_motion_or_alg: true,
            quality: None,
            battery: None,
            rpe: None,
            request: None,
            resting: None,
            stale_secs: 0,
            exercise: None,
            category: None,
            tracking: None,
            target_reps: None,
            target_note: None,
            timed_s: None,
            zone_low: None,
            zone_high: None,
        }
    }

    #[test]
    fn half_rom_does_not_render_as_good_quality() {
        // The arithmetic mean of (0.9, 0.0, 0.9) is exactly the 0.60 cutoff, so
        // the old code rendered "✓ good" for half range of motion while the
        // attention scorer flagged the same window.
        let mut card = card_with(Some(120), Some("in"));
        card.quality = Some(crate::quality::Quality {
            consistency: 0.9,
            rom: 0.0,
            smoothness: 0.9,
        });
        let html = render_card(&card);
        assert!(html.contains("check form"), "half ROM is a check:\n{html}");
        assert!(!html.contains("✓ good"), "not good:\n{html}");
        assert!(html.contains("width: 0%"), "the meter is empty:\n{html}");
    }

    #[test]
    fn glitch_free_reps_render_as_good_quality() {
        let mut card = card_with(Some(120), Some("in"));
        card.quality = Some(crate::quality::Quality {
            consistency: 0.97,
            rom: 1.0,
            smoothness: 1.0,
        });
        let html = render_card(&card);
        assert!(html.contains("✓ good"), "stays good:\n{html}");
        assert!(html.contains("consistency 0.97"), "subscores in the tooltip:\n{html}");
    }

    #[test]
    fn zone_badge_names_each_zone() {
        for (zone, label) in [("below", "below zone"), ("in", "in zone"), ("above", "above zone")] {
            let html = render_card(&card_with(Some(120), Some(zone)));
            assert!(html.contains(label), "{zone} renders '{label}':\n{html}");
            assert!(!html.contains("signal weak"), "{zone} is not weak signal");
        }
    }

    #[test]
    fn missing_hr_is_weak_signal_when_worn_and_off_body_when_absent() {
        // Worn band (motion/alg present) with no HR: weak PPG signal.
        let html = render_card(&card_with(None, None));
        assert!(html.contains("signal weak"), "no HR while worn cries weak signal:\n{html}");
        // No HR, no intensity, no alg: off-body.
        let mut off = card_with(None, None);
        off.has_motion_or_alg = false;
        let html_off = render_card(&off);
        assert!(html_off.contains("off-body"), "absent HR+motion+alg renders off-body:\n{html_off}");
        assert!(!html_off.contains("signal weak"), "off-body does not say signal weak:\n{html_off}");
    }

    #[test]
    fn cumulative_reps_render_with_and_without_target() {
        let mut c = card_with(Some(120), Some("in"));
        c.cum_reps = Some(12);
        c.target_reps = Some(15);
        assert!(render_card(&c).contains("12/15 reps"));
        c.target_reps = None;
        assert!(render_card(&c).contains("12 reps"));
    }

    #[test]
    fn hr_without_zone_is_not_weak_signal() {
        // The band only sends `zone` after receiving `set_zone`; HR streaming
        // without a zone must not wear the weak-signal badge, or re-seating
        // the sensor can never clear it.
        let html = render_card(&card_with(Some(120), None));
        assert!(!html.contains("signal weak"), "HR present is not weak:\n{html}");
        assert!(html.contains("no zone"), "missing zone is named:\n{html}");
        assert!(html.contains("120 <span>bpm</span>"), "HR value still shown:\n{html}");
    }
}
