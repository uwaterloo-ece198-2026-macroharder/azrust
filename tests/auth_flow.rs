// Auth foundation tests: passwords, tokens, Turnstile gating,
// participant register/login/logout, staff login/logout.
// Requires TEST_DATABASE_URL (default postgres://anson@127.0.0.1:5432/azrust_test).
use axum::body::Body;
use axum::http::{Request, StatusCode};
use ece198_macroharder_azrust::auth::{password, tokens, turnstile::Verifier};
use ece198_macroharder_azrust::routes::router;
use ece198_macroharder_azrust::{db, state::AppState};
use tower::ServiceExt;

static MIGRATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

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

async fn app(verifier: Verifier) -> (axum::Router, sqlx::PgPool) {
    let pool = pool().await;
    let mut st = AppState::new(pool.clone());
    st.turnstile = verifier;
    (router(st), pool)
}

async fn staff(pool: &sqlx::PgPool, username: &str, role: &str) {    let hash = password::hash("secret-pw").unwrap();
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

/// Rerun-safe: drop a previous run's account (tokens cascade, participant
/// code rows are orphaned but codes are random per register).
async fn fresh(pool: &sqlx::PgPool, username: &str) {
    sqlx::query("DELETE FROM users WHERE username=$1")
        .bind(username)
        .execute(pool)
        .await
        .unwrap();
}

async fn req(
    app: axum::Router,
    method: &str,
    uri: &str,
    headers: Vec<(&str, String)>,
    body: Vec<u8>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut b = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        b = b.header(k, v);
    }
    let res = app.oneshot(b.body(Body::from(body)).unwrap()).await.unwrap();
    let (parts, body) = res.into_parts();
    let bytes = axum::body::to_bytes(body, 1024 * 1024).await.unwrap().to_vec();
    (parts.status, parts.headers, bytes)
}

fn set_session(headers: &axum::http::HeaderMap) -> String {
    let sc = headers
        .get("set-cookie")
        .expect("set-cookie present")
        .to_str()
        .unwrap()
        .to_string();
    sc.split(';').next().unwrap().trim().to_string()
}

#[test]
fn password_roundtrip_and_wrong_rejected() {
    let h = password::hash("correct horse").unwrap();
    assert!(password::verify(&h, "correct horse"));
    assert!(!password::verify(&h, "wrong"));
    assert_ne!(h, password::hash("correct horse").unwrap(), "salts differ");
}

#[test]
fn empty_password_rejected() {
    assert!(password::hash("").is_err());
}

#[tokio::test]
async fn token_create_lookup_revoke() {
    let pool = pool().await;
    staff(&pool, "tok-user-01", "instructor").await;
    let uid: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username='tok-user-01'")
        .fetch_one(&pool)
        .await
        .unwrap();
    let (plain, hash) = tokens::generate();
    let exp = tokens::create(&pool, uid, tokens::TokenKind::App, &hash)
        .await
        .unwrap();
    assert!(exp > chrono::Utc::now());
    let found = tokens::lookup(&pool, &hash).await.unwrap().expect("found");
    assert_eq!(found.username, "tok-user-01");
    assert_eq!(found.role, "instructor");
    let _ = plain;
    tokens::revoke(&pool, &hash).await.unwrap();
    assert!(tokens::lookup(&pool, &hash).await.unwrap().is_none());
}

#[tokio::test]
async fn turnstile_disabled_accepts_anything() {
    let v = Verifier::disabled();
    assert!(v.verify("whatever", "login", None).await.is_ok());
}

#[tokio::test]
async fn turnstile_enabled_rejects_empty_without_network() {
    let v = Verifier::live(String::new());
    assert!(v.verify("", "login", None).await.is_err());
}

#[tokio::test]
async fn turnstile_live_rejects_when_hostnames_unconfigured() {
    // Fail-closed without a network call: secret set but no hostname
    // allowlist (or an oversized token) must reject.
    let v = Verifier::live("some-secret".to_string());
    assert!(v.verify("some-token", "login", None).await.is_err());
    let long = "x".repeat(2049);
    assert!(v.verify(&long, "login", None).await.is_err());
}

