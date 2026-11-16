#!/bin/sh
# Install the standalone Tailwind CLI for build.rs (one-time setup).
# Puts the pinned release in tools/ (gitignored); build.rs also accepts
# $TAILWIND_BIN or a `tailwindcss` already on PATH (e.g. global install).
# tools/tailwindcss is preferred over PATH: a globally installed `tailwindcss`
# is often a pnpm/npm shim around the JS CLI, which needs the npm package in
# the project's node_modules to resolve `@import "tailwindcss"`.
#
# TAILWIND_VER here MUST match TAILWIND_RELEASE in build.rs.
set -eu

TAILWIND_VER="v4.3.3"

cd "$(dirname "$0")/.."
mkdir -p tools

os="$(uname -s)"
arch="$(uname -m)"
case "$os-$arch" in
    Darwin-arm64) asset="tailwindcss-macos-arm64" ;;
    Darwin-x86_64) asset="tailwindcss-macos-x64" ;;
    Linux-x86_64) asset="tailwindcss-linux-x64" ;;
    Linux-aarch64|Linux-arm64) asset="tailwindcss-linux-arm64" ;;
    *) echo "error: no standalone build for $os-$arch — download manually from" >&2
       echo "  https://github.com/tailwindlabs/tailwindcss/releases/download/${TAILWIND_VER}/" >&2
       exit 1 ;;
esac

url="https://github.com/tailwindlabs/tailwindcss/releases/download/${TAILWIND_VER}/${asset}"
echo "fetching $url ..."
curl -sSL --fail --max-time 120 -o "tools/tailwindcss" "$url"
chmod +x "tools/tailwindcss"
tools/tailwindcss --help >/dev/null
echo "installed tools/tailwindcss ($asset $TAILWIND_VER)"
