use axum::{
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

/// HTTP error mapped to the Server API Specification §0 conventions.
///
/// Renders as `{ "type": "error", "code": "<code>", "message": "<human>" }`
/// with the status from the code→status table.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("bad_request: {0}")]
    BadRequest(String),
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("not_found: {0}")]
    NotFound(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("too_large: {0}")]
    TooLarge(String),
    #[error("invalid_frame: {0}")]
    InvalidFrame(String),
    #[error("rate_limited: {0}")]
    RateLimited(String),
    #[error("internal: {0}")]
    Internal(String),
}

impl AppError {
    /// Spec error code string (`bad_request`, `unauthorized`, ...).
    pub fn code(&self) -> &'static str {
        match self {
            Self::BadRequest(_) => "bad_request",
            Self::Unauthorized(_) => "unauthorized",
            Self::Forbidden(_) => "forbidden",
            Self::NotFound(_) => "not_found",
            Self::Conflict(_) => "conflict",
            Self::TooLarge(_) => "too_large",
            Self::InvalidFrame(_) => "invalid_frame",
            Self::RateLimited(_) => "rate_limited",
            Self::Internal(_) => "internal",
        }
    }

    /// HTTP status for the code per spec table.
    pub fn status(&self) -> StatusCode {
        match self {
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::TooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            Self::InvalidFrame(_) => StatusCode::UNPROCESSABLE_ENTITY,
            Self::RateLimited(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// Human-readable message carried in the `message` field.
    pub fn message(&self) -> &str {
        match self {
            Self::BadRequest(m)
            | Self::Unauthorized(m)
            | Self::Forbidden(m)
            | Self::NotFound(m)
            | Self::Conflict(m)
            | Self::TooLarge(m)
            | Self::InvalidFrame(m)
            | Self::RateLimited(m)
            | Self::Internal(m) => m,
        }
    }

    /// Constructor for `invalid_frame` (422) errors.
    pub fn invalid_frame(msg: impl Into<String>) -> Self {
        Self::InvalidFrame(msg.into())
    }

    /// Constructor mapping a `protocol::validate` failure (`Err(String)`)
    /// to `invalid_frame` (422) per API spec §1.
    pub fn from_validation(reason: String) -> Self {
        Self::InvalidFrame(reason)
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let status = self.status();
        // Storage/driver internals must never reach clients (bands, apps,
        // browsers). The detail is logged here, at the response boundary, so
        // every internal failure is recorded exactly once even when the
        // handler didn't log it — the client just gets a generic message.
        let message = match &self {
            Self::Internal(detail) => {
                tracing::error!(error = %detail, "internal error");
                "internal error".to_string()
            }
            other => other.message().to_string(),
        };
        let body = Json(json!({
            "type": "error",
            "code": self.code(),
            "message": message,
        }));
        let mut response = (status, body).into_response();
        if matches!(self, Self::RateLimited(_)) {
            response.headers_mut().insert(
                "retry-after",
                HeaderValue::from_static("1"),
            );
        }
        response
    }
}
