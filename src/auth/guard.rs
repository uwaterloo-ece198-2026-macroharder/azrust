use axum::extract::FromRequestParts;
use axum::http::header::COOKIE;
use axum::http::request::Parts;
use axum::http::HeaderMap;

use crate::auth::tokens;
use crate::error::AppError;
use crate::state::AppState;

/// Any staff session (instructor or volunteer), via the `session` cookie.
pub struct StaffAuth {
    pub user_id: i64,
    pub username: String,
    pub role: String,
}

/// Participant (or staff) API caller, via `Authorization: Bearer`.
pub struct AppAuth {
    pub user_id: i64,
    pub username: String,
    pub role: String,
}

/// Instructor-only endpoints (dashboard, commands, exports).
/// Volunteers get 403 here; they have their own read-only routes.
pub struct InstructorAuth(pub StaffAuth);

impl FromRequestParts<AppState> for StaffAuth {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let token = session_cookie(&parts.headers)
            .ok_or_else(|| AppError::Unauthorized("staff login required".to_string()))?;
        let found = tokens::lookup(&state.pool, &crate::routes::sha256_hex(&token))
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        match found {
            Some(a) if a.role == "instructor" || a.role == "volunteer" => Ok(Self {
                user_id: a.user_id,
                username: a.username,
                role: a.role,
            }),
            _ => Err(AppError::Unauthorized("staff login required".to_string())),
        }
    }
}

impl FromRequestParts<AppState> for InstructorAuth {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let staff = StaffAuth::from_request_parts(parts, state).await?;
        if staff.role != "instructor" {
            return Err(AppError::Forbidden("instructors only".to_string()));
        }
        Ok(Self(staff))
    }
}

impl FromRequestParts<AppState> for AppAuth {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let token = crate::routes::bearer_token(&parts.headers)
            .ok_or_else(|| AppError::Unauthorized("missing token".to_string()))?;
        let found = tokens::lookup(&state.pool, &crate::routes::sha256_hex(token))
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        match found {
            Some(a) => Ok(Self {
                user_id: a.user_id,
                username: a.username,
                role: a.role,
            }),
            None => Err(AppError::Unauthorized("unknown token".to_string())),
        }
    }
}

pub(crate) fn session_cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get(COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .map(str::trim)
        .find_map(|p| p.strip_prefix("session="))
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}
