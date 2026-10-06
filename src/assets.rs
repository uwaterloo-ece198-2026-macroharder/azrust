//! Browser JS asset URLs: vendored-local vs CDN.
//!
//! Version constants MUST match `scripts/vendor.sh` (`HTMX_VER`, `SSE_VER`,
//! `PETITE_VUE_VER`, `CHARTJS_VER`) — the local files and the CDN
//! URLs are the same bytes at the same versions. CDN paths differ per
//! package, so each asset has its own URL builder below (a plain base-URL
//! switch cannot work).
//!
//! Selection rule: explicit `ASSET_CDN=1/0` wins; otherwise local
//! `/static/vendor/*` only under deprecated `OFFLINE_DEMO=1`, CDN in all
//! other cases (including a bare checkout with no asset env set).
//! Call `init()` once at startup (after dotenv); templates call the
//! `pub fn` accessors directly, e.g. `<script src="{{ crate::assets::htmx() }}">`.
//!
//! CSS is not covered here: `assets/app.css` is compiled by build.rs into
//! `static/app.css` (see [`css_hash`] for its cache-buster).

use std::sync::OnceLock;

pub const HTMX_VER: &str = "2.0.4";
pub const SSE_VER: &str = "2.2.4";
pub const PETITE_VUE_VER: &str = "0.4.1";
pub const CHARTJS_VER: &str = "4.4.7";

/// Bump when any `static/*.js` app file changes: local vendor/app URLs carry
/// it as `?v=` so browsers drop stale heuristic caches (detail island +
/// chart.js must stay in sync). CDN URLs embed versions already.
pub const LOCAL_CACHE_BUST: &str = "4";

pub struct Urls {
    pub htmx: String,
    pub sse: String,
    pub petite_vue: String,
    pub chart: String,
}

static CONFIG: OnceLock<Urls> = OnceLock::new();

fn resolve() -> Urls {
    let cdn = match std::env::var("ASSET_CDN").as_deref() {
        Ok("1") | Ok("true") => true,
        Ok("0") | Ok("false") => false,
        // Deprecated OFFLINE_DEMO=1 keeps meaning "fully local"; the
        // deprecation notice itself is logged by main.rs.
        _ => std::env::var("OFFLINE_DEMO").as_deref() != Ok("1"),
    };
    Urls::new(cdn)
}

impl Urls {
    pub fn new(cdn: bool) -> Self {
        if cdn {
            Self {
                htmx: format!(
                    "https://cdn.jsdelivr.net/npm/htmx.org@{HTMX_VER}/dist/htmx.min.js"
                ),
                sse: format!(
                    "https://cdn.jsdelivr.net/npm/htmx-ext-sse@{SSE_VER}/sse.js"
                ),
                petite_vue: format!(
                    "https://cdn.jsdelivr.net/npm/petite-vue@{PETITE_VUE_VER}/dist/petite-vue.iife.js"
                ),
                chart: format!(
                    "https://cdn.jsdelivr.net/npm/chart.js@{CHARTJS_VER}/dist/chart.umd.min.js"
                ),
            }
        } else {
            Self {
                htmx: "/static/vendor/htmx.min.js".to_string(),
                sse: "/static/vendor/htmx-ext-sse.js".to_string(),
                petite_vue: format!(
                    "/static/vendor/petite-vue.iife.js?v={LOCAL_CACHE_BUST}"
                ),
                chart: format!(
                    "/static/vendor/chart.umd.min.js?v={LOCAL_CACHE_BUST}"
                ),
            }
        }
    }

    /// `true` when serving the pinned CDN URLs.
    pub fn is_cdn(&self) -> bool {
        self.htmx.starts_with("https://")
    }
}

/// Load startup config into the process-wide table. Prefer `init_with`
/// from validated [`Config`](crate::config::Config); falls back to env
/// (legacy path, e.g. tests that never call `main`).
pub fn init_with(cdn: bool) {
    let _ = CONFIG.set(Urls::new(cdn));
}

pub fn init() {
    let _ = CONFIG.set(resolve());
}

fn urls() -> &'static Urls {
    CONFIG.get_or_init(resolve)
}

/// Short mode string for the startup log, e.g. `cdn` / `local`.
pub fn mode() -> &'static str {
    if urls().is_cdn() {
        "cdn"
    } else {
        "local"
    }
}

/// One-line version pin summary for the startup log (skew detector).
pub fn describe() -> String {
    format!(
        "{} (htmx {}, sse {}, petite-vue {}, chart.js {}, css {})",
        mode(),
        HTMX_VER,
        SSE_VER,
        PETITE_VUE_VER,
        CHARTJS_VER,
        css_hash(),
    )
}

/// Content fingerprint of the build-time CSS bundle (`static/app.css`,
/// compiled by build.rs): `?v=` cache-buster for the stylesheet link.
/// Falls back to `"dev"` when built without build.rs (some IDE pipelines).
pub fn css_hash() -> &'static str {
    option_env!("AZRUST_CSS_HASH").unwrap_or("dev")
}

pub fn htmx() -> &'static str {
    &urls().htmx
}

pub fn sse() -> &'static str {
    &urls().sse
}

pub fn petite_vue() -> &'static str {
    &urls().petite_vue
}

pub fn chart() -> &'static str {
    &urls().chart
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cdn_urls_pin_versions_per_package() {
        let u = Urls::new(true);
        assert!(u.is_cdn());
        assert!(u.htmx.contains(&format!("htmx.org@{HTMX_VER}")));
        assert!(u.sse.contains(&format!("htmx-ext-sse@{SSE_VER}")));
        assert!(u.petite_vue.contains(&format!("petite-vue@{PETITE_VUE_VER}")));
        assert!(u.chart.contains(&format!("chart.js@{CHARTJS_VER}")));
    }

    #[test]
    fn local_urls_stay_on_static_vendor() {
        let u = Urls::new(false);
        assert!(!u.is_cdn());
        for url in [&u.htmx, &u.sse, &u.petite_vue, &u.chart] {
            assert!(url.starts_with("/static/vendor/"), "{url}");
        }
    }
}
