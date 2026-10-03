// HTTP route tests: POST /api/ingest (+ GET /health, GET /api/time).
// Requires TEST_DATABASE_URL (default postgres://anson@127.0.0.1:5432/azrust_test).
use axum::body::Body;
use axum::http::{Request, StatusCode};
use ece198_macroharder_azrust::routes::router;
use ece198_macroharder_azrust::{db, state::AppState};
use sha2::{Digest, Sha256};
use sqlx::Row;
use tower::ServiceExt;

static MIGRATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

async fn app() -> (axum::Router, sqlx::PgPool) {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://anson@127.0.0.1:5432/azrust_test".to_string());
    let pool = db::pool_with_max(&url, 2).await.expect("connect test db");
    MIGRATED
        .get_or_init(|| async {
            db::migrate(&pool).await.expect("migrate test db");
        })
        .await;
    let router = router(AppState::new(pool.clone()));
    (router, pool)
}

async fn device(pool: &sqlx::PgPool, hw: &str, token: &str) {
    let hash: String = Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    sqlx::query(
        "INSERT INTO devices (hw_id, token_hash) VALUES ($1,$2)
         ON CONFLICT (hw_id) DO UPDATE SET token_hash=$2",
    )
    .bind(hw)
    .bind(&hash)
    .execute(pool)
    .await
    .unwrap();
    let id: i64 = sqlx::query("SELECT id FROM devices WHERE hw_id=$1")
        .bind(hw)
        .fetch_one(pool)
        .await
        .map(|r| r.get::<i64, _>("id"))
        .unwrap();
    sqlx::query("DELETE FROM records WHERE device_id=$1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}

fn frames_body(seq0: i64, n: usize) -> serde_json::Value {
    let frames: Vec<_> = (0..n)
        .map(|i| {
            serde_json::json!({"seq": seq0 + i as i64, "ts": 1790000000000i64,
                "dur": 5000, "v": 2,
                "activity": {"hr": 118, "zone": "in", "reps": 3, "intensity": 0.42}})
        })
        .collect();
    serde_json::json!({"type": "frames", "boot_id": 7731902845112i64, "frames": frames})
}

async fn post(app: axum::Router, token: Option<&str>, body: Vec<u8>) -> (StatusCode, Vec<u8>) {
    let mut b = Request::builder()
        .method("POST")
        .uri("/api/ingest")
        .header("content-type", "application/json");
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    let res = app
        .oneshot(b.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 10 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    (status, bytes)
}

#[tokio::test]
async fn valid_packet_returns_ack_and_stores() {
    let (app, pool) = app().await;
    device(&pool, "TEST-HTTP-01", "tok-01").await;
    let (status, bytes) =
        post(app, Some("tok-01"), serde_json::to_vec(&frames_body(0, 2)).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    let ack: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(ack["type"], "ack");
    assert_eq!(ack["boot_id"], 7731902845112i64);
    assert_eq!(ack["acked_seq"], 1);
    assert!(ack["server_time"].as_i64().unwrap() > 1_700_000_000_000);
}

#[tokio::test]
async fn missing_auth_is_401() {
    let (app, _) = app().await;
    let (status, bytes) = post(app, None, br#"{"type":"x"}"#.to_vec()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let e: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(e["code"], "unauthorized");
}

#[tokio::test]
async fn wrong_token_is_401() {
    let (app, pool) = app().await;
    device(&pool, "TEST-HTTP-03", "tok-03").await;
    let (status, _) =
        post(app, Some("nope"), serde_json::to_vec(&frames_body(0, 1)).unwrap()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn malformed_json_is_400() {
    let (app, pool) = app().await;
    device(&pool, "TEST-HTTP-04", "tok-04").await;
    let (status, bytes) = post(app, Some("tok-04"), b"{not json".to_vec()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let e: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(e["code"], "bad_request");
}

#[tokio::test]
async fn non_increasing_seq_is_422_and_stores_nothing() {
    let (app, pool) = app().await;
    device(&pool, "TEST-HTTP-06", "tok-06").await;
    let mut body = frames_body(10, 2);
    body["frames"][1]["seq"] = serde_json::json!(10);
    let (status, bytes) = post(app, Some("tok-06"), serde_json::to_vec(&body).unwrap()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let e: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(e["code"], "invalid_frame");
    let n: i64 = sqlx::query("SELECT count(*) AS c FROM records WHERE device_id=(SELECT id FROM devices WHERE hw_id='TEST-HTTP-06')")
        .fetch_one(&pool)
        .await
        .unwrap()
        .get::<i64, _>("c");
    assert_eq!(n, 0);
}

#[tokio::test]
async fn duplicate_packet_acks_without_new_rows() {
    let (app, pool) = app().await;
    device(&pool, "TEST-HTTP-07", "tok-07").await;
    let body = serde_json::to_vec(&frames_body(0, 1)).unwrap();
    let (s1, _) = post(app.clone(), Some("tok-07"), body.clone()).await;
    let (s2, b2) = post(app, Some("tok-07"), body).await;
    assert_eq!((s1, s2), (StatusCode::OK, StatusCode::OK));
    let ack: serde_json::Value = serde_json::from_slice(&b2).unwrap();
    assert_eq!(ack["acked_seq"], 0);
}

#[tokio::test]
async fn oversize_body_is_413() {
    let (app, pool) = app().await;
    device(&pool, "TEST-HTTP-08", "tok-08").await;
    // 60 frames x 20 fixes with padding >> 64KB, all validation-legal
    let frames: Vec<_> = (0..60)
        .map(|i| {
            let fixes: Vec<_> = (0..20)
                .map(|j| serde_json::json!({"dt": j*250, "lat": 43.4723, "lon": -80.5449, "acc": 5.0, "src": "gps-xxxxxxxxxxxx"}))
                .collect();
            serde_json::json!({"seq": i, "ts": 1790000000000i64, "dur": 5000, "v": 2, "location": {"fixes": fixes}})
        })
        .collect();
    let body = serde_json::to_vec(&serde_json::json!({"type":"frames","boot_id":1,"frames":frames})).unwrap();
    assert!(body.len() > 64 * 1024, "fixture must exceed cap, got {}", body.len());
    let (status, bytes) = post(app, Some("tok-08"), body).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    let e: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(e["code"], "too_large");
}

#[tokio::test]
async fn health_and_time() {
    let (app, _) = app().await;
    let res = app
        .clone()
        .oneshot(Request::builder().uri("/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let res = app
        .oneshot(Request::builder().uri("/api/time").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(res.into_body(), 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(v["server_time"].as_i64().unwrap() > 1_700_000_000_000);
}

#[tokio::test]
async fn twenty_first_packet_in_a_second_is_429() {
    let (app, pool) = app().await;
    device(&pool, "TEST-HTTP-09", "tok-09").await;
    for _ in 0..20 {
        let body = serde_json::to_vec(&frames_body(0, 1)).unwrap();
        let (s, _) = post(app.clone(), Some("tok-09"), body).await;
        assert_eq!(s, StatusCode::OK);
    }
    let res = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/ingest")
                .header("authorization", "Bearer tok-09")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&frames_body(0, 1)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(
        res.headers().contains_key("retry-after"),
        "429 must carry Retry-After"
    );
    let bytes = axum::body::to_bytes(res.into_body(), 1024).await.unwrap();
    let e: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(e["code"], "rate_limited");
}
