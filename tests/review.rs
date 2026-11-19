// Review JSON API tests: records, latest, summary, advisory, export.
// Requires TEST_DATABASE_URL (default postgres://anson@127.0.0.1:5432/azrust_test).
use ece198_macroharder_azrust::auth::{password, turnstile::Verifier};
use ece198_macroharder_azrust::routes::router;
use ece198_macroharder_azrust::state::AppState;
use ece198_macroharder_azrust::db;
use sha2::{Digest, Sha256};
use sqlx::Row;

static MIGRATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://anson@127.0.0.1:5432/azrust_test".to_string());
    let pool = db::pool_with_max(&url, 2).await.expect("connect test db");
    MIGRATED
        .get_or_init(|| async {
            db::migrate(&pool).await.expect("migrate test db");
        })
        .await;
    pool
}

async fn staff(pool: &sqlx::PgPool, username: &str, role: &str) {
    let hash = password::hash("secret-pw").unwrap();
    sqlx::query(
        "INSERT INTO users (username, password_hash, role) VALUES ($1,$2,$3)
         ON CONFLICT (username) DO UPDATE SET password_hash=$2, role=$3",
    )
    .bind(username).bind(&hash).bind(role).execute(pool).await.unwrap();
}

async fn coach_cookie(addr: &str, user: &str) -> String {
    let res = client()
        .post(format!("http://{addr}/login"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(format!("username={user}&password=secret-pw&turnstile_token=x"))
        .send().await.unwrap();
    assert_eq!(res.status(), 303);
    res.headers().get("set-cookie").unwrap().to_str().unwrap()
        .split(';').next().unwrap().trim().to_string()
}

/// Fresh participant + linked device. Returns (device token, pid, code).
async fn linked(pool: &sqlx::PgPool, tag: &str) -> (String, i64, String) {
    let hw = format!("TEST-REV-{tag}");
    let token = format!("revtok-{tag}");
    let code = format!("R-{tag}");
    let hash: String = Sha256::digest(token.as_bytes())
        .iter().map(|b| format!("{b:02x}")).collect();
    sqlx::query(
        "INSERT INTO devices (hw_id, token_hash) VALUES ($1,$2)
         ON CONFLICT (hw_id) DO UPDATE SET token_hash=$2",
    )
    .bind(&hw).bind(&hash).execute(pool).await.unwrap();
    let dev: i64 = sqlx::query("SELECT id FROM devices WHERE hw_id=$1")
        .bind(&hw).fetch_one(pool).await
        .map(|r| r.get::<i64, _>("id")).unwrap();
    sqlx::query("DELETE FROM records WHERE device_id=$1").bind(dev).execute(pool).await.unwrap();
    let pid: i64 = sqlx::query(
        "INSERT INTO participants (code) VALUES ($1)
         ON CONFLICT (code) DO UPDATE SET code=$1 RETURNING id",
    )
    .bind(&code).fetch_one(pool).await
    .map(|r| r.get::<i64, _>("id")).unwrap();
    sqlx::query("DELETE FROM device_links WHERE device_id=$1 OR participant_id=$2")
        .bind(dev).bind(pid).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO device_links (device_id, participant_id) VALUES ($1,$2)")
        .bind(dev).bind(pid).execute(pool).await.unwrap();
    (token, pid, code)
}

async fn app() -> (String, sqlx::PgPool) {
    let pool = pool().await;
    let mut st = AppState::new(pool.clone());
    st.turnstile = Verifier::disabled();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(axum::serve(listener, router(st)).into_future());
    (addr, pool)
}

fn frame(ts: i64, seq: i64, zone: &str, reps: i64, quality: f64, rpe: Option<i64>, battery: Option<i64>) -> serde_json::Value {
    let mut activity = serde_json::json!({"hr": 120, "zone": zone, "reps": reps, "intensity": 0.4,
        "quality": {"consistency": quality, "rom": quality, "smoothness": quality}});
    if let Some(r) = rpe {
        activity["rpe"] = r.into();
    }
    let mut f = serde_json::json!({"seq": seq, "ts": ts + seq * 5000, "dur": 5000, "v": 2, "activity": activity});
    if let Some(b) = battery {
        f["battery"] = b.into();
    }
    f
}

async fn ingest(addr: &str, token: &str, frames: Vec<serde_json::Value>) {
    let body = serde_json::json!({"type": "frames", "boot_id": 7171, "frames": frames});
    let res = client().post(format!("http://{addr}/api/ingest")).bearer_auth(token)
        .json(&body).send().await.unwrap();
    assert_eq!(res.status(), 200);
}

/// Scenario: A below-zone coasting with missed reps; B above-zone with
/// dropping quality + RPE + low battery. Tag isolates parallel tests.
/// Returns (sid, pid_a, pid_b, ts0).
async fn scenario(addr: &str, pool: &sqlx::PgPool, tag: &str) -> (i64, i64, i64, i64) {
    let (ta, pa, _) = linked(pool, &format!("REVA-{tag}")).await;
    let (tb, pb, _) = linked(pool, &format!("REVB-{tag}")).await;
    let ts0 = chrono::Utc::now().timestamp_millis();
    // base 20s back so every frame (5s apart, ascending) is inside the
    // default session-window query and never in the future
    let base = ts0 - 20000;
    // A: 4x below, 1 rep each (assigned 10 later)
    ingest(addr, &ta, (0..4).map(|i| frame(base, i, "below", 1, 0.9, None, Some(80))).collect()).await;
    // B: 2x in (0.9) then 2x above (0.3), RPE 7 on last, battery 15
    ingest(addr, &tb, vec![
        frame(base, 0, "in", 2, 0.9, None, Some(80)),
        frame(base, 1, "in", 2, 0.9, None, Some(80)),
        frame(base, 2, "above", 2, 0.3, None, Some(15)),
        frame(base, 3, "above", 2, 0.3, Some(7), Some(15)),
    ]).await;
    let sid: i64 = sqlx::query_scalar::<_, Option<i64>>("SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1")
        .fetch_one(pool).await.unwrap().unwrap_or(1);
    staff(pool, "rev-coach-01", "instructor").await;
    let coach: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username='rev-coach-01'")
        .fetch_one(pool).await.unwrap();
    for (pid, ex, reps) in [(pa, "cardio", 10), (pb, "goblet_squat", 10)] {
        sqlx::query("INSERT INTO assignments (session_id, participant_id, exercise, target_reps, assigned_by) VALUES ($1,$2,$3,$4,$5)")
            .bind(sid).bind(pid).bind(ex).bind(reps).bind(coach).execute(pool).await.unwrap();
    }
    (sid, pa, pb, base)
}

#[tokio::test]
async fn records_lists_time_series_with_filters() {
    let (addr, pool) = app().await;
    staff(&pool, "rev-coach-02", "instructor").await;
    let (sid, pa, _, ts0) = scenario(&addr, &pool, "T1").await;
    let _ = sid;
    let cookie = coach_cookie(&addr, "rev-coach-02").await;
    let c = client();
    let res = c.get(format!("http://{addr}/api/participants/{pa}/records"))
        .header("cookie", cookie.clone()).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let v: serde_json::Value = res.json().await.unwrap();
    assert_eq!(v["records"].as_array().unwrap().len(), 4);
    assert_eq!(v["records"][0]["seq"], 0);
    assert_eq!(v["records"][0]["ts"], ts0);
    // type filter + limit returns the NEWEST `limit` rows in chronological order (C12)
    let res = c.get(format!("http://{addr}/api/participants/{pa}/records?type=activity&limit=2"))
        .header("cookie", cookie.clone()).send().await.unwrap();
    let v: serde_json::Value = res.json().await.unwrap();
    let recs = v["records"].as_array().unwrap();
    assert_eq!(recs.len(), 2);
    assert_eq!(recs[0]["seq"], 2, "newest-N keeps latest rows: {v}");
    assert_eq!(recs[1]["seq"], 3, "and returns them chronologically: {v}");
    // unknown participant -> 404
    let res = c.get(format!("http://{addr}/api/participants/999999/records"))
        .header("cookie", cookie).send().await.unwrap();
    assert_eq!(res.status(), 404);
}

#[tokio::test]
async fn latest_shows_state_assignment_and_zone() {
    let (addr, pool) = app().await;
    staff(&pool, "rev-coach-03", "instructor").await;
    let (_, _, pb, _) = scenario(&addr, &pool, "T2").await;
    // zone row via SQL (zone endpoints tested elsewhere)
    let sid: i64 = sqlx::query_scalar::<_, Option<i64>>("SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1")
        .fetch_one(&pool).await.unwrap().unwrap_or(1);
    sqlx::query("INSERT INTO session_zones (session_id, participant_id, low_bpm, high_bpm) VALUES ($1,$2,96,120) ON CONFLICT (session_id, participant_id) DO UPDATE SET low_bpm=96, high_bpm=120")
        .bind(sid).bind(pb).execute(&pool).await.unwrap();
    let cookie = coach_cookie(&addr, "rev-coach-03").await;
    let res = client().get(format!("http://{addr}/api/participants/{pb}/latest"))
        .header("cookie", cookie).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let v: serde_json::Value = res.json().await.unwrap();
    assert_eq!(v["code"], "R-REVB-T2");
    assert!(v["attention"].as_f64().unwrap() > 0.4, "above+low quality scores");
    assert_eq!(v["assignment"]["exercise"], "goblet_squat");
    assert_eq!(v["zone"]["low_bpm"], 96);
    assert_eq!(v["battery"], 15);
    assert_eq!(v["battery_low"], true);
}

#[tokio::test]
async fn latest_404_for_never_seen() {
    let (addr, pool) = app().await;
    staff(&pool, "rev-coach-04", "instructor").await;
    let pid: i64 = sqlx::query(
        "INSERT INTO participants (code) VALUES ('R-GHOST') ON CONFLICT (code) DO UPDATE SET code='R-GHOST' RETURNING id",
    ).fetch_one(&pool).await.map(|r| r.get::<i64, _>("id")).unwrap();
    let cookie = coach_cookie(&addr, "rev-coach-04").await;
    let res = client().get(format!("http://{addr}/api/participants/{pid}/latest"))
        .header("cookie", cookie).send().await.unwrap();
    assert_eq!(res.status(), 404);
}

#[tokio::test]
async fn summary_aggregates_assigned_vs_done() {
    let (addr, pool) = app().await;
    staff(&pool, "rev-coach-05", "instructor").await;
    let (sid, pa, pb, _) = scenario(&addr, &pool, "T3").await;
    let cookie = coach_cookie(&addr, "rev-coach-05").await;
    let res = client().get(format!("http://{addr}/api/sessions/{sid}/summary"))
        .header("cookie", cookie).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let v: serde_json::Value = res.json().await.unwrap();
    let ps = v["participants"].as_array().unwrap();
    // the global open session also holds other tests' rows; find our own
    assert!(ps.len() >= 2);
    let a = ps.iter().find(|p| p["participant_id"] == pa).unwrap();
    assert_eq!(a["time_in_zone_s"]["below"], 20); // 4 x 5s
    assert_eq!(a["total_reps"], 4);
    assert_eq!(a["done_vs_assigned"], "4/10 reps");
    let b = ps.iter().find(|p| p["participant_id"] == pb).unwrap();
    assert_eq!(b["time_in_zone_s"]["above"], 10);
    assert_eq!(b["rpe"]["max"], 7);
    assert_eq!(b["rpe"]["last"], 7);
    assert_eq!(b["rpe"]["count"], 1);
    assert_eq!(b["battery_low"], true);
}

#[tokio::test]
async fn advisory_highlights_plainly() {
    let (addr, pool) = app().await;
    staff(&pool, "rev-coach-06", "instructor").await;
    let (sid, _, pb, _) = scenario(&addr, &pool, "T4").await;
    let cookie = coach_cookie(&addr, "rev-coach-06").await;
    let res = client().get(format!("http://{addr}/api/sessions/{sid}/advisory"))
        .header("cookie", cookie).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let v: serde_json::Value = res.json().await.unwrap();
    let h = v["highlights"].as_array().unwrap().iter()
        .map(|x| x.as_str().unwrap().to_string()).collect::<Vec<_>>().join("\n");
    assert!(h.contains("R-REVA") && h.contains("below"), "coaster flagged:\n{h}");
    assert!(h.contains("R-REVB") && h.contains("above"), "over-zone flagged:\n{h}");
    assert!(h.contains("4/10"), "missed reps flagged:\n{h}");
    let _ = pb;
}

#[tokio::test]
async fn export_json_and_csv_mirror_summary() {
    let (addr, pool) = app().await;
    staff(&pool, "rev-coach-07", "instructor").await;
    let (sid, pa, pb, _) = scenario(&addr, &pool, "T5").await;
    let cookie = coach_cookie(&addr, "rev-coach-07").await;
    let c = client();
    let res = c.get(format!("http://{addr}/api/sessions/{sid}/export?format=json"))
        .header("cookie", cookie.clone()).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let v: serde_json::Value = res.json().await.unwrap();
    let ps = v["participants"].as_array().unwrap();
    assert!(ps.iter().any(|p| p["participant_id"] == pa));
    assert!(ps.iter().any(|p| p["participant_id"] == pb));
    let res = c.get(format!("http://{addr}/api/sessions/{sid}/export?format=csv"))
        .header("cookie", cookie).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert!(res.headers()["content-type"].to_str().unwrap().contains("text/csv"));
    let text = res.text().await.unwrap();
    let mut lines = text.lines();
    assert!(lines.next().unwrap().contains("participant_id"), "csv header");
    let rows: Vec<&str> = lines.collect();
    assert!(rows.len() >= 2);
    assert!(rows.iter().any(|r| r.contains("REVA-T5")));
    assert!(rows.iter().any(|r| r.contains("REVB-T5")));
}

#[tokio::test]
async fn review_routes_reject_volunteer_and_anonymous() {
    let (addr, pool) = app().await;
    staff(&pool, "rev-vol-08", "volunteer").await;
    let (sid, pa, _, _) = scenario(&addr, &pool, "T6").await;
    let c = client();
    let vol = coach_cookie(&addr, "rev-vol-08").await;
    for uri in [
        format!("/api/participants/{pa}/records"),
        format!("/api/participants/{pa}/latest"),
        format!("/api/sessions/{sid}/summary"),
        format!("/api/sessions/{sid}/advisory"),
        format!("/api/sessions/{sid}/export?format=json"),
    ] {
        let r = c.get(format!("http://{addr}{uri}")).header("cookie", vol.clone())
            .send().await.unwrap();
        assert_eq!(r.status(), 403, "{uri} volunteer");
        let r = c.get(format!("http://{addr}{uri}")).send().await.unwrap();
        assert_eq!(r.status(), 401, "{uri} anonymous");
    }
}
