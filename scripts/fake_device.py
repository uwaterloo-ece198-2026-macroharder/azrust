#!/usr/bin/env python3
"""Fake-device acceptance script + continuous live simulator.

Two modes (Backend §8, ARCHITECTURE §7). Uses the seeded dev database
(devices DEV-000<n> with tokens "dev-token-<n>").

Acceptance mode (default) — burst + checks:
    python3 scripts/fake_device.py --server http://127.0.0.1:3000 --devices 3 --frames 6

    Server must run with the dev database, e.g.:
    DATABASE_URL=postgres://anson@127.0.0.1:5432/azrust_dev OFFLINE_DEMO=1 cargo run

    Checks: WS hello/welcome, per-packet acks, duplicate resend (same ack),
    reboot (new boot_id, seq restart), HTTP relay parity, whole-packet 422 on
    one bad frame. Exit non-zero on the first mismatch.

Live mode — simulate real continuous devices with random changing data:
    python3 scripts/fake_device.py --live --server http://127.0.0.1:3000 --devices 3
    python3 scripts/fake_device.py --live --devices 6 --interval 2 --duration 300 --seed 42
    python3 scripts/fake_device.py --live --devices 1 --transport http --interval 5

    Each device holds a WS connection (or POSTs to /api/ingest with
    --transport http) and emits one frame per --interval seconds forever
    (or for --duration seconds). HR random-walks toward a drifting effort
    target so zone flips below/in/above over time; intensity/reps/quality
    jitter; battery drains slowly; occasional HR dropouts (weak signal),
    idle windows, form dips, RPE reports, resting flags, rare call/urgent
    requests and GPS fixes. All frames stay
    inside the protocol validation limits (dur 1000-60000, battery 0-100,
    hr positive, zone below|in|above, rpe 1-10, request call|urgent,
    quality 0-1, <=20 fixes).

    Ctrl-C stops cleanly. On disconnect the device reconnects with the same
    boot_id/seq stream after a short backoff.
"""

import argparse
import asyncio
import json
import random
import sys
import time
import urllib.error
import urllib.request

import websockets

ZONES = ["below", "in", "in", "above"]

# Live-sim tuning (kept inside protocol limits).
ZONE_LOW_HR = 115
ZONE_HIGH_HR = 150
BASE_LAT = 43.4723
BASE_LON = -80.5449


def frame(seq, base_ts, i):
    return {
        "seq": seq,
        "ts": base_ts + seq * 5000,
        "dur": 5000,
        "v": 2,
        "battery": 82,
        "activity": {
            "hr": 90 + i * 8,
            "zone": ZONES[i % len(ZONES)],
            "reps": 3,
            "intensity": 0.30 + 0.05 * i,
            "quality": {"consistency": 0.88, "rom": 0.72, "smoothness": 0.80},
        },
    }


def check(name, cond, detail=""):
    print(("PASS " if cond else "FAIL ") + name + (f" ({detail})" if detail else ""))
    if not cond:
        sys.exit(1)


