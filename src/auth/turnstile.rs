use std::time::Duration;

use cf_turnstile::{SiteVerifyRequest, TurnstileClient};
use secrecy::Secret;

/// Cloudflare Turnstile gate (Backend §6.1).
/// `disabled()` is for tests and the offline-demo flag only; the default
/// is fail-closed (verification errors reject). The HTTPS client is built
/// lazily so merely constructing a live verifier never touches the
/// network or the process TLS state.
#[derive(Clone)]
pub struct Verifier {
    secret: Option<String>,
}

impl Verifier {
    pub fn disabled() -> Self {
        Self { secret: None }
    }

    pub fn live(secret: String) -> Self {
        Self {
            secret: Some(secret),
        }
    }

    /// Whether verification (and therefore the browser widget) is on.
    /// When disabled, login pages must not reference Cloudflare at all —
    /// no SDK script, no widget — so offline demos make zero external calls.
    pub fn is_enabled(&self) -> bool {
        self.secret.is_some()
    }

    pub async fn verify(&self, token: &str) -> Result<(), String> {
        let Some(secret) = &self.secret else {
            return Ok(());
        };
        if token.is_empty() {
            return Err("turnstile token required".to_string());
        }
        let client = TurnstileClient::new(Secret::new(secret.clone()));
        let resp = tokio::time::timeout(
            Duration::from_secs(5),
            client.siteverify(SiteVerifyRequest {
                response: token.to_string(),
                ..Default::default()
            }),
        )
        .await
        .map_err(|_| "turnstile verification timed out".to_string())?
        .map_err(|e| e.to_string())?;
        resp.success
            .then_some(())
            .ok_or_else(|| "turnstile verification failed".to_string())
    }
}
