// Session-block push tests: tapping a block button pushes `set_block` to
// every linked band (queued for the BLE relay when offline), and linking a
// band mid-session queues the current block for it.
// Uses an isolated database (azrust_block) so the broadcast to all linked
// bands cannot pollute the shared test database's command queues.
use ece198_macroharder_azrust::auth::{password, turnstile::Verifier};
use ece198_macroharder_azrust::db;
use ece198_macroharder_azrust::routes::router;
use ece198_macroharder_azrust::state::AppState;
use sha2::{Digest, Sha256};
use sqlx::Row;

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

/// Isolated database per test (name derived from `tag`), migrated with
/// seeds (open session included). Separate from the dashboard suite's
/// azrust_sess and from each other, so parallel tests never race on
/// DROP/CREATE and the block broadcast cannot pollute the shared test DB.
async fn isolated(tag: &str) -> (String, sqlx::PgPool) {
    // sqlx 0.9 only accepts 'static SQL strings, so the per-test database
    // names are literals selected by tag.
    let (drop_sql, create_sql, url): (&'static str, &'static str, String) = match tag {
        "tap" => (
            "DROP DATABASE IF EXISTS \"azrust_block_tap\"",
            "CREATE DATABASE \"azrust_block_tap\"",
            "postgres://anson@127.0.0.1:5432/azrust_block_tap".to_string(),
        ),
        _ => (
            "DROP DATABASE IF EXISTS \"azrust_block_link\"",
            "CREATE DATABASE \"azrust_block_link\"",
            "postgres://anson@127.0.0.1:5432/azrust_block_link".to_string(),
        ),
    };
    let admin = db::pool_with_max("postgres://anson@127.0.0.1:5432/postgres", 1)
        .await
        .unwrap();
    sqlx::query(drop_sql).execute(&admin).await.unwrap();
    sqlx::query(create_sql).execute(&admin).await.unwrap();
    admin.close().await;
    let pool = db::pool_with_max(&url, 2).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let mut st = AppState::new(pool.clone());
    st.turnstile = Verifier::disabled();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(axum::serve(listener, router(st)).into_future());
    (addr, pool)
}

async fn coach(pool: &sqlx::PgPool, username: &str) {
    let hash = password::hash("secret-pw").unwrap();
    sqlx::query(
        "INSERT INTO users (username, password_hash, role) VALUES ($1,$2,$3)
         ON CONFLICT (username) DO UPDATE SET password_hash=$2, role=$3",
    )
    .bind(username)
    .bind(&hash)
    .bind("instructor")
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

/// Linked device + participant. Returns (device token, pid).
async fn linked(pool: &sqlx::PgPool, tag: &str) -> (String, i64) {
    let hw = format!("TEST-BLK-{tag}");
    let token = format!("blktok-{tag}");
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
    let pid: i64 = sqlx::query(
        "INSERT INTO participants (code) VALUES ($1)
         ON CONFLICT (code) DO UPDATE SET code=$1 RETURNING id",
    )
    .bind(format!("BLK-{tag}"))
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

async fn open_sid(pool: &sqlx::PgPool) -> i64 {
    sqlx::query_scalar::<_, Option<i64>>("SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1")
        .fetch_one(pool)
        .await
        .unwrap()
        .unwrap()
}

async fn device_commands(addr: &str, token: &str) -> Vec<serde_json::Value> {
    client()
        .get(format!("http://{addr}/api/device/commands"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap()["commands"]
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn block_tap_pushes_set_block_to_linked_band() {
    let (addr, pool) = isolated("tap").await;
    coach(&pool, "blk-coach-01").await;
    let (token, _) = linked(&pool, "TAP1").await;
    let cookie = cookie_for(&addr, "blk-coach-01").await;
    let sid = open_sid(&pool).await;
    let c = client();

    let res = c
        .post(format!("http://{addr}/sessions/{sid}/block"))
        .header("cookie", cookie)
        .header("HX-Request", "true")
        .header("content-type", "application/x-www-form-urlencoded")
        .body("block=strength")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let trigger = res
        .headers()
        .get("hx-trigger")
        .expect("block change fires a toast")
        .to_str()
        .unwrap()
        .to_string();
    assert!(trigger.contains("strength"), "toast names the block: {trigger}");
    let html = res.text().await.unwrap();
    assert!(html.contains("strength"), "header shows the new block");

    // Offline band (no WS): the command waits in its relay queue.
    let cmds = device_commands(&addr, &token).await;
    assert!(
        cmds.iter()
            .any(|c| c["cmd"] == "set_block" && c["block"] == "strength"),
        "set_block queued for the band, got {cmds:?}"
    );
}

#[tokio::test]
async fn linking_mid_session_queues_current_block() {
    let (addr, pool) = isolated("link").await;
    coach(&pool, "blk-coach-02").await;
    let sid = open_sid(&pool).await;
    let cookie = cookie_for(&addr, "blk-coach-02").await;
    let c = client();
    // Move the session to cardio first.
    assert_eq!(
        c.post(format!("http://{addr}/sessions/{sid}/block"))
            .header("cookie", cookie.clone())
            .header("content-type", "application/x-www-form-urlencoded")
            .body("block=cardio")
            .send()
            .await
            .unwrap()
            .status(),
        303
    );
    // A band swapped in mid-session learns the phase on link.
    let hw = "TEST-BLK-LINK1";
    let token = "blktok-LINK1";
    let hash: String = Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    sqlx::query("INSERT INTO devices (hw_id, token_hash) VALUES ($1,$2)")
        .bind(hw)
        .bind(&hash)
        .execute(&pool)
        .await
        .unwrap();
    let pid: i64 = sqlx::query("INSERT INTO participants (code) VALUES ('BLK-LINK1') RETURNING id")
        .fetch_one(&pool)
        .await
        .map(|r| r.get::<i64, _>("id"))
        .unwrap();
    // Set an active zone and assignment for this participant BEFORE linking
    // so a mid-session swap syncs block + zone + exercise (C16).
    let coach_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username='blk-coach-02'")
        .fetch_one(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO session_zones (session_id, participant_id, low_bpm, high_bpm, set_by)
         VALUES ($1,$2,80,130,$3)",
    )
    .bind(sid)
    .bind(pid)
    .bind(coach_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO assignments (session_id, participant_id, exercise, target_reps, assigned_by)
         VALUES ($1,$2,'Goblet squats',12,$3)",
    )
    .bind(sid)
    .bind(pid)
    .bind(coach_id)
    .execute(&pool)
    .await
    .unwrap();
    let res = c
        .post(format!("http://{addr}/admin/participants/{pid}/link"))
        .header("cookie", cookie)
        .header("HX-Request", "true")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(format!("hw_id={hw}&device_token={token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let cmds = device_commands(&addr, token).await;
    assert!(
        cmds.iter()
            .any(|c| c["cmd"] == "set_block" && c["block"] == "cardio"),
        "freshly linked band gets the current block, got {cmds:?}"
    );
    assert!(
        cmds.iter()
            .any(|c| c["cmd"] == "set_zone" && c["low_bpm"] == 80 && c["high_bpm"] == 130),
        "freshly linked band gets active target zone, got {cmds:?}"
    );
    assert!(
        cmds.iter()
            .any(|c| c["cmd"] == "set_exercise" && c["exercise"] == "Goblet squats" && c["target_reps"] == 12),
        "freshly linked band gets active exercise, got {cmds:?}"
    );
}
