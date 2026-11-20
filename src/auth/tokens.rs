use chrono::{DateTime, Duration, Utc};

/// Opaque session tokens: 32 random bytes rendered hex; only the
/// sha256 is stored (`auth_tokens.token_hash`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Web,
    App,
}

impl TokenKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::App => "app",
        }
    }

    /// Lifetimes per Backend §6.1: 12h web, 30d app.
    pub fn ttl(&self) -> Duration {
        match self {
            Self::Web => Duration::hours(12),
            Self::App => Duration::days(30),
        }
    }
}

pub struct Authed {
    pub user_id: i64,
    pub username: String,
    pub role: String,
    pub kind: String,
}

/// Returns (plaintext token, hex sha256 for storage).
pub fn generate() -> (String, String) {
    let bytes: [u8; 32] = rand::random();
    let plain: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    (plain.clone(), crate::routes::sha256_hex(&plain))
}

pub fn expiry(kind: TokenKind) -> DateTime<Utc> {
    Utc::now() + kind.ttl()
}

pub async fn create(
    pool: &sqlx::PgPool,
    user_id: i64,
    kind: TokenKind,
    hash: &str,
) -> Result<DateTime<Utc>, sqlx::Error> {
    let exp = expiry(kind);
    sqlx::query(
        "INSERT INTO auth_tokens (user_id, token_hash, kind, expires_at) VALUES ($1,$2,$3,$4)",
    )
    .bind(user_id)
    .bind(hash)
    .bind(kind.as_str())
    .bind(exp)
    .execute(pool)
    .await?;
    Ok(exp)
}

/// Resolve a token hash to its user; expired tokens do not resolve.
/// Callers must check `kind` (`web` vs `app`) and `role` — lookup alone
/// does not enforce them (API spec §8 matrix).
pub async fn lookup(pool: &sqlx::PgPool, hash: &str) -> Result<Option<Authed>, sqlx::Error> {
    sqlx::query_as::<_, (i64, String, String, String)>(
        "SELECT u.id, u.username, u.role, t.kind FROM auth_tokens t
         JOIN users u ON u.id = t.user_id
         WHERE t.token_hash = $1 AND t.expires_at > now()",
    )
    .bind(hash)
    .fetch_optional(pool)
    .await
    .map(|opt| {
        opt.map(|(user_id, username, role, kind)| Authed {
            user_id,
            username,
            role,
            kind,
        })
    })
}

pub async fn revoke(pool: &sqlx::PgPool, hash: &str) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM auth_tokens WHERE token_hash = $1")
        .bind(hash)
        .execute(pool)
        .await
        .map(|_| ())
}

/// Revoke every active session token for a user (used on admin password reset
/// or role downgrade so old sessions cannot linger).
pub async fn revoke_all_for_user(pool: &sqlx::PgPool, user_id: i64) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM auth_tokens WHERE user_id = $1")
        .bind(user_id)
        .execute(pool)
        .await
        .map(|_| ())
}

/// Revoke all sessions for a user except the caller's current token (used on
/// self-service password change so other devices are signed out without
/// kicking the active browser).
pub async fn revoke_others_for_user(
    pool: &sqlx::PgPool,
    user_id: i64,
    keep_hash: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM auth_tokens WHERE user_id = $1 AND token_hash <> $2")
        .bind(user_id)
        .bind(keep_hash)
        .execute(pool)
        .await
        .map(|_| ())
}