class DeviceSim:
    """Per-device random-walk state for live mode (one instance per device)."""

    def __init__(self, n, rng):
        self.n = n
        self.rng = rng
        self.seq = 0
        self.hr = 95.0 + n * 4.0 + rng.uniform(-5.0, 5.0)
        self.target = self.hr
        self.retarget_in = 0
        self.battery = rng.randint(78, 100)
        self.resting = False
        self.q = [0.88, 0.72, 0.80]
        self.lat = BASE_LAT + rng.uniform(-0.002, 0.002)
        self.lon = BASE_LON + rng.uniform(-0.002, 0.002)

    def zone_for(self, hr):
        if hr < ZONE_LOW_HR:
            return "below"
        if hr > ZONE_HIGH_HR:
            return "above"
        return "in"

    def next_frame(self, dur_ms):
        r = self.rng
        # Effort target drifts every ~4-8 frames so HR (and zone) visibly
        # moves between rest (~95) and work (~165) over a minute or two.
        if self.retarget_in <= 0:
            self.target = r.uniform(95.0, 165.0)
            self.retarget_in = r.randint(4, 8)
        else:
            self.retarget_in -= 1
        self.hr += (self.target - self.hr) * 0.15 + r.gauss(0.0, 1.5)
        self.hr = max(55.0, min(185.0, self.hr))
        hr = int(round(self.hr))

        # Occasional HR dropout -> weak-signal frame (no hr, usually no zone).
        dropout = r.random() < 0.04
        if dropout:
            activity = {"reps": 0, "intensity": 0.0}
            if r.random() < 0.5:
                activity["zone"] = r.choice(ZONES)
            activity["resting"] = self.resting
        else:
            # Idle windows (~8%): still, low intensity, zero reps.
            idle = r.random() < 0.08
            if idle:
                intensity = round(r.uniform(0.0, 0.04), 2)
                reps = 0
            else:
                base = (hr - 90.0) / 80.0
                intensity = round(max(0.0, min(1.0, base + r.gauss(0.0, 0.08))), 2)
                reps = r.randint(0, 4) if intensity > 0.2 else 0
            # Quality random-walks near good form, with rare dips (check form).
            for k in range(3):
                self.q[k] = max(0.0, min(1.0, self.q[k] + r.gauss(0.0, 0.03)))
                if r.random() < 0.02:
                    self.q[k] = round(r.uniform(0.20, 0.45), 2)
            activity = {
                "hr": hr,
                "zone": self.zone_for(hr),
                "reps": reps,
                "intensity": intensity,
                "quality": {
                    "consistency": round(self.q[0], 2),
                    "rom": round(self.q[1], 2),
                    "smoothness": round(self.q[2], 2),
                },
            }
            if r.random() < 0.03:
                activity["rpe"] = max(1, min(10, int(round((hr - 90.0) / 10.0))))
            # Deliberate-rest flag: toggles rarely, then rides every frame
            # like the band (MacroBand long-V), so the grid shows rest vs idle.
            if r.random() < 0.02:
                self.resting = not self.resting
            activity["resting"] = self.resting
            # Help calls: single-frame events the server latches for display.
            roll = r.random()
            if roll < 0.005:
                activity["request"] = "urgent"
            elif roll < 0.015:
                activity["request"] = "call"

        # Slow battery drain (~1% per ~30 frames), floor at 5%.
        if r.random() < 1.0 / 30.0 and self.battery > 5:
            self.battery -= 1

        out = {
            "seq": self.seq,
            "ts": int(time.time() * 1000),
            "dur": dur_ms,
            "v": 2,
            "battery": self.battery,
            "activity": activity,
        }
        # Occasional GPS fix so location history stays alive.
        if r.random() < 0.10:
            self.lat += r.gauss(0.0, 0.00005)
            self.lon += r.gauss(0.0, 0.00005)
            out["location"] = {
                "fixes": [
                    {
                        "dt": 0,
                        "lat": round(self.lat, 6),
                        "lon": round(self.lon, 6),
                        "acc": 5.0,
                        "src": "gps",
                    }
                ]
            }
        self.seq += 1
        return out


async def recv_ack(ws, what):
    """Next ack, skipping interleaved server-to-device commands (e.g. cues)."""
    while True:
        msg = json.loads(await asyncio.wait_for(ws.recv(), 10))
        if msg.get("type") == "ack":
            return msg
        check(f"{what} sees command {msg.get('cmd')}", msg.get("type") == "command", msg)


async def run_ws(args, n, token):
    uri = args.server.replace("http://", "ws://").replace("https://", "wss://")
    boot = 9000 + n
    async with websockets.connect(
        f"{uri}/ws/device", additional_headers=[("Authorization", f"Bearer {token}")]
    ) as ws:
        await ws.send(json.dumps({"type": "hello", "boot_id": boot}))
        welcome = json.loads(await asyncio.wait_for(ws.recv(), 10))
        check(f"dev{n} welcome", welcome["type"] == "welcome", welcome)
        base_ts = int(time.time() * 1000) - 30000
        frames = [frame(i, base_ts, i) for i in range(args.frames)]
        await ws.send(json.dumps({"type": "frames", "boot_id": boot, "frames": frames}))
        ack = await recv_ack(ws, f"dev{n} ws ack")
        check(f"dev{n} ws ack", ack["acked_seq"] == args.frames - 1, ack)
        # duplicate resend: same ack, harmless
        await ws.send(json.dumps({"type": "frames", "boot_id": boot, "frames": frames}))
        dup = await recv_ack(ws, f"dev{n} ws dup ack")
        check(f"dev{n} ws dup ack", dup["acked_seq"] == args.frames - 1, dup)
        # reboot: new boot_id, seq restarts at 0
        await ws.send(
            json.dumps(
                {
                    "type": "frames",
                    "boot_id": boot + 5000,
                    "frames": [frame(0, base_ts, 0)],
                }
            )
        )
        reboot = await recv_ack(ws, f"dev{n} ws reboot ack")
        check(f"dev{n} ws reboot ack", reboot["acked_seq"] == 0, reboot)
        return frames


