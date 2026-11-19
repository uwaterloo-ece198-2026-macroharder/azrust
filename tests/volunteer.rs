// Volunteer view tests: GET /volunteer, /volunteer/{id}, /volunteer/stream.
// Requires TEST_DATABASE_URL (default postgres://anson@127.0.0.1:5432/azrust_test).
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

async fn server() -> (SocketAddr, sqlx::PgPool) {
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
    tokio::spawn(axum::serve(listener, router(st)).into_future());
    (addr, pool)
}

async fn login_cookie(client: &reqwest::Client, addr: SocketAddr, user: &str) -> String {
    let res = client
        .post(format!("http://{addr}/login"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(format!("username={user}&password=secret-pw&turnstile_token=x"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 303);
    res.headers().get("set-cookie").unwrap().to_str().unwrap()
        .split(';').next().unwrap().trim().to_string()
}

async fn fresh_participant(pool: &sqlx::PgPool, tag: &str) -> (i64, String) {
    let code = format!("V-{tag}");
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

async fn linked_device(pool: &sqlx::PgPool, tag: &str, pid: i64) -> String {
    let hw = format!("TEST-VOL-{tag}");
    let token = format!("voltok-{tag}");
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
    sqlx::query("DELETE FROM device_links WHERE device_id=$1 OR participant_id=$2")
        .bind(dev).bind(pid).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO device_links (device_id, participant_id) VALUES ($1,$2)")
        .bind(dev).bind(pid).execute(pool).await.unwrap();
    token
}

async fn post_frames(client: &reqwest::Client, addr: SocketAddr, token: &str, zone: &str, seq: i64) {
    let body = serde_json::json!({"type": "frames", "boot_id": 6160, "frames": [
        {"seq": seq, "ts": 1790000000000i64, "dur": 5000, "v": 2,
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
            .await.expect("stream starved").expect("stream ended").unwrap();
        buf.push_str(std::str::from_utf8(&chunk).unwrap());
        while let Some(pos) = buf.find("\n\n") {
            let block = buf[..pos].to_string();
            buf = buf[pos + 2..].to_string();
            let (mut ev, mut data) = (String::new(), String::new());
            for line in block.lines() {
                if let Some(v) = line.strip_prefix("event: ") { ev = v.to_string(); }
                else if let Some(v) = line.strip_prefix("data: ") {
                    if !data.is_empty() { data.push('\n'); }
                    data.push_str(v);
                }
            }
            if !ev.is_empty() {
                events.push((ev.clone(), data.clone()));
                if ev == want { return events; }
            }
        }
    }
    events
}

#[tokio::test]
async fn volunteer_list_requires_staff() {
    let (addr, _) = server().await;
    let res = client().get(format!("http://{addr}/volunteer")).send().await.unwrap();
    assert_eq!(res.status(), 401);
}

#[tokio::test]
async fn volunteer_list_ranked_html_without_controls() {
    let (addr, pool) = server().await;
    staff(&pool, "vol-viewer-01", "volunteer").await;
    let (hi_pid, hi_code) = fresh_participant(&pool, "HI1").await;
    let (lo_pid, lo_code) = fresh_participant(&pool, "LO1").await;
    let hi_tok = linked_device(&pool, "HI1", hi_pid).await;
    let lo_tok = linked_device(&pool, "LO1", lo_pid).await;
    let c = client();
    // needy: above-zone + idle (0.8); calm: in-zone — send calm as active
    post_frames(&c, addr, &hi_tok, "above", 0).await;
    let calm = serde_json::json!({"type": "frames", "boot_id": 6160, "frames": [
        {"seq": 0, "ts": 1790000000000i64, "dur": 5000, "v": 2,
         "activity": {"hr": 110, "zone": "in", "reps": 3, "intensity": 0.4}}
    ]});
    let res = c.post(format!("http://{addr}/api/ingest")).bearer_auth(&lo_tok)
        .json(&calm).send().await.unwrap();
    assert_eq!(res.status(), 200);

    let cookie = login_cookie(&c, addr, "vol-viewer-01").await;
    let html = c.get(format!("http://{addr}/volunteer")).header("cookie", cookie)
        .send().await.unwrap().text().await.unwrap();
    let hi_pos = html.find(&hi_code).expect("needy code listed");
    let lo_pos = html.find(&lo_code).expect("calm code listed");
    assert!(hi_pos < lo_pos, "highest need ranks first");
    assert!(html.contains("above zone"), "plain reason shown");
    assert!(!html.contains("hx-post"), "read-only: no write controls");
    assert!(
        html.matches("<form").count() == 1 && html.contains("action=\"/logout\""),
        "logout is the only form"
    );
    assert!(
        !html.contains("href=\"/admin/participants\"") && !html.contains("href=\"/sessions\""),
        "volunteer nav hides instructor-only links"
    );
    let _ = (hi_pid, lo_pid);
}

#[tokio::test]
async fn volunteer_detail_shows_only_allowed_fields() {
    let (addr, pool) = server().await;
    staff(&pool, "vol-viewer-02", "volunteer").await;
    staff(&pool, "vol-coach-02", "instructor").await;
    let (pid, code) = fresh_participant(&pool, "DET1").await;
    let tok = linked_device(&pool, "DET1", pid).await;
    let c = client();
    post_frames(&c, addr, &tok, "above", 0).await;
    // assignment via SQL (assign endpoints land later)
    let sid: i64 = sqlx::query_scalar::<_, Option<i64>>("SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1")
        .fetch_one(&pool).await.unwrap().unwrap_or(1);
    let coach: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username='vol-coach-02'")
        .fetch_one(&pool).await.unwrap();
    sqlx::query("INSERT INTO assignments (session_id, participant_id, exercise, target_reps, assigned_by) VALUES ($1,$2,'goblet_squat',15,$3)")
        .bind(sid).bind(pid).bind(coach).execute(&pool).await.unwrap();

    let cookie = login_cookie(&c, addr, "vol-viewer-02").await;
    let res = c.get(format!("http://{addr}/volunteer/{pid}")).header("cookie", cookie.clone())
        .send().await.unwrap();
    assert_eq!(res.status(), 200);
    let html = res.text().await.unwrap();
    assert!(html.contains(&code));
    assert!(html.contains("goblet_squat"));
    assert!(html.contains("above zone"));
    assert!(
        html.matches("<form").count() == 1 && html.contains("action=\"/logout\""),
        "logout is the only form"
    );
    let res = c.get(format!("http://{addr}/volunteer/999999")).header("cookie", cookie)
        .send().await.unwrap();
    assert_eq!(res.status(), 404);
}

#[tokio::test]
async fn volunteer_stream_emits_ranked_lists() {
    let (addr, pool) = server().await;
    staff(&pool, "vol-viewer-03", "volunteer").await;
    let (pid, code) = fresh_participant(&pool, "STRM1").await;
    let tok = linked_device(&pool, "STRM1", pid).await;
    let c = client();
    post_frames(&c, addr, &tok, "in", 0).await;
    let cookie = login_cookie(&c, addr, "vol-viewer-03").await;
    let res = c.get(format!("http://{addr}/volunteer/stream")).header("cookie", cookie)
        .send().await.unwrap();
    assert_eq!(res.status(), 200);
    let mut stream = res.bytes_stream();
    let events = collect_until(&mut stream, "list", Duration::from_secs(5)).await;
    assert!(events.iter().any(|(e, _)| e == "list"));
    assert!(events.iter().any(|(_, d)| d.contains(&code)));

    // worsen -> a fresh ranked list arrives
    post_frames(&c, addr, &tok, "above", 1).await;
    let events = collect_until(&mut stream, "list", Duration::from_secs(5)).await;
    assert!(events.iter().any(|(_, d)| d.contains("above zone")));
}

#[tokio::test]
async fn instructor_may_preview_volunteer_routes() {
    let (addr, pool) = server().await;
    staff(&pool, "vol-coach-09", "instructor").await;
    let c = client();
    let cookie = login_cookie(&c, addr, "vol-coach-09").await;
    for uri in ["/volunteer".to_string(), "/volunteer/1".to_string()] {
        let res = c.get(format!("http://{addr}{uri}")).header("cookie", cookie.clone())
            .send().await.unwrap();
        assert!(res.status() == 200 || res.status() == 404, "{uri}: {}", res.status());
    }
}
