// DB-backed ingest-store tests. Requires PostgreSQL 18 with the schema applied:
//   TEST_DATABASE_URL (default postgres://anson@127.0.0.1:5432/azrust_test)
// Each test uses a unique device hw_id so tests are parallel-safe.
use ece198_macroharder_azrust::db;
use ece198_macroharder_azrust::ingest::store_packet;
use ece198_macroharder_azrust::protocol::{Activity, Frame, FramesPacket, Location, Fix};
use sqlx::Row;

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

async fn device(pool: &sqlx::PgPool, hw: &str) -> i64 {
    let id = sqlx::query(
        "INSERT INTO devices (hw_id, token_hash) VALUES ($1,'x')
         ON CONFLICT (hw_id) DO UPDATE SET token_hash='x' RETURNING id",
    )
    .bind(hw)
    .fetch_one(pool)
    .await
    .unwrap()
    .get::<i64, _>("id");
    // Self-cleaning fixture: drop rows from previous runs so counts are exact.
    sqlx::query("DELETE FROM records WHERE device_id=$1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    id
}

fn frame(seq: i64, with_location: bool) -> Frame {
    Frame {
        seq,
        ts: 1_790_000_000_000,
        dur: 5000,
        v: 2,
        battery: Some(82),
        activity: Some(Activity {
            hr: Some(118),
            zone: Some("in".to_string()),
            reps: Some(3),
            intensity: Some(0.42),
            rpe: None,
            resting: None,
            request: None,
            alg: None,
            timed_s: None,
            quality: None,
        }),
        location: with_location.then(|| Location {
            fixes: vec![Fix {
                dt: 1000,
                lat: 43.4723,
                lon: -80.5449,
                acc: Some(5.0),
                src: Some("gps".to_string()),
            }],
        }),
    }
}

fn packet(frames: Vec<Frame>) -> FramesPacket {
    FramesPacket {
        boot_id: 7731902845112,
        frames,
    }
}

#[tokio::test]
async fn stores_one_row_per_section() {
    let pool = pool().await;
    let dev = device(&pool, "TEST-STORE-01").await;
    let out = store_packet(&pool, dev, Some(1), Some(1), &packet(vec![frame(0, true)]))
        .await
        .unwrap();
    assert_eq!(out.rows_inserted, 2);
    assert_eq!(out.max_seq, Some(0));
    let n: i64 = sqlx::query("SELECT count(*) AS c FROM records WHERE device_id=$1")
        .bind(dev)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get::<i64, _>("c");
    assert_eq!(n, 2);
}

#[tokio::test]
async fn duplicate_packet_inserts_nothing() {
    let pool = pool().await;
    let dev = device(&pool, "TEST-STORE-02").await;
    let p = packet(vec![frame(0, true)]);
    store_packet(&pool, dev, None, None, &p).await.unwrap();
    let out = store_packet(&pool, dev, None, None, &p).await.unwrap();
    assert_eq!(out.rows_inserted, 0);
}

#[tokio::test]
async fn unlinked_device_stored_with_null_participant() {
    let pool = pool().await;
    let dev = device(&pool, "TEST-STORE-03").await;
    store_packet(&pool, dev, None, None, &packet(vec![frame(0, false)]))
        .await
        .unwrap();
    let pid: Option<i64> =
        sqlx::query("SELECT participant_id AS p FROM records WHERE device_id=$1")
            .bind(dev)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get::<Option<i64>, _>("p");
    assert_eq!(pid, None);
}

#[tokio::test]
async fn sectionless_frame_stores_nothing_but_advances_seq() {
    let pool = pool().await;
    let dev = device(&pool, "TEST-STORE-04").await;
    let mut f = frame(7, false);
    f.activity = None;
    let out = store_packet(&pool, dev, None, None, &packet(vec![f]))
        .await
        .unwrap();
    assert_eq!(out.rows_inserted, 0);
    assert_eq!(out.max_seq, Some(7));
}

#[tokio::test]
async fn device_time_and_section_data_round_trip() {
    let pool = pool().await;
    let dev = device(&pool, "TEST-STORE-05").await;
    store_packet(&pool, dev, Some(1), Some(1), &packet(vec![frame(3, false)]))
        .await
        .unwrap();
    let row = sqlx::query(
        "SELECT extract(epoch from ts)::bigint AS ts_ms, type AS t, data AS d FROM records WHERE device_id=$1",
    )
    .bind(dev)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.get::<i64, _>("ts_ms") * 1000, 1_790_000_000_000);
    assert_eq!(row.get::<String, _>("t"), "activity");
    let data: serde_json::Value = row.get::<serde_json::Value, _>("d");
    assert_eq!(data["hr"], 118);
    assert_eq!(data["zone"], "in");
}
