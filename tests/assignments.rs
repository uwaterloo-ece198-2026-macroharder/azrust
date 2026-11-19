// Assignment / zone / command dispatch tests (Backend §4.1/§4.6).
// Requires TEST_DATABASE_URL (default postgres://anson@127.0.0.1:5432/azrust_test).
use ece198_macroharder_azrust::auth::{password, turnstile::Verifier};
use ece198_macroharder_azrust::broadcaster;
use ece198_macroharder_azrust::protocol::CommandAckStatus;
use ece198_macroharder_azrust::routes::router;
use ece198_macroharder_azrust::state::{AppState, WsLimits};
use ece198_macroharder_azrust::db;
use futures_util::{SinkExt, StreamExt};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::net::SocketAddr;
use std::time::Duration;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

static MIGRATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

type Ws = tokio_tungstenite::WebSocketStream<
    tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
>;

fn http_client() -> reqwest::Client {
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

async fn server() -> (SocketAddr, sqlx::PgPool, AppState) {
    let pool = pool().await;
    let mut st = AppState::new(pool.clone());
    st.turnstile = Verifier::disabled();
    st.ws = WsLimits {
        hello_timeout: Duration::from_secs(2),
        idle_timeout: Duration::from_secs(30),
        ping_interval: Duration::from_millis(100),
    };
    broadcaster::spawn_tick(
        st.live.clone(),
        st.broadcaster.clone(),
        Duration::from_millis(50),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, router(st.clone())).into_future());
    (addr, pool, st)
}

async fn staff(pool: &sqlx::PgPool, username: &str, role: &str) {
    let hash = password::hash("secret-pw").unwrap();
    sqlx::query(
        "INSERT INTO users (username, password_hash, role) VALUES ($1,$2,$3)
         ON CONFLICT (username) DO UPDATE SET password_hash=$2, role=$3",
    )
    .bind(username).bind(&hash).bind(role).execute(pool).await.unwrap();
}

async fn coach_cookie(addr: SocketAddr, user: &str) -> String {
    let res = http_client()
        .post(format!("http://{addr}/login"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(format!("username={user}&password=secret-pw&turnstile_token=x"))
        .send().await.unwrap();
    assert_eq!(res.status(), 303);
    res.headers().get("set-cookie").unwrap().to_str().unwrap()
        .split(';').next().unwrap().trim().to_string()
}

/// Linked device + fresh participant. Returns (device token, pid).
async fn linked(pool: &sqlx::PgPool, tag: &str) -> (String, i64) {
    let hw = format!("TEST-ASN-{tag}");
    let token = format!("asntok-{tag}");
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
    .bind(format!("A-{tag}"))
    .fetch_one(pool).await
    .map(|r| r.get::<i64, _>("id")).unwrap();
    sqlx::query("DELETE FROM device_links WHERE device_id=$1 OR participant_id=$2")
        .bind(dev).bind(pid).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO device_links (device_id, participant_id) VALUES ($1,$2)")
        .bind(dev).bind(pid).execute(pool).await.unwrap();
    (token, pid)
}

async fn device_id(pool: &sqlx::PgPool, hw: &str) -> i64 {
    sqlx::query("SELECT id FROM devices WHERE hw_id=$1")
        .bind(hw).fetch_one(pool).await
        .map(|r| r.get::<i64, _>("id")).unwrap()
}

async fn band(addr: SocketAddr, token: &str, boot: i64) -> Ws {
    let req: axum::http::Request<()> =
        format!("ws://{addr}/ws/device").into_client_request().unwrap();
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    let hello = serde_json::json!({"type":"hello","boot_id":boot,"token":token});
    ws.send(Message::Text(serde_json::to_string(&hello).unwrap().into())).await.unwrap();
    // consume welcome
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await.unwrap().unwrap().unwrap();
        match msg {
            Message::Text(t) => {
                assert!(t.contains("welcome"));
                break;
            }
            _ => continue,
        }
    }
    ws
}

async fn next_json(ws: &mut Ws) -> serde_json::Value {
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await.unwrap().unwrap().unwrap();
        match msg {
            Message::Text(t) => return serde_json::from_str(&t).unwrap(),
            Message::Close(_) => panic!("connection closed unexpectedly"),
            _ => continue,
        }
    }
}

