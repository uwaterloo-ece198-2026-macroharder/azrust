use sqlx::postgres::PgPoolOptions;

pub async fn pool(url: &str) -> Result<sqlx::PgPool, sqlx::Error> {
    pool_with_max(url, 10).await
}

/// Small pools for tests (each test binary spawns many pools at once).
pub async fn pool_with_max(url: &str, max: u32) -> Result<sqlx::PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(max)
        .connect(url)
        .await
}

pub async fn migrate(pool: &sqlx::PgPool) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!("./migrations").run(pool).await
}
