//! Build-time Tailwind CSS compilation.
//!
//! Replaces the Tailwind browser build (which recompiled all CSS on every
//! page load with a flash of unstyled content). `assets/app.css` is compiled
//! to `static/app.css` (served at `/static/app.css`) on every build whose
//! inputs changed: stylesheet, templates, Rust sources (class strings live
//! in `dashboard.rs`/`routes/` too), and client JS.
//!
//! Requires the standalone Tailwind CLI v4 — resolution order:
//!   1. `$TAILWIND_BIN` (explicit path),
//!   2. `<repo>/tools/tailwindcss` (installed by `scripts/fetch-tailwind.sh`),
//!   3. `tailwindcss` on `PATH`.
//! The vendored binary wins over `PATH` because it is standalone and pinned:
//! a global `tailwindcss` is often a pnpm/npm shim around the JS CLI, which
//! resolves `@import "tailwindcss"` via Node from the stylesheet's directory
//! and fails with "Can't resolve 'tailwindcss'" outside a project that has
//! the npm package installed.
//! Without one the build fails with instructions (CSS can't be half-built).
//! A content fingerprint is exported as `AZRUST_CSS_HASH` for the `?v=`
//! cache-buster in `templates/_tw.html`.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::process::Command;

/// Standalone Tailwind CLI release — keep in sync with `TAILWIND_VER` in
/// `scripts/fetch-tailwind.sh`.
const TAILWIND_RELEASE: &str = "v4.3.3";

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let input = manifest.join("assets/app.css");
    let output = manifest.join("static/app.css");

    println!("cargo:rerun-if-changed=assets/app.css");
    println!("cargo:rerun-if-changed=templates");
    println!("cargo:rerun-if-changed=migrations");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=static/toast.js");
    println!("cargo:rerun-if-changed=static/alerts.js");
    println!("cargo:rerun-if-changed=static/chart.js");
    println!("cargo:rerun-if-changed=static/exercise-picker.js");
    println!("cargo:rerun-if-changed=static/liquid-glass.js");
    println!("cargo:rerun-if-env-changed=TAILWIND_BIN");

    let bin = resolve_binary(&manifest);
    let status = Command::new(&bin)
        .current_dir(&manifest)
        .arg("-i")
        .arg(&input)
        .arg("-o")
        .arg(&output)
        .arg("--minify")
        .status();
    match status {
        Ok(s) if s.success() => {}
        Ok(s) => {
            eprintln!("error: tailwindcss exited with {s} (input: {})", input.display());
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("error: failed to run {}: {e}", bin.display());
            std::process::exit(1);
        }
    }

    let css = std::fs::read(&output).unwrap_or_else(|e| {
        eprintln!("error: tailwindcss produced no output ({}): {e}", output.display());
        std::process::exit(1);
    });
    let mut h = DefaultHasher::new();
    css.len().hash(&mut h);
    css.hash(&mut h);
    println!("cargo:rustc-env=AZRUST_CSS_HASH={:016x}", h.finish());
}

fn resolve_binary(manifest: &PathBuf) -> PathBuf {
    if let Ok(p) = std::env::var("TAILWIND_BIN") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return p;
        }
        eprintln!("error: TAILWIND_BIN={} is not a file", p.display());
        std::process::exit(1);
    }
    // Candidate executable names (`tailwindcss.exe` on Windows).
    let names = ["tailwindcss", "tailwindcss.exe"];
    // Prefer the pinned standalone binary vendored by scripts/fetch-tailwind.sh;
    // a `tailwindcss` on PATH may be a JS shim that needs node_modules.
    for name in names {
        let tools = manifest.join("tools").join(name);
        if tools.is_file() {
            return tools;
        }
    }
    if let Some(found) = std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths).find_map(|dir| {
            names.iter().map(|n| dir.join(n)).find(|p| p.is_file())
        })
    }) {
        return found;
    }
    eprintln!(
        "error: Tailwind CLI {TAILWIND_RELEASE} not found.\n\
         Install it once with:\n\n  \
         scripts/fetch-tailwind.sh   # → tools/tailwindcss\n\n  \
         or download the standalone executable from\n  \
         https://github.com/tailwindlabs/tailwindcss/releases/download/{TAILWIND_RELEASE}/\n  \
         and point TAILWIND_BIN at it (or put `tailwindcss` on PATH).\n\
         Note: the npm/pnpm `tailwindcss` is a JS CLI and only works if the\n\
         `tailwindcss` package is installed in this project's node_modules;\n\
         the standalone binary is preferred and needs no Node setup."
    );
    std::process::exit(1);
}