#[tokio::test]
async fn register_creates_participant_and_token() {
    let (app, pool) = app(Verifier::disabled()).await;
    fresh(&pool, "reg-01").await;
    let body = serde_json::json!({"username":"reg-01","password":"pw-01","turnstile_token":"x"});
    let (s, _, b) = req(
        app,
        "POST",
        "/api/auth/register",
        vec![("content-type", "application/json".into())],
        serde_json::to_vec(&body).unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let v: serde_json::Value = serde_json::from_slice(&b).unwrap();
    assert!(v["token"].as_str().unwrap().len() >= 32);
    let code: String = sqlx::query_scalar(
        "SELECT p.code FROM participants p JOIN users u ON u.id=p.user_id WHERE u.username='reg-01'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(code.starts_with("P-"));
}

#[tokio::test]
async fn register_duplicate_username_409() {
    let (app, pool) = app(Verifier::disabled()).await;
    fresh(&pool, "reg-dup").await;
    let body = serde_json::json!({"username":"reg-dup","password":"pw","turnstile_token":"x"});
    let bytes = serde_json::to_vec(&body).unwrap();
    let (s1, _, _) = req(
        app.clone(),
        "POST",
        "/api/auth/register",
        vec![("content-type", "application/json".into())],
        bytes.clone(),
    )
    .await;
    assert_eq!(s1, StatusCode::CREATED);
    let (s2, _, b2) = req(
        app,
        "POST",
        "/api/auth/register",
        vec![("content-type", "application/json".into())],
        bytes,
    )
    .await;
    assert_eq!(s2, StatusCode::CONFLICT);
    let e: serde_json::Value = serde_json::from_slice(&b2).unwrap();
    assert_eq!(e["code"], "conflict");
}

#[tokio::test]
async fn register_requires_turnstile_when_enabled() {
    let (app, _) = app(Verifier::live(String::new())).await;
    let body = serde_json::json!({"username":"reg-ts","password":"pw","turnstile_token":""});
    let (s, _, b) = req(
        app,
        "POST",
        "/api/auth/register",
        vec![("content-type", "application/json".into())],
        serde_json::to_vec(&body).unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let e: serde_json::Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(e["code"], "bad_request");
}

#[tokio::test]
async fn app_login_logout_flow() {
    let (app, pool) = app(Verifier::disabled()).await;
    fresh(&pool, "app-01").await;
    let reg = serde_json::json!({"username":"app-01","password":"pw-01","turnstile_token":"x"});
    let (s, _, _) = req(
        app.clone(),
        "POST",
        "/api/auth/register",
        vec![("content-type", "application/json".into())],
        serde_json::to_vec(&reg).unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let login = serde_json::json!({"username":"app-01","password":"pw-01","turnstile_token":"x"});
    let (s, _, b) = req(
        app.clone(),
        "POST",
        "/api/auth/login",
        vec![("content-type", "application/json".into())],
        serde_json::to_vec(&login).unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let token = serde_json::from_slice::<serde_json::Value>(&b)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let (s, _, _) = req(
        app.clone(),
        "POST",
        "/api/auth/logout",
        vec![("authorization", format!("Bearer {token}"))],
        vec![],
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _, _) = req(
        app,
        "POST",
        "/api/auth/logout",
        vec![("authorization", format!("Bearer {token}"))],
        vec![],
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn staff_login_sets_cookie_and_role_redirect() {
    let (app, _) = app(Verifier::disabled()).await;
    let pool = pool().await;
    staff(&pool, "coach-01", "instructor").await;
    staff(&pool, "helper-01", "volunteer").await;
    let form = |u: &str| format!("username={u}&password=secret-pw&turnstile_token=x").into_bytes();
    let (s, h, _) = req(
        app.clone(),
        "POST",
        "/login",
        vec![("content-type", "application/x-www-form-urlencoded".into())],
        form("coach-01"),
    )
    .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(set_session(&h).starts_with("session="));
    assert_eq!(h.get("location").unwrap(), "/");
    let (s, h, _) = req(
        app,
        "POST",
        "/login",
        vec![("content-type", "application/x-www-form-urlencoded".into())],
        form("helper-01"),
    )
    .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert_eq!(h.get("location").unwrap(), "/volunteer");
}

#[tokio::test]
async fn staff_login_rejects_bad_password_and_participants() {
    let (app, pool) = app(Verifier::disabled()).await;
    staff(&pool, "coach-02", "instructor").await;
    let bad = "username=coach-02&password=nope&turnstile_token=x".as_bytes().to_vec();
    let (s, _, _) = req(
        app.clone(),
        "POST",
        "/login",
        vec![("content-type", "application/x-www-form-urlencoded".into())],
        bad,
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // participants must use the app endpoints, not the browser login
    fresh(&pool, "part-99").await;
    let reg = serde_json::json!({"username":"part-99","password":"pw","turnstile_token":"x"});
    req(
        app.clone(),
        "POST",
        "/api/auth/register",
        vec![("content-type", "application/json".into())],
        serde_json::to_vec(&reg).unwrap(),
    )
    .await;
    let p = "username=part-99&password=pw&turnstile_token=x".as_bytes().to_vec();
    let (s, _, _) = req(
        app,
        "POST",
        "/login",
        vec![("content-type", "application/x-www-form-urlencoded".into())],
        p,
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn staff_login_htmx_failure_swaps_banner_with_200() {
    // htmx only swaps 2xx bodies: a failed htmx login must come back 200
    // carrying the re-rendered page + error banner, or the user sees
    // nothing change (error only in the devtools console).
    let (app, pool) = app(Verifier::disabled()).await;
    staff(&pool, "coach-htmx", "instructor").await;
    let bad = "username=coach-htmx&password=nope&turnstile_token=x"
        .as_bytes()
        .to_vec();
    let (s, _, b) = req(
        app,
        "POST",
        "/login",
        vec![
            ("content-type", "application/x-www-form-urlencoded".into()),
            ("hx-request", "true".into()),
        ],
        bad,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(String::from_utf8_lossy(&b).contains("Invalid username or password"));
}

#[tokio::test]
async fn staff_logout_revokes_session() {
    let (app, pool) = app(Verifier::disabled()).await;
    staff(&pool, "coach-03", "instructor").await;
    let form = "username=coach-03&password=secret-pw&turnstile_token=x".as_bytes().to_vec();
    let (_, h, _) = req(
        app.clone(),
        "POST",
        "/login",
        vec![("content-type", "application/x-www-form-urlencoded".into())],
        form,
    )
    .await;
    let cookie = set_session(&h);
    let (s, h2, _) = req(
        app,
        "POST",
        "/logout",
        vec![("cookie", cookie.clone())],
        vec![],
    )
    .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(h2.get("set-cookie").unwrap().to_str().unwrap().contains("Max-Age=0"));
    // our session token is gone; other tests' sessions are untouched
    let ours: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM auth_tokens t JOIN users u ON u.id=t.user_id WHERE u.username='coach-03'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(ours, 0);
}