def post_ingest(args, token, packet):
    req = urllib.request.Request(
        f"{args.server}/api/ingest",
        data=json.dumps(packet).encode(),
        headers={
            "Authorization": f"Bearer {token}",
            "Content-Type": "application/json",
        },
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=10) as res:
        return res.status, json.loads(res.read())


async def recv_live_ack(ws, dev, timeout=10):
    """Wait for the next ack, auto-acking any interleaved commands."""
    while True:
        msg = json.loads(await asyncio.wait_for(ws.recv(), timeout))
        mtype = msg.get("type")
        if mtype == "ack":
            return msg
        if mtype == "command":
            cmd_id = msg.get("cmd_id")
            print(f"dev{dev} cmd <{msg.get('cmd')}> id={cmd_id} -> applied", flush=True)
            try:
                await ws.send(
                    json.dumps(
                        {"type": "command_ack", "cmd_id": cmd_id, "status": "applied"}
                    )
                )
            except Exception as e:  # noqa: BLE001 - log and keep waiting for ack
                print(f"dev{dev} ack send failed: {e}", flush=True)
            continue
        print(f"dev{dev} note: {msg}", flush=True)


async def run_live_ws(args, n, rng, stop_at):
    uri = args.server.replace("http://", "ws://").replace("https://", "wss://")
    token = f"dev-token-{n}"
    sim = DeviceSim(n, rng)
    # Fresh boot per run so live frames never collide with acceptance seqs.
    boot = (int(time.time()) % 1_000_000) + 9000 + n * 1000
    dur_ms = int(args.interval * 1000)
    backoff = 2
    while True:
        try:
            async with websockets.connect(
                f"{uri}/ws/device",
                additional_headers=[("Authorization", f"Bearer {token}")],
            ) as ws:
                await ws.send(json.dumps({"type": "hello", "boot_id": boot}))
                welcome = json.loads(await asyncio.wait_for(ws.recv(), 10))
                if welcome.get("type") != "welcome":
                    print(f"dev{n} unexpected hello reply: {welcome}", flush=True)
                    await asyncio.sleep(backoff)
                    continue
                print(f"dev{n} connected (boot={boot})", flush=True)
                backoff = 2
                while stop_at is None or time.time() < stop_at:
                    f = sim.next_frame(dur_ms)
                    await ws.send(
                        json.dumps({"type": "frames", "boot_id": boot, "frames": [f]})
                    )
                    try:
                        ack = await recv_live_ack(ws, n)
                    except asyncio.TimeoutError:
                        print(f"dev{n} seq={f['seq']} no ack (timeout)", flush=True)
                        break  # reconnect, keep sim state + seq stream
                    a = f.get("activity", {})
                    print(
                        f"dev{n} seq={f['seq']} hr={a.get('hr')} zone={a.get('zone')} "
                        f"reps={a.get('reps')} int={a.get('intensity')} "
                        f"batt={f.get('battery')} acked={ack.get('acked_seq')}",
                        flush=True,
                    )
                    try:
                        await asyncio.sleep(args.interval)
                    except asyncio.CancelledError:
                        return
                return
        except asyncio.CancelledError:
            return
        except Exception as e:  # noqa: BLE001 - reconnect on any transport error
            if stop_at is not None and time.time() >= stop_at:
                return
            print(f"dev{n} disconnected ({e}); retry in {backoff}s", flush=True)
            await asyncio.sleep(backoff)
            backoff = min(backoff * 2, 30)


