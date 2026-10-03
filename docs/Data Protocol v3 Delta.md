# Data Protocol v3 Delta — RPE + Battery (Product §4.6/§4.10)

Companion to `Server Client Data Protocol.md` v0.2. No breaking change: frame `v` stays **2**; both fields are optional and receivers ignore unknowns per §1.

## New fields

| Field | Location | Type | Meaning |
|---|---|---|---|
| `battery` | frame top-level, sibling of `activity` | int 0–100, optional | Device charge %. Sent when known (e.g. once per minute is fine — repeat last value or omit). Server shows low-battery badge when ≤20 |
| `activity.rpe` | inside `activity` | int 1–10, optional | Single-press Rate of Perceived Exertion (Product §4.6). Attach to the current window on press; omit otherwise |

Example:
```json
{ "seq": 42, "ts": 1790000005000, "dur": 5000, "v": 2, "battery": 18,
  "activity": { "hr": 121, "zone": "above", "reps": 3, "intensity": 0.44, "rpe": 7 } }
```

## Validation (extends Protocol §7)

- `battery`, if present, integer 0–100; `activity.rpe`, if present, integer 1–10. Violations reject the whole packet (422) like any other field error.
- Repeated identical `rpe` across consecutive windows is treated server-side as one log (dedupe in summary code, not rejection).

## Transport / storage notes

- Both fields ride the existing `frames` message on WS + HTTP + BLE relay unchanged (BLE framing §5.2 untouched; ~10 extra bytes).
- Server stores them as-sent in `records.data` JSONB (no new columns); `latest` returns last `battery` + `battery_low`; `summary`/`export` include RPE count/max/last + `battery_low`.
- Old firmware (no fields) and old servers (ignore unknowns) interoperate in both directions.
