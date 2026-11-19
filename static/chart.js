// Participant history island (Dashboard Design §3.4).
// petite-vue store + real Chart.js, no build step. Mounted from detail.html:
//   <div v-scope="HistoryChart({ pid: 7, cutoff: 0.6 })"
//        @vue:mounted="start" @vue:unmounted="stop">
// Fetches /api/participants/{id}/records?type=activity (+ /latest for the
// header/assignment line) with the instructor cookie (same-origin fetch).
// Stays live via a native EventSource on /stream: `card` events for our pid
// re-fetch (debounced — the broadcast tick is 1s, refetching 500 records
// every tick would hammer the DB). No htmx-sse needed; EventSource sends
// the session cookie same-origin so instructor auth just works.
// Quality cutoff comes from the server (scorer::QUALITY_CHECK_BELOW via
// data prop) so cards, advisory, and charts share one threshold.
//
// Globals (vendored, deferred): window.Chart (chart.umd.min.js),
// window.PetiteVue (petite-vue.iife.js). This file must stay a plain script,
// not a module: detail.html loads it with `defer` after the vendors.
(function () {
    "use strict";

    var ZONE_COLORS = { below: "#0284c7", in: "#059669", above: "#e11d48" };
    var ZONE_DEFAULT = "#6b7280";
    var QUALITY_GOOD = "#059669";
    var QUALITY_CHECK = "#d97706";
    var RPE_COLOR = "#7c3aed";

    // Axis/grid/legend colours come from the page theme (CSS custom
    // properties in assets/app.css) so the canvas follows light/dark mode.
    function themeColors() {
        var cs = getComputedStyle(document.documentElement);
        var text = (cs.getPropertyValue("--chart-text") || "").trim() || "#6b7280";
        var grid = (cs.getPropertyValue("--chart-grid") || "").trim() || "rgba(0,0,0,0.08)";
        return { text: text, grid: grid };
    }
    function applyTheme(chart) {
        var c = themeColors();
        var o = chart.options;
        if (o.plugins && o.plugins.legend && o.plugins.legend.labels) {
            o.plugins.legend.labels.color = c.text;
        }
        ["x", "y", "y1"].forEach(function (k) {
            var sc = o.scales && o.scales[k];
            if (!sc) return;
            sc.ticks = sc.ticks || {};
            sc.ticks.color = c.text;
            sc.grid = sc.grid || {};
            sc.grid.color = c.grid;
            sc.border = sc.border || {};
            sc.border.color = c.grid;
            if (sc.title) sc.title.color = c.text;
        });
    }

    function fmtTime(ms) {
        try {
            return new Date(ms).toLocaleTimeString([], {
                hour: "2-digit",
                minute: "2-digit",
                second: "2-digit",
            });
        } catch (e) {
            return String(ms);
        }
    }

    // A flat dashed reference line across the plotted time range. Guides are
    // skipped by the tooltip so hovering only reports real readings.
    function guide(label, from, to, y, color) {
        return {
            label: label,
            isGuide: true,
            data: [{ x: from, y: y }, { x: to, y: y }],
            borderColor: color,
            borderWidth: 1,
            borderDash: [6, 4],
            pointRadius: 0,
            pointHitRadius: 0,
            tension: 0,
            fill: false,
        };
    }
    // Shared options: one y-axis, time on x, no legend (the captions in
    // detail.html explain the colours), tooltips for real readings only.
    function chartOptions(yScale, label) {
        return {
            responsive: true,
            maintainAspectRatio: false,
            interaction: { mode: "nearest", axis: "x", intersect: false },
            plugins: {
                legend: { display: false },
                tooltip: {
                    filter: function (item) { return !item.dataset.isGuide; },
                    callbacks: {
                        title: function (items) {
                            if (!items.length) return "";
                            return fmtTime(items[0].parsed.x);
                        },
                        label: label,
                    },
                },
            },
            scales: {
                x: {
                    type: "linear",
                    ticks: {
                        autoSkip: true,
                        maxTicksLimit: 6,
                        callback: function (v) { return fmtTime(v); },
                    },
                },
                y: yScale,
            },
        };
    }
    function rpeDataset(data) {
        return {
            label: "RPE",
            data: data,
            showLine: false,
            type: "scatter",
            backgroundColor: RPE_COLOR,
            borderColor: RPE_COLOR,
            pointRadius: 5,
            pointStyle: "triangle",
        };
    }

    // The aggregate comes from the server (`quality_avg`, crate::quality), so
    // the plotted line and the card label cannot drift apart. Do not recompute
    // it here: that is exactly how they drifted before.
    function qualityOf(rec) {
        return typeof rec.quality_avg === "number" ? rec.quality_avg : null;
    }

    // Derive HR zone from target zone bounds when the band omitted `zone`
    // (mirrors server scorer::effective_zone).
    function effectiveZone(p, bounds) {
        if (p.zone) return p.zone;
        if (p.hr != null && bounds && bounds[1] >= bounds[0]) {
            if (p.hr < bounds[0]) return "below";
            if (p.hr > bounds[1]) return "above";
            return "in";
        }
        return null;
    }

    // petite-vue store factory. `props` comes from the v-scope expression.
    function HistoryChart(props) {
        // Class instances MUST live outside the reactive scope: petite-vue
        // deep-wraps every scope property in a Proxy, and proxying objects
        // with internal slots (Chart.js charts, EventSources) breaks their
        // methods ("Cannot create proxy with a non-object" / illegal
        // invocation). Closure locals stay invisible to reactivity.
        var hrChart = null;
        var qChart = null;
        var themed = false;
        // Target zone from /latest, drawn as two dashed guide lines.
        var zoneBounds = null;
        var eventSrc = null;
        // Zone per HR point, read by the segment-color callback at draw
        // time. Refreshed alongside the data so in-place updates recolor.
        var hrZonesCache = [];
        return {
            pid: props.pid,
            cutoff:
                typeof props.cutoff === "number" && isFinite(props.cutoff)
                    ? props.cutoff
                    : 0.6,
            tab: "session", // "session" | "all"
            headerCode: "",
            frameCount: 0,
            assignmentLine: "—",
            zoneLine: "—",
            notice: "",
            hasQuality: true,
            esErrors: 0,
            lastLoadAt: 0,
            refreshTimer: null,

            // Lifecycle: detail.html wires @vue:mounted="start".
            start: function () {
                this.load();
                this.connect();
            },
            stop: function () {
                this.disconnect();
            },

            // Open the shared instructor stream; each `card` event for our
            // participant schedules a debounced re-fetch. Other pids,
            // `snapshot` (full grid HTML), and `location` events are ignored.
            connect: function () {
                var self = this;
                if (eventSrc || typeof window.EventSource === "undefined") return;
                try {
                    eventSrc = new window.EventSource("/stream");
                } catch (e) {
                    eventSrc = null;
                    return;
                }
                self.esErrors = 0;
                eventSrc.addEventListener("card", function (ev) {
                    self.esErrors = 0;
                    // Trailing quote keeps card-7 from matching card-71.
                    if ((ev.data || "").indexOf('id="card-' + self.pid + '"') === -1) return;
                    self.scheduleRefresh();
                });
                eventSrc.onerror = function () {
                    self.esErrors = (self.esErrors || 0) + 1;
                    // Dead session or lost auth: stop instead of reconnecting
                    // forever (EventSource retries on its own).
                    if (self.esErrors >= 3) self.disconnect();
                };
            },

            disconnect: function () {
                if (this.refreshTimer) {
                    clearTimeout(this.refreshTimer);
                    this.refreshTimer = null;
                }
                if (eventSrc) {
                    try {
                        eventSrc.close();
                    } catch (e) {}
                    eventSrc = null;
                }
            },

            // At most one re-fetch per REFRESH_MS; a trailing call covers
            // bursts (live tick) without dropping the newest frames.
            scheduleRefresh: function () {
                var self = this;
                var REFRESH_MS = 5000;
                var now = Date.now();
                var elapsed = now - (self.lastLoadAt || 0);
                if (elapsed < REFRESH_MS) {
                    if (!self.refreshTimer) {
                        self.refreshTimer = setTimeout(function () {
                            self.refreshTimer = null;
                            self.load();
                        }, REFRESH_MS - elapsed);
                    }
                    return;
                }
                self.load();
            },

            setTab: function (t) {
                if (this.tab === t) return;
                this.tab = t;
                this.load();
            },

            load: function () {
                var self = this;
                self.lastLoadAt = Date.now();
                self.notice = "";
                var q =
                    self.tab === "all"
                        ? "?type=activity&limit=500&from=0"
                        : "?type=activity&limit=500";
                fetch("/api/participants/" + self.pid + "/records" + q)
                    .then(function (res) {
                        if (!res.ok) throw new Error("records: HTTP " + res.status);
                        return res.json();
                    })
                    .then(function (j) {
                        var pts = (j.records || []).map(function (r) {
                            var d = r.data || {};
                            return {
                                ts: r.ts,
                                hr: typeof d.hr === "number" ? d.hr : null,
                                zone: typeof d.zone === "string" ? d.zone : null,
                                rpe: typeof d.rpe === "number" ? d.rpe : null,
                                q: qualityOf(r),
                            };
                        });
                        self.frameCount = pts.length;
                        if (!pts.length) {
                            self.notice = "No activity frames in this window.";
                        }
                        return fetch("/api/participants/" + self.pid + "/latest")
                            .then(function (lr) {
                                if (lr.ok) return lr.json();
                                return null;
                            })
                            .then(function (latest) {
                                if (latest) {
                                    self.headerCode = latest.code || "";
                                    var a = latest.assignment;
                                    self.assignmentLine =
                                        a && a.exercise
                                            ? a.exercise +
                                              (a.target_reps != null
                                                  ? " · " + a.target_reps + " reps"
                                                  : "")
                                            : "—";
                                    var z = latest.zone;
                                    zoneBounds =
                                        z && z.low_bpm != null && z.high_bpm != null
                                            ? [z.low_bpm, z.high_bpm]
                                            : null;
                                    self.zoneLine =
                                        z && z.low_bpm != null && z.high_bpm != null
                                            ? z.low_bpm + "–" + z.high_bpm + " bpm"
                                            : "—";
                                }
                                self.render(pts);
                            });
                    })
                    .catch(function (err) {
                        self.notice = String((err && err.message) || err);
                        self.render([]);
                    });
            },

            // Two stacked charts with one y-axis each, so neither needs a
            // legend to decode: heart rate (coloured by zone, target zone as
            // dashed lines, effort ratings as triangles) and movement quality
            // (0-1, the "check form" cutoff as a dashed line).
            render: function (pts) {
                var box = document.getElementById("chart-" + this.pid);
                var hrCanvas = box && box.querySelector('canvas[data-chart="hr"]');
                var qCanvas = box && box.querySelector('canvas[data-chart="quality"]');
                if (!hrCanvas || !qCanvas) return;
                if (typeof window.Chart === "undefined") {
                    this.notice =
                        "Chart.js failed to load (re-run scripts/vendor.sh).";
                    return;
                }
                var self = this;
                var hr = pts.filter(function (p) { return p.hr != null; });
                hrZonesCache = hr.map(function (p) { return effectiveZone(p, zoneBounds); });
                var hrData = hr.map(function (p) { return { x: p.ts, y: p.hr }; });
                var qData = pts
                    .filter(function (p) { return p.q != null; })
                    .map(function (p) { return { x: p.ts, y: p.q }; });
                var rpeData = hr
                    .filter(function (p) { return p.rpe != null; })
                    .map(function (p) { return { x: p.ts, y: p.hr, rpe: p.rpe }; });
                self.hasQuality = qData.length > 0;

                var xMin = null;
                var xMax = null;
                pts.forEach(function (p) {
                    if (xMin === null || p.ts < xMin) xMin = p.ts;
                    if (xMax === null || p.ts > xMax) xMax = p.ts;
                });

                var hrSets = [
                    {
                        label: "Heart rate",
                        data: hrData,
                        borderWidth: 2,
                        tension: 0.15,
                        pointRadius: 0,
                        borderColor: ZONE_DEFAULT,
                        segment: {
                            borderColor: function (c) {
                                var z = hrZonesCache[c.p1DataIndex];
                                return ZONE_COLORS[z] || ZONE_DEFAULT;
                            },
                        },
                    },
                ];
                if (zoneBounds && hrData.length && xMin !== null) {
                    hrSets.push(guide("Zone low", xMin, xMax, zoneBounds[0], ZONE_COLORS["in"]));
                    hrSets.push(guide("Zone high", xMin, xMax, zoneBounds[1], ZONE_COLORS["in"]));
                }
                if (rpeData.length) {
                    hrSets.push(rpeDataset(rpeData));
                }

                var qSets = [
                    {
                        label: "Quality",
                        data: qData,
                        borderWidth: 1.5,
                        tension: 0.15,
                        pointRadius: 3,
                        borderColor: "#8e8e93",
                        pointBackgroundColor: function (c) {
                            var y = c.raw && c.raw.y;
                            return y != null && y >= self.cutoff
                                ? QUALITY_GOOD
                                : QUALITY_CHECK;
                        },
                        pointBorderColor: "transparent",
                    },
                ];
                if (qData.length && xMin !== null) {
                    qSets.push(guide("Check form below", xMin, xMax, self.cutoff, QUALITY_CHECK));
                }

                if (hrChart && qChart) {
                    // Live refresh: swap the data in with animations off, so
                    // new points snap in instead of replaying the draw-in.
                    hrChart.data.datasets = hrSets;
                    qChart.data.datasets = qSets;
                    hrChart.update("none");
                    qChart.update("none");
                    return;
                }

                window.Chart.defaults.font.family =
                    getComputedStyle(document.body).fontFamily;
                hrChart = new window.Chart(hrCanvas, {
                    type: "line",
                    data: { datasets: hrSets },
                    options: chartOptions(
                        { title: { display: true, text: "bpm" } },
                        function (item) {
                            if (item.dataset.label === "RPE") {
                                return "Effort rating (RPE) " + item.raw.rpe + " of 10";
                            }
                            var z = hrZonesCache[item.dataIndex];
                            var word = z === "in" ? "in zone"
                                : z === "below" ? "below zone"
                                : z === "above" ? "above zone" : "";
                            return "Heart rate " + item.parsed.y + " bpm" +
                                (word ? " · " + word : "");
                        }
                    ),
                });
                qChart = new window.Chart(qCanvas, {
                    type: "line",
                    data: { datasets: qSets },
                    options: chartOptions(
                        { min: 0, max: 1, title: { display: true, text: "score" } },
                        function (item) {
                            var qv = item.parsed.y;
                            return "Quality " + qv.toFixed(2) +
                                (qv >= self.cutoff ? " · good" : " · check form");
                        }
                    ),
                });
                [hrChart, qChart].forEach(function (c) {
                    applyTheme(c);
                    c.update("none");
                });
                if (!themed) {
                    themed = true;
                    // Re-colour on theme toggle or OS appearance change.
                    var retheme = function () {
                        [hrChart, qChart].forEach(function (c) {
                            if (!c) return;
                            applyTheme(c);
                            c.update("none");
                        });
                    };
                    document.addEventListener("azrust:theme", retheme);
                    if (window.matchMedia) {
                        var mq = window.matchMedia("(prefers-color-scheme: dark)");
                        if (mq.addEventListener) mq.addEventListener("change", retheme);
                    }
                }
            },
        };
    }

    // Expose the factory for the v-scope expression, then mount.
    window.HistoryChart = HistoryChart;
    function boot() {
        if (!window.PetiteVue || !window.PetiteVue.createApp) return;
        window.PetiteVue.createApp({ HistoryChart: HistoryChart }).mount();
    }
    if (document.readyState === "loading") {
        document.addEventListener("DOMContentLoaded", boot);
    } else {
        boot();
    }
})();