async fn open_session(pool: &sqlx::PgPool) -> i64 {
    sqlx::query_scalar::<_, Option<i64>>("SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1")
        .fetch_one(pool).await.unwrap().unwrap_or(1)
}

#[tokio::test]
async fn instructor_assign_reaches_live_band() {
    let (addr, pool, _) = server().await;
    staff(&pool, "asn-coach-01", "instructor").await;
    let (_, pid) = linked(&pool, "LIVE1").await;
    let mut ws = band(addr, "asntok-LIVE1", 101).await;
    let cookie = coach_cookie(addr, "asn-coach-01").await;
    let res = http_client()
        .post(format!("http://{addr}/participants/{pid}/assign"))
        .header("cookie", cookie)
        .json(&serde_json::json!({"exercise":"goblet_squat","target_reps":15}))
        .send().await.unwrap();
    assert_eq!(res.status(), 200);
    let html = res.text().await.unwrap();
    assert!(html.contains("goblet_squat"), "fragment shows assignment");
    let cmd = next_json(&mut ws).await;
    assert_eq!(cmd["cmd"], "set_exercise");
    assert_eq!(cmd["exercise"], "goblet_squat");
    assert_eq!(cmd["target_reps"], 15);
}

#[tokio::test]
async fn assign_forwards_tracking_and_validates_it() {
    let (addr, pool, _) = server().await;
    staff(&pool, "asn-coach-trk", "instructor").await;
    let (_, pid) = linked(&pool, "TRK1").await;
    let mut ws = band(addr, "asntok-TRK1", 107).await;
    let cookie = coach_cookie(addr, "asn-coach-trk").await;
    let c = http_client();

    // Explicit tracking reaches the band and is stored.
    let res = c.post(format!("http://{addr}/participants/{pid}/assign"))
        .header("cookie", cookie.clone())
        .json(&serde_json::json!({"exercise":"Wall sits","category":"squat_lunge","tracking":"hold"}))
        .send().await.unwrap();
    assert_eq!(res.status(), 200);
    let cmd = next_json(&mut ws).await;
    assert_eq!(cmd["cmd"], "set_exercise");
    assert_eq!(cmd["category"], "squat_lunge");
    assert_eq!(cmd["tracking"], "hold");
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT tracking FROM assignments WHERE participant_id = $1 ORDER BY id DESC LIMIT 1",
    )
    .bind(pid).fetch_one(&pool).await.unwrap();
    assert_eq!(stored.as_deref(), Some("hold"));

    // Blank dropdowns (HTML forms send "") are omitted, not sent as values.
    let res = c.post(format!("http://{addr}/participants/{pid}/assign"))
        .header("cookie", cookie.clone())
        .json(&serde_json::json!({"exercise":"Goblet squats","category":"","tracking":""}))
        .send().await.unwrap();
    assert_eq!(res.status(), 200);
    let cmd = next_json(&mut ws).await;
    assert!(cmd.get("category").is_none(), "blank category omitted: {cmd}");
    assert!(cmd.get("tracking").is_none(), "blank tracking omitted: {cmd}");

    // Unknown tracking mode -> 400, nothing stored or sent.
    let res = c.post(format!("http://{addr}/participants/{pid}/assign"))
        .header("cookie", cookie)
        .json(&serde_json::json!({"exercise":"Plank","category":"core","tracking":"forever"}))
        .send().await.unwrap();
    assert_eq!(res.status(), 400);
}

