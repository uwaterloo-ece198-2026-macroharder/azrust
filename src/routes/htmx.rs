//! Shared htmx fragment contract (Dashboard §4).
//!
//! htmx only swaps 2xx response bodies into the target — a 4xx body is
//! dropped silently (`htmx:responseError`, old DOM untouched, error visible
//! only in devtools). Every htmx fragment endpoint therefore follows one rule:
//!
//! - success: swap the visible fragment as before, plus
//!   `HX-Trigger: {"toast": {msg, kind: "success"}}`. The toast is what
//!   survives the next SSE re-render (live cards re-render without status).
//! - failure: `200 + HX-Reswap: none` (target untouched, never wiped) with
//!   the message delivered via the `toast` trigger and an OOB `#toast` patch.
//!
//! Non-htmx callers (JSON API, no-JS fallback, tests) keep real statuses and
//! the `{type, code, message}` envelope. Clients render the toast in the
//! fixed `#toast` container (`showToast` in grid.html / detail.html,
//! `/static/toast.js` on the admin pages).

use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};

use crate::dashboard;
use crate::error::AppError;

pub fn is_htmx(headers: &HeaderMap) -> bool {
    headers.contains_key("hx-request")
}

/// `HX-Trigger` payload for the global toast: `{toast: {msg, kind}}`.
///
/// The value must stay pure ASCII: XHR exposes response headers as
/// Latin-1, so raw UTF-8 bytes arrive as mojibake
/// (`Zone 60–120 bpm · …` → `Zone 60â… Â· …`). Every non-ASCII
/// char is escaped as `\uXXXX`, which `JSON.parse` on the client turns back
/// into the real character. This also covers non-ASCII user input (e.g. an
/// exercise name) flowing through the same header.
pub fn toast_trigger(msg: &str, kind: &str) -> HeaderValue {
    let v = ascii_json(&serde_json::json!({"toast": {"msg": msg, "kind": kind}}));
    HeaderValue::from_str(&v).unwrap_or_else(|_| HeaderValue::from_static("{}"))
}

/// Serialize JSON with every non-ASCII char `\u`-escaped. Structural JSON
/// characters are all ASCII, so post-serialization escaping is safe.
fn ascii_json(value: &serde_json::Value) -> String {
    let mut out = String::new();
    for c in value.to_string().chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            // UTF-16 code units: astral chars become a surrogate pair, which
            // is exactly what JSON `\u` escapes expect.
            let mut buf = [0u16; 2];
            for unit in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

/// OOB `#toast` patch. htmx applies out-of-band swaps even when the main
/// swap is suppressed (`HX-Reswap: none`), so error feedback lands without
/// wiping the card, row, or panel being edited.
pub fn toast_oob(msg: &str, kind: &str) -> String {
    let cls = if kind == "error" {
        "toast toast-error"
    } else {
        "toast toast-success"
    };
    format!(
        "<div id=\"toast\" hx-swap-oob=\"true\" class=\"{cls}\" role=\"status\">{}</div>",
        dashboard::html_escape(msg)
    )
}

/// htmx-aware error response: visible toast for htmx fragment swaps, real
/// status + JSON envelope for everyone else.
pub fn form_err(headers: &HeaderMap, e: AppError) -> Response {
    form_err_for(is_htmx(headers), e)
}

/// [`form_err`] by pre-read flag, for the extractors in [`super::extract`]
/// (the request — headers included — is consumed by parsing).
pub(crate) fn form_err_for(htmx: bool, e: AppError) -> Response {
    if htmx {
        let msg = e.message().to_string();
        let mut h = HeaderMap::new();
        h.insert("hx-trigger", toast_trigger(&msg, "error"));
        h.insert("hx-reswap", HeaderValue::from_static("none"));
        (StatusCode::OK, h, Html(toast_oob(&msg, "error"))).into_response()
    } else {
        e.into_response()
    }
}

/// Attach the success toast to an htmx fragment swap. Plain/JSON callers are
/// untouched (an `HX-Trigger` header there would just be noise).
pub fn with_success_toast(mut resp: Response, headers: &HeaderMap, msg: &str) -> Response {
    if is_htmx(headers) {
        resp.headers_mut()
            .insert("hx-trigger", toast_trigger(msg, "success"));
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: XHR decodes response headers as Latin-1, so a raw-UTF-8
    /// `HX-Trigger` arrived as `Zone 60â120 bpm Â· command sent`.
    #[test]
    fn toast_trigger_stays_ascii_and_round_trips() {
        let msg = "Zone 60–120 bpm · command sent";
        let v = toast_trigger(msg, "success");
        let s = v.to_str().expect("header must be str-safe");
        assert!(s.is_ascii(), "header must survive Latin-1 exposure: {s}");
        // …while the client parses back exactly what the server sent.
        let parsed: serde_json::Value = serde_json::from_str(s).unwrap();
        assert_eq!(parsed["toast"]["msg"], msg);
        assert_eq!(parsed["toast"]["kind"], "success");
    }

    #[test]
    fn ascii_json_escapes_non_bmp_chars() {
        let v = ascii_json(&serde_json::json!({"m": "squat \u{1F3CB}–go"}));
        assert!(v.is_ascii(), "{v}");
        let parsed: serde_json::Value = serde_json::from_str(&v).unwrap();
        assert_eq!(parsed["m"], "squat \u{1F3CB}–go");
    }
}
