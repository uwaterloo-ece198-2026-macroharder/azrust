#!/usr/bin/env python3
"""Fake-device acceptance script (Backend §8, ARCHITECTURE §7).

Streams synthetic frames (hr, zone, quality) for N simulated participants
over both transports and checks every ack. Uses the seeded dev database
(devices DEV-000<n> with tokens "dev-token-<n>").

Usage:
    python3 scripts/fake_device.py --server http://127.0.0.1:3000 --devices 3 --frames 6

    Server must run with the dev database, e.g.:
    DATABASE_URL=postgres://anson@127.0.0.1:5432/azrust_dev OFFLINE_DEMO=1 cargo run

Checks: WS hello/welcome, per-packet acks, duplicate resend (same ack),
reboot (new boot_id, seq restart), HTTP relay parity, whole-packet 422 on
one bad frame. Exit non-zero on the first mismatch.
"""

import argparse
import asyncio
import json
import sys
import time
import urllib.request

import websockets

ZONES = ["below", "in", "in", "above"]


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
    args = ap.parse_args()
    asyncio.run(main_async(args))


main()
