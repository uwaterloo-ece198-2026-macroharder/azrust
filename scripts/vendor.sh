#!/bin/sh
# Vendor pinned browser JS into static/vendor/ (Dashboard Design: no runtime
# CDN, offline-demo safe). Re-run to refresh; the server serves /static/*
# directly, so checked-in copies keep `cargo run` working with no network.
#
# Versions are pinned here. htmx-ext-sse upstream ships as `sse.js`; we save
# it as htmx-ext-sse.js to match the template/docs filename.
set -eu

HTMX_VER="2.0.4"
SSE_VER="2.2.4"
VUE_VER="3.5.13"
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

fetch vue.esm-browser.js \
    "https://unpkg.com/vue@${VUE_VER}/dist/vue.esm-browser.js" \
    "https://cdn.jsdelivr.net/npm/vue@${VUE_VER}/dist/vue.esm-browser.js"

fetch tailwind-browser.js \
    "https://cdn.jsdelivr.net/npm/@tailwindcss/browser@${TW_VER}" \
    "https://unpkg.com/@tailwindcss/browser@${TW_VER}/dist/index.global.js"

ls -la
