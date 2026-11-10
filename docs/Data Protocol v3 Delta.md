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

## Call + resting (MacroBand M5)

Additive fields from the band's help-request / rest state machines. Frame `v`
stays **2**; receivers ignore unknowns per §1.

| Field | Location | Type | Meaning |
|---|---|---|---|
| `resting` | inside `activity` | bool, optional | Deliberate-rest flag (band long-V toggle). Sent on **every** frame while known; omit when the band has no rest state. Distinct from idle (reps 0 + low intensity): a resting participant is choosing to rest, not disengaged |
| `request` | inside `activity` | `call` \| `urgent`, optional | Single-frame help-request event. `call` = "call instructor" (menu confirm or long-O), `urgent` = "feeling unwell" (O+V chord). Sent on the one carrying frame only, not repeated |

Example (resting participant calling for help):
```json
{ "seq": 43, "ts": 1790000010000, "dur": 5000, "v": 2,
  "activity": { "hr": 121, "zone": "above", "reps": 0, "intensity": 0.02, "resting": true, "request": "call" } }
```

### Validation (extends Protocol §7)

- `activity.resting`, if present, must be a boolean; `activity.request`, if
  present, must be `call` or `urgent`. Violations reject the whole packet
  (422) like any other field error.

### Server display semantics

- `request` is an event: the server latches it per participant (a later frame
  without the field does not clear it), scores `urgent` +0.9 / `call` +0.7,
  shows a banner on the dashboard card (`📞 CALL` / `🆘 URGENT`), ranks it
  first on the volunteer view, and counts it in the session summary/advisory.
  **Only an instructor can clear it** — `POST /participants/{id}/ack` drops the
  latch, re-scores, and re-renders the card. Volunteers cannot: their view is
  read-only. The stored record keeps the original request frame, so the
  acknowledgement is not a rewrite of history, only of the live view.
- `resting` is state: the latest value wins. It suppresses the idle attention
  penalty and renders as a `😴 resting` note; it never clears a latched call.

## Algorithm version tag (MacroBand activity scoring)

Additive, optional. Frame `v` stays **2**; receivers ignore unknowns per §1.

| Field | Location | Type | Meaning |
|---|---|---|---|
| `alg` | inside `activity` | string, 1–16 chars of `[a-z0-9._-]`, optional | Which definitions produced `intensity` and `quality`, e.g. `q1`. Sent whenever either field is sent; omit otherwise |

Why it exists: `intensity` and `quality` are calibrated metrics, and their
definitions will change as the band is validated (`MacroBand/docs/ACTIVITY_SCORING.md`).
The tag makes stored history interpretable after such a change. **`alg` is
sticky**: a new definition gets a new string, and a string is never reused for
different math.

Example:
```json
{ "seq": 44, "ts": 1790000015000, "dur": 5000, "v": 2,
  "activity": { "hr": 118, "zone": "in", "reps": 3, "intensity": 0.42, "alg": "q1",
                "quality": { "consistency": 0.88, "rom": 0.72, "smoothness": 0.80 } } }
```

### Validation (extends Protocol §7)

- `alg`, if present, must be 1–16 characters from `[a-z0-9._-]`; otherwise the
  whole packet is rejected (422). The **value** is opaque: a server accepts a
  version it does not know, so a newer band never breaks an older server.
- `quality`, when present, still carries all three subscores (§2.2). The band
  omits the whole object rather than sending a partial or defaulted score, so
  a missing `quality` means "not computable", never "0".

### Server consumption

- Store `alg` as-sent (`records.data` JSONB, no new columns) and carry it into
  `summary`/`export` so a reviewer can tell which definition produced a number.
- Aggregate the three subscores with a **geometric mean**, not an arithmetic
  one: the arithmetic mean dilutes a single failed dimension (half-ROM plus two
  good scores averages to exactly the 0.6 check threshold and passes). Weight
  session roll-ups by `reps` so a 1-rep window does not outweigh a 4-rep one.

