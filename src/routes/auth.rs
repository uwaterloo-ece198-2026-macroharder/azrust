use super::extract::EnvelopeJson;
use axum::extract::rejection::FormRejection;
use axum::extract::State;
use axum::http::header::{LOCATION, SET_COOKIE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Form, Json};
use serde::Deserialize;

use crate::auth::{guard::session_cookie, password, tokens};
use crate::error::AppError;
use crate::routes::pages::{sitekey, LoginTemplate};
use crate::routes::{bearer_token, sha256_hex};
use crate::state::AppState;

/// Rate-limit key per Backend §7: IP + username. The IP comes from
/// `X-Forwarded-For` when behind Caddy (production) and falls back to
/// username-only for direct connects and `oneshot` unit tests.
fn auth_limit_key(username: &str, headers: &HeaderMap) -> i64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    if let Some(ip) = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
    {
        ip.trim().hash(&mut h);
    }
    username.hash(&mut h);
    h.finish() as i64
}

const SESSION_COOKIE: &str = "session";
const WEB_MAX_AGE: i64 = 12 * 3600;

/// Stable Turnstile actions per protected surface (1–32 chars, `[A-Za-z0-9_-]`).
/// The browser widget's `data-action` and the phone app's Turnstile call must
/// send the matching value; siteverify's `action` is compared exactly.
const LOGIN_ACTION: &str = "login";
const REGISTER_ACTION: &str = "register";
const APP_LOGIN_ACTION: &str = "app-login";

/// Client IP for siteverify `remoteip`: first `X-Forwarded-For` entry when
/// behind Caddy, else `None` (direct connects / unit tests).
fn client_ip(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[derive(Deserialize)]
pub struct LoginForm {
    username: String,
    password: String,
    // The widget auto-inserts `cf-turnstile-response` into the form; our
    // hidden input / htmx params carry `turnstile_token`. They must be
    // separate fields (a serde `alias` would 422 on duplicate when both
    // are present) — `token()` prefers the first non-empty one.
    #[serde(default)]
    turnstile_token: Option<String>,
    #[serde(default, rename = "cf-turnstile-response")]
    cf_turnstile_response: Option<String>,
}

#[derive(Deserialize)]
pub struct AuthBody {
    username: String,
    password: String,
    #[serde(default)]
    turnstile_token: Option<String>,
    #[serde(default, rename = "cf-turnstile-response")]
    cf_turnstile_response: Option<String>,
}

/// First non-empty Turnstile token from either field name.
fn form_token<'a>(turnstile_token: Option<&'a str>, cf_response: Option<&'a str>) -> Option<&'a str> {
    turnstile_token
        .filter(|s| !s.is_empty())
        .or_else(|| cf_response.filter(|s| !s.is_empty()))
        .or(turnstile_token)
        .or(cf_response)
}

async fn check_turnstile(
    state: &AppState,
    token: Option<&str>,
    expected_action: &str,
    headers: &HeaderMap,
) -> Result<(), AppError> {
    let ip = client_ip(headers);
    state
        .turnstile
        .verify(token.unwrap_or(""), expected_action, ip.as_deref())
        .await
        .map_err(AppError::BadRequest)
}

fn set_session_cookie(token: &str, max_age: i64, secure: bool) -> String {
    // `Secure` only when the client used https (Caddy sets
    // `X-Forwarded-Proto`). An unconditional `Secure` makes plain-http
    // logins loop back to /login: the browser drops the cookie on write
    // (non-localhost http), so every later page 303s to login.
    if secure {
        format!(
            "{SESSION_COOKIE}={token}; HttpOnly; Path=/; Max-Age={max_age}; SameSite=Lax; Secure"
        )
    } else {
        format!("{SESSION_COOKIE}={token}; HttpOnly; Path=/; Max-Age={max_age}; SameSite=Lax")
    }
}

fn clear_session_cookie(secure: bool) -> &'static str {
    // Must match the `Secure` attribute the cookie was set with, or the
    // browser keeps the old session on https.
    if secure {
        "session=; HttpOnly; Path=/; Max-Age=0; SameSite=Lax; Secure"
    } else {
        "session=; HttpOnly; Path=/; Max-Age=0; SameSite=Lax"
    }
}