async def run_live_http(args, n, rng, stop_at):
    token = f"dev-token-{n}"
    sim = DeviceSim(n, rng)
    boot = (int(time.time()) % 1_000_000) + 9000 + n * 1000
    dur_ms = int(args.interval * 1000)
    while stop_at is None or time.time() < stop_at:
        f = sim.next_frame(dur_ms)
        try:
            status, ack = await asyncio.to_thread(
                post_ingest, args, token, {"type": "frames", "boot_id": boot, "frames": [f]}
            )
            a = f.get("activity", {})
            print(
                f"dev{n} seq={f['seq']} hr={a.get('hr')} zone={a.get('zone')} "
                f"batt={f.get('battery')} http={status} acked={ack.get('acked_seq')}",
                flush=True,
            )
        except Exception as e:  # noqa: BLE001 - keep streaming through errors
            print(f"dev{n} seq={f['seq']} http failed: {e}", flush=True)
        try:
            await asyncio.sleep(args.interval)
        except asyncio.CancelledError:
            return


async def live_main(args):
    if args.interval < 1.0:
        print("error: --interval must be >= 1.0s (protocol dur floor is 1000ms)")
        sys.exit(2)
    stop_at = time.time() + args.duration if args.duration > 0 else None
    base_rng = random.Random(args.seed) if args.seed is not None else random.Random()
    # Derive per-device streams deterministically without coupling them.
    rngs = [random.Random(base_rng.randrange(2**32)) for _ in range(args.devices)]
    mode = f"ws live" if args.transport == "ws" else "http live"
    dur = f"{args.duration:g}s" if args.duration > 0 else "until stopped"
    print(
        f"LIVE ({mode}): {args.devices} device(s), "
        f"1 frame / {args.interval:g}s, {dur} [Ctrl-C to stop]",
        flush=True,
    )
    runner = run_live_ws if args.transport == "ws" else run_live_http
    tasks = [asyncio.create_task(runner(args, n + 1, rngs[n], stop_at)) for n in range(args.devices)]
    try:
        await asyncio.gather(*tasks)
    except asyncio.CancelledError:
        pass
    print("LIVE stopped", flush=True)


async def main_async(args):
    # one bad frame rejects the whole packet (422)
    bad = {
        "type": "frames",
        "boot_id": 1,
        "frames": [
            {"seq": 0, "ts": 1790000000000, "dur": 5000, "v": 2},
            {"seq": 0, "ts": 1790000000000, "dur": 5000, "v": 2},
        ],
    }
    req = urllib.request.Request(
        f"{args.server}/api/ingest",
        data=json.dumps(bad).encode(),
        headers={"Authorization": "Bearer dev-token-1", "Content-Type": "application/json"},
        method="POST",
    )
    try:
        urllib.request.urlopen(req, timeout=10)
        check("bad packet rejected", False, "expected 422")
    except urllib.error.HTTPError as e:
        check("bad packet rejected", e.code == 422, e.code)

    for n in range(1, args.devices + 1):
        token = f"dev-token-{n}"
        frames = await run_ws(args, n, token)
        # HTTP relay of the same frames (fresh boot to show parity, not dedupe)
        status, ack = await asyncio.to_thread(
            post_ingest,
            args,
            token,
            {"type": "frames", "boot_id": 9100 + n, "frames": frames},
        )
        check(f"dev{n} http relay", status == 200 and ack["acked_seq"] == args.frames - 1, ack)
    print(f"ALL GREEN ({args.devices} devices x {args.frames} frames, WS + HTTP)")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--server", default="http://127.0.0.1:3000")
    ap.add_argument("--devices", type=int, default=3)
    ap.add_argument("--frames", type=int, default=6)
    ap.add_argument("--live", action="store_true", help="continuous random-data simulation")
    ap.add_argument("--interval", type=float, default=5.0, help="seconds between live frames (>=1.0)")
    ap.add_argument("--duration", type=float, default=0, help="live run seconds (0 = forever)")
    ap.add_argument("--seed", type=int, default=None, help="RNG seed for reproducible live data")
    ap.add_argument("--transport", choices=["ws", "http"], default="ws", help="live transport")
    args = ap.parse_args()
    try:
        if args.live:
            asyncio.run(live_main(args))
        else:
            asyncio.run(main_async(args))
    except KeyboardInterrupt:
        print("\nstopped", flush=True)


main()
