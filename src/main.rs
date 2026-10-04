use std::env;
use std::time::Duration;

use ece198_macroharder_azrust::auth::turnstile::Verifier;
use ece198_macroharder_azrust::broadcaster;
use ece198_macroharder_azrust::routes::router;
use ece198_macroharder_azrust::state::AppState;
use ece198_macroharder_azrust::db;

#[tokio::main]
async fn main() {
    // Load `.env` first so `env::var` below picks up file-based config.
    // Missing file is fine (env / shell exports still work).
    dotenvy::dotenv().ok();

    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let db_url = env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let pool = db::pool(&db_url).await.expect("connect database");
    db::migrate(&pool).await.expect("run migrations");

    let mut app_state = AppState::new(pool);
    // Canonical Turnstile env: secret lives only in the env/secret store
    // (`TURNSTILE_SECRET`), never in chat, logs, or diffs. `TURNSTILE_HOSTNAMES`
    // is the deployment-specific frontend hostname allowlist compared against
    // siteverify's `hostname` (e.g. local: `localhost,127.0.0.1`; production:
    // the real host only — never mix `localhost` into production).
    if let Ok(secret) = env::var("TURNSTILE_SECRET") {
        if !secret.is_empty() {
            let hostnames = env::var("TURNSTILE_HOSTNAMES")
                .map(|v| ece198_macroharder_azrust::auth::turnstile::parse_hostnames(&v))
                .unwrap_or_default();
            if hostnames.is_empty() {
                tracing::warn!(
                    "TURNSTILE_SECRET is set but TURNSTILE_HOSTNAMES is empty: Turnstile verification will fail closed until hostnames are configured"
                );
            }
            app_state.turnstile = Verifier::live_with_hostnames(secret, hostnames);
        }
    }
    if env::var("OFFLINE_DEMO").as_deref() == Ok("1") {
        tracing::warn!("OFFLINE_DEMO=1: Turnstile verification disabled");
        app_state.turnstile = Verifier::disabled();
    }

    broadcaster::spawn_tick(
        app_state.live.clone(),
        app_state.broadcaster.clone(),
        Duration::from_secs(1),
    );

    let port = env::var("PORT").unwrap_or_else(|_| "3000".to_string());
    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}"))
        .await
        .expect("bind listener");
    tracing::info!("azrust listening on 0.0.0.0:{port}");
    // `ConnectInfo` feeds IP+username auth rate limiting (Backend §7).
    // Tests using `oneshot` get `None` and fall back to username-only keys.
    axum::serve(
        listener,
        router(app_state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
    .expect("serve");
}
