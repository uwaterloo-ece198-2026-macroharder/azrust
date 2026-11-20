// Help-call regression tests: a MacroBand `activity.request` ("call"/"urgent")
// + `resting` frame must survive ingest and show up on the instructor grid,
// volunteer ranking, latest API, and session summary.
// Requires TEST_DATABASE_URL (default postgres://anson@127.0.0.1:5432/azrust_test).
use ece198_macroharder_azrust::auth::{password, turnstile::Verifier};
use ece198_macroharder_azrust::db;
use ece198_macroharder_azrust::routes::router;
use ece198_macroharder_azrust::state::AppState;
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

async fn app() -> (String, sqlx::PgPool) {
    let pool = pool().await;
    let mut st = AppState::new(pool.clone());
    st.turnstile = Verifier::disabled();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(axum::serve(listener, router(st)).into_future());
    (addr, pool)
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

async fn cookie_for(addr: &str, user: &str) -> String {
    let res = client()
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

/// Fresh linked device + participant. Returns (device token, pid, code).
async fn linked(pool: &sqlx::PgPool, tag: &str) -> (String, i64, String) {
    let hw = format!("TEST-CALL-{tag}");
    let token = format!("calltok-{tag}");
    let code = format!("C-{tag}");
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
    .bind(&code)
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
    (token, pid, code)
}

fn frame(seq: i64, extra: serde_json::Value) -> serde_json::Value {
    let mut activity =
        serde_json::json!({"hr": 110, "zone": "in", "reps": 3, "intensity": 0.4});
    for (k, v) in extra.as_object().unwrap() {
        activity[k] = v.clone();
    }
    serde_json::json!({"seq": seq, "ts": 1790000000000i64 + seq * 5000,
        "dur": 5000, "v": 2, "activity": activity})
}

async fn ingest(addr: &str, token: &str, frames: Vec<serde_json::Value>) -> reqwest::Response {
    let body = serde_json::json!({"type": "frames", "boot_id": 4242, "frames": frames});
    client()
        .post(format!("http://{addr}/api/ingest"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn call_frame_surfaces_everywhere() {
    let (addr, pool) = app().await;
    staff(&pool, "call-coach-01", "instructor").await;
    staff(&pool, "call-vol-01", "volunteer").await;
    let (token, pid, code) = linked(&pool, "E2E1").await;
    let c = client();

    // One MacroBand-style frame: resting + call on the same window.
    let res = ingest(
        &addr,
        &token,
        vec![frame(0, serde_json::json!({"resting": true, "request": "call"}))],
    )
    .await;
    assert_eq!(res.status(), 200);

    let coach = cookie_for(&addr, "call-coach-01").await;
    let latest: serde_json::Value = c
        .get(format!("http://{addr}/api/participants/{pid}/latest"))
        .header("cookie", coach.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(latest["request"], "call");
    assert_eq!(latest["resting"], true);
    assert!(
        latest["attention"].as_f64().unwrap() >= 0.69,
        "call tops attention: {latest}"
    );
    assert_eq!(latest["activity"]["request"], "call");
    assert_eq!(latest["activity"]["resting"], true);

    // A later window without the field: the rest flag follows the band,
    // but the call keeps flagging until the session ends.
    let res = ingest(
        &addr,
        &token,
        vec![frame(1, serde_json::json!({"resting": false}))],
    )
    .await;
    assert_eq!(res.status(), 200);
    let latest: serde_json::Value = c
        .get(format!("http://{addr}/api/participants/{pid}/latest"))
        .header("cookie", coach.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(latest["request"], "call", "call latches: {latest}");
    assert_eq!(latest["resting"], false);

    // Instructor grid shows the call banner on this participant's card.
    let grid = c
        .get(format!("http://{addr}/"))
        .header("cookie", coach.clone())
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(grid.contains(&format!("card-{pid}")), "live card present");
    assert!(grid.contains("CALL"), "call banner on grid:\n{grid}");

    // Volunteer ranking flags the call reason.
    let vol = cookie_for(&addr, "call-vol-01").await;
    let list = c
        .get(format!("http://{addr}/volunteer"))
        .header("cookie", vol)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(list.contains(&code), "caller listed");
    assert!(
        list.contains("Called for assistance") && list.contains("HELP REQUESTED"),
        "call reason shown:\n{list}"
    );

    // Session summary counts the call and the advisory names it.
    let sid: i64 =
        sqlx::query_scalar::<_, Option<i64>>("SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap()
            .unwrap();
    let sum: serde_json::Value = c
        .get(format!("http://{addr}/api/sessions/{sid}/summary"))
        .header("cookie", coach.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let me = sum["participants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["participant_id"] == pid)
        .expect("caller in summary")
        .clone();
    assert_eq!(me["calls"], 1);
    let adv: serde_json::Value = c
        .get(format!("http://{addr}/api/sessions/{sid}/advisory"))
        .header("cookie", coach)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let highlights = adv["highlights"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h.as_str().unwrap().to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        highlights.contains(&code) && highlights.contains("called for help"),
        "advisory names the call:\n{highlights}"
    );
}

#[tokio::test]
async fn unknown_request_value_is_rejected_whole_packet() {
    let (addr, pool) = app().await;
    let (token, _, _) = linked(&pool, "E2E2").await;
    let res = ingest(
        &addr,
        &token,
        vec![frame(0, serde_json::json!({"request": "help"}))],
    )
    .await;
    assert_eq!(res.status(), 422);
}
