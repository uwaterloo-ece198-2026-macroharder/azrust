#!/bin/sh
# Vendor pinned browser JS into static/vendor/ (offline mode: OFFLINE_DEMO=1
# serves these; otherwise the pinned jsDelivr URLs in src/assets.rs are used).
# Re-run to refresh; the server serves /static/*
# directly, so checked-in copies keep `cargo run` working with no network.
#
# Versions are pinned here AND in src/assets.rs (HTMX_VER, SSE_VER,
# PETITE_VUE_VER, CHARTJS_VER, TW_VER). Keep both in sync: a skew means
# online and offline render different library bytes.
#
# Versions are pinned here. htmx-ext-sse upstream ships as `sse.js`; we save
# it as htmx-ext-sse.js to match the template/docs filename.
set -eu

HTMX_VER="2.0.4"
SSE_VER="2.2.4"
PETITE_VUE_VER="0.4.1"
CHARTJS_VER="4.4.7"
TW_VER="4.3.3"

cd "$(dirname "$0")/../static/vendor"

fetch() {
    dest="$1"; shift
    for url in "$@"; do
        if curl -sSL --fail --max-time 60 -o "$dest" "$url"; then
            return 0
        fi
        echo "warn: failed $url" >&2
    done
    echo "error: could not fetch $dest" >&2
    return 1
}

fetch htmx.min.js \
    "https://unpkg.com/htmx.org@${HTMX_VER}/dist/htmx.min.js" \
    "https://cdn.jsdelivr.net/npm/htmx.org@${HTMX_VER}/dist/htmx.min.js"

fetch htmx-ext-sse.js \
    "https://unpkg.com/htmx-ext-sse@${SSE_VER}/sse.js" \
    "https://cdn.jsdelivr.net/npm/htmx-ext-sse@${SSE_VER}/sse.js"

fetch petite-vue.iife.js \
    "https://cdn.jsdelivr.net/npm/petite-vue@${PETITE_VUE_VER}/dist/petite-vue.iife.js" \
    "https://unpkg.com/petite-vue@${PETITE_VUE_VER}/dist/petite-vue.iife.js"

fetch chart.umd.min.js \
    "https://cdn.jsdelivr.net/npm/chart.js@${CHARTJS_VER}/dist/chart.umd.min.js" \
    "https://unpkg.com/chart.js@${CHARTJS_VER}/dist/chart.umd.js"

fetch tailwind-browser.js \
    "https://cdn.jsdelivr.net/npm/@tailwindcss/browser@${TW_VER}" \
    "https://unpkg.com/@tailwindcss/browser@${TW_VER}/dist/index.global.js"

ls -la