/// Whether the session cookie gets `Secure`: the validated `SECURE_COOKIES`
/// value when configured, else true when the original client request was
/// https. Override with `SECURE_COOKIES=1/0` if the proxy setup differs from
/// the default (Caddy `reverse_proxy` sets `X-Forwarded-Proto`).
fn cookie_secure(headers: &HeaderMap, configured: Option<bool>) -> bool {
    if let Some(v) = configured {
        return v;
    }
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .is_some_and(|proto| proto.trim().eq_ignore_ascii_case("https"))
}

/// Failed browser login re-renders the login page with an error banner.
fn login_error(message: &str, status: StatusCode, turnstile_enabled: bool) -> Response {
    use askama::Template;
    let html = LoginTemplate {
        sitekey: sitekey(),
        turnstile_enabled,
        has_error: true,
        error: message.to_string(),
    }
    .render()
    .unwrap_or_else(|_| "login failed".to_string());
    (status, axum::response::Html(html)).into_response()
}

/// Browser login failure with a status htmx will actually swap: htmx only
/// swaps 2xx bodies into the page and fires `htmx:responseError` (leaving the
/// old page untouched, error only in the devtools console) for 4xx/5xx — so
/// htmx requests get 200 carrying the banner, while plain POSTs keep the real
/// status for non-JS clients and tests.
fn login_failure(
    headers: &HeaderMap,
    message: &str,
    status: StatusCode,
    turnstile_enabled: bool,
) -> Response {
    let status = if headers.contains_key("hx-request") {
        StatusCode::OK
    } else {
        status
    };
    login_error(message, status, turnstile_enabled)
}

/// Redirect target: htmx requests get `HX-Redirect` so the browser does a
/// full navigation; plain posts get a classic 303.
fn login_redirect(headers: &HeaderMap, dest: &str, cookie: &str) -> Result<Response, AppError> {
    let cookie = axum::http::HeaderValue::from_str(cookie)
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let mut res = if headers.contains_key("hx-request") {
        let mut r = (StatusCode::OK, "").into_response();
        r.headers_mut().insert(
            axum::http::HeaderName::from_static("hx-redirect"),
            axum::http::HeaderValue::from_str(dest)
                .map_err(|e| AppError::Internal(e.to_string()))?,
        );
        r
    } else {
        let mut r = (StatusCode::SEE_OTHER, "").into_response();
        r.headers_mut().insert(
            LOCATION,
            axum::http::HeaderValue::from_str(dest)
                .map_err(|e| AppError::Internal(e.to_string()))?,
        );
        r
    };
    res.headers_mut().insert(SET_COOKIE, cookie);
    Ok(res)
}

