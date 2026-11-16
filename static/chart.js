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

    function rpeDataset(data) {
        return {
            label: "RPE",
            data: data,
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

    // petite-vue store factory. `props` comes from the v-scope expression.
    function HistoryChart(props) {
        // Class instances MUST live outside the reactive scope: petite-vue
        // deep-wraps every scope property in a Proxy, and proxying objects
        // with internal slots (Chart.js charts, EventSources) breaks their
        // methods ("Cannot create proxy with a non-object" / illegal
        // invocation). Closure locals stay invisible to reactivity.
        var chartInst = null;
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

            render: function (pts) {
                var canvas = document.querySelector(
                    "#chart-" + this.pid + " canvas"
                );
                if (!canvas) return;
                if (typeof window.Chart === "undefined") {
                    this.notice =
                        "Chart.js failed to load (re-run scripts/vendor.sh).";
                    return;
                }
                var hr = pts.filter(function (p) { return p.hr != null; });
                if (!hr.length) return;

                var self = this;
                hrZonesCache = hr.map(function (p) { return p.zone; });
                var hrData = hr.map(function (p) { return { x: p.ts, y: p.hr }; });
                var qData = pts
                    .filter(function (p) { return p.q != null; })
                    .map(function (p) { return { x: p.ts, y: p.q }; });
                var rpeData = hr
                    .filter(function (p) { return p.rpe != null; })
                    .map(function (p) { return { x: p.ts, y: p.hr, rpe: p.rpe }; });

                // Live refresh: patch data in place with animations off, so
                // new points snap in instead of replaying the full draw-in
                // animation every 5s. Only the first paint animates.
                if (chartInst) {
                    chartInst.data.datasets[0].data = hrData;
                    chartInst.data.datasets[1].data = qData;
                    var hasRpe = !!chartInst.data.datasets[2];
                    if (rpeData.length && !hasRpe) {
                        chartInst.data.datasets.push(rpeDataset(rpeData));
                    } else if (rpeData.length && hasRpe) {
                        chartInst.data.datasets[2].data = rpeData;
                    } else if (!rpeData.length && hasRpe) {
                        chartInst.data.datasets.splice(2, 1);
                    }
                    chartInst.update("none");
                    return;
                }

                var datasets = [
                    {
                        label: "HR (bpm)",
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
                    {
                        label: "Quality (0–1)",
                        data: qData,
                        yAxisID: "y1",
                        type: "line",
                        borderWidth: 1.5,
                        tension: 0.15,
                        pointRadius: 2,
                        borderColor: "#a16207",
                        pointBackgroundColor: function (c) {
                            var y = c.raw && c.raw.y;
                            return y != null && y >= self.cutoff
                                ? QUALITY_GOOD
                                : QUALITY_CHECK;
                        },
                    },
                ];
                if (rpeData.length) {
                    datasets.push(rpeDataset(rpeData));
                }

                var tc = themeColors();
                window.Chart.defaults.font.family =
                    getComputedStyle(document.body).fontFamily;
                chartInst = new window.Chart(canvas, {
                    type: "line",
                    data: { datasets: datasets },
                    options: {
                        responsive: true,
                        maintainAspectRatio: false,
                        interaction: { mode: "index", intersect: false },
                        plugins: {
                            legend: {
                                display: true,
                                labels: { color: tc.text, usePointStyle: true, boxWidth: 8 },
                            },
                            tooltip: {
                                callbacks: {
                                    title: function (items) {
                                        if (!items.length) return "";
                                        return fmtTime(items[0].parsed.x);
                                    },
                                    label: function (item) {
                                        if (item.dataset.label === "RPE") {
                                            return "RPE " + item.raw.rpe;
                                        }
                                        if (item.dataset.yAxisID === "y1") {
                                            var qv = item.parsed.y;
                                            var mark =
                                                qv >= self.cutoff
                                                    ? "✓ good"
                                                    : "! check";
                                            return (
                                                "Quality " + mark + " (" + qv.toFixed(2) + ")"
                                            );
                                        }
                                        return "HR " + item.parsed.y + " bpm";
                                    },
                                },
                            },
                        },
                        scales: {
                            x: {
                                type: "linear",
                                title: { display: true, text: "time" },
                                ticks: {
                                    autoSkip: true,
                                    maxTicksLimit: 6,
                                    callback: function (v) { return fmtTime(v); },
                                },
                            },
                            y: { title: { display: true, text: "bpm" } },
                            y1: {
                                min: 0,
                                max: 1,
                                position: "right",
                                grid: { drawOnChartArea: false },
                                title: { display: true, text: "quality" },
                            },
                        },
                    },
                });
                applyTheme(chartInst);
                chartInst.update("none");
                // Re-colour on theme toggle or OS appearance change.
                var retheme = function () {
                    if (!chartInst) return;
                    applyTheme(chartInst);
                    chartInst.update("none");
                };
                document.addEventListener("azrust:theme", retheme);
                if (window.matchMedia) {
                    var mq = window.matchMedia("(prefers-color-scheme: dark)");
                    if (mq.addEventListener) mq.addEventListener("change", retheme);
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
