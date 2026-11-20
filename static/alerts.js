// Audio chime + browser Notification watcher for live help requests (`call`
// and `urgent`) on the Instructor Live Grid (`/`) and Volunteer Queue
// (`/volunteer`). Zero external assets: synthesizes tones via Web Audio API.
//
// Usage: include `<button id="alert-toggle" type="button">...</button>` and
// load this script after htmx. Items carrying `data-request="call"|"urgent"`
// on `[id^="card-"]` or `[id^="vol-"]` trigger chimes only on *new* requests
// or escalations (`call` -> `urgent`), never on initial page paint.
(function () {
    "use strict";

    var STORAGE_KEY = "azrust-alerts-sound";
    var enabled = true;
    try {
        enabled = localStorage.getItem(STORAGE_KEY) !== "off";
    } catch (_) {}

    var audioCtx = null;
    var seen = new Map();
    var initialized = false;

    function getAudioCtx() {
        var Ctor = window.AudioContext || window.webkitAudioContext;
        if (!Ctor) return null;
        if (!audioCtx) {
            try {
                audioCtx = new Ctor();
            } catch (_) {
                return null;
            }
        }
        if (audioCtx.state === "suspended") {
            audioCtx.resume().catch(function () {});
        }
        return audioCtx;
    }

    // Unlock audio on the first user gesture so background SSE updates can chime.
    function unlockAudio() {
        if (!enabled) return;
        getAudioCtx();
    }
    window.addEventListener("pointerdown", unlockAudio, { once: true, passive: true });
    window.addEventListener("keydown", unlockAudio, { once: true, passive: true });

    function playTone(ctx, freq, startOffset, duration, peakGain, wave) {
        var now = ctx.currentTime + startOffset;
        var osc = ctx.createOscillator();
        var gain = ctx.createGain();
        osc.type = wave || "sine";
        osc.frequency.setValueAtTime(freq, now);
        gain.gain.setValueAtTime(0.0001, now);
        gain.gain.exponentialRampToValueAtTime(peakGain, now + 0.02);
        gain.gain.exponentialRampToValueAtTime(0.0001, now + duration);
        osc.connect(gain);
        gain.connect(ctx.destination);
        osc.start(now);
        osc.stop(now + duration + 0.02);
    }

    function playChime(kind) {
        if (!enabled) return;
        var ctx = getAudioCtx();
        if (!ctx) return;
        if (kind === "urgent") {
            // Distinct 3-pulse urgent alert (880 -> 1046 -> 880 Hz).
            playTone(ctx, 880, 0.0, 0.16, 0.22, "triangle");
            playTone(ctx, 1046.5, 0.19, 0.16, 0.24, "triangle");
            playTone(ctx, 880, 0.38, 0.22, 0.22, "triangle");
        } else if (kind === "call") {
            // Warm two-note ascending chime (587 -> 880 Hz).
            playTone(ctx, 587.33, 0.0, 0.16, 0.16, "sine");
            playTone(ctx, 880, 0.17, 0.24, 0.18, "sine");
        } else {
            // Subtle confirmation blip when enabling sound.
            playTone(ctx, 740, 0.0, 0.09, 0.09, "sine");
        }
    }

    function sendBrowserNotification(kind, code, pid) {
        if (!enabled) return;
        if (typeof window.Notification === "undefined") return;
        if (window.Notification.permission !== "granted") return;
        // Avoid noisy desktop banners if the user is actively looking at the tab.
        if (!document.hidden && document.hasFocus && document.hasFocus()) return;
        var isUrgent = kind === "urgent";
        var title = isUrgent ? "URGENT HELP — " + code : "Help requested — " + code;
        var body = isUrgent
            ? code + " triggered an urgent help alert on their band."
            : code + " called for assistance on their band.";
        try {
            var n = new window.Notification(title, {
                body: body,
                tag: "azrust-help-" + pid,
                requireInteraction: isUrgent,
            });
            n.onclick = function () {
                try {
                    window.focus();
                } catch (_) {}
                n.close();
            };
        } catch (_) {}
    }

    function syncButton() {
        var btn = document.getElementById("alert-toggle");
        if (!btn) return;
        btn.setAttribute("aria-pressed", enabled ? "true" : "false");
        btn.setAttribute("data-alerts", enabled ? "on" : "off");
        btn.classList.toggle("is-active", enabled);
        var label = enabled
            ? "Audio & browser alerts on — click to mute"
            : "Alerts muted — click to enable chime & notifications";
        btn.setAttribute("aria-label", label);
        btn.title = label;
    }

    function scanRequests(notify) {
        var nodes = document.querySelectorAll('[id^="card-"][data-request], [id^="vol-"][data-request]');
        var nextSeen = new Map();
        var topChime = null;

        for (var i = 0; i < nodes.length; i++) {
            var el = nodes[i];
            var req = el.dataset.request || "";
            if (req !== "call" && req !== "urgent") continue;
            var pid = el.dataset.pid || el.id.replace(/^(card|vol)-/, "");
            var codeEl = el.querySelector(".code");
            var code = codeEl ? codeEl.textContent.trim() : "Participant #" + pid;
            nextSeen.set(pid, req);

            if (notify) {
                var prev = seen.get(pid);
                var isNew = !prev;
                var escalated = prev === "call" && req === "urgent";
                if (isNew || escalated) {
                    if (req === "urgent") topChime = "urgent";
                    else if (!topChime) topChime = "call";
                    sendBrowserNotification(req, code, pid);
                }
            }
        }

        seen = nextSeen;
        if (notify && topChime) {
            playChime(topChime);
        }
    }

    function init() {
        if (initialized) return;
        initialized = true;
        var btn = document.getElementById("alert-toggle");
        if (btn) {
            btn.addEventListener("click", function () {
                enabled = !enabled;
                try {
                    localStorage.setItem(STORAGE_KEY, enabled ? "on" : "off");
                } catch (_) {}
                syncButton();
                if (enabled) {
                    playChime("test");
                    if (
                        typeof window.Notification !== "undefined" &&
                        window.Notification.permission === "default"
                    ) {
                        window.Notification.requestPermission().catch(function () {});
                    }
                }
            });
            syncButton();
        }
        // Snapshot already-active requests without chiming on initial load.
        scanRequests(false);
    }

    function onDomUpdate() {
        if (!initialized) return;
        scanRequests(true);
    }

    if (document.readyState === "loading") {
        document.addEventListener("DOMContentLoaded", init);
    } else {
        init();
    }
    document.body.addEventListener("htmx:afterSettle", onDomUpdate);
    document.body.addEventListener("htmx:oobAfterSwap", onDomUpdate);
    document.body.addEventListener("htmx:oobErrorNoTarget", onDomUpdate);
    document.body.addEventListener("htmx:sseMessage", function () {
        // Defer one tick so htmx finishes swapping the SSE payload into the DOM.
        setTimeout(onDomUpdate, 0);
    });
})();