/// Staff browser login (instructor/volunteer only; participants use the app).
/// Every rejection is logged with a stage (`rate_limited`, `turnstile`,
/// `unknown_user`, `wrong_role`, `bad_password`) so `RUST_LOG=info` server
/// logs show exactly which step failed. Tokens and passwords are never logged.
pub async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    form: Result<Form<LoginForm>, FormRejection>,
) -> Result<Response, AppError> {
    // A malformed form must re-render the login page like any other failure,
    // never axum's default plaintext 422.
    let f = match form {
        Ok(Form(f)) => f,
        Err(e) => {
            tracing::warn!(error = %e.body_text(), "login rejected: bad_form");
            return Ok(login_failure(
                &headers,
                "Invalid login form — please try again",
                StatusCode::BAD_REQUEST,
                state.turnstile.is_enabled(),
            ));
        }
    };
    let username = f.username.clone();
    let has_ip = headers.contains_key("x-forwarded-for");
    if !state.auth_limiter.check(auth_limit_key(&f.username, &headers)) {
        tracing::warn!(username = %username, has_ip, "login rejected: rate_limited");
        return Ok(login_failure(
            &headers,
            "Too many attempts — wait a moment",
            StatusCode::TOO_MANY_REQUESTS,
            state.turnstile.is_enabled(),
        ));
    }
    if let Err(e) = check_turnstile(&state, form_token(f.turnstile_token.as_deref(), f.cf_turnstile_response.as_deref()), LOGIN_ACTION, &headers).await {
        tracing::warn!(username = %username, has_ip, turnstile_enabled = state.turnstile.is_enabled(), detail = e.message(), "login rejected: turnstile");
        return Ok(login_failure(
            &headers,
            "Turnstile verification failed — please try again (each challenge works once)",
            StatusCode::BAD_REQUEST,
            state.turnstile.is_enabled(),
        ));
    }
    let row: Option<(i64, String, String)> = sqlx::query_as(
        "SELECT id, role, password_hash FROM users WHERE username = $1",
    )
    .bind(&f.username)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| {
        tracing::error!(username = %username, error = %e.to_string(), "login db lookup failed");
        AppError::Internal(e.to_string())
    })?;
    let Some((user_id, role, hash)) = row else {
        tracing::warn!(username = %username, "login rejected: unknown_user");
        return Ok(login_failure(
            &headers,
            "Invalid username or password",
            StatusCode::UNAUTHORIZED,
            state.turnstile.is_enabled(),
        ));
    };
    if role != "admin" && role != "instructor" && role != "volunteer" {
        tracing::warn!(username = %username, role = %role, "login rejected: wrong_role (browser login is staff-only)");
        return Ok(login_failure(
            &headers,
            "Invalid username or password",
            StatusCode::UNAUTHORIZED,
            state.turnstile.is_enabled(),
        ));
    }
    // Argon2 takes ~0.5s; never block the executor with it.
    let pw = f.password.clone();
    let ok = tokio::task::spawn_blocking(move || password::verify(&hash, &pw))
        .await
        .map_err(|e| {
            tracing::error!(username = %username, error = %e.to_string(), "login password check join failed");
            AppError::Internal(e.to_string())
        })?;
    if !ok {
        tracing::warn!(username = %username, role = %role, "login rejected: bad_password");
        return Ok(login_failure(
            &headers,
            "Invalid username or password",
            StatusCode::UNAUTHORIZED,
            state.turnstile.is_enabled(),
        ));
    }
    let (plain, hash) = tokens::generate();
    tokens::create(&state.pool, user_id, tokens::TokenKind::Web, &hash)
        .await
        .map_err(|e| {
            tracing::error!(username = %username, error = %e.to_string(), "login session create failed");
            AppError::Internal(e.to_string())
        })?;
    let dest = if role == "volunteer" { "/volunteer" } else { "/" };
    tracing::info!(username = %username, role = %role, dest, secure = cookie_secure(&headers, state.secure_cookies), "login ok");
    login_redirect(&headers, dest, &set_session_cookie(&plain, WEB_MAX_AGE, cookie_secure(&headers, state.secure_cookies)))
}

/// Staff logout: revoke the session cookie, clear it, redirect to login.
pub async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    if let Some(token) = session_cookie(&headers) {
        tokens::revoke(&state.pool, &sha256_hex(&token))
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
    }
    Ok((
        StatusCode::SEE_OTHER,
        [
            (LOCATION, "/login"),
            (SET_COOKIE, clear_session_cookie(cookie_secure(&headers, state.secure_cookies))),
        ],
        "",
    )
        .into_response())
}