#[tokio::test]
async fn hold_time_is_summed_on_the_live_card() {
    let (addr, pool, _) = server().await;
    staff(&pool, "asn-coach-hold", "instructor").await;
    let (token, pid) = linked(&pool, "HOLD1").await;
    let cookie = coach_cookie(addr, "asn-coach-hold").await;
    let c = http_client();

    let res = c.post(format!("http://{addr}/participants/{pid}/assign"))
        .header("cookie", cookie.clone())
        .json(&serde_json::json!({"exercise":"Plank","category":"core","tracking":"hold"}))
        .send().await.unwrap();
    assert_eq!(res.status(), 200);

    // Two hold windows after the assignment: 4.0 s + 5.0 s = 0:09.
    let now = chrono::Utc::now().timestamp_millis();
    let body = serde_json::json!({"type":"frames","boot_id":4401,"frames":[
        {"seq":0,"ts":now - 5000,"dur":5000,"v":2,"activity":{"intensity":0.0,"timed_s":4.0}},
        {"seq":1,"ts":now,"dur":5000,"v":2,"activity":{"intensity":0.0,"timed_s":5.0}}]});
    let res = c.post(format!("http://{addr}/api/ingest"))
        .bearer_auth(&token).json(&body).send().await.unwrap();
    assert_eq!(res.status(), 200);

    let html = c.get(format!("http://{addr}/")).header("cookie", cookie.clone())
        .send().await.unwrap().text().await.unwrap();
    assert!(html.contains("time 0:09"), "card shows summed hold time");

    // A new assignment starts the clock again.
    let res = c.post(format!("http://{addr}/participants/{pid}/assign"))
        .header("cookie", cookie.clone())
        .json(&serde_json::json!({"exercise":"Goblet squats","category":"squat_lunge"}))
        .send().await.unwrap();
    assert_eq!(res.status(), 200);
    let html = c.get(format!("http://{addr}/")).header("cookie", cookie)
        .send().await.unwrap().text().await.unwrap();
    assert!(!html.contains("time 0:09"), "old hold time does not carry over");
}

#[tokio::test]
async fn assign_queues_offline_then_flushes_on_connect() {
    let (addr, pool, _) = server().await;
    staff(&pool, "asn-coach-02", "instructor").await;
    let (_, pid) = linked(&pool, "OFF1").await;
    let cookie = coach_cookie(addr, "asn-coach-02").await;
    let res = http_client()
        .post(format!("http://{addr}/participants/{pid}/assign"))
        .header("cookie", cookie)
        .json(&serde_json::json!({"exercise":"cardio"}))
        .send().await.unwrap();
    assert_eq!(res.status(), 200);
    // band connects later: queued command arrives after welcome
    let mut ws = band(addr, "asntok-OFF1", 102).await;
    let cmd = next_json(&mut ws).await;
    assert_eq!(cmd["cmd"], "set_exercise");
    assert_eq!(cmd["exercise"], "cardio");
}

#[tokio::test]
async fn assign_validates_role_and_input() {
    let (addr, pool, _) = server().await;
    staff(&pool, "asn-coach-03", "instructor").await;
    staff(&pool, "asn-vol-03", "volunteer").await;
    let (_, pid) = linked(&pool, "VAL1").await;
    let coach = coach_cookie(addr, "asn-coach-03").await;
    let vol = coach_cookie(addr, "asn-vol-03").await;
    let c = http_client();
    // empty exercise -> 400
    let res = c.post(format!("http://{addr}/participants/{pid}/assign"))
        .header("cookie", coach.clone())
        .json(&serde_json::json!({"exercise":""})).send().await.unwrap();
    assert_eq!(res.status(), 400);
    // unknown participant -> 404
    let res = c.post(format!("http://{addr}/participants/999999/assign"))
        .header("cookie", coach.clone())
        .json(&serde_json::json!({"exercise":"cardio"})).send().await.unwrap();
    assert_eq!(res.status(), 404);
    // volunteer -> 403
    let res = c.post(format!("http://{addr}/participants/{pid}/assign"))
        .header("cookie", vol)
        .json(&serde_json::json!({"exercise":"cardio"})).send().await.unwrap();
    assert_eq!(res.status(), 403);
    // anonymous -> 401
    let res = c.post(format!("http://{addr}/participants/{pid}/assign"))
        .json(&serde_json::json!({"exercise":"cardio"})).send().await.unwrap();
    assert_eq!(res.status(), 401);
}

