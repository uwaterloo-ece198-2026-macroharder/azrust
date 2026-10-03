// WebSocket device tests: WS /ws/device (Protocol §4.2).
// Requires TEST_DATABASE_URL (default postgres://anson@127.0.0.1:5432/azrust_test).
// Short WS timeouts keep the suite fast; pings (100ms) prove liveness implicitly.
use axum::http::Request;
use ece198_macroharder_azrust::routes::router;
use ece198_macroharder_azrust::db;
use ece198_macroharder_azrust::state::{AppState, WsLimits};
use futures_util::{SinkExt, StreamExt};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::net::SocketAddr;
use std::time::Duration;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

static MIGRATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

type Ws = tokio_tungstenite::WebSocketStream<
    tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
>;

fn test_limits() -> WsLimits {
    WsLimits {
        hello_timeout: Duration::from_millis(300),
        idle_timeout: Duration::from_secs(5),
        ping_interval: Duration::from_millis(100),
    }
}

async fn server() -> (SocketAddr, sqlx::PgPool) {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://anson@127.0.0.1:5432/azrust_test".to_string());
    let pool = db::pool_with_max(&url, 2).await.expect("connect test db");
    MIGRATED
        .get_or_init(|| async {
            db::migrate(&pool).await.expect("migrate test db");
        })
        .await;
    let mut st = AppState::new(pool.clone());
    st.ws = test_limits();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, router(st)).into_future());
    (addr, pool)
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

async fn connect(addr: SocketAddr, auth: Option<&str>) -> Ws {
    let mut req = format!("ws://{addr}/ws/device").into_client_request().unwrap();
    if let Some(t) = auth {
        req.headers_mut().insert(
            "authorization",
            format!("Bearer {t}").parse().unwrap(),
        );
    }
    let req: Request<()> = req;
    let (ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    ws
}

async fn send(ws: &mut Ws, v: &serde_json::Value) {
    ws.send(Message::Text(serde_json::to_string(v).unwrap().into()))
        .await
        .unwrap();
}

/// Next meaningful message: Text payload or a Close code. Pings/pongs skipped.
async fn next_msg(ws: &mut Ws) -> Result<serde_json::Value, u16> {
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("read timeout")
            .expect("stream ended");
        match msg.unwrap() {
            Message::Text(t) => return Ok(serde_json::from_str(&t).unwrap()),
            Message::Close(f) => {
                return Err(f.map(|c| c.code.into()).unwrap_or(1005));
            }
            _ => continue,
        }
    }
}

fn frames(boot: i64, n: usize, seq0: i64) -> serde_json::Value {
    let frames: Vec<_> = (0..n)
        .map(|i| {
            serde_json::json!({"seq": seq0 + i as i64, "ts": 1790000000000i64,
                "dur": 5000, "v": 2,
                "activity": {"hr": 118, "zone": "in", "reps": 3, "intensity": 0.42}})
        })
        .collect();
    serde_json::json!({"type": "frames", "boot_id": boot, "frames": frames})
}

#[tokio::test]
async fn hello_token_auth_full_flow() {
    let (addr, pool) = server().await;
    device(&pool, "TEST-WS-01", "wstok-01").await;
    let mut ws = connect(addr, None).await;
    send(&mut ws, &serde_json::json!({"type":"hello","boot_id":1111,"token":"wstok-01"})).await;
    let w = next_msg(&mut ws).await.unwrap();
    assert_eq!(w["type"], "welcome");
    assert!(w["acked_seq"].is_null());

    send(&mut ws, &frames(1111, 2, 0)).await;
    let a = next_msg(&mut ws).await.unwrap();
    assert_eq!(a["type"], "ack");
    assert_eq!(a["boot_id"], 1111);
    assert_eq!(a["acked_seq"], 1);
    assert!(a["server_time"].as_i64().unwrap() > 1_700_000_000_000);

    let n: i64 = sqlx::query("SELECT count(*) AS c FROM records WHERE device_id=(SELECT id FROM devices WHERE hw_id='TEST-WS-01')")
        .fetch_one(&pool).await.unwrap().get::<i64,_>("c");
    assert_eq!(n, 2);
}

#[tokio::test]
async fn header_auth_without_token_in_hello() {
    let (addr, pool) = server().await;
    device(&pool, "TEST-WS-02", "wstok-02").await;
    let mut ws = connect(addr, Some("wstok-02")).await;
    send(&mut ws, &serde_json::json!({"type":"hello","boot_id":2222})).await;
    let w = next_msg(&mut ws).await.unwrap();
    assert_eq!(w["type"], "welcome");
}

#[tokio::test]
async fn bad_token_closes_4401() {
    let (addr, pool) = server().await;
    device(&pool, "TEST-WS-03", "wstok-03").await;
    let mut ws = connect(addr, None).await;
    send(&mut ws, &serde_json::json!({"type":"hello","boot_id":3333,"token":"wrong"})).await;
    assert_eq!(next_msg(&mut ws).await.unwrap_err(), 4401);
}

