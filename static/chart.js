// Participant history island (Dashboard Design §3.4).
// petite-vue store + real Chart.js, no build step. Mounted from detail.html:
//   <div v-scope="HistoryChart({ pid: 7, cutoff: 0.6 })"
//        @vue:mounted="start" @vue:unmounted="stop">
// Fetches /api/participants/{id}/records?type=activity (+ /latest for the
// header/assignment line) with the instructor cookie (same-origin fetch).
// Stays live via a native EventSource on /stream: `card` events for our pid
// re-fetch (debounced — the broadcast tick is 1s, refetching records every
// tick would hammer the DB). No htmx-sse needed; EventSource sends the
// session cookie same-origin so instructor auth just works.
// Quality cutoff comes from the server (scorer::QUALITY_CHECK_BELOW via
// data prop) so cards, advisory, and charts share one threshold.
//
// Long-session readability:
// - Bounds are derived from frames that actually carry HR or quality so
//   hours of off-body (hr: null) frames never squish HR to one edge.
// - Sessions longer than 15 minutes default to the latest 15m window, with
//   5m / 15m / 30m / 1h / All presets, pan/zoom buttons, a timeline scrubber,
//   horizontal drag-to-pan, and Ctrl+scroll / pinch zoom synced across both
//   Heart rate and Movement quality charts.
// - Gaps longer than 60s break the line instead of drawing misleading
//   diagonals across empty intervals.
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
    var PHASE_META = {
        warmup: { label: "Warm-up", line: "rgba(2, 132, 199, 0.55)", fill: "rgba(2, 132, 199, 0.05)", text: "#0284c7" },
        cardio: { label: "Cardio", line: "rgba(234, 88, 12, 0.55)", fill: "rgba(234, 88, 12, 0.05)", text: "#ea580c" },
        strength: { label: "Strength", line: "rgba(124, 58, 237, 0.55)", fill: "rgba(124, 58, 237, 0.05)", text: "#7c3aed" },
        cooldown: { label: "Cool-down", line: "rgba(5, 150, 105, 0.55)", fill: "rgba(5, 150, 105, 0.05)", text: "#059669" },
    };

    var PRESET_MS = {
        "5m": 5 * 60 * 1000,
        "15m": 15 * 60 * 1000,
        "30m": 30 * 60 * 1000,
        "1h": 60 * 60 * 1000,
        all: null,
    };
    var DEFAULT_WINDOW_MS = 15 * 60 * 1000;
    var MIN_SPAN_MS = 60 * 1000; // 1 minute minimum zoom window
    var GAP_MS = 60 * 1000; // break plotted lines across gaps > 60 s
    var EDGE_TOL_MS = 1500;
    var FETCH_LIMIT = 2000;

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

    function fmtTime(ms, includeDate, includeSeconds) {
        try {
            var d = new Date(ms);
            if (includeDate) {
                var opts = {
                    month: "short",
                    day: "numeric",
                    hour: "2-digit",
                    minute: "2-digit",
                };
                if (includeSeconds) opts.second = "2-digit";
                return d.toLocaleString([], opts);
            }
            var tOpts = { hour: "2-digit", minute: "2-digit" };
            if (includeSeconds) tOpts.second = "2-digit";
            return d.toLocaleTimeString([], tOpts);
        } catch (e) {
            return String(ms);
        }
    }

    function fmtTick(ms, spanMs) {
        if (spanMs > 24 * 60 * 60 * 1000) {
            return fmtTime(ms, true, false);
        }
        if (spanMs <= 10 * 60 * 1000) {
            return fmtTime(ms, false, true);
        }
        return fmtTime(ms, false, false);
    }

    function fmtDuration(ms) {
        var secs = Math.max(0, Math.round(ms / 1000));
        if (secs < 60) return secs + "s";
        var mins = Math.round(secs / 60);
        if (mins < 60) return mins + "m";
        var hrs = Math.floor(mins / 60);
        var remM = mins % 60;
        if (hrs < 24) return remM ? hrs + "h " + remM + "m" : hrs + "h";
        var days = Math.floor(hrs / 24);
        var remH = hrs % 24;
        return remH ? days + "d " + remH + "h" : days + "d";
    }

    function sameDay(a, b) {
        var da = new Date(a);
        var db = new Date(b);
        return (
            da.getFullYear() === db.getFullYear() &&
            da.getMonth() === db.getMonth() &&
            da.getDate() === db.getDate()
        );
    }

    // A flat dashed reference line across the visible time range. Guides are
    // skipped by the tooltip so hovering only reports real readings.
    function guide(label, from, to, y, color) {
        return {
            label: label,
            isGuide: true,
            guideY: y,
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

    // Insert null y breaks wherever consecutive points are separated by more
    // than GAP_MS so Chart.js lifts the pen instead of drawing across gaps.
    function buildHrSeries(pts, bounds) {
        var hrPts = pts.filter(function (p) { return p.hr != null; });
        var data = [];
        var zones = [];
        var isolated = [];
        for (var i = 0; i < hrPts.length; i++) {
            var p = hrPts[i];
            if (i > 0 && p.ts - hrPts[i - 1].ts > GAP_MS) {
                data.push({ x: hrPts[i - 1].ts + 1, y: null });
                zones.push(null);
                isolated.push(false);
            }
            var prevGap = i === 0 || p.ts - hrPts[i - 1].ts > GAP_MS;
            var nextGap = i === hrPts.length - 1 || hrPts[i + 1].ts - p.ts > GAP_MS;
            data.push({ x: p.ts, y: p.hr });
            zones.push(effectiveZone(p, bounds));
            isolated.push(prevGap && nextGap);
        }
        return { raw: hrPts, data: data, zones: zones, isolated: isolated };
    }

    function buildQualitySeries(pts) {
        var qPts = pts.filter(function (p) { return p.q != null; });
        var data = [];
        for (var i = 0; i < qPts.length; i++) {
            var p = qPts[i];
            if (i > 0 && p.ts - qPts[i - 1].ts > GAP_MS) {
                data.push({ x: qPts[i - 1].ts + 1, y: null });
            }
            data.push({ x: p.ts, y: p.q });
        }
        return { raw: qPts, data: data };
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
        // Zone + isolation metadata per HR point, aligned with hrData indices.
        var hrZonesCache = [];
        var hrIsolatedCache = [];
        var hrRawCache = [];
        var blockTransitions = [];

        // Draws subtle session-phase background bands, vertical dashed lines,
        // and compact phase labels on the Heart Rate chart canvas.
        var phaseMarkersPlugin = {
            id: "phaseMarkers",
            beforeDatasetsDraw: function (chart) {
                if (!blockTransitions.length || !chart.chartArea || !chart.scales || !chart.scales.x) {
                    return;
                }
                var ctx = chart.ctx;
                var area = chart.chartArea;
                var xScale = chart.scales.x;
                var minX = xScale.min;
                var maxX = xScale.max;
                if (minX == null || maxX == null || maxX <= minX) return;

                ctx.save();
                ctx.beginPath();
                ctx.rect(area.left, area.top, area.right - area.left, area.bottom - area.top);
                ctx.clip();

                for (var i = 0; i < blockTransitions.length; i++) {
                    var cur = blockTransitions[i];
                    var next = blockTransitions[i + 1];
                    var segStart = cur.ts;
                    var segEnd = next ? next.ts : maxX;
                    if (segEnd <= minX || segStart >= maxX) continue;
                    var meta = PHASE_META[cur.block];
                    if (!meta) continue;

                    var leftPx = xScale.getPixelForValue(Math.max(segStart, minX));
                    var rightPx = xScale.getPixelForValue(Math.min(segEnd, maxX));
                    if (rightPx > leftPx) {
                        ctx.fillStyle = meta.fill;
                        ctx.fillRect(leftPx, area.top, rightPx - leftPx, area.bottom - area.top);
                    }
                    if (segStart >= minX && segStart <= maxX) {
                        var lineX = xScale.getPixelForValue(segStart);
                        ctx.strokeStyle = meta.line;
                        ctx.lineWidth = 1.25;
                        ctx.setLineDash([4, 4]);
                        ctx.beginPath();
                        ctx.moveTo(lineX, area.top);
                        ctx.lineTo(lineX, area.bottom);
                        ctx.stroke();
                        ctx.setLineDash([]);
                    }
                    if (rightPx - leftPx >= 54) {
                        ctx.font = "600 10.5px " + (window.Chart.defaults.font.family || "system-ui, sans-serif");
                        var labelX = Math.max(area.left + 6, leftPx + 6);
                        var labelY = area.top + 13;
                        ctx.fillStyle = meta.text;
                        ctx.fillText(meta.label, labelX, labelY);
                    }
                }
                ctx.restore();
            },
        };
        // Full plotted time bounds (from active HR/quality points) & current
        // visible viewport [viewMin, viewMax], shared by both charts.
        var dataMin = null;
        var dataMax = null;
        var viewMin = null;
        var viewMax = null;
        var viewportInitialized = false;

        function currentSpan() {
            if (viewMin === null || viewMax === null) return 0;
            return Math.max(0, viewMax - viewMin);
        }

        function fullSpan() {
            if (dataMin === null || dataMax === null) return 0;
            return Math.max(0, dataMax - dataMin);
        }

        function chartOptions(yScale, labelFn) {
            return {
                responsive: true,
                maintainAspectRatio: false,
                animation: false,
                interaction: { mode: "nearest", axis: "x", intersect: false },
                plugins: {
                    legend: { display: false },
                    tooltip: {
                        filter: function (item) {
                            return !item.dataset.isGuide && item.parsed.y != null;
                        },
                        callbacks: {
                            title: function (items) {
                                if (!items.length) return "";
                                var multiDay =
                                    dataMin !== null &&
                                    dataMax !== null &&
                                    !sameDay(dataMin, dataMax);
                                return fmtTime(items[0].parsed.x, multiDay, true);
                            },
                            label: labelFn,
                        },
                    },
                },
                scales: {
                    x: {
                        type: "linear",
                        ticks: {
                            autoSkip: true,
                            maxTicksLimit: 6,
                            callback: function (v) {
                                return fmtTick(v, currentSpan() || fullSpan());
                            },
                        },
                    },
                    y: yScale,
                },
            };
        }

        function countVisibleHr() {
            if (!hrRawCache.length || viewMin === null || viewMax === null) return 0;
            var n = 0;
            for (var i = 0; i < hrRawCache.length; i++) {
                var t = hrRawCache[i].ts;
                if (t >= viewMin && t <= viewMax) n++;
            }
            return n;
        }

        function syncGuideEndpoints(chart) {
            if (!chart || viewMin === null || viewMax === null) return;
            var ds = chart.data.datasets || [];
            for (var i = 0; i < ds.length; i++) {
                if (ds[i].isGuide && ds[i].guideY != null) {
                    ds[i].data = [
                        { x: viewMin, y: ds[i].guideY },
                        { x: viewMax, y: ds[i].guideY },
                    ];
                }
            }
        }

        function hrPointRadius(ctx) {
            if (!ctx || !ctx.raw || ctx.raw.y == null) return 0;
            if (hrIsolatedCache[ctx.dataIndex]) return 3;
            return countVisibleHr() <= 40 ? 2.5 : 0;
        }

        function hrPointColor(ctx) {
            var z = hrZonesCache[ctx.dataIndex];
            return ZONE_COLORS[z] || ZONE_DEFAULT;
        }

        function syncReactiveViewport(scope) {
            var full = fullSpan();
            var span = currentSpan();
            var minAllowed = Math.min(MIN_SPAN_MS, full);
            var zoomed = full > MIN_SPAN_MS && span > 0 && span < full - 500;
            scope.isZoomed = zoomed;
            scope.canPanLeft = zoomed && viewMin > dataMin + 500;
            scope.canPanRight = zoomed && viewMax < dataMax - 500;
            scope.canZoomIn = full > MIN_SPAN_MS && span > minAllowed + 500;
            scope.canZoomOut = zoomed;
            if (zoomed && full > span) {
                var frac = (viewMin - dataMin) / (full - span);
                scope.scrubPos = Math.max(0, Math.min(1000, Math.round(frac * 1000)));
            } else {
                scope.scrubPos = 1000;
            }
            if (viewMin !== null && viewMax !== null) {
                var multiDay = !sameDay(viewMin, viewMax);
                var showSecs = span <= 10 * 60 * 1000;
                scope.windowLabel =
                    fmtTime(viewMin, multiDay, showSecs) +
                    " – " +
                    fmtTime(viewMax, multiDay, showSecs);
                scope.spanLabel =
                    "Showing " + fmtDuration(span) + " of " + fmtDuration(full);
            } else {
                scope.windowLabel = "";
                scope.spanLabel = "";
            }
        }

        function applyViewport(scope) {
            syncReactiveViewport(scope);
            [hrChart, qChart].forEach(function (c) {
                if (!c) return;
                if (viewMin !== null && viewMax !== null) {
                    c.options.scales.x.min = viewMin;
                    c.options.scales.x.max = viewMax;
                } else {
                    delete c.options.scales.x.min;
                    delete c.options.scales.x.max;
                }
                syncGuideEndpoints(c);
                c.update("none");
            });
        }

        function setViewRange(scope, min, max, opts) {
            opts = opts || {};
            if (dataMin === null || dataMax === null) return;
            var full = fullSpan();
            if (full <= 0) {
                viewMin = dataMin;
                viewMax = dataMax;
                scope.followLive = true;
                applyViewport(scope);
                return;
            }
            var minAllowed = Math.min(MIN_SPAN_MS, full);
            var span = Math.max(minAllowed, Math.min(max - min, full));
            var clampedMin = Math.max(dataMin, Math.min(min, dataMax - span));
            viewMin = clampedMin;
            viewMax = clampedMin + span;
            if (opts.preset !== undefined) {
                scope.preset = opts.preset;
            } else if (span >= full - 500) {
                scope.preset = "all";
            }
            if (opts.followLive !== undefined) {
                scope.followLive = opts.followLive;
            } else {
                scope.followLive = viewMax >= dataMax - EDGE_TOL_MS || span >= full - 500;
            }
            applyViewport(scope);
        }

        function cursorTimestamp(chart, clientX) {
            if (!chart || !chart.chartArea || viewMin === null || viewMax === null) {
                return viewMin !== null && viewMax !== null
                    ? (viewMin + viewMax) / 2
                    : null;
            }
            var rect = chart.canvas.getBoundingClientRect();
            var x = clientX - rect.left;
            var area = chart.chartArea;
            var w = Math.max(area.right - area.left, 1);
            var frac = Math.max(0, Math.min(1, (x - area.left) / w));
            return viewMin + frac * (viewMax - viewMin);
        }

        function attachInteractions(canvas, getChart, scope) {
            if (!canvas || canvas._azInteractive) return;
            canvas._azInteractive = true;

            var dragging = false;
            var dragStartX = 0;
            var dragStartMin = 0;
            var dragStartMax = 0;
            var box = canvas.parentElement;

            canvas.addEventListener("pointerdown", function (e) {
                if (e.button !== 0) return;
                if (!scope.isZoomed || viewMin === null || viewMax === null) return;
                dragging = true;
                dragStartX = e.clientX;
                dragStartMin = viewMin;
                dragStartMax = viewMax;
                if (box) box.classList.add("is-panning");
                if (canvas.setPointerCapture) {
                    try { canvas.setPointerCapture(e.pointerId); } catch (_) {}
                }
            });

            canvas.addEventListener("pointermove", function (e) {
                if (!dragging) return;
                var ch = getChart();
                var area = ch && ch.chartArea;
                var plotW = area ? area.right - area.left : canvas.clientWidth;
                var dx = e.clientX - dragStartX;
                var dt = -(dx / Math.max(plotW, 1)) * (dragStartMax - dragStartMin);
                setViewRange(scope, dragStartMin + dt, dragStartMax + dt);
            });

            function endDrag(e) {
                if (!dragging) return;
                dragging = false;
                if (box) box.classList.remove("is-panning");
                if (e && canvas.releasePointerCapture) {
                    try { canvas.releasePointerCapture(e.pointerId); } catch (_) {}
                }
            }
            canvas.addEventListener("pointerup", endDrag);
            canvas.addEventListener("pointercancel", endDrag);

            // Ctrl/Cmd + scroll (including trackpad pinch) zooms around the
            // cursor; horizontal trackpad swipe pans; plain vertical scroll
            // stays free to scroll the page.
            canvas.addEventListener(
                "wheel",
                function (e) {
                    if (dataMin === null || dataMax === null) return;
                    if (e.ctrlKey || e.metaKey) {
                        e.preventDefault();
                        var anchor = cursorTimestamp(getChart(), e.clientX);
                        var factor = e.deltaY > 0 ? 1.25 : 0.8;
                        scope.zoomAt(factor, anchor);
                        return;
                    }
                    if (
                        scope.isZoomed &&
                        Math.abs(e.deltaX) > Math.abs(e.deltaY) &&
                        Math.abs(e.deltaX) > 2
                    ) {
                        e.preventDefault();
                        var ch = getChart();
                        var area = ch && ch.chartArea;
                        var plotW = area ? area.right - area.left : canvas.clientWidth;
                        var dt = (e.deltaX / Math.max(plotW, 1)) * currentSpan();
                        setViewRange(scope, viewMin + dt, viewMax + dt);
                    }
                },
                { passive: false }
            );

            canvas.addEventListener("dblclick", function (e) {
                if (dataMin === null || dataMax === null) return;
                if (scope.canZoomIn) {
                    var anchor = cursorTimestamp(getChart(), e.clientX);
                    scope.zoomAt(0.5, anchor);
                } else {
                    scope.setPreset("all");
                }
            });
        }

        return {
            pid: props.pid,
            cutoff:
                typeof props.cutoff === "number" && isFinite(props.cutoff)
                    ? props.cutoff
                    : 0.6,
            tab: "session", // "session" | "all"
            preset: "all", // "5m" | "15m" | "30m" | "1h" | "all" | ""
            followLive: true,
            isZoomed: false,
            canPanLeft: false,
            canPanRight: false,
            canZoomIn: false,
            canZoomOut: false,
            scrubPos: 1000,
            windowLabel: "",
            spanLabel: "",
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
                viewportInitialized = false;
                this.followLive = true;
                this.load();
            },

            setPreset: function (p) {
                if (dataMin === null || dataMax === null) {
                    this.preset = p;
                    return;
                }
                var ms = PRESET_MS[p];
                var full = fullSpan();
                if (!ms || ms >= full) {
                    setViewRange(this, dataMin, dataMax, {
                        preset: "all",
                        followLive: true,
                    });
                } else {
                    setViewRange(this, dataMax - ms, dataMax, {
                        preset: p,
                        followLive: true,
                    });
                }
            },

            pan: function (dir) {
                if (viewMin === null || viewMax === null) return;
                var shift = dir * currentSpan() * 0.5;
                setViewRange(this, viewMin + shift, viewMax + shift);
            },

            zoom: function (factor) {
                if (viewMin === null || viewMax === null) return;
                var anchor = this.followLive ? viewMax : (viewMin + viewMax) / 2;
                this.zoomAt(factor, anchor);
            },

            zoomAt: function (factor, anchorTs) {
                if (dataMin === null || dataMax === null || viewMin === null || viewMax === null) {
                    return;
                }
                var full = fullSpan();
                if (full <= 0) return;
                var oldSpan = currentSpan();
                var minAllowed = Math.min(MIN_SPAN_MS, full);
                var newSpan = Math.max(minAllowed, Math.min(oldSpan * factor, full));
                var ratio =
                    oldSpan > 0 && anchorTs != null
                        ? Math.max(0, Math.min(1, (anchorTs - viewMin) / oldSpan))
                        : 0.5;
                var nextMin = (anchorTs != null ? anchorTs : viewMin + oldSpan * 0.5) - ratio * newSpan;
                var nextPreset = newSpan >= full - 500 ? "all" : "";
                setViewRange(this, nextMin, nextMin + newSpan, { preset: nextPreset });
            },

            jumpLatest: function () {
                if (dataMin === null || dataMax === null) return;
                var span = currentSpan() || Math.min(DEFAULT_WINDOW_MS, fullSpan());
                setViewRange(this, dataMax - span, dataMax, { followLive: true });
            },

            onScrub: function (ev) {
                if (dataMin === null || dataMax === null || viewMin === null || viewMax === null) {
                    return;
                }
                var full = fullSpan();
                var span = currentSpan();
                if (full <= span) return;
                var frac = Math.max(0, Math.min(1, Number(ev.target.value) / 1000));
                var nextMin = dataMin + frac * (full - span);
                setViewRange(this, nextMin, nextMin + span, {
                    followLive: frac >= 0.995,
                });
            },

            load: function () {
                var self = this;
                self.lastLoadAt = Date.now();
                self.notice = "";
                var q =
                    self.tab === "all"
                        ? "?type=activity&limit=" + FETCH_LIMIT + "&from=0"
                        : "?type=activity&limit=" + FETCH_LIMIT;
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
                        blockTransitions = (j.blocks || [])
                            .filter(function (b) { return b && typeof b.ts === "number" && typeof b.block === "string"; })
                            .sort(function (a, b) { return a.ts - b.ts; });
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
                var hrSeries = buildHrSeries(pts, zoneBounds);
                var qSeries = buildQualitySeries(pts);

                hrRawCache = hrSeries.raw;
                hrZonesCache = hrSeries.zones;
                hrIsolatedCache = hrSeries.isolated;

                var rpeData = hrSeries.raw
                    .filter(function (p) { return p.rpe != null; })
                    .map(function (p) { return { x: p.ts, y: p.hr, rpe: p.rpe }; });
                self.hasQuality = qSeries.raw.length > 0;

                // Compute plotted bounds from active (HR or quality) frames so
                // long stretches of off-body (hr: null) frames do not pile the
                // heart-rate line onto one edge.
                var active = pts.filter(function (p) {
                    return p.hr != null || p.q != null;
                });
                var boundSrc = active.length ? active : pts;
                var nextMin = null;
                var nextMax = null;
                boundSrc.forEach(function (p) {
                    if (nextMin === null || p.ts < nextMin) nextMin = p.ts;
                    if (nextMax === null || p.ts > nextMax) nextMax = p.ts;
                });
                if (nextMin !== null && nextMax !== null && nextMax - nextMin < 1000) {
                    nextMin -= 30 * 1000;
                    nextMax += 30 * 1000;
                }
                dataMin = nextMin;
                dataMax = nextMax;

                // Pick or update viewport before building guides so guides
                // span [viewMin, viewMax] cleanly.
                if (dataMin === null || dataMax === null) {
                    viewMin = null;
                    viewMax = null;
                    viewportInitialized = false;
                } else {
                    var full = dataMax - dataMin;
                    if (!viewportInitialized) {
                        viewportInitialized = true;
                        self.followLive = true;
                        if (full > DEFAULT_WINDOW_MS) {
                            self.preset = "15m";
                            viewMin = dataMax - DEFAULT_WINDOW_MS;
                            viewMax = dataMax;
                        } else {
                            self.preset = "all";
                            viewMin = dataMin;
                            viewMax = dataMax;
                        }
                    } else if (self.followLive) {
                        var presetMs = self.preset ? PRESET_MS[self.preset] : null;
                        if (self.preset === "all") {
                            viewMin = dataMin;
                            viewMax = dataMax;
                        } else if (presetMs) {
                            var eff = Math.min(presetMs, full);
                            viewMin = dataMax - eff;
                            viewMax = dataMax;
                        } else {
                            var keep = Math.min(currentSpan() || full, full);
                            viewMin = dataMax - keep;
                            viewMax = dataMax;
                        }
                    } else {
                        // Instructor panned back in history: preserve their
                        // window clamped inside the available data range.
                        var prevSpan = Math.min(currentSpan() || full, full);
                        var clamped = Math.max(dataMin, Math.min(viewMin, dataMax - prevSpan));
                        viewMin = clamped;
                        viewMax = clamped + prevSpan;
                    }
                }

                var gMin = viewMin !== null ? viewMin : dataMin;
                var gMax = viewMax !== null ? viewMax : dataMax;

                var hrSets = [
                    {
                        label: "Heart rate",
                        data: hrSeries.data,
                        borderWidth: 2,
                        tension: 0.15,
                        spanGaps: false,
                        pointRadius: hrPointRadius,
                        pointHoverRadius: 4.5,
                        pointBackgroundColor: hrPointColor,
                        pointBorderColor: "transparent",
                        borderColor: ZONE_DEFAULT,
                        segment: {
                            borderColor: function (c) {
                                var z = hrZonesCache[c.p1DataIndex];
                                return ZONE_COLORS[z] || ZONE_DEFAULT;
                            },
                        },
                    },
                ];
                if (zoneBounds && hrSeries.raw.length && gMin !== null) {
                    hrSets.push(guide("Zone low", gMin, gMax, zoneBounds[0], ZONE_COLORS["in"]));
                    hrSets.push(guide("Zone high", gMin, gMax, zoneBounds[1], ZONE_COLORS["in"]));
                }
                if (rpeData.length) {
                    hrSets.push(rpeDataset(rpeData));
                }

                var qSets = [
                    {
                        label: "Quality",
                        data: qSeries.data,
                        borderWidth: 1.5,
                        tension: 0.15,
                        spanGaps: false,
                        pointRadius: 3,
                        pointHoverRadius: 5,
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
                if (qSeries.raw.length && gMin !== null) {
                    qSets.push(guide("Check form below", gMin, gMax, self.cutoff, QUALITY_CHECK));
                }

                if (hrChart && qChart) {
                    hrChart.data.datasets = hrSets;
                    qChart.data.datasets = qSets;
                    applyViewport(self);
                    return;
                }

                window.Chart.defaults.font.family =
                    getComputedStyle(document.body).fontFamily;
                hrChart = new window.Chart(hrCanvas, {
                    type: "line",
                    data: { datasets: hrSets },
                    plugins: [phaseMarkersPlugin],
                    options: chartOptions(
                        { grace: "8%", title: { display: true, text: "bpm" } },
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
                });
                attachInteractions(hrCanvas, function () { return hrChart; }, self);
                attachInteractions(qCanvas, function () { return qChart; }, self);
                applyViewport(self);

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
