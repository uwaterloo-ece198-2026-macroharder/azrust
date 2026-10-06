//! Startup config: read once, validate, fail fast.
//!
//! Every env knob is parsed here before the server binds, connects, or
//! verifies anything. Invalid values are fatal with a one-line reason
//! instead of a panic or a silently-broken runtime (e.g. verification
//! enabled with no secret would otherwise reject every login with no hint
//! at startup). Secrets are stored but never logged.

use std::collections::HashMap;

pub struct Config {
    pub database_url: String,
    pub port: u16,
    pub turnstile_enabled: bool,
    pub turnstile_secret: String,
    pub turnstile_hostnames: Vec<String>,
    pub assets_cdn: bool,
    /// `None` = auto from `X-Forwarded-Proto` per request.
    pub secure_cookies: Option<bool>,
    /// Human reason for the Turnstile mode (for the startup log).
    pub turnstile_note: &'static str,
}

/// Parse a `1/0/true/false` flag. Unset or empty counts as unset; anything
/// else is an error (silently ignoring a typo'd flag is how deployments end
/// up running with the opposite of the intended config).
fn flag(vars: &HashMap<String, String>, name: &str) -> Result<Option<bool>, String> {
    match vars.get(name).map(String::as_str) {
        None | Some("") => Ok(None),
        Some("1") | Some("true") => Ok(Some(true)),
        Some("0") | Some("false") => Ok(Some(false)),
        Some(v) => Err(format!("{name}={v:?} invalid: use 1/0 or true/false")),
    }
}

fn get(vars: &HashMap<String, String>, name: &str) -> String {
    vars.get(name).cloned().unwrap_or_default()
}

pub fn load_from(vars: &HashMap<String, String>) -> Result<Config, String> {
    // Deprecated `OFFLINE_DEMO=1` keeps meaning "verification off, local
    // assets" (only the literal "1", as before). The deprecation notice
    // itself is logged by main.rs, which owns tracing at that point.
    let offline_demo = vars.get("OFFLINE_DEMO").is_some_and(|v| v == "1");

    let database_url = get(vars, "DATABASE_URL");
    if database_url.is_empty() {
        return Err("DATABASE_URL must be set (see .env.example)".to_string());
    }
    match database_url.split("://").next() {
        Some("postgres") | Some("postgresql") => {}
        Some(scheme) => {
            return Err(format!(
                "DATABASE_URL has unsupported scheme {scheme:?}: use postgres://..."
            ));
        }
        None => return Err("DATABASE_URL is not a URL (see .env.example)".to_string()),
    }

    let port_raw = get(vars, "PORT");
    let port: u16 = if port_raw.is_empty() {
        3000
    } else {
        port_raw
            .parse()
            .map_err(|_| format!("PORT={port_raw:?} invalid: must be 1-65535"))?
    };
    if port == 0 {
        return Err("PORT=0 invalid: must be 1-65535".to_string());
    }

    // Explicit TURNSTILE_ENABLED wins; otherwise deprecated OFFLINE_DEMO=1
    // disables; otherwise verification is on iff a secret is configured.
    let secret = get(vars, "TURNSTILE_SECRET");
    let (turnstile_enabled, turnstile_note) = match flag(vars, "TURNSTILE_ENABLED")? {
        Some(true) => (true, "TURNSTILE_ENABLED=1"),
        Some(false) => (false, "TURNSTILE_ENABLED=0"),
        None if offline_demo => (false, "deprecated OFFLINE_DEMO=1"),
        None if !secret.is_empty() => (true, "TURNSTILE_SECRET set"),
        None => (false, "no TURNSTILE_SECRET"),
    };

    let turnstile_hostnames = crate::auth::turnstile::parse_hostnames(&get(
        vars,
        "TURNSTILE_HOSTNAMES",
    ));
    if turnstile_enabled {
        if secret.is_empty() {
            return Err(
                "Turnstile verification is enabled but TURNSTILE_SECRET is missing/empty".to_string(),
            );
        }
        if turnstile_hostnames.is_empty() {
            return Err(
                "TURNSTILE_HOSTNAMES is empty: the siteverify hostname check would reject every login"
                    .to_string(),
            );
        }
    }

    // Explicit ASSET_CDN wins; otherwise local only under deprecated
    // OFFLINE_DEMO=1, CDN in all other cases.
    let assets_cdn = match flag(vars, "ASSET_CDN")? {
        Some(v) => v,
        None => !offline_demo,
    };

    Ok(Config {
        database_url,
        port,
        turnstile_enabled,
        turnstile_secret: secret,
        turnstile_hostnames,
        assets_cdn,
        secure_cookies: flag(vars, "SECURE_COOKIES")?,
        turnstile_note,
    })
}

