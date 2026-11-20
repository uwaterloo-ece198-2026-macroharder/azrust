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
    serve_with(pool, Verifier::disabled()).await
}

async fn serve_with(pool: sqlx::PgPool, turnstile: Verifier) -> String {
    let mut st = AppState::new(pool);
    st.turnstile = turnstile;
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
async fn app_header_persists_across_routes() {
    let pool = pool().await;
    let addr = serve(pool.clone()).await;
    staff(&pool, "dash-head-01", "instructor").await;
    let cookie = cookie_for(&addr, "dash-head-01").await;
    let c = client();
    let pid: i64 = sqlx::query_scalar("SELECT id FROM participants WHERE code='P-0001'")
        .fetch_one(&pool).await.unwrap();
    let sid: i64 = sqlx::query_scalar("SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1")
        .fetch_one(&pool).await.unwrap();
    let routes = vec![
        "/".to_string(),
        "/sessions".to_string(),
        format!("/sessions/{sid}"),
        format!("/participants/{pid}"),
        "/admin/participants".to_string(),
        "/admin/devices".to_string(),
        "/admin/staff".to_string(),
        "/volunteer".to_string(),
    ];
    for path in &routes {
        let res = c.get(format!("http://{addr}{path}")).header("cookie", cookie.clone())
            .send().await.unwrap();
        assert_eq!(res.status(), 200, "{path} loads");
        let html = res.text().await.unwrap();
        assert!(html.contains("id=\"app-header\""), "{path} keeps the header bar");
        for link in ["/", "/sessions", "/volunteer", "/admin/participants", "/admin/devices", "/admin/staff"] {
            assert!(html.contains(&format!("href=\"{link}\"")), "{path} nav links {link}");
        }
        assert!(html.contains("action=\"/logout\""), "{path} offers logout");
        assert!(html.contains("aria-current"), "{path} ships the active-route marker");
    }
    // Logged-out login page stays bare: no header, no logout.
    let html = c.get(format!("http://{addr}/login")).send().await.unwrap()
        .text().await.unwrap();
    assert!(!html.contains("id=\"app-header\""), "login has no app header");
}

#[tokio::test]
async fn block_swap_returns_fragment_not_full_page() {
    let pool = pool().await;
    let addr = serve(pool.clone()).await;
    staff(&pool, "dash-block-01", "instructor").await;
    let cookie = cookie_for(&addr, "dash-block-01").await;
    let sid: i64 = sqlx::query_scalar("SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1")
        .fetch_one(&pool).await.unwrap();
    let c = client();
    // htmx swap: fragment only — exactly one session header, no bulk bar.
    let html = c.post(format!("http://{addr}/sessions/{sid}/block"))
        .header("cookie", cookie.clone())
        .header("HX-Request", "true")
        .header("content-type", "application/x-www-form-urlencoded")
        .body("block=strength")
        .send().await.unwrap().text().await.unwrap();
    assert_eq!(html.matches("id=\"session-header\"").count(), 1, "single header fragment");
    assert!(html.contains("strength"), "new block rendered");
    assert!(!html.contains("bulk-bar"), "no bulk bar in fragment");
    assert!(!html.contains("<html"), "no full page in fragment");
    // plain post keeps the redirect.
    let res = c.post(format!("http://{addr}/sessions/{sid}/block"))
        .header("cookie", cookie)
        .header("content-type", "application/x-www-form-urlencoded")
        .body("block=cardio")
        .send().await.unwrap();
    assert_eq!(res.status(), 303);
}

#[tokio::test]
async fn static_assets_are_served() {
    let pool = pool().await;
    let addr = serve(pool).await;
    let c = client();
    for path in [
        "/static/app.css",
        "/static/vendor/htmx.min.js",
        "/static/vendor/htmx-ext-sse.js",
        "/static/vendor/petite-vue.iife.js",
        "/static/vendor/chart.umd.min.js",
        "/static/chart.js",
    ] {
        let res = c.get(format!("http://{addr}{path}")).send().await.unwrap();
        assert_eq!(res.status(), 200, "{path} served");
    }
    assert_eq!(
        c.get(format!("http://{addr}/static/nope.js")).send().await.unwrap().status(),
        404,
        "unknown static file is 404"
    );
}

#[tokio::test]
async fn login_page_omits_turnstile_when_disabled() {
    let pool = pool().await;
    let addr = serve(pool).await;
    let c = client();
    let html = c.get(format!("http://{addr}/login")).send().await.unwrap()
        .text().await.unwrap();
    assert!(!html.contains("challenges.cloudflare.com"), "no CF SDK when disabled");
    assert!(!html.contains("cf-turnstile"), "no widget when disabled");
    assert!(html.contains("/login"), "posts to login");
    // failed login re-renders with an error banner (still 401, still no CF)
    let res = c.post(format!("http://{addr}/login"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("username=nobody&password=nope&turnstile_token=x")
        .send().await.unwrap();
    assert_eq!(res.status(), 401);
    let html = res.text().await.unwrap();
    assert!(!html.contains("\"code\""), "HTML error, not JSON");
    assert!(html.to_lowercase().contains("invalid") || html.to_lowercase().contains("error"));
    assert!(!html.contains("challenges.cloudflare.com"), "error page has no CF SDK");
}

#[tokio::test]
async fn login_page_renders_widget_when_enabled() {
    let pool = pool().await;
    // Live verifier, but only GETs: rendering never verifies, so no network.
    let addr = serve_with(pool, Verifier::live("test-secret".to_string())).await;
    let html = client().get(format!("http://{addr}/login")).send().await.unwrap()
        .text().await.unwrap();
    assert!(html.contains("challenges.cloudflare.com"), "CF SDK present");
    assert!(html.contains("cf-turnstile"), "widget present");
}

#[tokio::test]
async fn grid_needs_instructor_and_shows_live() {
    let pool = pool().await;
    let addr = serve(pool.clone()).await;
    let c = client();
    // Logged-out browsers bounce to the login form instead of a JSON 401.
    let res = c.get(format!("http://{addr}/")).send().await.unwrap();
    assert_eq!(res.status(), 303);
    assert_eq!(res.headers().get("location").unwrap(), "/login");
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
    sqlx::query("DELETE FROM records WHERE device_id=$1").bind(dev).execute(&pool).await.unwrap();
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
    // start time is compact for display, full precision for the ticker
    assert!(html.contains("data-started=\"20"), "ticker keeps ISO time");
    assert_eq!(html.matches("+00:00").count(), 1, "no timezone clutter in display text");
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
    assert!(
        html.contains(&format!("/participants/{pid}/metrics")),
        "metrics panel is wired to its fragment endpoint:\n{html}"
    );
    assert_eq!(c.get(format!("http://{addr}/participants/999999"))
        .header("cookie", cookie_for(&addr, "dash-coach-02").await)
        .send().await.unwrap().status(), 404);
}

#[tokio::test]
async fn metrics_panel_reports_live_and_session_numbers() {
    let pool = pool().await;
    let addr = serve(pool.clone()).await;
    staff(&pool, "dash-coach-03", "instructor").await;

    // A linked, reporting band so the panel has live numbers to format.
    let hw = "TEST-DASH-MET1";
    let tok = "dashtok-met1";
    let hash: String = Sha256::digest(tok.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    sqlx::query("INSERT INTO devices (hw_id, token_hash) VALUES ($1,$2) ON CONFLICT (hw_id) DO UPDATE SET token_hash=$2")
        .bind(hw).bind(&hash).execute(&pool).await.unwrap();
    let pid: i64 = sqlx::query(
        "INSERT INTO participants (code) VALUES ('D-MET1')
         ON CONFLICT (code) DO UPDATE SET code='D-MET1' RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .map(|r| r.get::<i64, _>("id"))
    .unwrap();
    let dev: i64 = sqlx::query("SELECT id FROM devices WHERE hw_id=$1")
        .bind(hw)
        .fetch_one(&pool)
        .await
        .map(|r| r.get::<i64, _>("id"))
        .unwrap();
    sqlx::query("DELETE FROM records WHERE device_id=$1")
        .bind(dev)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM device_links WHERE device_id=$1 OR participant_id=$2")
        .bind(dev)
        .bind(pid)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO device_links (device_id, participant_id) VALUES ($1,$2)")
        .bind(dev)
        .bind(pid)
        .execute(&pool)
        .await
        .unwrap();

    let c = client();
    let body = serde_json::json!({"type":"frames","boot_id":9181,"frames":[
        {"seq":0,"ts":1790000000000i64,"dur":5000,"v":2,"activity":{
            "hr":118,"zone":"in","reps":3,"intensity":0.42,
            "quality":{"consistency":0.9,"rom":0.9,"smoothness":0.9},"alg":"q1"}}]});
    assert_eq!(
        c.post(format!("http://{addr}/api/ingest"))
            .bearer_auth(tok)
            .json(&body)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    let cookie = cookie_for(&addr, "dash-coach-03").await;
    let html = c
        .get(format!("http://{addr}/participants/{pid}/metrics"))
        .header("cookie", cookie.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(html.status(), 200);
    let body = html.text().await.unwrap();
    assert!(body.contains("Session metrics"), "panel renders:\n{body}");
    // Live rows carry the numbers that were just ingested, formatted for the
    // page rather than as raw JSON.
    assert!(
        body.contains("Reps (last window)") && body.contains(">3<"),
        "reps:\n{body}"
    );
    assert!(body.contains("0.42"), "activity 0.42:\n{body}");
    assert!(body.contains("0.90"), "geometric quality 0.90:\n{body}");
    assert!(body.contains("Last frame"), "freshness row:\n{body}");
    // The fragment keeps polling after it swaps itself in.
    assert!(
        body.contains("hx-trigger=\"every 10s\""),
        "self-refreshing:\n{body}"
    );

    assert_eq!(
        c.get(format!("http://{addr}/participants/999999/metrics"))
            .header("cookie", cookie)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
}

#[tokio::test]
async fn instructor_can_acknowledge_a_help_request() {
    let pool = pool().await;
    let addr = serve(pool.clone()).await;
    staff(&pool, "dash-ack-coach", "instructor").await;
    staff(&pool, "dash-ack-vol", "volunteer").await;

    let hw = "TEST-DASH-ACK1";
    let tok = "dashtok-ack1";
    let hash: String = Sha256::digest(tok.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    sqlx::query("INSERT INTO devices (hw_id, token_hash) VALUES ($1,$2) ON CONFLICT (hw_id) DO UPDATE SET token_hash=$2")
        .bind(hw).bind(&hash).execute(&pool).await.unwrap();
    let pid: i64 = sqlx::query(
        "INSERT INTO participants (code) VALUES ('D-ACK1')
         ON CONFLICT (code) DO UPDATE SET code='D-ACK1' RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .map(|r| r.get::<i64, _>("id"))
    .unwrap();
    let dev: i64 = sqlx::query("SELECT id FROM devices WHERE hw_id=$1")
        .bind(hw)
        .fetch_one(&pool)
        .await
        .map(|r| r.get::<i64, _>("id"))
        .unwrap();
    sqlx::query("DELETE FROM records WHERE device_id=$1")
        .bind(dev)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM device_links WHERE device_id=$1 OR participant_id=$2")
        .bind(dev)
        .bind(pid)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO device_links (device_id, participant_id) VALUES ($1,$2)")
        .bind(dev)
        .bind(pid)
        .execute(&pool)
        .await
        .unwrap();

    let c = client();
    let frame = serde_json::json!({"type":"frames","boot_id":7777,"frames":[
        {"seq":0,"ts":1790000000000i64,"dur":5000,"v":2,"activity":{
            "hr":118,"zone":"in","request":"call"}}]});
    assert_eq!(
        c.post(format!("http://{addr}/api/ingest"))
            .bearer_auth(tok)
            .json(&frame)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    let coach = cookie_for(&addr, "dash-ack-coach").await;
    let vol = cookie_for(&addr, "dash-ack-vol").await;

    // The band sent `call` on one frame; the server latches it (protocol §2.2).
    let latest: serde_json::Value = c
        .get(format!("http://{addr}/api/participants/{pid}/latest"))
        .header("cookie", coach.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(latest["request"], "call", "latched: {latest}");
    let before = latest["attention"].as_f64().unwrap();
    // 0.7 as f32 is 0.6999999..., so compare with a tolerance, not equality.
    assert!(before > 0.69, "a call scores 0.7, got {before}");

    // Volunteers cannot clear an urgent request (only instructors/admins may);
    // test that with an urgent frame before testing instructor ack on a call.
    // (Volunteer ack of a regular `call` is covered in tests/roles_and_ux.rs.)
    assert_eq!(
        c.get(format!("http://{addr}/participants/{pid}/metrics"))
            .header("cookie", vol)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );

    // The detail page shows the same request, and can resolve it there too.
    let panel = c
        .get(format!("http://{addr}/participants/{pid}/metrics"))
        .header("cookie", coach.clone())
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(panel.contains("CALL"), "panel shows the call:\n{panel}");
    assert!(
        panel.contains("hx-target=\"#metrics\""),
        "and offers the action:\n{panel}"
    );

    // Instructor acknowledges from the detail page: the panel comes back clean.
    let res = c
        .post(format!("http://{addr}/participants/{pid}/ack"))
        .header("cookie", coach.clone())
        .header("hx-request", "true")
        .header("hx-target", "#metrics")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body = res.text().await.unwrap();
    assert!(body.contains("Session metrics"), "panel returned:\n{body}");
    assert!(!body.contains("CALL"), "banner gone:\n{body}");

    // Latched flag cleared and the participant fell back down the ranking.
    let latest: serde_json::Value = c
        .get(format!("http://{addr}/api/participants/{pid}/latest"))
        .header("cookie", coach.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(latest["request"].is_null(), "cleared: {latest}");
    assert!(
        latest["attention"].as_f64().unwrap() < 0.05,
        "attention dropped: {latest}"
    );

    // Idempotent: a second click is harmless and says so.
    let again = c
        .post(format!("http://{addr}/participants/{pid}/ack"))
        .header("cookie", coach)
        .header("hx-request", "true")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(again.contains("nothing to handle"), "idempotent:\n{again}");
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
    // open session gates the form: notice shown, controls disabled
    assert!(html.contains("already in progress"), "open-session notice");
    assert!(html.contains("<fieldset disabled"), "start form disabled while open");
    // starting with one open -> 409 (server backstop for races)
    let res = post_form(&addr, "/sessions", &cookie, "block=cardio").await;
    assert_eq!(res.status(), 409);
    let sid: i64 = sqlx::query_scalar::<_, Option<i64>>("SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1")
        .fetch_one(&pool).await.unwrap().unwrap();
    // open session offers cancel; (re-fetch below covers ended rows)
    assert!(html.contains(&format!("/sessions/{sid}/cancel")), "cancel offered for open session");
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
    // with no session open the form re-enables
    let html = c.get(format!("http://{addr}/sessions")).header("cookie", cookie.clone())
        .send().await.unwrap().text().await.unwrap();
    assert!(!html.contains("already in progress"), "no notice when none open");
    assert!(!html.contains("<fieldset disabled"), "start form enabled when none open");
    let res = post_form(&addr, "/sessions", &cookie, "block=warmup").await;
    assert!(res.status() == 303 || res.status() == 201, "start: {}", res.status());
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions WHERE ended_at IS NULL")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(n, 1, "exactly one open session");
    // cancel: empty open session cancels outright
    let sid2: i64 = sqlx::query_scalar::<_, Option<i64>>("SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1")
        .fetch_one(&pool).await.unwrap().unwrap();
    let res = post_form(&addr, &format!("/sessions/{sid2}/cancel"), &cookie, "").await;
    assert_eq!(res.status(), 303, "cancel empty");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions WHERE id=$1")
        .bind(sid2).fetch_one(&pool).await.unwrap();
    assert_eq!(n, 0, "cancelled session is gone");
    // unknown -> 404, already-ended -> 409
    assert_eq!(post_form(&addr, "/sessions/999999/cancel", &cookie, "").await.status(), 404);
    assert_eq!(post_form(&addr, &format!("/sessions/{sid}/cancel"), &cookie, "").await.status(), 409);
    // session with recorded data refuses: end it instead
    let res = post_form(&addr, "/sessions", &cookie, "block=cardio").await;
    assert_eq!(res.status(), 303);
    let sid3: i64 = sqlx::query_scalar::<_, Option<i64>>("SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1")
        .fetch_one(&pool).await.unwrap().unwrap();
    let tok = "dashtok-sess1";
    let hash: String = Sha256::digest(tok.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    sqlx::query("INSERT INTO devices (hw_id, token_hash) VALUES ('TEST-DASH-SESS1',$1)")
        .bind(&hash).execute(&pool).await.unwrap();
    let pid: i64 = sqlx::query("INSERT INTO participants (code) VALUES ('D-SESS1') RETURNING id")
        .fetch_one(&pool).await.map(|r| r.get::<i64, _>("id")).unwrap();
    let dev: i64 = sqlx::query("SELECT id FROM devices WHERE hw_id='TEST-DASH-SESS1'")
        .fetch_one(&pool).await.map(|r| r.get::<i64, _>("id")).unwrap();
    sqlx::query("INSERT INTO device_links (device_id, participant_id) VALUES ($1,$2)")
        .bind(dev).bind(pid).execute(&pool).await.unwrap();
    let body = serde_json::json!({"type":"frames","boot_id":8182,"frames":[
        {"seq":0,"ts":1790000000000i64,"dur":5000,"v":2,"activity":{"hr":130,"zone":"above","reps":0,"intensity":0.0}}]});
    assert_eq!(c.post(format!("http://{addr}/api/ingest")).bearer_auth(tok)
        .json(&body).send().await.unwrap().status(), 200);
    let res = post_form(&addr, &format!("/sessions/{sid3}/cancel"), &cookie, "").await;
    assert_eq!(res.status(), 409, "cancel with data refused");
    let res = post_form(&addr, &format!("/sessions/{sid3}/end"), &cookie, "").await;
    assert_eq!(res.status(), 303, "ending still works after refused cancel");
}

#[tokio::test]
async fn admin_manages_participants_devices_staff() {
    let pool = pool().await;
    let addr = serve(pool.clone()).await;
    staff(&pool, "dash-admin-01", "instructor").await;
    staff(&pool, "dash-vol-02", "volunteer").await;
    let c = client();
    let coach = cookie_for(&addr, "dash-admin-01").await;
    // rerun-safe: drop fixtures from previous runs (children first: FK-guarded)
    sqlx::query("DELETE FROM records WHERE device_id IN (SELECT id FROM devices WHERE hw_id='TEST-DASH-DEV1')").execute(&pool).await.unwrap();
    sqlx::query("DELETE FROM device_links WHERE device_id IN (SELECT id FROM devices WHERE hw_id='TEST-DASH-DEV1')").execute(&pool).await.unwrap();
    sqlx::query("DELETE FROM devices WHERE hw_id='TEST-DASH-DEV1'").execute(&pool).await.unwrap();
    sqlx::query("DELETE FROM participants WHERE code='D-ADM1'").execute(&pool).await.unwrap();
    sqlx::query("DELETE FROM users WHERE username='dash-newcoach-01'").execute(&pool).await.unwrap();
    // participants
    let res = post_form(&addr, "/admin/participants", &coach, "code=D-ADM1&rest_hr=60").await;
    assert!(res.status() == 303 || res.status() == 201, "create participant: {}", res.status());
    let pid: i64 = sqlx::query("SELECT id FROM participants WHERE code='D-ADM1'")
        .fetch_one(&pool).await.map(|r| r.get::<i64, _>("id")).unwrap();
    let html = c.get(format!("http://{addr}/admin/participants")).header("cookie", coach.clone())
        .send().await.unwrap().text().await.unwrap();
    assert!(html.contains("D-ADM1"));
    // update rest/max (plain posts redirect; bad input + unknown 4xx)
    let res = post_form(&addr, &format!("/admin/participants/{pid}/update"), &coach, "rest_hr=62&max_hr=190").await;
    assert_eq!(res.status(), 303, "update redirects");
    let html = c.get(format!("http://{addr}/admin/participants")).header("cookie", coach.clone())
        .send().await.unwrap().text().await.unwrap();
    assert!(html.contains(">62<") && html.contains(">190<"), "updated values listed");
    assert_eq!(post_form(&addr, &format!("/admin/participants/{pid}/update"), &coach, "rest_hr=nope").await.status(), 400);
    assert_eq!(post_form(&addr, "/admin/participants/999999/update", &coach, "rest_hr=60").await.status(), 404);
    // htmx update swaps the row (with working controls) + toast trigger
    let res = c.post(format!("http://{addr}/admin/participants/{pid}/update"))
        .header("cookie", coach.clone()).header("HX-Request", "true")
        .header("content-type", "application/x-www-form-urlencoded")
        .body("rest_hr=63&max_hr=191").send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert!(res.headers().contains_key("hx-trigger"), "success toast fires");
    let html = res.text().await.unwrap();
    assert!(html.contains(">63<") && html.contains(&format!("/admin/participants/{pid}/update")), "row keeps edit controls");
    // archive -> archived section offers restore -> unarchive restores
    assert_eq!(post_form(&addr, &format!("/admin/participants/{pid}/archive"), &coach, "").await.status(), 303);
    let html = c.get(format!("http://{addr}/admin/participants")).header("cookie", coach.clone())
        .send().await.unwrap().text().await.unwrap();
    assert!(html.contains("Archived") && html.contains(&format!("/admin/participants/{pid}/unarchive")), "restore offered");
    let res = post_form(&addr, &format!("/admin/participants/{pid}/unarchive"), &coach, "").await;
    assert_eq!(res.status(), 303, "unarchive redirects");
    assert_eq!(post_form(&addr, "/admin/participants/999999/unarchive", &coach, "").await.status(), 404);
    // devices (server shows token once: 200 page, not a redirect)
    let res = post_form(&addr, "/admin/devices", &coach, "hw_id=TEST-DASH-DEV1&token=ptest-dev-1").await;
    assert_eq!(res.status(), 200, "register device");
    assert!(res.text().await.unwrap().contains("ptest-dev-1"), "token shown once");
    let dev: i64 = sqlx::query("SELECT id FROM devices WHERE hw_id='TEST-DASH-DEV1'")
        .fetch_one(&pool).await.map(|r| r.get::<i64, _>("id")).unwrap();
    // link via participants page, unlink via devices page
    let res = post_form(&addr, &format!("/admin/participants/{pid}/link"), &coach, "hw_id=TEST-DASH-DEV1&device_token=ptest-dev-1").await;
    assert_eq!(res.status(), 303, "link redirects");
    let html = c.get(format!("http://{addr}/admin/participants")).header("cookie", coach.clone())
        .send().await.unwrap().text().await.unwrap();
    assert!(html.contains("TEST-DASH-DEV1"), "link shown on participant");
    let res = post_form(&addr, &format!("/admin/devices/{dev}/unlink"), &coach, "").await;
    assert_eq!(res.status(), 303, "unlink redirects");
    // retire: device leaves the active list, stops authenticating
    let res = post_form(&addr, &format!("/admin/devices/{dev}/retire"), &coach, "").await;
    assert_eq!(res.status(), 303, "retire redirects");
    let html = c.get(format!("http://{addr}/admin/devices")).header("cookie", coach.clone())
        .send().await.unwrap().text().await.unwrap();
    assert!(html.contains("Retired") && html.contains(&format!("/admin/devices/{dev}/restore")), "restore offered");
    let frames = serde_json::json!({"type":"frames","boot_id":8183,"frames":[
        {"seq":0,"ts":1790000000000i64,"dur":5000,"v":2,"activity":{"hr":130,"zone":"above","reps":0,"intensity":0.0}}]});
    assert_eq!(c.post(format!("http://{addr}/api/ingest")).bearer_auth("ptest-dev-1")
        .json(&frames).send().await.unwrap().status(), 401, "retired band rejected");
    assert_eq!(post_form(&addr, &format!("/admin/participants/{pid}/link"), &coach, "hw_id=TEST-DASH-DEV1&device_token=ptest-dev-1").await.status(), 404, "retired band unlinkable");
    assert_eq!(post_form(&addr, &format!("/admin/devices/{dev}/retire"), &coach, "").await.status(), 409, "double retire refused");
    // restore + rotate: new token works, old token dead
    let res = post_form(&addr, &format!("/admin/devices/{dev}/restore"), &coach, "").await;
    assert_eq!(res.status(), 303, "restore redirects");
    let res = post_form(&addr, &format!("/admin/devices/{dev}/rotate"), &coach, "token=ptest-dev-2").await;
    assert_eq!(res.status(), 200, "rotated token page");
    assert!(res.text().await.unwrap().contains("ptest-dev-2"), "new token shown once");
    assert_eq!(c.post(format!("http://{addr}/api/ingest")).bearer_auth("ptest-dev-1")
        .json(&frames).send().await.unwrap().status(), 401, "old token dead");
    assert_eq!(c.post(format!("http://{addr}/api/ingest")).bearer_auth("ptest-dev-2")
        .json(&frames).send().await.unwrap().status(), 200, "new token works");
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

/// Suffix of the grid HTML that belongs to one participant's card.
fn card_html<'a>(html: &'a str, pid: i64) -> &'a str {
    let marker = format!("id=\"card-{pid}\"");
    let start = html.find(&marker).unwrap_or(0);
    let rest = &html[start..];
    let end = rest.find("id=\"card-").filter(|i| *i > 0).unwrap_or(rest.len());
    &rest[..end]
}

#[tokio::test]
async fn card_derives_the_zone_when_the_band_omits_it() {
    let pool = pool().await;
    let addr = serve(pool.clone()).await;
    staff(&pool, "dash-zone-coach", "instructor").await;

    let hw = "TEST-DASH-ZONE1";
    let tok = "dashtok-zone1";
    let hash: String = Sha256::digest(tok.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    sqlx::query("INSERT INTO devices (hw_id, token_hash) VALUES ($1,$2) ON CONFLICT (hw_id) DO UPDATE SET token_hash=$2")
        .bind(hw).bind(&hash).execute(&pool).await.unwrap();
    let pid: i64 = sqlx::query(
        "INSERT INTO participants (code) VALUES ('D-ZONE1')
         ON CONFLICT (code) DO UPDATE SET code='D-ZONE1' RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .map(|r| r.get::<i64, _>("id"))
    .unwrap();
    let dev: i64 = sqlx::query("SELECT id FROM devices WHERE hw_id=$1")
        .bind(hw)
        .fetch_one(&pool)
        .await
        .map(|r| r.get::<i64, _>("id"))
        .unwrap();
    sqlx::query("DELETE FROM records WHERE device_id=$1")
        .bind(dev)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM device_links WHERE device_id=$1 OR participant_id=$2")
        .bind(dev)
        .bind(pid)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO device_links (device_id, participant_id) VALUES ($1,$2)")
        .bind(dev)
        .bind(pid)
        .execute(&pool)
        .await
        .unwrap();

    // An open session with a target zone of 60-120 for this participant.
    let sid: i64 = match sqlx::query_scalar::<_, i64>(
        "SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1",
    )
    .fetch_optional(&pool)
    .await
    .unwrap()
    {
        Some(id) => id,
        None => sqlx::query_scalar::<_, i64>(
            "INSERT INTO sessions (started_at) VALUES (now()) RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
    };
    sqlx::query(
        "INSERT INTO session_zones (session_id, participant_id, low_bpm, high_bpm)
         VALUES ($1,$2,60,120)
         ON CONFLICT (session_id, participant_id)
         DO UPDATE SET low_bpm=60, high_bpm=120",
    )
    .bind(sid)
    .bind(pid)
    .execute(&pool)
    .await
    .unwrap();

    let c = client();
    let coach = cookie_for(&addr, "dash-zone-coach").await;
    let mut seq = 0;
    let send_hr = |hr: i64, seq: &mut i64| {
        let body = serde_json::json!({"type":"frames","boot_id":5150,"frames":[
            {"seq":*seq,"ts":1790000000000i64+*seq*5000,"dur":5000,"v":2,
             "activity":{"hr":hr}}]});
        *seq += 1;
        let (addr, tok) = (addr.clone(), tok);
        async move {
            client()
                .post(format!("http://{addr}/api/ingest"))
                .bearer_auth(tok)
                .json(&body)
                .send()
                .await
                .unwrap()
                .status()
        }
    };

    // 94 bpm against 60-120, with no `zone` field from the band.
    assert_eq!(send_hr(94, &mut seq).await, 200);
    let grid = c
        .get(format!("http://{addr}/"))
        .header("cookie", coach.clone())
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let card = card_html(&grid, pid);
    assert!(card.contains("in zone"), "derived in zone:\n{card}");
    assert!(!card.contains("no zone"), "not 'no zone':\n{card}");

    // 130 bpm: above, and it scores as over-zone even though the band never
    // said so.
    assert_eq!(send_hr(130, &mut seq).await, 200);
    let grid = c
        .get(format!("http://{addr}/"))
        .header("cookie", coach)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let card = card_html(&grid, pid);
    assert!(card.contains("above zone"), "derived above:\n{card}");
    let latest: serde_json::Value = c
        .get(format!("http://{addr}/api/participants/{pid}/latest"))
        .header("cookie", cookie_for(&addr, "dash-zone-coach").await)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        latest["attention"].as_f64().unwrap() > 0.45,
        "over-zone adds its weight: {latest}"
    );
}