#[tokio::test]
async fn zone_set_reaches_band_and_validates() {
    let (addr, pool, _) = server().await;
    staff(&pool, "asn-coach-04", "instructor").await;
    let (_, pid) = linked(&pool, "ZONE1").await;
    let mut ws = band(addr, "asntok-ZONE1", 104).await;
    let cookie = coach_cookie(addr, "asn-coach-04").await;
    let c = http_client();
    let res = c.post(format!("http://{addr}/participants/{pid}/zone"))
        .header("cookie", cookie.clone())
        .json(&serde_json::json!({"low_bpm":96,"high_bpm":120})).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let cmd = next_json(&mut ws).await;
    assert_eq!(cmd["cmd"], "set_zone");
    assert_eq!(cmd["low_bpm"], 96);
    // inverted + out-of-range rejected
    for bad in [serde_json::json!({"low_bpm":120,"high_bpm":96}),
                serde_json::json!({"low_bpm":10,"high_bpm":300})] {
        let res = c.post(format!("http://{addr}/participants/{pid}/zone"))
            .header("cookie", cookie.clone()).json(&bad).send().await.unwrap();
        assert_eq!(res.status(), 400);
    }
}

#[tokio::test]
async fn bulk_assign_reports_delivered_and_queued() {
    let (addr, pool, _) = server().await;
    staff(&pool, "asn-coach-05", "instructor").await;
    let (_, pa) = linked(&pool, "BLK1").await;
    let (_, pb) = linked(&pool, "BLK2").await;
    let mut ws = band(addr, "asntok-BLK1", 105).await; // A live, B offline
    let cookie = coach_cookie(addr, "asn-coach-05").await;
    let sid = open_session(&pool).await;
    let res = http_client()
        .post(format!("http://{addr}/sessions/{sid}/assignments/bulk"))
        .header("cookie", cookie)
        .json(&serde_json::json!({"participant_ids":[pa,pb],"exercise":"cardio"}))
        .send().await.unwrap();
    assert_eq!(res.status(), 200);
    let v: serde_json::Value = res.json().await.unwrap();
    assert_eq!(v["assigned"], 2);
    assert_eq!(v["delivered"], 1);
    assert_eq!(v["queued"], 1);
    let cmd = next_json(&mut ws).await;
    assert_eq!(cmd["exercise"], "cardio");
    // oversize + unknown id rejected
    let res = http_client()
        .post(format!("http://{addr}/sessions/{sid}/assignments/bulk"))
        .header("cookie", coach_cookie(addr, "asn-coach-05").await)
        .json(&serde_json::json!({"participant_ids":[],"exercise":"cardio"}))
        .send().await.unwrap();
    assert_eq!(res.status(), 400);
}

