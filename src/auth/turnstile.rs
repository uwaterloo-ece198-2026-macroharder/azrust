use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Cloudflare Turnstile gate (Backend §6.1).
/// `disabled()` is for tests and the offline-demo flag only; the default
/// is fail-closed (verification errors reject).
///
/// Canonical siteverify contract: browser → this backend → siteverify.
/// The handler requires a non-empty token (1–2048 chars), `success == true`,
/// the expected per-surface `action`, and a `hostname` in the deployment's
/// `TURNSTILE_HOSTNAMES` allowlist. Never call siteverify from the browser.
///
/// Verification goes through `reqwest` rather than `cf-turnstile`'s bundled
/// hyper client: this binary enables both the `ring` and `aws-lc-rs`
/// rustls crypto providers (via reqwest + hyper-rustls), so any client
/// that relies on rustls' implicit process-default provider panics at
/// request time with "Could not automatically determine the
/// process-level CryptoProvider" — which closes the connection without a
/// response (`ERR_EMPTY_RESPONSE` on `POST /login`). `reqwest` selects a
/// provider explicitly and is therefore panic-free here.
#[derive(Clone)]
pub struct Verifier {
    secret: Option<String>,
    hostnames: Vec<String>,
    client: reqwest::Client,
}

const SITEVERIFY_URL: &str = "https://challenges.cloudflare.com/turnstile/v0/siteverify";

#[derive(Serialize)]
struct SiteVerifyRequest<'a> {
    secret: &'a str,
    response: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    remoteip: Option<&'a str>,
}

#[derive(Deserialize)]
struct SiteVerifyResponse {
    success: bool,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    hostname: Option<String>,
    #[serde(default, rename = "error-codes")]
    error_codes: Vec<String>,
}

/// Parse `TURNSTILE_HOSTNAMES` (`"host1,host2"`) into a trimmed list.
/// Production must not include `localhost` or `127.0.0.1`.
pub fn parse_hostnames(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .collect()
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

impl Verifier {
    pub fn disabled() -> Self {
        Self {
            secret: None,
            hostnames: Vec::new(),
            client: http_client(),
        }
    }

    pub fn live(secret: String) -> Self {
        Self {
            secret: Some(secret),
            hostnames: Vec::new(),
            client: http_client(),
        }
    }

    /// Live verifier with an explicit hostname allowlist (from
    /// `TURNSTILE_HOSTNAMES`). Fail-closed: empty secret or empty
    /// hostnames reject without a network call.
    pub fn live_with_hostnames(secret: String, hostnames: Vec<String>) -> Self {
        Self {
            secret: Some(secret),
            hostnames,
            client: http_client(),
        }
    }

    /// Build from the process environment (`TURNSTILE_SECRET` +
    /// `TURNSTILE_HOSTNAMES`). Returns `None` when no secret is configured.
    pub fn from_env() -> Option<Self> {
        let secret = std::env::var("TURNSTILE_SECRET").ok()?;
        if secret.is_empty() {
            return None;
        }
        let hostnames = std::env::var("TURNSTILE_HOSTNAMES")
            .map(|v| parse_hostnames(&v))
            .unwrap_or_default();
        Some(Self::live_with_hostnames(secret, hostnames))
    }

    /// Whether verification (and therefore the browser widget) is on.
    /// When disabled, login pages must not reference Cloudflare at all —
    /// no SDK script, no widget — so offline demos make zero external calls.
    pub fn is_enabled(&self) -> bool {
        self.secret.is_some()
    }

    pub async fn verify(
        &self,
        token: &str,
        expected_action: &str,
        remote_ip: Option<&str>,
    ) -> Result<(), String> {
        let Some(secret) = &self.secret else {
            return Ok(());
        };
        // Fail closed before any network call when the deployment is not
        // fully configured. This also keeps unit tests offline.
        if secret.is_empty() {
            return Err("turnstile not configured".to_string());
        }
        if token.is_empty() {
            return Err("turnstile token required".to_string());
        }
        if token.len() > 2048 {
            return Err("turnstile token required".to_string());
        }
        if expected_action.is_empty() {
            return Err("turnstile not configured".to_string());
        }
        if self.hostnames.is_empty() {
            return Err("turnstile not configured".to_string());
        }
        // Canonical form-encoded siteverify body (never from the browser).
        let body = serde_urlencoded::to_string(&SiteVerifyRequest {
            secret,
            response: token,
            remoteip: remote_ip.filter(|s| !s.is_empty()),
        })
        .map_err(|e| e.to_string())?;
        let resp = self
            .client
            .post(SITEVERIFY_URL)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    "turnstile verification timed out".to_string()
                } else {
                    format!("turnstile verification failed: {e}")
                }
            })?;
        if !resp.status().is_success() {
            return Err(format!("turnstile verification failed: siteverify {}", resp.status()));
        }
        let result: SiteVerifyResponse = resp.json().await.map_err(|e| e.to_string())?;
        if !result.success {
            if result.error_codes.is_empty() {
                return Err("turnstile verification failed".to_string());
            }
            return Err(format!(
                "turnstile verification failed: {}",
                result.error_codes.join(", ")
            ));
        }
        if result.action.as_deref() != Some(expected_action) {
            return Err("turnstile verification failed".to_string());
        }
        match result.hostname.as_deref() {
            Some(h) if self.hostnames.iter().any(|e| e == h) => Ok(()),
            _ => Err("turnstile verification failed".to_string()),
        }
    }
}