/// Participant registration: user + pseudonymous participant + app token.
pub async fn register(
    State(state): State<AppState>,
    headers: HeaderMap,
    EnvelopeJson(b): EnvelopeJson<AuthBody>,
) -> Result<Response, AppError> {
    if !state.auth_limiter.check(auth_limit_key(&b.username, &headers)) {
        tracing::warn!(username = %b.username, "register rejected: rate_limited");
        return Err(AppError::RateLimited(
            "too many attempts — wait a moment".to_string(),
        ));
    }
    if let Err(e) = check_turnstile(&state, form_token(b.turnstile_token.as_deref(), b.cf_turnstile_response.as_deref()), REGISTER_ACTION, &headers).await {
        tracing::warn!(username = %b.username, detail = e.message(), "register rejected: turnstile");
        return Err(e);
    }
    if b.username.trim().is_empty() || b.password.is_empty() {
        return Err(AppError::BadRequest("username and password required".to_string()));
    }
    let pw = b.password.clone();
    let hash = tokio::task::spawn_blocking(move || password::hash(&pw))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .map_err(AppError::Internal)?;
    let mut tx = state.pool.begin().await.map_err(|e| AppError::Internal(e.to_string()))?;
    let user_id: i64 = match sqlx::query_scalar(
        "INSERT INTO users (username, password_hash, role) VALUES ($1,$2,'participant') RETURNING id",
    )
    .bind(b.username.trim())
    .bind(&hash)
    .fetch_one(&mut *tx)
    .await
    {
        Ok(id) => id,
        Err(e) if is_unique_violation(&e) => {
            tracing::warn!(username = %b.username, "register rejected: username_taken");
            return Err(AppError::Conflict("username taken".to_string()));
        }
        Err(e) => return Err(AppError::Internal(e.to_string())),
    };
    // Pseudonymous code; retry on the (unlikely) random collision.
    // Each attempt runs in a savepoint: a failed INSERT aborts only the
    // savepoint, so the retry (and the rest of the txn) can still succeed.
    let mut tries = 0;
    let participant_id: i64 = loop {
        tries += 1;
        let code = format!("P-{:04}", rand::random::<u16>() % 10000);
        sqlx::query("SAVEPOINT pcode")
            .execute(&mut *tx)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        match sqlx::query_scalar(
            "INSERT INTO participants (user_id, code) VALUES ($1,$2) RETURNING id",
        )
        .bind(user_id)
        .bind(&code)
        .fetch_one(&mut *tx)
        .await
        {
            Ok(id) => break id,
            Err(e) if is_unique_violation(&e) && tries < 10 => {
                sqlx::query("ROLLBACK TO SAVEPOINT pcode")
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| AppError::Internal(e.to_string()))?;
                continue;
            }
            Err(e) => return Err(AppError::Internal(e.to_string())),
        }
    };
    let _ = participant_id;
    let (plain, token_hash) = tokens::generate();
    let exp = tokens::expiry(tokens::TokenKind::App);
    sqlx::query(
        "INSERT INTO auth_tokens (user_id, token_hash, kind, expires_at) VALUES ($1,$2,'app',$3)",
    )
    .bind(user_id)
    .bind(&token_hash)
    .bind(exp)
    .execute(&mut *tx)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    tx.commit().await.map_err(|e| AppError::Internal(e.to_string()))?;
    tracing::info!(username = %b.username, "register ok");
    Ok((StatusCode::CREATED, Json(serde_json::json!({"token": plain, "expires_at": exp}))).into_response())
}

/// Participant app login.
pub async fn app_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    EnvelopeJson(b): EnvelopeJson<AuthBody>,
) -> Result<Response, AppError> {
    if !state.auth_limiter.check(auth_limit_key(&b.username, &headers)) {
        tracing::warn!(username = %b.username, "app_login rejected: rate_limited");
        return Err(AppError::RateLimited(
            "too many attempts — wait a moment".to_string(),
        ));
    }
    if let Err(e) = check_turnstile(&state, form_token(b.turnstile_token.as_deref(), b.cf_turnstile_response.as_deref()), APP_LOGIN_ACTION, &headers).await {
        tracing::warn!(username = %b.username, detail = e.message(), "app_login rejected: turnstile");
        return Err(e);
    }
    let row: Option<(i64, String, String)> =
        sqlx::query_as("SELECT id, role, password_hash FROM users WHERE username = $1")
            .bind(&b.username)
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
    let Some((user_id, role, hash)) = row else {
        tracing::warn!(username = %b.username, "app_login rejected: unknown_user");
        return Err(AppError::Unauthorized("invalid credentials".to_string()));
    };
    if role != "participant" {
        tracing::warn!(username = %b.username, role = %role, "app_login rejected: wrong_role");
        return Err(AppError::Unauthorized("invalid credentials".to_string()));
    }
    let pw = b.password.clone();
    let ok = tokio::task::spawn_blocking(move || password::verify(&hash, &pw))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    if !ok {
        tracing::warn!(username = %b.username, "app_login rejected: bad_password");
        return Err(AppError::Unauthorized("invalid credentials".to_string()));
    }
    let (plain, token_hash) = tokens::generate();
    let exp = tokens::create(&state.pool, user_id, tokens::TokenKind::App, &token_hash)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    tracing::info!(username = %b.username, "app_login ok");
    Ok((StatusCode::OK, Json(serde_json::json!({"token": plain, "expires_at": exp}))).into_response())
}

/// Participant app logout: revoke the bearer token.
pub async fn app_logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let Some(token) = bearer_token(&headers) else {
        return Err(AppError::Unauthorized("missing token".to_string()));
    };
    let hash = sha256_hex(token);
    let found = tokens::lookup(&state.pool, &hash)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    match found {
        Some(a) if a.kind == "app" => (),
        _ => return Err(AppError::Unauthorized("unknown token".to_string())),
    }
    tokens::revoke(&state.pool, &hash)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

fn is_unique_violation(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .is_some_and(|d| d.code().as_deref() == Some("23505"))
}
