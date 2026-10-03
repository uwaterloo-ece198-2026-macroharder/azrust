// Participant app + admin-link tests: /api/me, /api/me/assignment,
// /api/links, /api/account, /admin/links.
// Requires TEST_DATABASE_URL (default postgres://anson@127.0.0.1:5432/azrust_test).
use ece198_macroharder_azrust::auth::{password, turnstile::Verifier};
use ece198_macroharder_azrust::routes::router;
use ece198_macroharder_azrust::state::AppState;
use ece198_macroharder_azrust::db;
use sha2::{Digest, Sha256};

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

async fn fresh_user(pool: &sqlx::PgPool, username: &str) {
    sqlx::query("DELETE FROM users WHERE username=$1")
        .bind(username).execute(pool).await.unwrap();
}

async fn register(addr: &str, username: &str) -> String {
    let c = client();
    let body = serde_json::json!({"username":username,"password":"pw-01","turnstile_token":"x"});
    let res = c.post(format!("http://{addr}/api/auth/register"))
        .json(&body).send().await.unwrap();
    let status = res.status();
    let bytes = res.bytes().await.unwrap();
    if status != 201 {
        panic!(
            "{username} registers: status={status} body={}",
            String::from_utf8_lossy(&bytes)
        );
    }
    serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["token"]
        .as_str().unwrap().to_string()
}