#[tokio::test]
async fn missing_hello_closes_4401() {
    let (addr, _) = server().await;
    let mut ws = connect(addr, None).await;
    assert_eq!(next_msg(&mut ws).await.unwrap_err(), 4401);
}

#[tokio::test]
async fn invalid_frames_get_error_and_connection_survives() {
    let (addr, pool) = server().await;
    device(&pool, "TEST-WS-05", "wstok-05").await;
    let mut ws = connect(addr, None).await;
    send(&mut ws, &serde_json::json!({"type":"hello","boot_id":5555,"token":"wstok-05"})).await;
    assert_eq!(next_msg(&mut ws).await.unwrap()["type"], "welcome");
    let mut bad = frames(5555, 2, 9);
    bad["frames"][1]["seq"] = serde_json::json!(9);
    send(&mut ws, &bad).await;
    let e = next_msg(&mut ws).await.unwrap();
    assert_eq!(e["type"], "error");
    assert_eq!(e["code"], "invalid_frame");
    // connection still alive: good frames acked
    send(&mut ws, &frames(5555, 1, 20)).await;
    assert_eq!(next_msg(&mut ws).await.unwrap()["type"], "ack");
}

#[tokio::test]
async fn second_connection_replaces_first_with_4409() {
    let (addr, pool) = server().await;
    device(&pool, "TEST-WS-06", "wstok-06").await;
    let mut a = connect(addr, None).await;
    send(&mut a, &serde_json::json!({"type":"hello","boot_id":6666,"token":"wstok-06"})).await;
    assert_eq!(next_msg(&mut a).await.unwrap()["type"], "welcome");

    let mut b = connect(addr, None).await;
    send(&mut b, &serde_json::json!({"type":"hello","boot_id":6666,"token":"wstok-06"})).await;
    assert_eq!(next_msg(&mut b).await.unwrap()["type"], "welcome");

    assert_eq!(next_msg(&mut a).await.unwrap_err(), 4409);
    // survivor still works
    send(&mut b, &frames(6666, 1, 0)).await;
    assert_eq!(next_msg(&mut b).await.unwrap()["type"], "ack");
}

#[tokio::test]
async fn reconnect_reports_acked_seq_for_resume() {
    let (addr, pool) = server().await;
    device(&pool, "TEST-WS-07", "wstok-07").await;
    let mut ws = connect(addr, None).await;
    send(&mut ws, &serde_json::json!({"type":"hello","boot_id":7777,"token":"wstok-07"})).await;
    assert_eq!(next_msg(&mut ws).await.unwrap()["type"], "welcome");
    send(&mut ws, &frames(7777, 3, 0)).await;
    assert_eq!(next_msg(&mut ws).await.unwrap()["acked_seq"], 2);
    drop(ws);

    let mut ws2 = connect(addr, None).await;
    send(&mut ws2, &serde_json::json!({"type":"hello","boot_id":7777,"token":"wstok-07"})).await;
    let w = next_msg(&mut ws2).await.unwrap();
    assert_eq!(w["type"], "welcome");
    assert_eq!(w["acked_seq"], 2);
}

#[tokio::test]
async fn command_ack_is_accepted_and_ignored_for_now() {
    let (addr, pool) = server().await;
    device(&pool, "TEST-WS-08", "wstok-08").await;
    let mut ws = connect(addr, None).await;
    send(&mut ws, &serde_json::json!({"type":"hello","boot_id":8888,"token":"wstok-08"})).await;
    assert_eq!(next_msg(&mut ws).await.unwrap()["type"], "welcome");
    send(&mut ws, &serde_json::json!({"type":"command_ack","cmd_id":55,"status":"applied"})).await;
    // no reply expected; connection alive
    send(&mut ws, &frames(8888, 1, 0)).await;
    assert_eq!(next_msg(&mut ws).await.unwrap()["type"], "ack");
}

#[tokio::test]
async fn frame_flood_closes_with_4429() {
    let (addr, pool) = server().await;
    device(&pool, "TEST-WS-09", "wstok-09").await;
    let mut ws = connect(addr, None).await;
    send(&mut ws, &serde_json::json!({"type":"hello","boot_id":9990,"token":"wstok-09"})).await;
    assert_eq!(next_msg(&mut ws).await.unwrap()["type"], "welcome");
    // 60 single-frame packets in one burst: limit is 20/s
    for i in 0..60 {
        send(&mut ws, &frames(9990, 1, i)).await;
    }
    let mut code = 0;
    for _ in 0..70 {
        match next_msg(&mut ws).await {
            Err(c) => {
                code = c;
                break;
            }
            Ok(_) => continue,
        }
    }
    assert_eq!(code, 4429);
    assert_eq!(code, 4429);
}
