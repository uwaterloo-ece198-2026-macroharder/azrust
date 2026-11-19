// BLE-via-app relay tests: downlink queued commands reach the app over HTTP
// when the band has no live WS (Protocol §5-§6.2).
// Requires TEST_DATABASE_URL (default postgres://anson@127.0.0.1:5432/azrust_test).
use ece198_macroharder_azrust::auth::{password, turnstile::Verifier};
use ece198_macroharder_azrust::protocol::CommandAckStatus;
use ece198_macroharder_azrust::routes::router;
use ece198_macroharder_azrust::state::AppState;
use ece198_macroharder_azrust::{broadcaster, db};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::net::SocketAddr;
use std::time::Duration;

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
    db::migrate(&pool).await.expect("migrate test db");
    pool
}

async fn server() -> (SocketAddr, sqlx::PgPool, AppState) {
    let pool = pool().await;
    let mut st = AppState::new(pool.clone());
    st.turnstile = Verifier::disabled();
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
    .bind(username)
    .bind(&hash)
    .bind(role)
    .execute(pool)
    .await
    .unwrap();
}

async fn coach_cookie(addr: SocketAddr, user: &str) -> String {
    let res = http_client()
        .post(format!("http://{addr}/login"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(format!("username={user}&password=secret-pw&turnstile_token=x"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 303);
    res.headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .trim()
        .to_string()
}

async fn linked(pool: &sqlx::PgPool, tag: &str) -> (String, i64) {
    let hw = format!("TEST-RLY-{tag}");
    let token = format!("rlytok-{tag}");
    let hash: String = Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    sqlx::query(
        "INSERT INTO devices (hw_id, token_hash) VALUES ($1,$2)
         ON CONFLICT (hw_id) DO UPDATE SET token_hash=$2",
    )
    .bind(&hw)
    .bind(&hash)
    .execute(pool)
    .await
    .unwrap();
    let dev: i64 = sqlx::query("SELECT id FROM devices WHERE hw_id=$1")
        .bind(&hw)
        .fetch_one(pool)
        .await
        .map(|r| r.get::<i64, _>("id"))
        .unwrap();
    sqlx::query("DELETE FROM records WHERE device_id=$1")
        .bind(dev)
        .execute(pool)
        .await
        .unwrap();
    let pid: i64 = sqlx::query(
        "INSERT INTO participants (code) VALUES ($1)
         ON CONFLICT (code) DO UPDATE SET code=$1 RETURNING id",
    )
    .bind(format!("RLY-{tag}"))
    .fetch_one(pool)
    .await
    .map(|r| r.get::<i64, _>("id"))
    .unwrap();
    sqlx::query("DELETE FROM device_links WHERE device_id=$1 OR participant_id=$2")
        .bind(dev)
        .bind(pid)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO device_links (device_id, participant_id) VALUES ($1,$2)")
        .bind(dev)
        .bind(pid)
        .execute(pool)
        .await
        .unwrap();
    (token, pid)
}

fn frames(seq0: i64) -> serde_json::Value {
    serde_json::json!({"type": "frames", "boot_id": 555, "frames": [
        {"seq": seq0, "ts": 1790000000000i64, "dur": 5000, "v": 2,
         "activity": {"hr": 118, "zone": "in", "reps": 3, "intensity": 0.42}}
    ]})
}

#[tokio::test]
async fn ingest_piggybacks_queued_assign_for_offline_band() {
    let (addr, pool, _) = server().await;
    staff(&pool, "rly-coach-01", "instructor").await;
    let (token, pid) = linked(&pool, "PIG1").await;
    let cookie = coach_cookie(addr, "rly-coach-01").await;
    // No WS connected: assign queues.
    let res = http_client()
        .post(format!("http://{addr}/participants/{pid}/assign"))
        .header("cookie", cookie)
        .json(&serde_json::json!({"exercise": "goblet_squat", "target_reps": 15}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    // App relays frames over HTTP; ack carries the queued command.
    let res = http_client()
        .post(format!("http://{addr}/api/ingest"))
        .bearer_auth(&token)
        .json(&frames(0))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let ack: serde_json::Value = res.json().await.unwrap();
    assert_eq!(ack["type"], "ack");
    let cmds = ack["commands"].as_array().expect("commands array");
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0]["cmd"], "set_exercise");
    assert_eq!(cmds[0]["exercise"], "goblet_squat");
    // Queue drained: poll returns empty.
    let res = http_client()
        .get(format!("http://{addr}/api/device/commands"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let v: serde_json::Value = res.json().await.unwrap();
    assert!(v["commands"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn poll_and_ack_roundtrip_without_frames() {
    let (addr, pool, st) = server().await;
    staff(&pool, "rly-coach-02", "instructor").await;
    let (token, pid) = linked(&pool, "POLL1").await;
    let cookie = coach_cookie(addr, "rly-coach-02").await;
    http_client()
        .post(format!("http://{addr}/participants/{pid}/zone"))
        .header("cookie", cookie)
        .json(&serde_json::json!({"low_bpm": 96, "high_bpm": 120}))
        .send()
        .await
        .unwrap();
    // App polls with no frames to relay.
    let res = http_client()
        .get(format!("http://{addr}/api/device/commands"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let v: serde_json::Value = res.json().await.unwrap();
    let cmds = v["commands"].as_array().unwrap();
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0]["cmd"], "set_zone");
    let cmd_id = cmds[0]["cmd_id"].as_i64().unwrap();
    // Band applies over BLE; app forwards the ack.
    let res = http_client()
        .post(format!("http://{addr}/api/device/ack"))
        .bearer_auth(&token)
        .json(&serde_json::json!({"type": "command_ack", "cmd_id": cmd_id, "status": "applied"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let dev: i64 = sqlx::query("SELECT id FROM devices WHERE hw_id='TEST-RLY-POLL1'")
        .fetch_one(&pool)
        .await
        .map(|r| r.get::<i64, _>("id"))
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some((id, status)) = st.registry.last_ack(dev) {
            assert_eq!(id, cmd_id);
            assert_eq!(status, CommandAckStatus::Applied);
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "ack never recorded"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn over_zone_cue_returns_in_same_relay_response() {
    let (addr, pool, _) = server().await;
    let (token, _) = linked(&pool, "CUE2").await;
    // No WS: over-zone frame relayed via app gets the cue back inline.
    let body = serde_json::json!({"type": "frames", "boot_id": 556, "frames": [
        {"seq": 0, "ts": 1790000000000i64, "dur": 5000, "v": 2,
         "activity": {"hr": 160, "zone": "above", "reps": 0, "intensity": 0.0}}
    ]});
    let res = http_client()
        .post(format!("http://{addr}/api/ingest"))
        .bearer_auth(&token)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let ack: serde_json::Value = res.json().await.unwrap();
    let cmds = ack["commands"].as_array().expect("commands array");
    assert!(
        cmds.iter()
            .any(|c| c["cmd"] == "cue" && c["kind"] == "over_zone"),
        "expected over_zone cue, got {cmds:?}"
    );
}

#[tokio::test]
async fn relay_endpoints_reject_bad_auth() {
    let (addr, pool, _) = server().await;
    let _ = linked(&pool, "AUTH1").await;
    let c = http_client();
    assert_eq!(
        c.get(format!("http://{addr}/api/device/commands"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        c.get(format!("http://{addr}/api/device/commands"))
            .bearer_auth("nope")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        c.post(format!("http://{addr}/api/device/ack"))
            .bearer_auth("nope")
            .json(&serde_json::json!({"cmd_id": 1, "status": "applied"}))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
}

#[tokio::test]
async fn command_ack_alias_records_ack() {
    let (addr, pool, st) = server().await;
    let (token, _) = linked(&pool, "ALIAS1").await;
    let res = http_client()
        .post(format!("http://{addr}/api/device/command_ack"))
        .bearer_auth(&token)
        .json(&serde_json::json!({"type": "command_ack", "cmd_id": 77, "status": "applied"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let dev: i64 = sqlx::query("SELECT id FROM devices WHERE hw_id='TEST-RLY-ALIAS1'")
        .fetch_one(&pool)
        .await
        .map(|r| r.get::<i64, _>("id"))
        .unwrap();
    assert_eq!(st.registry.last_ack(dev), Some((77, CommandAckStatus::Applied)));
}
