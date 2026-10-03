// Dashboard page tests: login, grid, detail, sessions, admin.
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

async fn serve(pool: sqlx::PgPool) -> String {
    let mut st = AppState::new(pool);
    st.turnstile = Verifier::disabled();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(axum::serve(listener, router(st)).into_future());
    addr
}

async fn staff(pool: &sqlx::PgPool, username: &str, role: &str) {
    let hash = password::hash("secret-pw").unwrap();
    sqlx::query(
        "INSERT INTO users (username, password_hash, role) VALUES ($1,$2,$3)
         ON CONFLICT (username) DO UPDATE SET password_hash=$2, role=$3",
    )
    .bind(username).bind(&hash).bind(role).execute(pool).await.unwrap();
}

async fn cookie_for(addr: &str, user: &str) -> String {    let res = client()
        .post(format!("http://{addr}/login"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(format!("username={user}&password=secret-pw&turnstile_token=x"))
        .send().await.unwrap();
    assert_eq!(res.status(), 303);
    res.headers().get("set-cookie").unwrap().to_str().unwrap()
        .split(';').next().unwrap().trim().to_string()
}

async fn post_form(addr: &str, uri: &str, cookie: &str, body: &str) -> reqwest::Response {
    client()
        .post(format!("http://{addr}{uri}"))
        .header("cookie", cookie.to_string())
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body.to_string())
        .send()
        .await
        .unwrap()
}

/// Isolated database for session-lifecycle tests (ending the global open
/// session must never disturb the shared test database).
async fn isolated() -> (String, sqlx::PgPool) {
    let admin = db::pool_with_max("postgres://anson@127.0.0.1:5432/postgres", 1)
        .await.unwrap();
    sqlx::query("DROP DATABASE IF EXISTS \"azrust_sess\"").execute(&admin).await.unwrap();
    sqlx::query("CREATE DATABASE \"azrust_sess\"").execute(&admin).await.unwrap();
    admin.close().await;
    let pool = db::pool_with_max("postgres://anson@127.0.0.1:5432/azrust_sess", 2)
        .await.unwrap();
    db::migrate(&pool).await.unwrap();
    let addr = serve(pool.clone()).await;
    (addr, pool)
}

#[tokio::test]
async fn login_page_renders_widget_and_errors() {
    let pool = pool().await;
    let addr = serve(pool).await;
    let c = client();
    let html = c.get(format!("http://{addr}/login")).send().await.unwrap()
        .text().await.unwrap();
    assert!(html.contains("cf-turnstile"), "widget present");
    assert!(html.contains("/login"), "posts to login");
    // failed login re-renders with an error banner (still 401)
    let res = c.post(format!("http://{addr}/login"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("username=nobody&password=nope&turnstile_token=x")
        .send().await.unwrap();
    assert_eq!(res.status(), 401);
    let html = res.text().await.unwrap();
    assert!(!html.contains("\"code\""), "HTML error, not JSON");
    assert!(html.to_lowercase().contains("invalid") || html.to_lowercase().contains("error"));
}

#[tokio::test]
async fn grid_needs_instructor_and_shows_live() {
    let pool = pool().await;
    let addr = serve(pool.clone()).await;
    let c = client();
    assert_eq!(c.get(format!("http://{addr}/")).send().await.unwrap().status(), 401);
    staff(&pool, "dash-vol-01", "volunteer").await;
    staff(&pool, "dash-coach-01", "instructor").await;
    let vol = cookie_for(&addr, "dash-vol-01").await;
    assert_eq!(c.get(format!("http://{addr}/")).header("cookie", vol)
        .send().await.unwrap().status(), 403);
    // feed one linked participant, then the grid shows its card
    let hw = "TEST-DASH-GRID1";
    let tok = "dashtok-grid1";
    let hash: String = Sha256::digest(tok.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    sqlx::query("INSERT INTO devices (hw_id, token_hash) VALUES ($1,$2) ON CONFLICT (hw_id) DO UPDATE SET token_hash=$2")
        .bind(hw).bind(&hash).execute(&pool).await.unwrap();
    let pid: i64 = sqlx::query("INSERT INTO participants (code) VALUES ('D-GRID1') ON CONFLICT (code) DO UPDATE SET code='D-GRID1' RETURNING id")
        .fetch_one(&pool).await.map(|r| r.get::<i64, _>("id")).unwrap();
    let dev: i64 = sqlx::query("SELECT id FROM devices WHERE hw_id=$1").bind(hw)
        .fetch_one(&pool).await.map(|r| r.get::<i64, _>("id")).unwrap();
    sqlx::query("DELETE FROM device_links WHERE device_id=$1 OR participant_id=$2")
        .bind(dev).bind(pid).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO device_links (device_id, participant_id) VALUES ($1,$2)")
        .bind(dev).bind(pid).execute(&pool).await.unwrap();
    let body = serde_json::json!({"type":"frames","boot_id":8181,"frames":[
        {"seq":0,"ts":1790000000000i64,"dur":5000,"v":2,"activity":{"hr":130,"zone":"above","reps":0,"intensity":0.0}}]});
    assert_eq!(c.post(format!("http://{addr}/api/ingest")).bearer_auth(tok)
        .json(&body).send().await.unwrap().status(), 200);
    let coach = cookie_for(&addr, "dash-coach-01").await;
    let html = c.get(format!("http://{addr}/")).header("cookie", coach)
        .send().await.unwrap().text().await.unwrap();
    assert!(html.contains(&format!("card-{pid}")), "live card present");
    assert!(html.contains("D-GRID1"), "code present");
    assert!(html.contains("sse-connect=\"/stream\""), "live stream hookup");
    assert!(html.contains("By need"), "sort toggle");
    assert!(html.contains("assignments/bulk"), "bulk assign form");
}

#[tokio::test]
async fn detail_page_shows_profile_and_island() {
    let pool = pool().await;
    let addr = serve(pool.clone()).await;
    staff(&pool, "dash-coach-02", "instructor").await;
    let pid: i64 = sqlx::query("INSERT INTO participants (code) VALUES ('D-DET1') ON CONFLICT (code) DO UPDATE SET code='D-DET1' RETURNING id")
        .fetch_one(&pool).await.map(|r| r.get::<i64, _>("id")).unwrap();
    let cookie = cookie_for(&addr, "dash-coach-02").await;
    let c = client();
    let html = c.get(format!("http://{addr}/participants/{pid}")).header("cookie", cookie)
        .send().await.unwrap().text().await.unwrap();
    assert!(html.contains("D-DET1"));
    assert!(html.contains("chart-"), "Vue chart island mount");
    assert!(html.contains("/zone") && html.contains("/assign"), "zone/assign forms");
    assert_eq!(c.get(format!("http://{addr}/participants/999999"))
        .header("cookie", cookie_for(&addr, "dash-coach-02").await)
        .send().await.unwrap().status(), 404);
}

#[tokio::test]
async fn session_lifecycle_on_isolated_db() {
    let (addr, pool) = isolated().await;
    staff(&pool, "sess-coach-01", "instructor").await;
    let c = client();
    let cookie = cookie_for(&addr, "sess-coach-01").await;
    // list shows the seeded open session
    let html = c.get(format!("http://{addr}/sessions")).header("cookie", cookie.clone())
        .send().await.unwrap().text().await.unwrap();
    assert!(html.contains("Start"), "start form present");
    // starting with one open -> 409
    let res = post_form(&addr, "/sessions", &cookie, "block=cardio").await;
    assert_eq!(res.status(), 409);
    let sid: i64 = sqlx::query_scalar::<_, Option<i64>>("SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1")
        .fetch_one(&pool).await.unwrap().unwrap();
    // set block
    let res = post_form(&addr, &format!("/sessions/{sid}/block"), &cookie, "block=strength").await;
    assert!(res.status() == 303 || res.status() == 200, "block set: {}", res.status());
    let block: String = sqlx::query_scalar("SELECT block FROM sessions WHERE id=$1")
        .bind(sid).fetch_one(&pool).await.unwrap();
    assert_eq!(block, "strength");
    // past view renders summary + advisory + export links
    let html = c.get(format!("http://{addr}/sessions/{sid}")).header("cookie", cookie.clone())
        .send().await.unwrap().text().await.unwrap();
    assert!(html.contains("export"), "export links");
    assert!(html.contains("dvisory"), "advisory section");
    // end -> new start works
    let res = post_form(&addr, &format!("/sessions/{sid}/end"), &cookie, "").await;
    assert!(res.status() == 303 || res.status() == 200, "end: {}", res.status());
    let res = post_form(&addr, "/sessions", &cookie, "block=warmup").await;
    assert!(res.status() == 303 || res.status() == 201, "start: {}", res.status());
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions WHERE ended_at IS NULL")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(n, 1, "exactly one open session");
}

#[tokio::test]
async fn admin_manages_participants_devices_staff() {
    let pool = pool().await;
    let addr = serve(pool.clone()).await;
    staff(&pool, "dash-admin-01", "instructor").await;
    staff(&pool, "dash-vol-02", "volunteer").await;
    let c = client();
    let coach = cookie_for(&addr, "dash-admin-01").await;
    // rerun-safe: drop fixtures from previous runs
    sqlx::query("DELETE FROM participants WHERE code='D-ADM1'").execute(&pool).await.unwrap();
    sqlx::query("DELETE FROM devices WHERE hw_id='TEST-DASH-DEV1'").execute(&pool).await.unwrap();
    sqlx::query("DELETE FROM users WHERE username='dash-newcoach-01'").execute(&pool).await.unwrap();
    // participants
    let res = post_form(&addr, "/admin/participants", &coach, "code=D-ADM1&rest_hr=60").await;
    assert!(res.status() == 303 || res.status() == 201, "create participant: {}", res.status());
    let html = c.get(format!("http://{addr}/admin/participants")).header("cookie", coach.clone())
        .send().await.unwrap().text().await.unwrap();
    assert!(html.contains("D-ADM1"));
    // devices (server shows token once: 200 page, not a redirect)
    let res = post_form(&addr, "/admin/devices", &coach, "hw_id=TEST-DASH-DEV1&token=ptest-dev-1").await;
    assert_eq!(res.status(), 200, "register device");
    assert!(res.text().await.unwrap().contains("ptest-dev-1"), "token shown once");
    // staff
    let res = post_form(&addr, "/admin/staff", &coach, "username=dash-newcoach-01&password=pw-99&role=instructor").await;
    assert!(res.status() == 303 || res.status() == 201, "create staff: {}", res.status());
    let res = post_form(&addr, "/admin/staff", &coach, "username=dash-newcoach-01&password=pw-99&role=instructor").await;
    assert_eq!(res.status(), 409, "duplicate staff rejected");
    // volunteer is locked out of admin
    let vol = cookie_for(&addr, "dash-vol-02").await;
    let res = c.get(format!("http://{addr}/admin/participants")).header("cookie", vol)
        .send().await.unwrap();
    assert_eq!(res.status(), 403);
}
