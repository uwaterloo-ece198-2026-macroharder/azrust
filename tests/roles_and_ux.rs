// End-to-end tests for admin/instructor/volunteer roles, password changes,
// session review & export, volunteer help-call banners, and participant/device
// lifecycle fixes.
// Requires TEST_DATABASE_URL (or postgres://anson@127.0.0.1:5432/azrust_test).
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

async fn serve(pool: sqlx::PgPool) -> String {
    let mut st = AppState::new(pool);
    st.turnstile = Verifier::disabled();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(axum::serve(listener, router(st)).into_future());
    addr
}

async fn upsert_staff(pool: &sqlx::PgPool, username: &str, pw: &str, role: &str) -> i64 {
    let hash = password::hash(pw).unwrap();
    sqlx::query_scalar(
        "INSERT INTO users (username, password_hash, role) VALUES ($1,$2,$3)
         ON CONFLICT (username) DO UPDATE SET password_hash=$2, role=$3
         RETURNING id",
    )
    .bind(username)
    .bind(&hash)
    .bind(role)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn login_cookie(addr: &str, user: &str, pw: &str) -> Result<String, u16> {
    let res = client()
        .post(format!("http://{addr}/login"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(format!("username={user}&password={pw}&turnstile_token=x"))
        .send()
        .await
        .unwrap();
    if res.status() != 303 {
        return Err(res.status().as_u16());
    }
    Ok(res
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .trim()
        .to_string())
}

async fn post_form(addr: &str, path: &str, cookie: &str, body: &str) -> reqwest::Response {
    client()
        .post(format!("http://{addr}{path}"))
        .header("cookie", cookie)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body.to_string())
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn admin_role_controls_staff_and_password_resets() {
    let pool = pool().await;
    let addr = serve(pool.clone()).await;
    let c = client();

    let admin_id = upsert_staff(&pool, "ux-admin-01", "admin-pw-1", "admin").await;
    let coach_id = upsert_staff(&pool, "ux-coach-01", "coach-pw-1", "instructor").await;
    let vol_id = upsert_staff(&pool, "ux-vol-01", "vol-pw-1", "volunteer").await;

    let admin_cookie = login_cookie(&addr, "ux-admin-01", "admin-pw-1").await.unwrap();
    let coach_cookie = login_cookie(&addr, "ux-coach-01", "coach-pw-1").await.unwrap();
    let vol_cookie = login_cookie(&addr, "ux-vol-01", "vol-pw-1").await.unwrap();

    // Admin sees full dashboard + staff controls.
    let res = c
        .get(format!("http://{addr}/admin/staff"))
        .header("cookie", admin_cookie.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let html = res.text().await.unwrap();
    assert!(html.contains("Reset password"), "admin sees reset control:\n{html}");

    // Instructor cannot create an admin, change roles, reset passwords, or delete staff.
    assert_eq!(
        post_form(&addr, "/admin/staff", &coach_cookie, "username=ux-nope-adm&password=pw123456&role=admin")
            .await
            .status(),
        403
    );
    assert_eq!(
        post_form(&addr, &format!("/admin/staff/{vol_id}/role"), &coach_cookie, "role=instructor")
            .await
            .status(),
        403
    );
    assert_eq!(
        post_form(&addr, &format!("/admin/staff/{vol_id}/password"), &coach_cookie, "password=newpw123")
            .await
            .status(),
        403
    );
    assert_eq!(
        post_form(&addr, &format!("/admin/staff/{vol_id}/delete"), &coach_cookie, "")
            .await
            .status(),
        403
    );

    // Volunteer cannot reach /admin/staff or /sessions, but CAN reach /account.
    assert_eq!(
        c.get(format!("http://{addr}/admin/staff"))
            .header("cookie", vol_cookie.clone())
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        c.get(format!("http://{addr}/account"))
            .header("cookie", vol_cookie.clone())
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Volunteer self-service password change: wrong current pw rejected, valid succeeds,
    // other sessions revoked while current session stays valid.
    let vol_other_session = login_cookie(&addr, "ux-vol-01", "vol-pw-1").await.unwrap();
    assert_eq!(
        post_form(
            &addr,
            "/account/password",
            &vol_cookie,
            "current_password=wrong&new_password=newvol99&confirm_password=newvol99",
        )
        .await
        .status(),
        401
    );
    assert_eq!(
        post_form(
            &addr,
            "/account/password",
            &vol_cookie,
            "current_password=vol-pw-1&new_password=short&confirm_password=short",
        )
        .await
        .status(),
        400
    );
    let res = post_form(
        &addr,
        "/account/password",
        &vol_cookie,
        "current_password=vol-pw-1&new_password=newvol99&confirm_password=newvol99",
    )
    .await;
    assert_eq!(res.status(), 303);
    // Current session stays valid; other session was revoked.
    assert_eq!(
        c.get(format!("http://{addr}/volunteer"))
            .header("cookie", vol_cookie.clone())
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        c.get(format!("http://{addr}/volunteer"))
            .header("cookie", vol_other_session)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert!(login_cookie(&addr, "ux-vol-01", "vol-pw-1").await.is_err());
    assert!(login_cookie(&addr, "ux-vol-01", "newvol99").await.is_ok());

    // Admin resets instructor's password -> old instructor session is immediately revoked.
    let res = post_form(
        &addr,
        &format!("/admin/staff/{coach_id}/password"),
        &admin_cookie,
        "password=coach-pw-2",
    )
    .await;
    assert_eq!(res.status(), 303);
    let revoked = c
        .get(format!("http://{addr}/admin/staff"))
        .header("cookie", coach_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), 303);
    assert_eq!(revoked.headers().get("location").unwrap(), "/login");
    assert!(login_cookie(&addr, "ux-coach-01", "coach-pw-2").await.is_ok());

    // Admin promotes volunteer -> instructor, then deletes a disposable staff user.
    let res = post_form(
        &addr,
        &format!("/admin/staff/{vol_id}/role"),
        &admin_cookie,
        "role=instructor",
    )
    .await;
    assert_eq!(res.status(), 303);
    let role: String = sqlx::query_scalar("SELECT role FROM users WHERE id=$1")
        .bind(vol_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(role, "instructor");

    // Admin cannot delete themselves.
    assert_eq!(
        post_form(&addr, &format!("/admin/staff/{admin_id}/delete"), &admin_cookie, "")
            .await
            .status(),
        400
    );

    // Disposable staff user can be removed cleanly.
    let temp_id = upsert_staff(&pool, "ux-temp-01", "temppw123", "volunteer").await;
    assert_eq!(
        post_form(&addr, &format!("/admin/staff/{temp_id}/delete"), &admin_cookie, "")
            .await
            .status(),
        303
    );
}

#[tokio::test]
async fn archiving_participant_unlinks_device_and_vitals_are_validated() {
    let pool = pool().await;
    let addr = serve(pool.clone()).await;
    upsert_staff(&pool, "ux-adm-p", "pw-123456", "instructor").await;
    let cookie = login_cookie(&addr, "ux-adm-p", "pw-123456").await.unwrap();

    // Invalid HR vitals rejected.
    assert_eq!(
        post_form(&addr, "/admin/participants", &cookie, "code=UX-BAD1&rest_hr=150&max_hr=120")
            .await
            .status(),
        400
    );
    assert_eq!(
        post_form(&addr, "/admin/participants", &cookie, "code=UX-BAD2&rest_hr=-5")
            .await
            .status(),
        400
    );

    // Create two participants + one device, link first, archive first -> band is freed!
    let p1: i64 = sqlx::query_scalar(
        "INSERT INTO participants (code) VALUES ('UX-ARC1')
         ON CONFLICT (code) DO UPDATE SET archived_at = NULL RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let p2: i64 = sqlx::query_scalar(
        "INSERT INTO participants (code) VALUES ('UX-ARC2')
         ON CONFLICT (code) DO UPDATE SET archived_at = NULL RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let tok = "ux-arc-tok";
    let hash: String = Sha256::digest(tok.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let dev: i64 = sqlx::query(
        "INSERT INTO devices (hw_id, token_hash) VALUES ('UX-DEV-ARC1', $1)
         ON CONFLICT (hw_id) DO UPDATE SET token_hash=$1, retired_at=NULL RETURNING id",
    )
    .bind(&hash)
    .fetch_one(&pool)
    .await
    .map(|r| r.get::<i64, _>("id"))
    .unwrap();
    sqlx::query("DELETE FROM device_links WHERE device_id=$1 OR participant_id IN ($2,$3)")
        .bind(dev)
        .bind(p1)
        .bind(p2)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO device_links (device_id, participant_id) VALUES ($1,$2)")
        .bind(dev)
        .bind(p1)
        .execute(&pool)
        .await
        .unwrap();

    assert_eq!(
        post_form(&addr, &format!("/admin/participants/{p1}/archive"), &cookie, "")
            .await
            .status(),
        303
    );
    // Band must now be free to link to p2!
    let res = post_form(
        &addr,
        &format!("/admin/participants/{p2}/link"),
        &cookie,
        "hw_id=UX-DEV-ARC1&device_token=ux-arc-tok",
    )
    .await;
    assert_eq!(res.status(), 303, "freed band links to p2");
}

#[tokio::test]
async fn volunteer_can_ack_call_not_urgent_and_band_gets_help_ack_cue() {
    let pool = pool().await;
    let addr = serve(pool.clone()).await;
    upsert_staff(&pool, "ux-vol-ack", "volpw123", "volunteer").await;
    upsert_staff(&pool, "ux-inst-ack", "instpw123", "instructor").await;
    let vol_cookie = login_cookie(&addr, "ux-vol-ack", "volpw123").await.unwrap();
    let inst_cookie = login_cookie(&addr, "ux-inst-ack", "instpw123").await.unwrap();
    let c = client();

    let pid: i64 = sqlx::query_scalar(
        "INSERT INTO participants (code) VALUES ('UX-ACK1')
         ON CONFLICT (code) DO UPDATE SET archived_at = NULL RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let tok = "ux-ack-tok";
    let hash: String = Sha256::digest(tok.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let dev: i64 = sqlx::query(
        "INSERT INTO devices (hw_id, token_hash) VALUES ('UX-DEV-ACK1', $1)
         ON CONFLICT (hw_id) DO UPDATE SET token_hash=$1, retired_at=NULL RETURNING id",
    )
    .bind(&hash)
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

    // 1. Participant sends a regular "call" -> volunteer CAN mark it handled,
    //    and the band receives `cue` `help_ack`.
    let call_pkt = serde_json::json!({"type": "frames", "boot_id": 9101, "frames": [
        {"seq": 0, "ts": 1790000000000i64, "dur": 5000, "v": 2,
         "activity": {"hr": 110, "zone": "in", "request": "call"}}
    ]});
    assert_eq!(
        c.post(format!("http://{addr}/api/ingest"))
            .bearer_auth(tok)
            .json(&call_pkt)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let vol_html = c
        .get(format!("http://{addr}/volunteer"))
        .header("cookie", &vol_cookie)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        vol_html.contains(&format!("/participants/{pid}/ack")),
        "volunteer list shows Handled action on regular call"
    );
    let ack_res = post_form(&addr, &format!("/participants/{pid}/ack"), &vol_cookie, "").await;
    assert_eq!(ack_res.status(), 303, "volunteer can ack regular call");

    let cmds: serde_json::Value = c
        .get(format!("http://{addr}/api/device/commands"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        cmds["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|cmd| cmd["cmd"] == "cue" && cmd["kind"] == "help_ack"),
        "band receives help_ack cue: {cmds}"
    );

    // 2. Participant sends "urgent" -> volunteer gets 403, instructor succeeds
    //    and band receives `help_ack`.
    let urg_pkt = serde_json::json!({"type": "frames", "boot_id": 9101, "frames": [
        {"seq": 1, "ts": 1790000005000i64, "dur": 5000, "v": 2,
         "activity": {"hr": 150, "zone": "above", "request": "urgent"}}
    ]});
    assert_eq!(
        c.post(format!("http://{addr}/api/ingest"))
            .bearer_auth(tok)
            .json(&urg_pkt)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let vol_deny = post_form(&addr, &format!("/participants/{pid}/ack"), &vol_cookie, "").await;
    assert_eq!(vol_deny.status(), 403, "volunteer must NOT ack urgent");

    let inst_ok = post_form(&addr, &format!("/participants/{pid}/ack"), &inst_cookie, "").await;
    assert_eq!(inst_ok.status(), 303, "instructor can ack urgent");
    let cmds2: serde_json::Value = c
        .get(format!("http://{addr}/api/device/commands"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        cmds2["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|cmd| cmd["cmd"] == "cue" && cmd["kind"] == "help_ack"),
        "band receives help_ack cue after instructor ack: {cmds2}"
    );
}

#[tokio::test]
async fn session_notes_and_block_transitions_appear_in_review_records_and_exports() {
    let pool = pool().await;
    let addr = serve(pool.clone()).await;
    let uid = upsert_staff(&pool, "ux-notes-inst", "notespw123", "instructor").await;
    let cookie = login_cookie(&addr, "ux-notes-inst", "notespw123").await.unwrap();
    let c = client();

    // Ensure a clean open session for this test.
    sqlx::query("UPDATE sessions SET ended_at = now() WHERE ended_at IS NULL")
        .execute(&pool)
        .await
        .unwrap();
    let _ = uid;
    assert_eq!(
        post_form(&addr, "/sessions", &cookie, "block=warmup&notes=Initial+plan")
            .await
            .status(),
        303
    );
    let sid: i64 = sqlx::query_scalar("SELECT id FROM sessions WHERE ended_at IS NULL LIMIT 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        post_form(&addr, &format!("/sessions/{sid}/block"), &cookie, "block=cardio")
            .await
            .status(),
        303
    );
    assert_eq!(
        post_form(
            &addr,
            &format!("/sessions/{sid}/notes"),
            &cookie,
            "notes=Great+energy+in+cardio+block",
        )
        .await
        .status(),
        303
    );

    // JSON export includes saved notes and both phase transitions.
    let exp_json: serde_json::Value = c
        .get(format!("http://{addr}/api/sessions/{sid}/export?format=json"))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(exp_json["notes"], "Great energy in cardio block");
    let blocks = exp_json["blocks"].as_array().expect("blocks array present");
    assert!(blocks.len() >= 2, "recorded warmup -> cardio transitions: {blocks:?}");
    assert_eq!(blocks[0]["block"], "warmup");
    assert_eq!(blocks[1]["block"], "cardio");

    // Review page renders both the phase timeline and saved notes.
    let html = c
        .get(format!("http://{addr}/sessions/{sid}"))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(html.contains("Session phase timeline"), "phase timeline rendered");
    assert!(html.contains("Great energy in cardio block"), "server-saved notes rendered");
}
