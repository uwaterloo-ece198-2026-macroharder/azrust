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

    // Resolve browser-asset URLs (local vendor vs pinned CDN) before serving.
    ece198_macroharder_azrust::assets::init();

    // Default to `info` for this crate when `RUST_LOG` is unset: with a bare
    // `from_default_env` an unset var silences everything and auth failures
    // become undebuggable. Operators can still override via `RUST_LOG`.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new(
                    "ece198_macroharder_azrust=info,tower_http=info",
                )
            }),
        )
        .init();

    let db_url = match env::var("DATABASE_URL") {
        Ok(v) if !v.is_empty() => v,
        _ => {
            tracing::error!("FATAL: DATABASE_URL must be set (see .env.example)");
            std::process::exit(1);
        }
    };
    let pool = match db::pool(&db_url).await {
        Ok(pool) => pool,
        Err(e) => {
            tracing::error!(db = %db_display(&db_url), error = %e.to_string(), "FATAL: cannot connect to database (is Postgres running and DATABASE_URL correct?)");
            std::process::exit(1);
        }
    };
    if let Err(e) = db::migrate(&pool).await {
        tracing::error!(error = %e.to_string(), "FATAL: database migration failed");
        std::process::exit(1);
    }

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
    let port = env::var("PORT").unwrap_or_else(|_| "3000".to_string());
    // Pre-serve setup summary (single place to verify deployment config).
    // `DATABASE_URL` may embed credentials, so only host/db is logged.
    tracing::info!(
        port = %port,
        db = %db_display(&db_url),
        static_dir = "static",
        assets = %ece198_macroharder_azrust::assets::describe(),
        turnstile_enabled = app_state.turnstile.is_enabled(),
        offline_demo = env::var("OFFLINE_DEMO").as_deref() == Ok("1"),
        "server setup complete",
    );

    broadcaster::spawn_tick(
        app_state.live.clone(),
        app_state.broadcaster.clone(),
        Duration::from_secs(1),
    );

    let listener = match tokio::net::TcpListener::bind(format!("0.0.0.0:{port}")).await {
        Ok(listener) => listener,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            tracing::error!(port = %port, "FATAL: address already in use (another server instance still running? stop it or set PORT to a free port)");
            std::process::exit(1);
        }
        Err(e) => {
            tracing::error!(port = %port, error = %e.to_string(), "FATAL: cannot bind listener");
            std::process::exit(1);
        }
    };
    tracing::info!("azrust listening on 0.0.0.0:{port}");
    // `ConnectInfo` feeds IP+username auth rate limiting (Backend §7).
    // Tests using `oneshot` get `None` and fall back to username-only keys.
    if let Err(e) = axum::serve(
        listener,
        router(app_state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
    {
        tracing::error!(error = %e.to_string(), "FATAL: server error");
        std::process::exit(1);
    }
}

/// `DATABASE_URL` with credentials stripped (`postgres://user:pass@host/db`
/// becomes `host/db`) for safe logging.
fn db_display(url: &str) -> String {
    let after_scheme = url.split("://").nth(1).unwrap_or(url);
    after_scheme.split('@').last().unwrap_or(after_scheme).to_string()
}
