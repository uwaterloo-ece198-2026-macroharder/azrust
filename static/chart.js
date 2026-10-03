// Participant history island (Dashboard Design: Vue island outside hx-swap).
// Mounts on <div id="chart-{pid}" data-pid="{pid}"> (see detail.html).
// Fetches /api/participants/{id}/records?type=activity (+ /latest header)
// with the instructor cookie (same-origin fetch) and draws HR + quality.
import { createApp, ref, onMounted, watch } from "vue";

const mount = document.querySelector('[id^="chart-"]');
if (mount) {
    const pid = mount.dataset.pid;
    createApp({
        setup() {
            const tab = ref("session"); // "session" | "all"
            const points = ref([]);
            const header = ref(null);
            const notice = ref("");

            async function load() {
                notice.value = "";
                const q =
                    tab.value === "all"
                        ? "?type=activity&limit=500&from=0"
                        : "?type=activity&limit=500";
                const res = await fetch(
                    `/api/participants/${pid}/records${q}`,
                );
                if (!res.ok) {
                    notice.value = `records: HTTP ${res.status}`;
                    points.value = [];
                } else {
                    const j = await res.json();
                    points.value = (j.records || []).map((r) => ({
                        ts: r.ts,
                        hr: r.data.hr ?? null,
                        zone: r.data.zone ?? null,
                        rpe: r.data.rpe ?? null,
                        q:
                            r.data.quality == null
                                ? null
                                : (r.data.quality.consistency +
                                      r.data.quality.rom +
                                      r.data.quality.smoothness) /
                                  3,
                    }));
                    if (points.value.length === 0) {
                        notice.value = "No activity frames in this window.";
                    }
                }
                const latest = await fetch(
                    `/api/participants/${pid}/latest`,
                );
                header.value = latest.ok ? await latest.json() : null;
                requestAnimationFrame(draw);
            }

            function draw() {
                const canvas = mount.querySelector("canvas");
                if (!canvas) return;
                const W = (canvas.width = mount.clientWidth || 640);
                const H = (canvas.height = 220);
                const ctx = canvas.getContext("2d");
                ctx.clearRect(0, 0, W, H);
                const pts = points.value.filter((p) => p.hr != null);
                if (pts.length === 0) return;
                const t0 = pts[0].ts;
                const t1 = pts[pts.length - 1].ts || t0 + 1;
                const hrs = pts.map((p) => p.hr);
                const lo = Math.min(...hrs) - 5;
                const hi = Math.max(...hrs) + 5;
                const X = (t) => ((t - t0) / (t1 - t0 || 1)) * (W - 8) + 4;
                const Y = (h) => H - 12 - ((h - lo) / (hi - lo || 1)) * (H - 30);
                const zoneColor = { below: "#0284c7", in: "#059669", above: "#e11d48" };
                // quality band (bottom strip, green->amber by value)
                pts.forEach((p) => {
                    if (p.q == null) return;
                    ctx.fillStyle = p.q >= 0.6 ? "#a7f3d0" : "#fde68a";
                    ctx.fillRect(X(p.ts) - 1, H - 10, 3, 8);
                });
                // HR polyline, segmented by zone color
                ctx.lineWidth = 2;
                for (let i = 1; i < pts.length; i++) {
                    ctx.strokeStyle = zoneColor[pts[i].zone] || "#6b7280";
                    ctx.beginPath();
                    ctx.moveTo(X(pts[i - 1].ts), Y(pts[i - 1].hr));
                    ctx.lineTo(X(pts[i].ts), Y(pts[i].hr));
                    ctx.stroke();
                }
                // RPE markers
                ctx.fillStyle = "#7c3aed";
                pts.forEach((p) => {
                    if (p.rpe == null) return;
                    ctx.beginPath();
                    ctx.arc(X(p.ts), Y(p.hr) - 8, 4, 0, 7);
                    ctx.fill();
                    ctx.fillText(`RPE ${p.rpe}`, X(p.ts) + 6, Y(p.hr) - 6);
                });
                ctx.fillStyle = "#374151";
                ctx.fillText(`${lo}`, 4, H - 14);
                ctx.fillText(`${hi}`, 4, 12);
            }

            watch(tab, load);
            onMounted(() => {
                load();
                window.addEventListener("resize", draw);
            });

            return { tab, points, header, notice };
        },
        template: `
            <div>
                <div>
                    <button class="btn btn-ghost" @click="tab='session'" :disabled="tab==='session'">This session</button>
                    <button class="btn btn-ghost" @click="tab='all'" :disabled="tab==='all'">Across sessions</button>
                    <span v-if="header"> · {{ header.code }} · {{ points.length }} frames</span>
                </div>
                <p v-if="notice">{{ notice }}</p>
                <canvas></canvas>
            </div>`,
    }).mount(mount);
}
