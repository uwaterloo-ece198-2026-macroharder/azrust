// Global feedback toast for htmx fragment forms (admin create/archive,
// session block, and any future fragment endpoint following the toast
// contract in src/routes/htmx.rs).
//
// Server contract: success swaps the fragment AND fires
// HX-Trigger `toast` {msg, kind}; errors skip the swap (HX-Reswap:none) and
// deliver via the `toast` trigger plus an OOB #toast patch. Both need the
// `#toast` container below and this script. Grid/detail pages carry the same
// logic inline (their bulk/chart scripts call showToast directly).
// Bump the `?v=` query in templates when editing this file.

function showToast(msg, kind) {
    var t = document.getElementById("toast");
    if (!t || !msg) return;
    t.textContent = msg;
    t.classList.remove("hidden", "toast-success", "toast-error");
    t.classList.add(kind === "error" ? "toast-error" : "toast-success");
    clearTimeout(window._toastTimer);
    window._toastTimer = setTimeout(function () {
        var el = document.getElementById("toast");
        if (el) el.classList.add("hidden");
    }, 5000);
}

(function () {
    function detailOf(d) {
        // htmx wraps HX-Trigger JSON values differently across versions:
        // {msg,kind}, {value:{msg,kind}}, or a plain string.
        if (d == null) return {};
        if (typeof d === "string") return { msg: d, kind: "info" };
        if (d.value && typeof d.value === "object") return d.value;
        return d;
    }
    document.body.addEventListener("toast", function (e) {
        var d = detailOf(e.detail);
        showToast(d.msg || d.message, d.kind);
    });
    // OOB #toast patches (the error path) also need the auto-hide timer.
    document.body.addEventListener("htmx:oobAfterSwap", function (e) {
        var tgt = e.detail && e.detail.target;
        if (tgt && tgt.id === "toast") {
            clearTimeout(window._toastTimer);
            window._toastTimer = setTimeout(function () {
                var el = document.getElementById("toast");
                if (el) el.classList.add("hidden");
            }, 5000);
        }
    });
    // Safety net: any htmx error outside the toast contract (auth 401/403,
    // 5xx, network) still surfaces something human-readable.
    document.body.addEventListener("htmx:responseError", function (e) {
        var xhr = e.detail && e.detail.xhr;
        var msg = "request failed" + (xhr ? " (" + xhr.status + ")" : "");
        try {
            var j = JSON.parse(xhr.responseText);
            if (j && j.message) msg = j.message;
        } catch (_) {
            var txt = (xhr.responseText || "")
                .replace(/<[^>]*>/g, " ")
                .replace(/\s+/g, " ")
                .trim();
            if (txt) msg = txt.slice(0, 200);
        }
        showToast(msg, "error");
    });
})();