/// Load from the process environment. Fatal-exits with a logged reason on
/// invalid config; call after tracing init.
pub fn load() -> Config {
    let vars: HashMap<String, String> = std::env::vars().collect();
    match load_from(&vars) {
        Ok(cfg) => cfg,
        Err(e) => {
            tracing::error!("FATAL: invalid config: {e}");
            std::process::exit(1);
        }
    }
}

/// `DATABASE_URL` with credentials stripped (`postgres://user:pass@host/db`
/// becomes `host/db`) for safe logging.
pub fn db_display(url: &str) -> String {
    let after_scheme = url.split("://").nth(1).unwrap_or(url);
    after_scheme
        .split('@')
        .last()
        .unwrap_or(after_scheme)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn defaults_are_safe_offline_free() {
        let cfg = load_from(&vars(&[("DATABASE_URL", "postgres://u@h:5432/db")])).unwrap();
        assert_eq!(cfg.port, 3000);
        assert!(!cfg.turnstile_enabled);
        assert!(cfg.assets_cdn);
        assert_eq!(cfg.secure_cookies, None);
    }

    #[test]
    fn secret_auto_enables_turnstile() {
        let cfg = load_from(&vars(&[
            ("DATABASE_URL", "postgres://u@h:5432/db"),
            ("TURNSTILE_SECRET", "s3cret"),
            ("TURNSTILE_HOSTNAMES", "example.com"),
        ]))
        .unwrap();
        assert!(cfg.turnstile_enabled);
    }

    #[test]
    fn explicit_on_requires_secret_and_hostnames() {
        assert!(load_from(&vars(&[
            ("DATABASE_URL", "postgres://u@h:5432/db"),
            ("TURNSTILE_ENABLED", "1"),
        ]))
        .is_err());
        assert!(load_from(&vars(&[
            ("DATABASE_URL", "postgres://u@h:5432/db"),
            ("TURNSTILE_ENABLED", "1"),
            ("TURNSTILE_SECRET", "s3cret"),
        ]))
        .is_err());
        assert!(load_from(&vars(&[
            ("DATABASE_URL", "postgres://u@h:5432/db"),
            ("TURNSTILE_ENABLED", "true"),
            ("TURNSTILE_SECRET", "s3cret"),
            ("TURNSTILE_HOSTNAMES", "example.com"),
        ]))
        .is_ok());
    }

    #[test]
    fn garbage_flags_are_fatal() {
        let db = ("DATABASE_URL", "postgres://u@h:5432/db");
        assert!(load_from(&vars(&[db, ("TURNSTILE_ENABLED", "yes")])).is_err());
        assert!(load_from(&vars(&[db, ("ASSET_CDN", "maybe")])).is_err());
        assert!(load_from(&vars(&[db, ("SECURE_COOKIES", "2")])).is_err());
        assert!(load_from(&vars(&[db, ("PORT", "abc")])).is_err());
        assert!(load_from(&vars(&[db, ("PORT", "0")])).is_err());
        assert!(load_from(&vars(&[db, ("PORT", "70000")])).is_err());
    }

    #[test]
    fn database_url_is_required_and_checked() {
        assert!(load_from(&vars(&[])).is_err());
        assert!(load_from(&vars(&[("DATABASE_URL", "sqlite://x")])).is_err());
        assert!(
            load_from(&vars(&[("DATABASE_URL", "postgres://u@h:5432/db")])).is_ok()
        );
    }

    #[test]
    fn deprecated_offline_demo_still_disables_and_localizes() {
        let cfg = load_from(&vars(&[
            ("DATABASE_URL", "postgres://u@h:5432/db"),
            ("OFFLINE_DEMO", "1"),
            ("TURNSTILE_SECRET", "s3cret"),
            ("TURNSTILE_HOSTNAMES", "example.com"),
        ]))
        .unwrap();
        assert!(!cfg.turnstile_enabled);
        assert!(!cfg.assets_cdn);
        assert_eq!(cfg.turnstile_note, "deprecated OFFLINE_DEMO=1");
    }

    #[test]
    fn explicit_flags_beat_deprecated_offline_demo() {
        let cfg = load_from(&vars(&[
            ("DATABASE_URL", "postgres://u@h:5432/db"),
            ("OFFLINE_DEMO", "1"),
            ("TURNSTILE_ENABLED", "1"),
            ("TURNSTILE_SECRET", "s3cret"),
            ("TURNSTILE_HOSTNAMES", "example.com"),
            ("ASSET_CDN", "1"),
        ]))
        .unwrap();
        assert!(cfg.turnstile_enabled);
        assert!(cfg.assets_cdn);
    }
}
