// Liquid Glass refraction for the floating controls layer.
//
// Technique (after https://kube.io/blog/liquid-glass-css-svg/): each glass
// element gets its own SVG filter used as `backdrop-filter: url(#id)`:
//   1. a displacement map, computed per element size from a convex
//      "squircle" bezel profile and Snell's law (n = 1.5), bends the
//      backdrop inward near the rounded edges like a real glass lens;
//   2. a specular rim map adds the bright edge highlight (light from the
//      top-left);
//   3. a light blur + saturation boost keeps text on top legible.
//
// Only Chromium can use SVG filters as backdrop-filter. Every other browser
// (and anyone with "reduce transparency" on) keeps the plain CSS
// blur fallback in assets/app.css, so nothing breaks.
//
// Applied to: SELECTOR below. Elements swapped in by htmx (session bar,
// toast) are picked up by a MutationObserver; size changes by a
// ResizeObserver. Maps are cached by size. Pure UI: no app behaviour here.
(function () {
    "use strict";

    var SELECTOR = "#app-header, #session-header, .controls, #toast:not(.hidden), .login-panel";
    var ua = navigator.userAgent || "";
    var chromium = /Chrome\/\d+/.test(ua) && !/CriOS|FxiOS|EdgiOS/.test(ua);
    if (!chromium) return;
    if (!window.CSS || !CSS.supports || !CSS.supports("backdrop-filter", "url(#a)")) return;
    if (!window.ResizeObserver || !window.MutationObserver) return;
    var mqTransparency = window.matchMedia
        ? window.matchMedia("(prefers-reduced-transparency: reduce)")
        : null;

    var NS = "http://www.w3.org/2000/svg";
    var XLINK = "http://www.w3.org/1999/xlink";
    var N = 128; // samples across the bezel
    var MAX_PIXELS = 1600000; // skip absurdly large surfaces (perf guard)

    // ---- Bezel refraction profile (computed once) -------------------------
    // Surface height f(x) = (1 - (1 - x)^4)^(1/4) across the bezel, x in
    // [0, 1] from the edge inward. For a vertical ray hitting the surface,
    // refract with Snell's law (air -> glass, n = 1.5) and measure how far
    // it travels sideways before reaching the base plane. Convex profile
    // => displacement always points inward (never samples outside).
    var LUT = (function () {
        var eta = 1 / 1.5;
        var T = 1.4; // glass thickness relative to bezel width
        var out = new Float32Array(N);
        var max = 0;
        for (var i = 0; i < N; i++) {
            var x = (i + 0.5) / N;
            var a = 1 - Math.pow(1 - x, 4);
            var f = Math.pow(a, 0.25);
            var fp = Math.pow(1 - x, 3) * Math.pow(a, -0.75);
            var slope = T * fp;
            var len = Math.sqrt(slope * slope + 1);
            var nu = -slope / len;
            var nz = 1 / len;
            var k = 1 - eta * eta * (1 - nz * nz);
            var c = eta * nz - Math.sqrt(Math.max(k, 0));
            var tu = c * nu;
            var tz = -eta + c * nz;
            var d = tz < 0 ? (tu * T * f) / -tz : 0;
            out[i] = d;
            if (d > max) max = d;
        }
        for (var j = 0; j < N; j++) out[j] = max ? out[j] / max : 0;
        return out;
    })();

    // Light direction for the rim highlight (top-left), unit vector.
    var LX = -0.55;
    var LY = -0.835;

    var cache = Object.create(null);
    var cacheSize = 0;
    var canvas = document.createElement("canvas");
    var ctx = canvas.getContext("2d");
    if (!ctx) return;

    function makeMaps(w, h, r) {
        var key = w + "x" + h + "r" + r;
        if (cache[key]) return cache[key];
        if (++cacheSize > 48) {
            cache = Object.create(null);
            cacheSize = 1;
        }
        r = Math.max(0, Math.min(r, w / 2, h / 2));
        var bezel = Math.max(6, Math.min(r > 0 ? r : 12, 24, w / 2, h / 2));
        var rim = 1.6;
        var glow = bezel * 0.55;
        var cw = w / 2;
        var ch = h / 2;
        canvas.width = w;
        canvas.height = h;
        var disp = ctx.createImageData(w, h);
        var spec = ctx.createImageData(w, h);
        var D = disp.data;
        var S = spec.data;
        for (var y = 0; y < h; y++) {
            var py = y + 0.5;
            var dy = py - ch;
            var sy = dy < 0 ? -1 : 1;
            var qy = Math.abs(dy) - (ch - r);
            for (var x = 0; x < w; x++) {
                var o = (y * w + x) * 4;
                var px = x + 0.5;
                var dx = px - cw;
                var sx = dx < 0 ? -1 : 1;
                var qx = Math.abs(dx) - (cw - r);
                var d, nx, ny;
                if (qx > 0 && qy > 0) {
                    var l = Math.sqrt(qx * qx + qy * qy);
                    d = r - l;
                    nx = (sx * qx) / l;
                    ny = (sy * qy) / l;
                } else if (qx > qy) {
                    d = r - qx;
                    nx = sx;
                    ny = 0;
                } else {
                    d = r - qy;
                    nx = 0;
                    ny = sy;
                }
                // Displacement (R = x, G = y; 128 = neutral). Inward = -n.
                var R = 128;
                var G = 128;
                if (d >= 0 && d < bezel) {
                    var m = LUT[Math.min(N - 1, Math.floor((d / bezel) * N))];
                    R = 128 - nx * m * 127;
                    G = 128 - ny * m * 127;
                }
                D[o] = R;
                D[o + 1] = G;
                D[o + 2] = 128;
                D[o + 3] = 255;
                // Specular rim: thin bright edge + soft inner glow, strongest
                // where the edge faces the light, dimmer on the far side.
                var A = 0;
                if (d >= 0 && d < glow) {
                    var dot = nx * LX + ny * LY;
                    var facing = dot > 0 ? dot : -dot * 0.55;
                    var edge = d < rim ? Math.pow(1 - d / rim, 1.4) * (0.35 + 0.65 * facing) : 0;
                    var soft = Math.pow(1 - d / glow, 2.2) * 0.22 * facing;
                    A = Math.max(edge * 0.95, soft);
                }
                S[o] = 255;
                S[o + 1] = 255;
                S[o + 2] = 255;
                S[o + 3] = A * 255;
            }
        }
        ctx.putImageData(disp, 0, 0);
        var dispUrl = canvas.toDataURL("image/png");
        ctx.putImageData(spec, 0, 0);
        var specUrl = canvas.toDataURL("image/png");
        var res = {
            disp: dispUrl,
            spec: specUrl,
            // feDisplacementMap offset = scale * (C - 0.5): scale = 2 * max px.
            scale: 2 * bezel * 0.8,
        };
        cache[key] = res;
        return res;
    }

    // ---- SVG filter host -------------------------------------------------
    var svg = document.createElementNS(NS, "svg");
    svg.setAttribute("aria-hidden", "true");
    svg.setAttribute("focusable", "false");
    svg.setAttribute("width", "0");
    svg.setAttribute("height", "0");
    svg.style.cssText = "position:absolute;width:0;height:0;overflow:hidden;pointer-events:none";
    var defs = document.createElementNS(NS, "defs");
    svg.appendChild(defs);

    function node(tag, attrs) {
        var n = document.createElementNS(NS, tag);
        for (var k in attrs) n.setAttribute(k, attrs[k]);
        return n;
    }
    function image(href, w, h, result) {
        var img = node("feImage", {
            x: 0,
            y: 0,
            width: w,
            height: h,
            preserveAspectRatio: "none",
            result: result,
        });
        img.setAttribute("href", href);
        img.setAttributeNS(XLINK, "xlink:href", href);
        return img;
    }
    function cssNum(cs, name, fallback) {
        var v = parseFloat(cs.getPropertyValue(name));
        return isFinite(v) ? v : fallback;
    }

    var seq = 0;
    var live = []; // { el, filter }
    var ro = new ResizeObserver(function (entries) {
        entries.forEach(function (e) {
            var el = e.target;
            var st = el.__lg;
            if (!st) return;
            if (!st.key) {
                update(el);
                return;
            }
            clearTimeout(st.t);
            st.t = setTimeout(function () { update(el); }, 120);
        });
    });

    function update(el) {
        var st = el.__lg;
        if (!st) return;
        if (mqTransparency && mqTransparency.matches) {
            detach(el);
            return;
        }
        var w = Math.round(el.offsetWidth);
        var h = Math.round(el.offsetHeight);
        if (w < 8 || h < 8 || w * h > MAX_PIXELS) {
            el.classList.remove("lg-active");
            el.style.removeProperty("backdrop-filter");
            return;
        }
        var cs = getComputedStyle(el);
        var r = Math.round(parseFloat(cs.borderTopLeftRadius) || 0);
        var blur = cssNum(cs, "--lg-blur", 2.5);
        var sat = cssNum(cs, "--lg-saturate", 1.6);
        var key = w + "x" + h + "r" + r + "b" + blur + "s" + sat;
        if (st.key === key) return;
        st.key = key;
        var maps = makeMaps(w, h, r);
        var f = node("filter", {
            id: st.id,
            x: 0,
            y: 0,
            width: w,
            height: h,
            filterUnits: "userSpaceOnUse",
            "color-interpolation-filters": "sRGB",
        });
        f.appendChild(node("feGaussianBlur", { in: "SourceGraphic", stdDeviation: blur, result: "blur" }));
        f.appendChild(image(maps.disp, w, h, "map"));
        f.appendChild(
            node("feDisplacementMap", {
                in: "blur",
                in2: "map",
                scale: maps.scale.toFixed(1),
                xChannelSelector: "R",
                yChannelSelector: "G",
                result: "refracted",
            }),
        );
        f.appendChild(node("feColorMatrix", { in: "refracted", type: "saturate", values: sat, result: "vivid" }));
        f.appendChild(image(maps.spec, w, h, "spec"));
        f.appendChild(node("feComposite", { in: "spec", in2: "vivid", operator: "over" }));
        var old = document.getElementById(st.id);
        if (old && old.parentNode === defs) defs.replaceChild(f, old);
        else defs.appendChild(f);
        if (!svg.isConnected) document.body.appendChild(svg);
        el.style.setProperty("backdrop-filter", "url(#" + st.id + ")");
        el.classList.add("lg-active");
    }

    function attach(el) {
        if (el.__lg) return;
        el.__lg = { id: "lg-" + ++seq, key: "" };
        live.push(el);
        ro.observe(el);
        update(el);
    }
    function detach(el) {
        var st = el.__lg;
        if (!st) return;
        clearTimeout(st.t);
        ro.unobserve(el);
        var f = document.getElementById(st.id);
        if (f && f.parentNode === defs) defs.removeChild(f);
        el.classList.remove("lg-active");
        el.style.removeProperty("backdrop-filter");
        el.__lg = null;
    }

    // Pick up htmx swaps (session bar, toast) and drop filters for elements
    // that left the DOM. Batched to one pass per frame.
    var pending = false;
    function scan() {
        pending = false;
        live = live.filter(function (el) {
            if (el.isConnected && el.matches(SELECTOR)) return true;
            detach(el);
            return false;
        });
        document.querySelectorAll(SELECTOR).forEach(attach);
    }
    function schedule() {
        if (!pending) {
            pending = true;
            requestAnimationFrame(scan);
        }
    }

    function boot() {
        document.body.appendChild(svg);
        scan();
        new MutationObserver(schedule).observe(document.body, {
            childList: true,
            subtree: true,
            attributes: true,
            attributeFilter: ["class"],
        });
        if (mqTransparency && mqTransparency.addEventListener) {
            mqTransparency.addEventListener("change", function () {
                live.slice().forEach(detach);
                live = [];
                scan();
            });
        }
    }
    if (document.readyState === "loading") {
        document.addEventListener("DOMContentLoaded", boot);
    } else {
        boot();
    }
})();