async fn mkdevice(pool: &sqlx::PgPool, hw: &str, token: &str) {
    let hash: String = Sha256::digest(token.as_bytes())
        .iter().map(|b| format!("{b:02x}")).collect();
    sqlx::query(
        "INSERT INTO devices (hw_id, token_hash) VALUES ($1,$2)
         ON CONFLICT (hw_id) DO UPDATE SET token_hash=$2",
    )
    .bind(hw).bind(&hash).execute(pool).await.unwrap();
    sqlx::query("DELETE FROM device_links WHERE device_id=(SELECT id FROM devices WHERE hw_id=$1)")
        .bind(hw).execute(pool).await.unwrap();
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

#[tokio::test]
async fn me_shows_profile_and_null_device() {
    let (addr, pool) = app().await;
    fresh_user(&pool, "me-01").await;
    let tok = register(&addr, "me-01").await;
    let res = client().get(format!("http://{addr}/api/me"))
        .bearer_auth(&tok).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let v: serde_json::Value = res.json().await.unwrap();
    assert_eq!(v["username"], "me-01");
    assert!(v["code"].as_str().unwrap().starts_with("P-"));
    assert!(v["device"].is_null());
    // no token -> 401, garbage -> 401
    assert_eq!(client().get(format!("http://{addr}/api/me")).send().await.unwrap().status(), 401);
    assert_eq!(client().get(format!("http://{addr}/api/me")).bearer_auth("nope")
        .send().await.unwrap().status(), 401);
}

#[tokio::test]
async fn link_unlink_flow() {
    let (addr, pool) = app().await;
    fresh_user(&pool, "link-01").await;
    mkdevice(&pool, "TEST-P-LINK1", "plink-1").await;
    let tok = register(&addr, "link-01").await;
    let c = client();
    let post_link = |body: serde_json::Value| {
        let c = client();
        let tok = tok.clone();
        let addr = addr.clone();
        async move {
            c.post(format!("http://{addr}/api/links")).bearer_auth(tok).json(&body)
                .send().await.unwrap()
        }
    };
    let body = serde_json::json!({"hw_id":"TEST-P-LINK1","device_token":"plink-1"});
    assert_eq!(post_link(body.clone()).await.status(), 201);
    // duplicate -> 409
    assert_eq!(post_link(body).await.status(), 409);
    // me shows the link
    let v: serde_json::Value = c.get(format!("http://{addr}/api/me")).bearer_auth(&tok)
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(v["device"]["hw_id"], "TEST-P-LINK1");
    // unlink -> 200, device gone from profile, second unlink -> 404
    let res = c.post(format!("http://{addr}/api/links/unlink")).bearer_auth(&tok)
        .send().await.unwrap();
    assert_eq!(res.status(), 200);
    let v: serde_json::Value = c.get(format!("http://{addr}/api/me")).bearer_auth(&tok)
        .send().await.unwrap().json().await.unwrap();
    assert!(v["device"].is_null());
    let res = c.post(format!("http://{addr}/api/links/unlink")).bearer_auth(&tok)
        .send().await.unwrap();
    assert_eq!(res.status(), 404);
}

#[tokio::test]
async fn link_rejects_unknown_wrong_and_taken() {
    let (addr, pool) = app().await;
    fresh_user(&pool, "link-02").await;
    fresh_user(&pool, "link-03").await;
    mkdevice(&pool, "TEST-P-LINK2", "plink-2").await;
    let t2 = register(&addr, "link-02").await;
    let t3 = register(&addr, "link-03").await;
    let c = client();
    // unknown hw -> 404
    let res = c.post(format!("http://{addr}/api/links")).bearer_auth(&t2)
        .json(&serde_json::json!({"hw_id":"NOPE","device_token":"x"})).send().await.unwrap();
    assert_eq!(res.status(), 404);
    // wrong token -> 401
    let res = c.post(format!("http://{addr}/api/links")).bearer_auth(&t2)
        .json(&serde_json::json!({"hw_id":"TEST-P-LINK2","device_token":"wrong"})).send().await.unwrap();
    assert_eq!(res.status(), 401);
    // link ok, then another participant cannot take the device -> 409
    let res = c.post(format!("http://{addr}/api/links")).bearer_auth(&t2)
        .json(&serde_json::json!({"hw_id":"TEST-P-LINK2","device_token":"plink-2"})).send().await.unwrap();
    assert_eq!(res.status(), 201);
    let res = c.post(format!("http://{addr}/api/links")).bearer_auth(&t3)
        .json(&serde_json::json!({"hw_id":"TEST-P-LINK2","device_token":"plink-2"})).send().await.unwrap();
    assert_eq!(res.status(), 409);
    // and t3 cannot link a second device while... t3 has none; link another -> ok then 409 on third
    mkdevice(&pool, "TEST-P-LINK3", "plink-3").await;
    mkdevice(&pool, "TEST-P-LINK4", "plink-4").await;
    let res = c.post(format!("http://{addr}/api/links")).bearer_auth(&t3)
        .json(&serde_json::json!({"hw_id":"TEST-P-LINK3","device_token":"plink-3"})).send().await.unwrap();
    assert_eq!(res.status(), 201);
    let res = c.post(format!("http://{addr}/api/links")).bearer_auth(&t3)
        .json(&serde_json::json!({"hw_id":"TEST-P-LINK4","device_token":"plink-4"})).send().await.unwrap();
    assert_eq!(res.status(), 409);
}

#[tokio::test]
async fn my_assignment_null_then_set() {
    let (addr, pool) = app().await;
    fresh_user(&pool, "asg-01").await;
    let tok = register(&addr, "asg-01").await;
    let c = client();
    let v: serde_json::Value = c.get(format!("http://{addr}/api/me/assignment")).bearer_auth(&tok)
        .send().await.unwrap().json().await.unwrap();
    assert!(v.is_null());
    // assignment via SQL (assign endpoints tested elsewhere)
    let sid: i64 = sqlx::query_scalar::<_, Option<i64>>("SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1")
        .fetch_one(&pool).await.unwrap().unwrap_or(1);
    let pid: i64 = sqlx::query_scalar("SELECT p.id FROM participants p JOIN users u ON u.id=p.user_id WHERE u.username='asg-01'")
        .fetch_one(&pool).await.unwrap();
    staff(&pool, "asg-coach-01", "instructor").await;
    let coach: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username='asg-coach-01'")
        .fetch_one(&pool).await.unwrap();
    sqlx::query("INSERT INTO assignments (session_id, participant_id, exercise, target_reps, assigned_by) VALUES ($1,$2,'cardio',12,$3)")
        .bind(sid).bind(pid).bind(coach).execute(&pool).await.unwrap();
    let v: serde_json::Value = c.get(format!("http://{addr}/api/me/assignment")).bearer_auth(&tok)
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(v["exercise"], "cardio");
    assert_eq!(v["target_reps"], 12);
}

#[tokio::test]
async fn delete_account_unlinks_and_revokes() {
    let (addr, pool) = app().await;
    fresh_user(&pool, "bye-01").await;
    mkdevice(&pool, "TEST-P-BYE1", "pbye-1").await;
    let tok = register(&addr, "bye-01").await;
    let c = client();
    let res = c.post(format!("http://{addr}/api/links")).bearer_auth(&tok)
        .json(&serde_json::json!({"hw_id":"TEST-P-BYE1","device_token":"pbye-1"})).send().await.unwrap();
    assert_eq!(res.status(), 201);
    let res = c.delete(format!("http://{addr}/api/account")).bearer_auth(&tok)
        .send().await.unwrap();
    assert_eq!(res.status(), 204);
    // token dead, device link closed, user gone
    assert_eq!(c.get(format!("http://{addr}/api/me")).bearer_auth(&tok)
        .send().await.unwrap().status(), 401);
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM device_links l JOIN devices d ON d.id=l.device_id
         WHERE d.hw_id='TEST-P-BYE1' AND l.unlinked_at IS NULL")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn admin_link_override() {
    let (addr, pool) = app().await;
    staff(&pool, "adm-coach-01", "instructor").await;
    staff(&pool, "adm-vol-01", "volunteer").await;
    fresh_user(&pool, "adm-part-01").await;
    mkdevice(&pool, "TEST-P-ADM1", "padm-1").await;
    let _ = register(&addr, "adm-part-01").await;
    let pid: i64 = sqlx::query_scalar("SELECT p.id FROM participants p JOIN users u ON u.id=p.user_id WHERE u.username='adm-part-01'")
        .fetch_one(&pool).await.unwrap();
    let c = client();
    let cookie = coach_cookie(&addr, "adm-coach-01").await;
    let body = serde_json::json!({"participant_id":pid,"hw_id":"TEST-P-ADM1","device_token":"padm-1"});
    let res = c.post(format!("http://{addr}/admin/links")).header("cookie", cookie.clone())
        .json(&body).send().await.unwrap();
    assert_eq!(res.status(), 201);
    // duplicate -> 409
    let res = c.post(format!("http://{addr}/admin/links")).header("cookie", cookie.clone())
        .json(&body).send().await.unwrap();
    assert_eq!(res.status(), 409);
    // volunteer -> 403, anonymous -> 401
    let vol = coach_cookie(&addr, "adm-vol-01").await;
    let res = c.post(format!("http://{addr}/admin/links")).header("cookie", vol)
        .json(&body).send().await.unwrap();
    assert_eq!(res.status(), 403);
    let res = c.post(format!("http://{addr}/admin/links")).json(&body).send().await.unwrap();
    assert_eq!(res.status(), 401);
    // admin unlink by device
    let dev: i64 = sqlx::query_scalar("SELECT id FROM devices WHERE hw_id='TEST-P-ADM1'")
        .fetch_one(&pool).await.unwrap();
    let res = c.post(format!("http://{addr}/admin/links/unlink")).header("cookie", cookie)
        .json(&serde_json::json!({"device_id":dev})).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let res = c.post(format!("http://{addr}/admin/links/unlink")).header("cookie", coach_cookie(&addr, "adm-coach-01").await)
        .json(&serde_json::json!({"device_id":dev})).send().await.unwrap();
    assert_eq!(res.status(), 404);
}
