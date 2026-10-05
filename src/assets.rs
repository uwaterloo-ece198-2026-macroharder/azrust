//! Browser JS asset URLs: vendored-local vs CDN.
//!
//! Version constants MUST match `scripts/vendor.sh` (`HTMX_VER`, `SSE_VER`,
//! `PETITE_VUE_VER`, `CHARTJS_VER`, `TW_VER`) — the local files and the CDN
//! URLs are the same bytes at the same versions. CDN paths differ per
//! package, so each asset has its own URL builder below (a plain base-URL
//! switch cannot work).
//!
//! Selection rule: `OFFLINE_DEMO=1` forces local `/static/vendor/*` (no
//! internet needed); otherwise the pinned jsDelivr URLs are used.
//! `ASSET_CDN=1` / `ASSET_CDN=0` overrides the rule both ways.
//! Call `init()` once at startup (after dotenv); templates call the
//! `pub fn` accessors directly, e.g. `<script src="{{ crate::assets::htmx() }}">`.

use std::sync::OnceLock;

pub const HTMX_VER: &str = "2.0.4";
pub const SSE_VER: &str = "2.2.4";
pub const PETITE_VUE_VER: &str = "0.4.1";
pub const CHARTJS_VER: &str = "4.4.7";
pub const TW_VER: &str = "4.3.3";

/// Bump when any `static/*.js` app file changes: local vendor/app URLs carry
/// it as `?v=` so browsers drop stale heuristic caches (detail island +
/// chart.js must stay in sync). CDN URLs embed versions already.
pub const LOCAL_CACHE_BUST: &str = "4";

pub struct Urls {
    pub tailwind: String,
    pub htmx: String,
    pub sse: String,
    pub petite_vue: String,
    pub chart: String,
}

static CONFIG: OnceLock<Urls> = OnceLock::new();

fn resolve() -> Urls {
    let offline = std::env::var("OFFLINE_DEMO").as_deref() == Ok("1");
    let cdn = match std::env::var("ASSET_CDN").as_deref() {
        Ok("1") | Ok("true") => true,
        Ok("0") | Ok("false") => false,
        _ => !offline,
    };
    Urls::new(cdn)
}

impl Urls {
    pub fn new(cdn: bool) -> Self {
        if cdn {
            Self {
                tailwind: format!(
                    "https://cdn.jsdelivr.net/npm/@tailwindcss/browser@{TW_VER}/dist/index.global.js"
                ),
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
                tailwind: "/static/vendor/tailwind-browser.js".to_string(),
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
        self.tailwind.starts_with("https://")
    }
}

/// Load startup config into the process-wide table. Call once from `main`
/// after dotenv; subsequent calls are ignored.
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
        "{} (htmx {}, sse {}, petite-vue {}, chart.js {}, tw {})",
        mode(),
        HTMX_VER,
        SSE_VER,
        PETITE_VUE_VER,
        CHARTJS_VER,
        TW_VER
    )
}

pub fn tailwind() -> &'static str {
    &urls().tailwind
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
        assert!(u.tailwind.contains(&format!("@tailwindcss/browser@{TW_VER}")));
    }

    #[test]
    fn local_urls_stay_on_static_vendor() {
        let u = Urls::new(false);
        assert!(!u.is_cdn());
        for url in [&u.tailwind, &u.htmx, &u.sse, &u.petite_vue, &u.chart] {
            assert!(url.starts_with("/static/vendor/"), "{url}");
        }
    }
}
