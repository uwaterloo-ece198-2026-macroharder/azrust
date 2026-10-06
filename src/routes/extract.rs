//! Request extractors that own input-parsing errors.
//!
//! axum's built-in `Json`/`Form`/`Query` rejections render as plaintext and
//! bypass both the API error envelope (`AppError`) and the htmx toast
//! contract (`htmx::form_err`). These thin wrappers map every parse failure
//! into the right surface up front, so handlers only deal with *domain*
//! errors (unknown participant, bad block, code taken, …).
//!
//! - [`EnvelopeJson`]: JSON APIs — failure becomes `400` + envelope.
//! - [`EnvelopeForm`]: plain-HTML forms — same (browsers see the error page
//!   via the content-negotiation layer in [`super::html_error_pages`]).
//! - [`EnvelopeQuery`]: query strings on JSON APIs — same.
//! - [`FragmentForm`]: htmx fragment forms — failure goes through the toast
//!   contract (`200 + HX-Reswap: none` for htmx, envelope otherwise).
//! - [`FragmentBody`]: fragment endpoints accepting JSON *or* form-encoded
//!   bodies (assign/zone/bulk serve both htmx forms and JSON callers).
//!
//! Deliberate exception: `POST /login` parses its form by hand, because a
//! failure there must re-render the login page with a banner, not the
//! envelope or a toast.

use axum::extract::{FromRequest, Request};
use axum::response::Response;

use super::htmx;
use crate::error::AppError;

/// Cap for [`FragmentBody`]: fragment forms/JSON are tiny (assign, zone,
/// bulk). Matches axum's default 2MB body limit, enforced before parsing so
/// oversized requests are rejected cheaply.
const MAX_FRAGMENT_BYTES: usize = 2 * 1024 * 1024;

/// JSON body with envelope errors (participant/app/admin JSON APIs).
pub struct EnvelopeJson<T>(pub T);

impl<T, S> FromRequest<S> for EnvelopeJson<T>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = AppError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let path = req.uri().path().to_string();
        match axum::Json::<T>::from_request(req, state).await {
            Ok(axum::Json(v)) => Ok(Self(v)),
            Err(e) => {
                tracing::warn!(path = %path, error = %e.body_text(), "rejected: bad JSON");
                Err(AppError::BadRequest(format!("bad JSON: {}", e.body_text())))
            }
        }
    }
}

/// Form body with envelope errors (plain-HTML posts like start-session).
pub struct EnvelopeForm<T>(pub T);

impl<T, S> FromRequest<S> for EnvelopeForm<T>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = AppError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let path = req.uri().path().to_string();
        match axum::Form::<T>::from_request(req, state).await {
            Ok(axum::Form(v)) => Ok(Self(v)),
            Err(e) => {
                tracing::warn!(path = %path, error = %e.body_text(), "rejected: bad form");
                Err(AppError::BadRequest(format!("bad form: {}", e.body_text())))
            }
        }
    }
}

/// Query string with envelope errors.
pub struct EnvelopeQuery<T>(pub T);

impl<T, S> FromRequest<S> for EnvelopeQuery<T>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = AppError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let path = req.uri().path().to_string();
        match axum::extract::Query::<T>::from_request(req, state).await {
            Ok(axum::extract::Query(v)) => Ok(Self(v)),
            Err(e) => {
                tracing::warn!(path = %path, error = %e.body_text(), "rejected: bad query");
                Err(AppError::BadRequest(format!("bad query: {}", e.body_text())))
            }
        }
    }
}

/// Form body for htmx fragment endpoints (block, admin writes): parse
/// failures go through the toast contract instead of vanishing.
pub struct FragmentForm<T>(pub T);

impl<T, S> FromRequest<S> for FragmentForm<T>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let path = req.uri().path().to_string();
        let is_htmx = htmx::is_htmx(req.headers());
        match axum::Form::<T>::from_request(req, state).await {
            Ok(axum::Form(v)) => Ok(Self(v)),
            Err(e) => Err(fragment_rejection(
                &path,
                is_htmx,
                AppError::BadRequest(format!("bad form: {}", e.body_text())),
            )),
        }
    }
}

/// JSON-or-form body for fragment endpoints serving both htmx forms and JSON
/// callers (assign/zone/bulk). Content-Type decides, exactly like a browser
/// vs. API client split; parse failures go through the toast contract.
pub struct FragmentBody<T>(pub T);

impl<T, S> FromRequest<S> for FragmentBody<T>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(req: Request, _state: &S) -> Result<Self, Self::Rejection> {
        let path = req.uri().path().to_string();
        let is_htmx = htmx::is_htmx(req.headers());
        let is_json = req
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.starts_with("application/json"));
        let bytes = axum::body::to_bytes(req.into_body(), MAX_FRAGMENT_BYTES)
            .await
            .map_err(|e| {
                fragment_rejection(
                    &path,
                    is_htmx,
                    AppError::BadRequest(format!("bad body: {e}")),
                )
            })?;
        if is_json {
            serde_json::from_slice::<T>(&bytes).map(Self).map_err(|e| {
                fragment_rejection(
                    &path,
                    is_htmx,
                    AppError::BadRequest(format!("bad JSON: {e}")),
                )
            })
        } else {
            serde_urlencoded::from_bytes::<T>(&bytes)
                .map(Self)
                .map_err(|e| {
                    fragment_rejection(
                        &path,
                        is_htmx,
                        AppError::BadRequest(format!("bad form: {e}")),
                    )
                })
        }
    }
}

/// Log once at warn (parse failures are client faults, always worth a line)
/// and render through the toast contract.
fn fragment_rejection(path: &str, is_htmx: bool, err: AppError) -> Response {
    tracing::warn!(path = %path, error = err.message(), "rejected: bad body");
    htmx::form_err_for(is_htmx, err)
}
