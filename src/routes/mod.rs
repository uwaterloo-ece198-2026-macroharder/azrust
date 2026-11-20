pub mod ack;
pub mod admin;
pub mod api;
pub mod assign;
pub mod auth;
pub mod device_ws;
pub mod extract;
pub mod htmx;
pub mod ingest_http;
pub mod pages;
pub mod participant;
pub mod relay;
pub mod stream;
pub mod volunteer;

use crate::state::{now_ms, AppState};
use axum::body::to_bytes;
use axum::extract::Request;
use axum::http::HeaderMap;
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use sha2::{Digest, Sha256};
use tower_http::services::ServeDir;
use tower_http::trace::{DefaultMakeSpan, DefaultOnRequest, DefaultOnResponse, TraceLayer};

/// Browsers navigating page routes must never see raw JSON errors.
/// When a non-API response fails with the JSON error envelope and the client
/// asked for HTML (navigation `Accept` carries `text/html`), re-render it as
/// an error page with the same status. Untouched: JSON API clients and the
/// no-JS/fetch paths (`Accept: */*`), htmx swaps (same), event streams, and
/// non-JSON bodies (login's HTML banner, static 404s).
async fn html_error_pages(req: Request, next: Next) -> Response {
    let wants_html = req
        .headers()
        .get(axum::http::header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("text/html"));
    let is_api = req.uri().path().starts_with("/api");
    let resp = next.run(req).await;
    if !wants_html || is_api || resp.status().as_u16() < 400 {
        return resp;
    }
    let is_json = resp
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("application/json"));
    if !is_json {
        return resp;
    }
    let status = resp.status();
    let retry_after = resp.headers().get("retry-after").cloned();
    let message = to_bytes(resp.into_body(), 64 * 1024)
        .await
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| {
            v.get("message")
                .and_then(|m| m.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "something went wrong".to_string());
    let html = crate::dashboard::page_shell(
        "Error",
        &format!(
            "<section class=\"card\"><h2 class=\"mt-0\">Something went wrong</h2>\
             <p>{}</p><p><a href=\"/\">Back to live grid</a></p></section>",
            crate::dashboard::html_escape(&message)
        ),
    );
    let mut res = (status, Html(html)).into_response();
    if let Some(v) = retry_after {
        res.headers_mut().insert("retry-after", v);
    }
    res
}

/// Unknown paths get the spec error envelope (browsers see the HTML error
/// page via [`html_error_pages`]) instead of axum's default empty 404.
async fn fallback() -> Response {
    crate::error::AppError::NotFound("not found".to_string()).into_response()
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .nest_service("/static", ServeDir::new("static"))
        .route("/api/time", get(server_time))
        .route("/api/ingest", post(ingest_http::ingest))
        .route("/api/device/commands", get(relay::commands))
        .route("/api/device/ack", post(relay::ack))
        .route("/api/device/command_ack", post(relay::ack))
        .route("/ws/device", get(device_ws::device_ws))
        .route("/login", post(auth::login))
        .route("/logout", post(auth::logout))
        .route("/login", get(pages::login_page))
        .route("/", get(pages::grid))
        .route("/participants/{id}", get(pages::detail))
        .route("/participants/{id}/metrics", get(pages::metrics))
        .route("/participants/{id}/location", get(pages::location))
        .route("/sessions", get(pages::sessions).post(pages::start_session))
        .route("/sessions/{id}", get(pages::session_detail))
        .route("/sessions/{id}/end", post(pages::end_session))
        .route("/sessions/{id}/cancel", post(pages::cancel_session))
        .route("/sessions/{id}/block", post(pages::set_block))
        .route("/sessions/{id}/notes", post(pages::save_session_notes))
        .route(
            "/admin/participants",
            get(pages::admin_participants).post(pages::admin_create_participant),
        )
        .route("/admin/participants/{id}/archive", post(pages::admin_archive_participant))
        .route("/admin/participants/{id}/unarchive", post(pages::admin_unarchive_participant))
        .route("/admin/participants/{id}/update", post(pages::admin_update_participant))
        .route("/admin/participants/{id}/link", post(pages::admin_link_participant))
        .route("/admin/participants/{id}/unlink", post(pages::admin_unlink_participant))
        .route("/admin/devices/{id}/unlink", post(pages::admin_unlink_device))
        .route("/admin/devices/{id}/retire", post(pages::admin_retire_device))
        .route("/admin/devices/{id}/restore", post(pages::admin_restore_device))
        .route("/admin/devices/{id}/rotate", post(pages::admin_rotate_token))
        .route(
            "/admin/devices",
            get(pages::admin_devices).post(pages::admin_create_device),
        )
        .route(
            "/admin/staff",
            get(pages::admin_staff).post(pages::admin_create_staff),
        )
        .route("/admin/staff/{id}/role", post(pages::admin_update_staff_role))
        .route("/admin/staff/{id}/password", post(pages::admin_reset_staff_password))
        .route("/admin/staff/{id}/delete", post(pages::admin_delete_staff))
        .route("/account", get(pages::account_page))
        .route("/account/password", post(pages::change_own_password))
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
        .route("/participants/{id}/ack", post(ack::ack))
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
        .fallback(fallback)
        .layer(middleware::from_fn(html_error_pages))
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
