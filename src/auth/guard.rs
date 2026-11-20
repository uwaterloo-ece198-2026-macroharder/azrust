use axum::extract::FromRequestParts;
use axum::http::header::{COOKIE, LOCATION};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::auth::tokens;
use crate::error::AppError;
use crate::state::AppState;

/// Any staff session (admin, instructor, or volunteer), via the `session` cookie.
pub struct StaffAuth {
    pub user_id: i64,
    pub username: String,
    pub role: String,
}

impl StaffAuth {
    pub fn is_admin(&self) -> bool {
        self.role == "admin"
    }

    pub fn is_instructor_or_admin(&self) -> bool {
        self.role == "admin" || self.role == "instructor"
    }
}

/// Participant API caller, via `Authorization: Bearer` (kind=`app`).
pub struct AppAuth {
    pub user_id: i64,
    pub username: String,
    pub role: String,
}

/// Instructor/admin endpoints (dashboard, commands, exports).
/// Volunteers get 403 here; they have their own read-only routes.
pub struct InstructorAuth(pub StaffAuth);

/// Admin-only endpoints (staff role changes, password resets, admin creation).
pub struct AdminAuth(pub StaffAuth);

/// Instructor auth for full-page browser routes (e.g. `GET /`).
/// Unauthenticated visits get a 303 to `/login` instead of a JSON 401 so
/// the browser lands on the login form; wrong-role still 403s as JSON.
pub struct InstructorPageAuth(pub StaffAuth);

/// Staff auth for full-page browser routes (e.g. `/volunteer`, `/volunteer/{id}`).
/// Browser navigations (`Accept: text/html`) with an expired/missing session
/// redirect 303 to `/login`; non-HTML API/test clients still get 401 JSON.
pub struct StaffPageAuth(pub StaffAuth);

impl FromRequestParts<AppState> for StaffPageAuth {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        match StaffAuth::from_request_parts(parts, state).await {
            Ok(auth) => Ok(Self(auth)),
            Err(AppError::Unauthorized(msg)) => {
                let wants_html = parts
                    .headers
                    .get(axum::http::header::ACCEPT)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|a| a.contains("text/html"));
                if wants_html {
                    Err((StatusCode::SEE_OTHER, [(LOCATION, "/login")], "").into_response())
                } else {
                    Err(AppError::Unauthorized(msg).into_response())
                }
            }
            Err(e) => Err(e.into_response()),
        }
    }
}

impl FromRequestParts<AppState> for InstructorPageAuth {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        match InstructorAuth::from_request_parts(parts, state).await {
            Ok(auth) => Ok(Self(auth.0)),
            Err(AppError::Unauthorized(_)) => Err((
                StatusCode::SEE_OTHER,
                [(LOCATION, "/login")],
                "",
            )
                .into_response()),
            Err(e) => Err(e.into_response()),
        }
    }
}

impl FromRequestParts<AppState> for StaffAuth {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let path = parts.uri.path().to_string();
        let token = session_cookie(&parts.headers)
            .ok_or_else(|| {
                tracing::warn!(path = %path, "auth rejected: no_session");
                AppError::Unauthorized("staff login required".to_string())
            })?;
        let found = tokens::lookup(&state.pool, &crate::routes::sha256_hex(&token))
            .await
            .map_err(|e| {
                tracing::error!(path = %path, error = %e.to_string(), "auth session lookup failed");
                AppError::Internal(e.to_string())
            })?;
        match found {
            Some(a)
                if a.kind == "web"
                    && (a.role == "admin" || a.role == "instructor" || a.role == "volunteer") =>
            {
                Ok(Self {
                    user_id: a.user_id,
                    username: a.username,
                    role: a.role,
                })
            }
            Some(a) => {
                tracing::warn!(path = %path, role = %a.role, kind = %a.kind, "auth rejected: wrong_role");
                Err(AppError::Unauthorized("staff login required".to_string()))
            }
            _ => {
                tracing::warn!(path = %path, "auth rejected: unknown_session");
                Err(AppError::Unauthorized("staff login required".to_string()))
            }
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
        if !staff.is_instructor_or_admin() {
            tracing::warn!(path = %parts.uri.path(), role = %staff.role, "auth rejected: instructors_only");
            return Err(AppError::Forbidden("instructors only".to_string()));
        }
        Ok(Self(staff))
    }
}

impl FromRequestParts<AppState> for AdminAuth {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let staff = StaffAuth::from_request_parts(parts, state).await?;
        if !staff.is_admin() {
            tracing::warn!(path = %parts.uri.path(), role = %staff.role, "auth rejected: admins_only");
            return Err(AppError::Forbidden("admins only".to_string()));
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
        let token = crate::routes::bearer_token(&parts.headers).ok_or_else(|| {
            tracing::warn!(path = %parts.uri.path(), "auth rejected: no_bearer");
            AppError::Unauthorized("missing token".to_string())
        })?;
        let found = tokens::lookup(&state.pool, &crate::routes::sha256_hex(token))
            .await
            .map_err(|e| {
                tracing::error!(path = %parts.uri.path(), error = %e.to_string(), "auth token lookup failed");
                AppError::Internal(e.to_string())
            })?;
        match found {
            Some(a) if a.kind == "app" && a.role == "participant" => Ok(Self {
                user_id: a.user_id,
                username: a.username,
                role: a.role,
            }),
            Some(a) => {
                tracing::warn!(path = %parts.uri.path(), role = %a.role, kind = %a.kind, "auth rejected: wrong_token_kind");
                Err(AppError::Unauthorized("unknown token".to_string()))
            }
            _ => {
                tracing::warn!(path = %parts.uri.path(), "auth rejected: unknown_token");
                Err(AppError::Unauthorized("unknown token".to_string()))
            }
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
