// Instructor live stream tests: GET /stream (SSE).
// Requires TEST_DATABASE_URL (default postgres://anson@127.0.0.1:5432/azrust_test).
// Real TCP server + reqwest streaming client.
use ece198_macroharder_azrust::auth::{password, turnstile::Verifier};
use ece198_macroharder_azrust::broadcaster;
use ece198_macroharder_azrust::routes::router;
use ece198_macroharder_azrust::state::AppState;
use ece198_macroharder_azrust::db;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::net::SocketAddr;
use std::time::Duration;

static MIGRATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

/// No redirects: login/logout answer 303 and unbuilt pages would 404.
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
    .bind(username)
    .bind(&hash)
    .bind(role)
    .execute(pool)
    .await
    .unwrap();
}

/// Live server with short broadcast tick. Returns (addr, pool, state).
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

async fn login_cookie(client: &reqwest::Client, addr: SocketAddr, user: &str) -> String {    let res = client
        .post(format!("http://{addr}/login"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(format!(
            "username={user}&password=secret-pw&turnstile_token=x"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 303);
    let sc = res
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    sc.split(';').next().unwrap().trim().to_string()
}

async fn linked_device(pool: &sqlx::PgPool, tag: &str, pid: i64) -> String {
    let hw = format!("TEST-STR-{tag}");
    let token = format!("strtok-{tag}");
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
    token
}

async fn fresh_participant(pool: &sqlx::PgPool, tag: &str) -> (i64, String) {
    let code = format!("S-{tag}");
    let pid: i64 = sqlx::query(
        "INSERT INTO participants (code) VALUES ($1)
         ON CONFLICT (code) DO UPDATE SET code=$1 RETURNING id",
    )
    .bind(&code)
    .fetch_one(pool)
    .await
    .map(|r| r.get::<i64, _>("id"))
    .unwrap();
    (pid, code)
}

async fn post_frames(client: &reqwest::Client, addr: SocketAddr, token: &str, zone: &str, seq: i64) {
    let body = serde_json::json!({"type": "frames", "boot_id": 5150, "frames": [
        {"seq": seq, "ts": 1790000000000i64 + seq * 5000, "dur": 5000, "v": 2,
         "activity": {"hr": 150, "zone": zone, "reps": 0, "intensity": 0.0}}
    ]});
    let res = client
        .post(format!("http://{addr}/api/ingest"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
}

/// Collect SSE events until `want` event arrives or timeout. Returns all seen.
async fn collect_until(
    stream: &mut (impl futures_util::Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Unpin),
    want: &str,
    timeout: Duration,
) -> Vec<(String, String)> {
    let mut buf = String::new();
    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        let chunk = tokio::time::timeout_at(deadline, stream.next())
            .await
            .expect("stream starved")
            .expect("stream ended")
            .unwrap();
        buf.push_str(std::str::from_utf8(&chunk).unwrap());
        while let Some(pos) = buf.find("\n\n") {
            let block = buf[..pos].to_string();
            buf = buf[pos + 2..].to_string();
            let (mut ev, mut data) = (String::new(), String::new());
            for line in block.lines() {
                if let Some(v) = line.strip_prefix("event: ") {
                    ev = v.to_string();
                } else if let Some(v) = line.strip_prefix("data: ") {
                    if !data.is_empty() {
                        data.push('\n');
                    }
                    data.push_str(v);
                }
            }
            if !ev.is_empty() {
                events.push((ev.clone(), data.clone()));
                if ev == want {
                    return events;
                }
            }
        }
    }
    events
}

#[tokio::test]
async fn stream_rejects_unauthenticated() {
    let (addr, pool) = (server().await.0, pool().await);
    let _ = pool;
    let client = client();
    let res = client
        .get(format!("http://{addr}/stream"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);
}

#[tokio::test]
async fn stream_rejects_volunteer_and_bearer() {
    let (addr, pool, _) = server().await;
    staff(&pool, "str-vol-01", "volunteer").await;
    let client = client();
    let cookie = login_cookie(&client, addr, "str-vol-01").await;
    let res = client
        .get(format!("http://{addr}/stream"))
        .header("cookie", cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
}

#[tokio::test]
async fn instructor_gets_snapshot_then_card() {
    let (addr, pool, _) = server().await;
    staff(&pool, "str-coach-01", "instructor").await;
    let (pid, code) = fresh_participant(&pool, "SNAP1").await;
    let token = linked_device(&pool, "SNAP1", pid).await;
    let client = client();
    post_frames(&client, addr, &token, "above", 0).await;
    // let the 50ms tick broadcast before connecting (else snapshot still covers it)
    let cookie = login_cookie(&client, addr, "str-coach-01").await;
    let res = client
        .get(format!("http://{addr}/stream"))
        .header("cookie", cookie.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let mut stream = res.bytes_stream();
    let events = collect_until(&mut stream, "snapshot", Duration::from_secs(5)).await;
    let snap = events.iter().find(|(e, _)| e == "snapshot").expect("snapshot");
    assert!(snap.1.contains(&format!("card-{pid}")), "card id in snapshot");
    assert!(snap.1.contains(&code), "code in snapshot");

    // new frames -> card event with fresh data
    post_frames(&client, addr, &token, "in", 1).await;
    let events = collect_until(&mut stream, "card", Duration::from_secs(5)).await;
    let card = events.iter().find(|(e, _)| e == "card").expect("card");
    assert!(card.1.contains(&format!("card-{pid}")));
    assert!(card.1.contains("in zone"));
}
