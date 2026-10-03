// Live-pipeline tests: ingest paths (HTTP + WS) feed LiveState.
// Requires TEST_DATABASE_URL (default postgres://anson@127.0.0.1:5432/azrust_test).
// Fresh participants per test (unique codes) keep device_links parallel-safe.
use axum::body::Body;
use axum::http::{Request, StatusCode};
use ece198_macroharder_azrust::routes::router;
use ece198_macroharder_azrust::state::AppState;
use ece198_macroharder_azrust::{broadcaster, db};
use futures_util::{SinkExt, StreamExt};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::net::SocketAddr;
use std::time::Duration;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};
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

/// Linked device + fresh participant. Returns (device token, participant id).
async fn linked(pool: &sqlx::PgPool, tag: &str) -> (String, i64) {
    let hw = format!("TEST-LIVE-{tag}");
    let token = format!("livetok-{tag}");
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
    .bind(format!("L-{tag}"))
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

fn over_zone_idle_frames() -> serde_json::Value {
    serde_json::json!({"type": "frames", "boot_id": 4242, "frames": [
        {"seq": 0, "ts": 1790000000000i64, "dur": 5000, "v": 2,
         "activity": {"hr": 150, "zone": "above", "reps": 0, "intensity": 0.0}}
    ]})
}

#[tokio::test]
async fn http_ingest_updates_live_and_broadcasts() {
    let pool = pool().await;
    let (token, pid) = linked(&pool, "HTTP1").await;
    let state = AppState::new(pool.clone());
    let app = router(state.clone());
    let res = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/ingest")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&over_zone_idle_frames()).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    let e = state.live.get(pid).expect("live entry present");
    assert_eq!(e.activity.as_ref().unwrap()["zone"], "above");
    assert_eq!(e.attention, 0.8);
    drop(e);

    let b = broadcaster::Broadcaster::new(16);
    assert_eq!(b.drain_dirty(&state.live), 1);
    assert_eq!(b.drain_dirty(&state.live), 0);
}

#[tokio::test]
async fn ws_ingest_updates_live() {
    let pool = pool().await;
    let (token, pid) = linked(&pool, "WS1").await;
    let state = AppState::new(pool.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, router(state.clone())).into_future());

    let req: axum::http::Request<()> =
        format!("ws://{addr}/ws/device").into_client_request().unwrap();
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    let hello = serde_json::json!({"type":"hello","boot_id":4242,"token":token});
    ws.send(Message::Text(serde_json::to_string(&hello).unwrap().into()))
        .await
        .unwrap();
    // read helpers skip control frames (server pings interleave freely)
    async fn next_text(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    ) -> serde_json::Value {
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            if let Message::Text(t) = msg {
                return serde_json::from_str(&t).unwrap();
            }
        }
    }
    let welcome = next_text(&mut ws).await;
    assert_eq!(welcome["type"], "welcome");

    ws.send(Message::Text(
        serde_json::to_string(&over_zone_idle_frames()).unwrap().into(),
    ))
    .await
    .unwrap();
    let ack = next_text(&mut ws).await;
    assert_eq!(ack["type"], "ack");
    assert_eq!(state.live.get(pid).expect("live entry").attention, 0.8);
}

#[tokio::test]
async fn unlinked_device_skips_live_state() {
    let pool = pool().await;
    // device with no link
    let token = "livetok-NOLINK";
    let hash: String = Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    sqlx::query(
        "INSERT INTO devices (hw_id, token_hash) VALUES ('TEST-LIVE-NOLINK',$1)
         ON CONFLICT (hw_id) DO UPDATE SET token_hash=$1",
    )
    .bind(&hash)
    .execute(&pool)
    .await
    .unwrap();
    let state = AppState::new(pool.clone());
    let res = router(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/ingest")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&over_zone_idle_frames()).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(state.live.snapshot().is_empty());
}
