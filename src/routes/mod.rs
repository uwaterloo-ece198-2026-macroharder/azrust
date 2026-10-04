pub mod admin;
pub mod api;
pub mod assign;
pub mod auth;
pub mod device_ws;
pub mod ingest_http;
pub mod pages;
pub mod participant;
pub mod relay;
pub mod stream;
pub mod volunteer;

use crate::state::{now_ms, AppState};
use axum::http::HeaderMap;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use sha2::{Digest, Sha256};
use tower_http::services::ServeDir;
use tower_http::trace::{DefaultMakeSpan, DefaultOnRequest, DefaultOnResponse, TraceLayer};

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .nest_service("/static", ServeDir::new("static"))
        .route("/api/time", get(server_time))
        .route("/api/ingest", post(ingest_http::ingest))
        .route("/api/device/commands", get(relay::commands))
        .route("/api/device/ack", post(relay::ack))
        .route("/ws/device", get(device_ws::device_ws))
        .route("/login", post(auth::login))
        .route("/logout", post(auth::logout))
        .route("/login", get(pages::login_page))
        .route("/", get(pages::grid))
        .route("/participants/{id}", get(pages::detail))
        .route("/participants/{id}/location", get(pages::location))
        .route("/sessions", get(pages::sessions).post(pages::start_session))
        .route("/sessions/{id}", get(pages::session_detail))
        .route("/sessions/{id}/end", post(pages::end_session))
        .route("/sessions/{id}/block", post(pages::set_block))
        .route(
            "/admin/participants",
            get(pages::admin_participants).post(pages::admin_create_participant),
        )
        .route("/admin/participants/{id}/archive", post(pages::admin_archive_participant))
        .route(
            "/admin/devices",
            get(pages::admin_devices).post(pages::admin_create_device),
        )
        .route(
            "/admin/staff",
            get(pages::admin_staff).post(pages::admin_create_staff),
        )
        .route("/api/auth/register", post(auth::register))
        .route("/api/auth/login", post(auth::app_login))
        .route("/api/auth/logout", post(auth::app_logout))
        .route("/stream", get(stream::stream))
        .route("/api/participants/{id}/records", get(api::records))
        .route("/api/participants/{id}/latest", get(api::latest))
        .route("/api/sessions/{id}/summary", get(api::summary))
        .route("/api/sessions/{id}/advisory", get(api::advisory))
        .route("/api/sessions/{id}/export", get(api::export))
        .route("/participants/{id}/assign", post(assign::assign))
        .route("/participants/{id}/zone", post(assign::zone))
        .route("/sessions/{id}/assignments/bulk", post(assign::bulk))
        .route("/volunteer", get(volunteer::list))
        .route("/volunteer/{id}", get(volunteer::detail))
        .route("/volunteer/stream", get(volunteer::stream))
        .route("/api/me", get(participant::me))
        .route("/api/me/assignment", get(participant::my_assignment))
        .route("/api/links", post(participant::link))
        .route("/api/links/unlink", post(participant::unlink))
        .route("/api/account", delete(participant::delete_account))
        .route("/admin/links", post(admin::links))
        .route("/admin/links/unlink", post(admin::unlink))
        // Request/response log for every endpoint (method, uri, status,
        // latency). Handler-level warn/error logs add the *reason*; rejections
        // inside handlers keep their specific messages.
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(DefaultMakeSpan::new().level(tracing::Level::INFO))
                .on_request(DefaultOnRequest::new().level(tracing::Level::INFO))
                .on_response(
                    DefaultOnResponse::new()
                        .level(tracing::Level::INFO)
                        .latency_unit(tower_http::LatencyUnit::Millis),
                ),
        )
        .with_state(state)
}

/// Shared device/staff bearer parsing: `Authorization: Bearer <token>`.
/// Tokens are never accepted in URLs.
pub(crate) fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .filter(|t| !t.is_empty())
}

/// Device tokens are stored as lowercase hex sha256; compare hashes only.
pub(crate) fn sha256_hex(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({"status": "ok", "version": env!("CARGO_PKG_VERSION")}))
}

async fn server_time() -> Json<serde_json::Value> {
    Json(serde_json::json!({"server_time": now_ms()}))
}
