use std::time::Duration;

use crate::auth::turnstile::Verifier;
use crate::broadcaster::Broadcaster;
use crate::commands::CmdRegistry;
use crate::live::LiveState;
use crate::ratelimit::RateLimiter;

#[derive(Clone)]
pub struct AppState {
    pub pool: sqlx::PgPool,
    pub ws: WsLimits,
    pub registry: CmdRegistry,
    pub live: LiveState,
    pub broadcaster: Broadcaster,
    pub limiter: RateLimiter,
    /// Stricter rate limiter for login/register endpoints (10 attempts/min per IP+username).
    pub auth_limiter: RateLimiter,
    /// Fail-closed by default (empty secret rejects); tests use `Verifier::disabled()`.
    pub turnstile: Verifier,
    /// Validated `SECURE_COOKIES` (`None` = auto from `X-Forwarded-Proto`).
    /// Set from [`Config`](crate::config::Config) at startup; `None` in tests.
    pub secure_cookies: Option<bool>,
}

impl AppState {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self {
            pool,
            ws: WsLimits::default(),
            registry: CmdRegistry::default(),
            live: LiveState::default(),
            broadcaster: Broadcaster::default(),
            limiter: RateLimiter::default(),
            auth_limiter: RateLimiter::new(10, Duration::from_secs(60)),
            turnstile: Verifier::live(String::new()),
            secure_cookies: None,
        }
    }
}

#[derive(Clone, Copy)]
pub struct WsLimits {
    pub hello_timeout: Duration,
    pub idle_timeout: Duration,
    pub ping_interval: Duration,
}

impl Default for WsLimits {
    fn default() -> Self {
        Self {
            hello_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(60),
            ping_interval: Duration::from_secs(15),
        }
    }
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