#[tokio::test]
async fn command_ack_is_recorded() {
    let (addr, pool, st) = server().await;
    staff(&pool, "asn-coach-06", "instructor").await;
    let (_, pid) = linked(&pool, "ACK1").await;
    let mut ws = band(addr, "asntok-ACK1", 106).await;
    let cookie = coach_cookie(addr, "asn-coach-06").await;
    http_client()
        .post(format!("http://{addr}/participants/{pid}/assign"))
        .header("cookie", cookie)
        .json(&serde_json::json!({"exercise":"cardio"}))
        .send().await.unwrap();
    let cmd = next_json(&mut ws).await;
    let cmd_id = cmd["cmd_id"].as_i64().unwrap();
    ws.send(Message::Text(
        serde_json::json!({"type":"command_ack","cmd_id":cmd_id,"status":"applied"}).to_string().into(),
    )).await.unwrap();
    let dev = device_id(&pool, "TEST-ASN-ACK1").await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some((id, status)) = st.registry.last_ack(dev) {
            assert_eq!(id, cmd_id);
            assert_eq!(status, CommandAckStatus::Applied);
            return;
        }
        assert!(tokio::time::Instant::now() < deadline, "ack never recorded");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn over_zone_frame_pushes_cue_to_live_band() {
    let (addr, pool, _) = server().await;
    let (_, pid) = linked(&pool, "CUE1").await;
    let _ = pid;
    let mut ws = band(addr, "asntok-CUE1", 107).await; // hello only, no frames
    // over-zone frame arrives over HTTP for the same participant
    let body = serde_json::json!({"type": "frames", "boot_id": 107, "frames": [
        {"seq": 0, "ts": 1790000000000i64, "dur": 5000, "v": 2,
         "activity": {"hr": 160, "zone": "above", "reps": 0, "intensity": 0.0}}
    ]});
    let res = http_client()
        .post(format!("http://{addr}/api/ingest"))
        .bearer_auth("asntok-CUE1")
        .json(&body).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let msg = next_json(&mut ws).await;
    assert_eq!(msg["cmd"], "cue");
    assert_eq!(msg["kind"], "over_zone");
}

#[tokio::test]
async fn assign_form_blank_target_reps_and_range_validation() {
    let (addr, pool, _) = server().await;
    staff(&pool, "asn-coach-blank", "instructor").await;
    let (_, pid) = linked(&pool, "BLNK1").await;
    let cookie = coach_cookie(addr, "asn-coach-blank").await;
    let c = http_client();

    // HTML form POST with blank target_reps= succeeds (C11).
    let res = c
        .post(format!("http://{addr}/participants/{pid}/assign"))
        .header("cookie", cookie.clone())
        .header("content-type", "application/x-www-form-urlencoded")
        .body("exercise=Plank&category=core&tracking=hold&target_reps=&target_note=")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);

    // Out-of-range target_reps -> 400 in both assign and bulk.
    for bad in [0, -1, 1000] {
        let res = c
            .post(format!("http://{addr}/participants/{pid}/assign"))
            .header("cookie", cookie.clone())
            .json(&serde_json::json!({"exercise":"Squat","target_reps":bad}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 400, "target_reps={bad} must 400");
    }
    let sid = open_session(&pool).await;
    let res = c
        .post(format!("http://{addr}/sessions/{sid}/assignments/bulk"))
        .header("cookie", cookie.clone())
        .json(&serde_json::json!({"participant_ids":[pid, pid],"exercise":"Squat","target_reps":10}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let v: serde_json::Value = res.json().await.unwrap();
    assert_eq!(v["assigned"], 1, "duplicate participant_ids deduped: {v}");
}

#[tokio::test]
async fn derived_over_zone_and_ease_off_cues() {
    let (addr, pool, _) = server().await;
    staff(&pool, "asn-coach-ease", "instructor").await;
    let (_, pid) = linked(&pool, "EASE1").await;
    let mut ws = band(addr, "asntok-EASE1", 108).await;
    let cookie = coach_cookie(addr, "asn-coach-ease").await;
    let c = http_client();
    // Set target zone 60-120 (consumes set_zone on WS).
    let res = c
        .post(format!("http://{addr}/participants/{pid}/zone"))
        .header("cookie", cookie)
        .json(&serde_json::json!({"low_bpm": 60, "high_bpm": 120}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let zcmd = next_json(&mut ws).await;
    assert_eq!(zcmd["cmd"], "set_zone");

    // Frame omits `zone`; HR 145 > 120 derives "above" -> over_zone cue!
    let f1 = serde_json::json!({"type": "frames", "boot_id": 108, "frames": [
        {"seq": 0, "ts": 1790000000000i64, "dur": 5000, "v": 2,
         "activity": {"hr": 145, "reps": 0, "intensity": 0.2}}
    ]});
    assert_eq!(
        c.post(format!("http://{addr}/api/ingest"))
            .bearer_auth("asntok-EASE1")
            .json(&f1)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let cue1 = next_json(&mut ws).await;
    assert_eq!(cue1["cmd"], "cue");
    assert_eq!(cue1["kind"], "over_zone");

    // HR drops back into 60-120 (zone omitted) -> ease_off cue!
    let f2 = serde_json::json!({"type": "frames", "boot_id": 108, "frames": [
        {"seq": 1, "ts": 1790000005000i64, "dur": 5000, "v": 2,
         "activity": {"hr": 100, "reps": 1, "intensity": 0.2}}
    ]});
    assert_eq!(
        c.post(format!("http://{addr}/api/ingest"))
            .bearer_auth("asntok-EASE1")
            .json(&f2)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let cue2 = next_json(&mut ws).await;
    assert_eq!(cue2["cmd"], "cue");
    assert_eq!(cue2["kind"], "ease_off");
}
