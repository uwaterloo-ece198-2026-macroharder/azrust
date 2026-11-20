use serde::Serialize;

use crate::error::AppError;

/// Per-participant session aggregates (API spec §6: summary/export).
/// Computed in Rust over `records.data` JSONB — no inner-field SQL filters.
#[derive(Clone, Debug, Serialize)]
pub struct RpeInfo {
    pub count: usize,
    pub max: Option<i64>,
    pub last: Option<i64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Assigned {
    pub exercise: String,
    pub target_reps: Option<i64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ParticipantSummary {
    pub participant_id: i64,
    pub code: String,
    pub frames: usize,
    pub avg_hr: Option<f64>,
    pub time_in_zone_s: ZoneTime,
    pub total_reps: i64,
    /// Hold/carry seconds over the session (band `activity.timed_s`).
    pub total_timed_s: f64,
    pub avg_quality: QualityAvg,
    pub rpe: RpeInfo,
    pub battery_low: bool,
    pub calls: usize,
    pub urgents: usize,
    pub resting_windows: usize,
    pub assigned: Option<Assigned>,
    pub done_vs_assigned: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ZoneTime {
    pub below: i64,
    pub above: i64,
    #[serde(rename = "in")]
    pub in_zone: i64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct QualityAvg {
    pub consistency: Option<f64>,
    pub rom: Option<f64>,
    pub smoothness: Option<f64>,
    /// The session's headline quality: the same geometric aggregate the card
    /// shows, over the session means. `None` unless all three are known.
    pub overall: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BlockSpan {
    pub block: String,
    pub started_at: String,
    pub started_at_ms: i64,
    pub duration_s: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct SessionSummary {
    pub session_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub blocks: Vec<BlockSpan>,
    pub participants: Vec<ParticipantSummary>,
}

/// Convert raw `(block, started_at)` transitions into contiguous duration spans
/// bounded by `end_at`. Pure function so review UI and JSON export agree.
pub fn compute_block_spans(
    raw: &[(String, chrono::DateTime<chrono::Utc>)],
    end_at: chrono::DateTime<chrono::Utc>,
) -> Vec<BlockSpan> {
    let mut out = Vec::with_capacity(raw.len());
    for (idx, (block, start)) in raw.iter().enumerate() {
        let next = raw.get(idx + 1).map(|(_, t)| *t).unwrap_or(end_at);
        let duration_s = (next - *start).num_seconds().max(0);
        out.push(BlockSpan {
            block: block.clone(),
            started_at: start.to_rfc3339(),
            started_at_ms: start.timestamp_millis(),
            duration_s,
        });
    }
    out
}

struct Rec {
    typ: String,
    dur_ms: i32,
    data: serde_json::Value,
}

fn mean(xs: &[f64]) -> Option<f64> {
    (!xs.is_empty()).then(|| xs.iter().sum::<f64>() / xs.len() as f64)
}

pub async fn session_summary(pool: &sqlx::PgPool, sid: i64) -> Result<SessionSummary, AppError> {
    let meta: Option<(
        chrono::DateTime<chrono::Utc>,
        Option<chrono::DateTime<chrono::Utc>>,
        Option<String>,
        Option<String>,
    )> = sqlx::query_as(
        "SELECT started_at, ended_at, block, notes FROM sessions WHERE id = $1",
    )
    .bind(sid)
    .fetch_optional(pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let Some((started_at, ended_at, block, notes)) = meta else {
        return Err(AppError::NotFound("unknown session".to_string()));
    };
    let raw_blocks: Vec<(String, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT block, started_at FROM session_blocks
         WHERE session_id = $1 ORDER BY started_at ASC, id ASC",
    )
    .bind(sid)
    .fetch_all(pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let blocks = compute_block_spans(&raw_blocks, ended_at.unwrap_or_else(chrono::Utc::now));
    // Anyone with records or an assignment in this session.
    let people: Vec<(i64, String)> = sqlx::query_as(
        "SELECT p.id, p.code FROM participants p WHERE EXISTS
           (SELECT 1 FROM records r WHERE r.session_id = $1 AND r.participant_id = p.id)
            OR EXISTS
           (SELECT 1 FROM assignments a WHERE a.session_id = $1 AND a.participant_id = p.id)
         ORDER BY p.id",
    )
    .bind(sid)
    .fetch_all(pool)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let mut participants = Vec::with_capacity(people.len());
    for (pid, code) in people {
        let rows: Vec<(String, i32, serde_json::Value)> = sqlx::query_as(
            "SELECT type, dur_ms, data FROM records
             WHERE session_id = $1 AND participant_id = $2 ORDER BY ts ASC",
        )
        .bind(sid)
        .bind(pid)
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
        let recs: Vec<Rec> = rows
            .into_iter()
            .map(|(typ, dur_ms, data)| Rec { typ, dur_ms, data })
            .collect();
        let assigned: Option<Assigned> = sqlx::query_as(
            "SELECT exercise, target_reps FROM assignments
             WHERE session_id = $1 AND participant_id = $2
             ORDER BY assigned_at DESC LIMIT 1",
        )
        .bind(sid)
        .bind(pid)
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .map(|(exercise, target_reps): (String, Option<i32>)| Assigned {
            exercise,
            target_reps: target_reps.map(i64::from),
        });
        let zone_bounds: Option<(i64, i64)> = sqlx::query_as::<_, (i32, i32)>(
            "SELECT low_bpm, high_bpm FROM session_zones
             WHERE session_id = $1 AND participant_id = $2",
        )
        .bind(sid)
        .bind(pid)
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .map(|(lo, hi)| (i64::from(lo), i64::from(hi)));
        participants.push(summarize(pid, &code, &recs, assigned, zone_bounds));
    }
    Ok(SessionSummary {
        session_id: sid,
        block,
        notes: notes.and_then(|n| {
            let t = n.trim().to_string();
            (!t.is_empty()).then_some(t)
        }),
        started_at: Some(started_at.to_rfc3339()),
        ended_at: ended_at.map(|e| e.to_rfc3339()),
        blocks,
        participants,
    })
}

fn summarize(
    pid: i64,
    code: &str,
    recs: &[Rec],
    assigned: Option<Assigned>,
    zone_bounds: Option<(i64, i64)>,
) -> ParticipantSummary {
    let mut hrs = Vec::new();
    let mut zone = ZoneTime::default();
    let mut total_reps = 0i64;
    let mut total_timed_s = 0f64;
    let mut cons = Vec::new();
    let mut rom = Vec::new();
    let mut smooth = Vec::new();
    let mut rpe_count = 0usize;
    let mut rpe_max: Option<i64> = None;
    let mut rpe_last: Option<i64> = None;
    // v3 delta: repeated identical `rpe` across consecutive windows is one
    // log (band repeats the press). `None` breaks the chain, so press 7,
    // omit, press 7 counts twice while 7,7 counts once.
    let mut prev_rpe: Option<i64> = None;
    let mut battery_low = false;
    let mut calls = 0usize;
    let mut urgents = 0usize;
    let mut resting_windows = 0usize;
    let mut frames = 0usize;
    for r in recs {
        if r.typ != "activity" {
            continue;
        }
        frames += 1;
        let d = &r.data;
        let secs = i64::from(r.dur_ms) / 1000;
        match crate::scorer::effective_zone_value(d, zone_bounds) {
            Some("below") => zone.below += secs,
            Some("above") => zone.above += secs,
            Some("in") => zone.in_zone += secs,
            _ => {}
        }
        if let Some(hr) = d.get("hr").and_then(|h| h.as_i64()) {
            hrs.push(hr as f64);
        }
        if let Some(r) = d.get("reps").and_then(|v| v.as_i64()) {
            total_reps += r;
        }
        if let Some(t) = d.get("timed_s").and_then(|v| v.as_f64()) {
            total_timed_s += t;
        }
        if let Some(q) = d.get("quality").and_then(crate::quality::Quality::from_json) {
            cons.push(q.consistency);
            rom.push(q.rom);
            smooth.push(q.smoothness);
        }
        match d.get("rpe").and_then(|v| v.as_i64()) {
            Some(rpe) if Some(rpe) == prev_rpe => {}
            Some(rpe) => {
                rpe_count += 1;
                rpe_max = Some(rpe_max.map_or(rpe, |m: i64| m.max(rpe)));
                rpe_last = Some(rpe);
                prev_rpe = Some(rpe);
            }
            None => prev_rpe = None,
        }
        if d.get("battery").and_then(|b| b.as_i64()).is_some_and(|b| b <= 20) {
            battery_low = true;
        }
        match d.get("request").and_then(|v| v.as_str()) {
            Some("call") => calls += 1,
            Some("urgent") => urgents += 1,
            _ => {}
        }
        if d.get("resting").and_then(|v| v.as_bool()) == Some(true) {
            resting_windows += 1;
        }
    }
    let done_vs_assigned = assigned.as_ref().and_then(|a| {
        a.target_reps
            .map(|t| format!("{total_reps}/{t} reps"))
    });
    ParticipantSummary {
        participant_id: pid,
        code: code.to_string(),
        frames,
        avg_hr: mean(&hrs),
        time_in_zone_s: zone,
        total_reps,
        total_timed_s,
        avg_quality: QualityAvg {
            consistency: mean(&cons),
            rom: mean(&rom),
            smoothness: mean(&smooth),
            overall: match (mean(&cons), mean(&rom), mean(&smooth)) {
                (Some(c), Some(r), Some(s)) => Some(crate::quality::geometric_mean(&[c, r, s])),
                _ => None,
            },
        },
        rpe: RpeInfo {
            count: rpe_count,
            max: rpe_max,
            last: rpe_last,
        },
        battery_low,
        calls,
        urgents,
        resting_windows,
        assigned,
        done_vs_assigned,
    }
}

/// Advisory highlights: plain-language, never a decision (Backend §5.4).
pub fn advisories(sum: &SessionSummary) -> Vec<String> {
    let mut out = Vec::new();
    for p in &sum.participants {
        if p.urgents > 0 {
            out.push(format!(
                "{} sent {} urgent help request{}",
                p.code,
                p.urgents,
                if p.urgents == 1 { "" } else { "s" }
            ));
        }
        if p.calls > 0 {
            out.push(format!(
                "{} called for help ({}x)",
                p.code, p.calls
            ));
        }
        let total = p.time_in_zone_s.below + p.time_in_zone_s.in_zone + p.time_in_zone_s.above;
        if total > 0 {
            let pct = p.time_in_zone_s.below * 100 / total;
            if pct >= 50 {
                out.push(format!(
                    "{} spent {pct}% of active time below zone",
                    p.code
                ));
            }
        }
        if p.time_in_zone_s.above > 0 {
            out.push(format!(
                "{} went above zone for {}s",
                p.code, p.time_in_zone_s.above
            ));
        }
        if let (Some(t), d) = (
            p.assigned.as_ref().and_then(|a| a.target_reps),
            p.done_vs_assigned.clone().unwrap_or_default(),
        ) {
            if p.total_reps < t {
                out.push(format!("{} did {d} assigned reps", p.code));
            }
        }
        let qdrop = p
            .avg_quality
            .overall
            .is_some_and(|q| q < crate::scorer::QUALITY_CHECK_BELOW);
        if qdrop && p.frames >= 2 {
            out.push(format!(
                "{} movement quality needs a check",
                p.code
            ));
        }
    }
    out
}

#[cfg(test)]
mod logic_tests {
    use super::*;

    fn activity(zone: &str, reps: i64, q: f64, rpe: Option<i64>) -> Rec {
        let mut d = serde_json::json!({"hr": 120, "zone": zone, "reps": reps, "intensity": 0.4,
            "quality": {"consistency": q, "rom": q, "smoothness": q}});
        if let Some(r) = rpe {
            d["rpe"] = r.into();
        }
        Rec {
            typ: "activity".to_string(),
            dur_ms: 5000,
            data: d,
        }
    }

    #[test]
    fn summary_sums_timed_seconds() {
        let mut a = activity("in", 0, 0.9, None);
        a.data["timed_s"] = 4.5.into();
        let mut b = activity("in", 0, 0.9, None);
        b.data["timed_s"] = 3.0.into();
        let c = activity("in", 2, 0.9, None); // a rep window carries none
        let s = summarize(7, "P-1", &[a, b, c], None, None);
        assert!((s.total_timed_s - 7.5).abs() < 1e-9, "got {}", s.total_timed_s);
        assert_eq!(s.total_reps, 2);
    }

    #[test]
    fn summary_folds_zones_reps_and_rpe() {
        let recs = vec![
            activity("below", 1, 0.9, None),
            activity("above", 2, 0.3, Some(7)),
        ];
        let s = summarize(
            7,
            "P-1",
            &recs,
            Some(Assigned {
                exercise: "x".into(),
                target_reps: Some(10),
            }),
            None,
        );
        assert_eq!(s.time_in_zone_s.below, 5);
        assert_eq!(s.time_in_zone_s.above, 5);
        assert_eq!(s.total_reps, 3);
        assert_eq!(s.rpe.max, Some(7));
        assert_eq!(s.done_vs_assigned.as_deref(), Some("3/10 reps"));
    }

    #[test]
    fn repeated_rpe_in_consecutive_windows_counts_once() {
        let recs = vec![
            activity("in", 1, 0.9, Some(7)),
            activity("in", 1, 0.9, Some(7)),
            activity("in", 1, 0.9, Some(8)),
            activity("in", 1, 0.9, Some(8)),
            activity("in", 1, 0.9, None),
            activity("in", 1, 0.9, Some(7)),
        ];
        let s = summarize(7, "P-1", &recs, None, None);
        assert_eq!(s.rpe.count, 3);
        assert_eq!(s.rpe.max, Some(8));
        assert_eq!(s.rpe.last, Some(7));
    }

    #[test]
    fn summary_derives_zone_from_bounds_when_omitted() {
        let rec = |hr: i64| Rec {
            typ: "activity".to_string(),
            dur_ms: 5000,
            data: serde_json::json!({"hr": hr, "reps": 1}),
        };
        let recs = vec![rec(55), rec(95), rec(135)];
        let s = summarize(7, "P-1", &recs, None, Some((60, 120)));
        assert_eq!(s.time_in_zone_s.below, 5);
        assert_eq!(s.time_in_zone_s.in_zone, 5);
        assert_eq!(s.time_in_zone_s.above, 5);
    }

    #[test]
    fn advisories_show_both_urgent_and_call_and_align_quality_threshold() {
        let mut r1 = activity("in", 1, 0.9, None);
        r1.data["request"] = "urgent".into();
        let mut r2 = activity("in", 1, 0.9, None);
        r2.data["request"] = "call".into();
        // consistency 0.55, rom 0.9, smoothness 0.9 => geometric mean ~0.76 >= 0.6
        r1.data["quality"] =
            serde_json::json!({"consistency": 0.55, "rom": 0.9, "smoothness": 0.9});
        r2.data["quality"] =
            serde_json::json!({"consistency": 0.55, "rom": 0.9, "smoothness": 0.9});
        let p = summarize(7, "P-7", &[r1, r2], None, None);
        let adv = advisories(&SessionSummary {
            session_id: 1,
            block: None,
            notes: None,
            started_at: None,
            ended_at: None,
            blocks: Vec::new(),
            participants: vec![p],
        });
        assert!(adv.iter().any(|h| h.contains("urgent")), "urgent shown: {adv:?}");
        assert!(
            adv.iter().any(|h| h.contains("called for help")),
            "call shown too: {adv:?}"
        );
        assert!(
            !adv.iter().any(|h| h.contains("movement quality")),
            "overall >= 0.6 must not trigger advisory: {adv:?}"
        );
    }

    #[test]
    fn compute_block_spans_calculates_contiguous_phase_durations() {
        let t0 = chrono::DateTime::from_timestamp(1_790_000_000, 0).unwrap();
        let t1 = t0 + chrono::Duration::seconds(300);
        let t2 = t1 + chrono::Duration::seconds(900);
        let end = t2 + chrono::Duration::seconds(420);
        let spans = compute_block_spans(
            &[
                ("warmup".to_string(), t0),
                ("cardio".to_string(), t1),
                ("cooldown".to_string(), t2),
            ],
            end,
        );
        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].block, "warmup");
        assert_eq!(spans[0].duration_s, 300);
        assert_eq!(spans[1].block, "cardio");
        assert_eq!(spans[1].duration_s, 900);
        assert_eq!(spans[2].block, "cooldown");
        assert_eq!(spans[2].duration_s, 420);
    }
}
