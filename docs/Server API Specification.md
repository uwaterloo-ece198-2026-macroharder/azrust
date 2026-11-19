# Server API Specification

Status: draft v1.1 — derived from `Server Backend Design.md` v0.3, `Server Client Data Protocol.md` v0.2 + v3 delta (RPE/battery), and `Product Design.md` v1.0.
Scope: every HTTP / WebSocket / SSE endpoint the server exposes. Wire frame format, BLE GATT, and buffering rules live in the Data Protocol doc; storage and dashboard behavior live in the Backend Design doc. This file is the buildable contract.

Conventions:
- Base: `https://<host>` (TLS required outside local dev). All JSON is UTF-8.
- Time on the wire: integer milliseconds since Unix epoch UTC. Server stores `TIMESTAMPTZ`.
- Unknown JSON fields MUST be ignored by the receiver. Devices MUST ignore unknown message `type` and unknown `cmd`.
- Device never sends participant/session IDs; server resolves them from `device_links` + open session.
- Frame format version: `v = 2`.
- Auth kinds:
  - `staff-cookie`: `auth_tokens.kind='web'`, cookie session. Roles: `instructor`, `volunteer`.
  - `app-bearer`: `Authorization: Bearer <token>`, `kind='app'`, role `participant`.
  - `device-token`: `Authorization: Bearer <device token>` (HTTP) or `hello.token` (WS). Never in URL.
- Error body (HTTP): `{ "type": "error", "code": "<code>", "message": "<human>" }` except WS `error` messages which are `{ "type":"error","code","message" }` on the socket. Malformed JSON/form/query input maps into this envelope too (never the framework's plaintext rejection). `internal` bodies always carry the generic `"internal error"` message — the detail goes to the server log at the response boundary, never to the client.
- Error codes: `bad_request→400`, `unauthorized→401`, `forbidden→403`, `not_found→404`, `conflict→409`, `too_large→413`, `invalid_frame→422`, `rate_limited→429 (+Retry-After)`, `internal→5xx`.
- Surfaces: JSON API clients always get the envelope above. htmx fragment endpoints (`assign`, `zone`, `block`, admin writes) return `200 + HX-Reswap: none` with an `HX-Trigger` toast + OOB `#toast` patch on failure (htmx drops 4xx bodies silently), and the swapped fragment + success toast on success — see `src/routes/htmx.rs`. Browser navigations (`Accept: text/html`) to non-`/api` routes get the same failure re-rendered as an error page with the original status.

---

## 0. Health, Time

### `GET /health`
- Auth: none.
- Response `200`: `{ "status": "ok", "version": "0.1.0" }`.
- Purpose: load-balancer / proxy check.

### `GET /api/time`
- Auth: none.
- Response `200`: `{ "server_time": 1790000001120 }` (ms epoch).
- Purpose: first clock sync before frames. Later syncs use `server_time` in `welcome`/`ack`.

---

## 1. Device Upload (device-token)

Both transports carry identical `frames` → `ack` semantics and call the same ingest core.

Common `frames` request body (v2 + v3 delta: `battery`, `activity.rpe`):
```json
{ "type": "frames", "boot_id": 7731902845112, "frames": [
  { "seq": 41, "ts": 1790000000000, "dur": 5000, "v": 2, "battery": 82,
    "activity": { "hr": 118, "zone": "in", "reps": 3, "intensity": 0.42, "rpe": 5,
                  "quality": { "consistency": 0.88, "rom": 0.72, "smoothness": 0.80 } },
    "location": { "fixes": [ { "dt": 1000, "lat": 43.4723, "lon": -80.5449, "acc": 5.0, "src": "gps" } ] } }
]}
```
`battery`: optional frame-level integer 0–100 (device charge; MAY be omitted — absence means unknown, never an error; shown as low-battery badge when ≤20). `activity.rpe`: optional integer 1–10 from the band's single-press RPE button (one RPE per press, attached to the current window; omit otherwise). Both are stored as-sent in `records.data`; unknown fields still ignored.
Validation (whole packet rejected on any failure): valid JSON, `type=frames`, integer `boot_id`; ≤100 frames/packet, ≤64KB/message; per frame integer `seq,ts,dur,v`, `seq` strictly increasing; `dur` 1000–60000; `ts` ≤60s in future (past allowed); ≤20 fixes/frame, `lat` [-90,90], `lon` [-180,180]; `activity`/`location` if present are objects; `hr` positive int if present; `quality` object values in [0,1]; `rpe` int 1–10 if present; `battery` int 0–100 if present; `zone`, if present, MUST be `below|in|above` (else 422); unknown `v` stored + logged. Empty-frame (no sections) stores nothing but updates liveness.

Ingest semantics: resolve `participant_id` (active link, nullable) + `session_id` (open session, nullable); one txn, one row per section (`type=activity|location`), `ON CONFLICT (device_id,boot_id,seq,type) DO NOTHING`; `ack.acked_seq` = max `seq` in packet; ack means stored → device may drop `seq ≤ acked_seq`.

### `POST /api/ingest`
- Auth: `device-token` header.
- Request: `frames` message above. Response: `ack`:
```json
{ "type": "ack", "boot_id": 7731902845112, "acked_seq": 41, "server_time": 1790000005130 }
```
- Status: `200` + ack on success (including duplicates — idempotent). `401` bad token, `413` too large, `422 invalid_frame`, `429 + Retry-After`, `5xx` retryable.
- Retry (device/app): retry on 429/5xx/network with backoff; do NOT retry 400/401/413/422 — discard packet, log, continue.
- Rate limit: 20 pkt/s/device (default). Body-size limit enforced before parse.

### `WS /ws/device`
- Auth: `Authorization` header on upgrade, else `hello.token`.
- Client → server:
  - `hello`: `{ "type":"hello","boot_id":7731902845112,"token":"<optional>" }` — MUST arrive within 10s or server closes 4401.
  - `frames`: same as HTTP.
  - `command_ack`: `{ "type":"command_ack","cmd_id":55,"status":"applied|ignored|error" }`.
- Server → client:
  - `welcome`: `{ "type":"welcome","server_time":1790000001120,"acked_seq":40|null }` (`acked_seq` = max stored seq for this device+boot_id; device drops `≤acked_seq`, resends rest).
  - `ack`: same shape as HTTP, one per `frames`.
  - `command`: `{ "type":"command","cmd_id":55,"cmd":"set_zone|set_exercise|cue", ... }` — see §2.
  - `error`: `{ "type":"error","code":"invalid_frame|...","message":"..." }`.
- Keepalive: server ping every 15s; close after 60s no traffic (defaults). One active conn/device: newest replaces oldest (old gets 4409). Close codes: 4401 unauthorized/hello-timeout, 4409 replaced, 4429 rate-limited.

---

## 2. Server-to-Device Commands (via WS; via BLE `command` char on fallback)

Sent when instructor assigns/zones or scorer sees over-zone. Device replies `command_ack`; unknown `cmd` → `ignored`.

- `set_zone`: `{ "type":"command","cmd_id":1,"cmd":"set_zone","low_bpm":96,"high_bpm":120 }` — store zone; set `activity.zone` (`below|in|above`); may fire local over-zone cue.
- `set_exercise`: `{ "type":"command","cmd_id":2,"cmd":"set_exercise","exercise":"goblet_squat","category":"squat_lunge","tracking":"reps","target_reps":15 }` (`tracking` and `target_reps` optional) — switch rep/quality algorithm; short "new assignment" cue.
- `cue`: `{ "type":"command","cmd_id":3,"cmd":"cue","kind":"over_zone|assignment|ease_off" }` — LED/haptic only.
- `command_ack.status`: `applied` acted, `ignored` unknown cmd, `error` failed.

---

## 3. Staff — Instructor (staff-cookie, role=instructor)

HTML pages are server-rendered with Askama + htmx (SSE ext) + Tailwind CSS for styling; admin/assign forms return fragments for in-place swap. Until pages exist, SQL seed is acceptable.

### `GET /login`
- Auth: none. Returns login HTML with Cloudflare Turnstile widget. Sets no state.

### `POST /login`
- Auth: none. Form `{ username, password, turnstile_token }`. Verifies Turnstile via `siteverify` first (single-use; test keys in dev; offline flag may disable for demos), then argon2, then creates `auth_tokens(kind=web, 12h)`, sets `HttpOnly Secure SameSite=Lax` cookie.
- Success `303 → /` (or `/volunteer` for volunteer role). Failure `401` re-render with error (bad credentials or bad Turnstile → `400`). Rate-limited per IP+username.

### `POST /logout`
- Auth: staff-cookie. Revokes token, clears cookie. `303 → /login`.

### `GET /`
- Auth: instructor. Live grid for open session. `401 → login`, `403` for volunteer/participant (use `/volunteer`). Empty state if no open session ("no active session" + link to `/sessions`).

### `GET /participants/{id}`
- Auth: instructor. Detail page + Vue chart island (island outside `hx-swap` or `hx-preserve`). `404` unknown id. Island fetches `GET /api/participants/{id}/records` + `/latest`.

### `GET /sessions`
- Auth: instructor. Session list HTML (id, started_at, ended_at, block, counts).

### `GET /sessions/{id}`
- Auth: instructor. Past-session view (uses `/api/sessions/{id}/summary` + `/advisory`).

### `POST /sessions`
- Auth: instructor. Body `{ block?: "warmup|cardio|strength|cooldown", notes? }`. Creates session with `started_at=now()`. `409` if open session exists (partial unique index `one_open_session`). Returns `303` or fragment.

### `POST /sessions/{id}/end`
- Auth: instructor. Sets `ended_at=now()`. `404` / `409` if already ended. Ends global session; ingest after this gets `session_id=null`.

### `POST /sessions/{id}/block`
- Auth: instructor. Body `{ block: "warmup|cardio|strength|cooldown" }`. Updates `sessions.block`. `400` bad value.

### `POST /participants/{id}/assign`
- Auth: instructor. Body `{ exercise: "goblet_squat|cardio|...", category?: "squat_lunge|push|pull|hinge|core|carry|mobility|stretch|cardio", tracking?: "reps|hold|timed|none", target_reps?: int, target_note?: "stay in zone 12 min" }`. Appends `assignments` row (`assigned_by`, `assigned_at=now()`). Requires open session (uses its id). Dispatches `set_exercise` command (WS live or BLE-queued). Returns updated row fragment. `404` participant, `400` missing exercise.

### `POST /sessions/{id}/assignments/bulk`
- Auth: instructor. Group assign (Product §4.3: apply to a group, then override per-person). Body `{ participant_ids: [7,9,12], exercise: "...", category?: "...", tracking?: "reps|hold|timed|none", target_reps?: int, target_note?: "..." }` (1–30 ids, must all belong to open session scope; `400` on empty/oversize/unknown id).
- Semantics: one txn appending one `assignments` row per id with the same `assigned_by/assigned_at`; dispatches one `set_exercise` command per device (live WS or BLE-queued; per-device failures do not roll back stored rows — response reports `acked: [...], queued: [...]`).
- Response `200`: `{ "session_id":3, "exercise":"...", "assigned": 12, "queued": 2 }` or HTML fragment for htmx grid refresh. `404` session, `409` session already ended.

### `POST /participants/{id}/zone`
- Auth: instructor. Body `{ low_bpm: int, high_bpm: int }` (`low < high`, both positive, sane range e.g. 40–220 else `400`). Upserts `session_zones(session_id,participant_id)`. Dispatches `set_zone`. Returns fragment.

### Admin
- `GET /admin/participants` + `POST /admin/participants` — create `{ code: "P-0142" (unique), rest_hr?, max_hr? }`, optional link `user_id`; list + archive (`archived_at`).
- `GET /admin/devices` + `POST /admin/devices` — register `{ hw_id (unique), token }` (server stores hash only; token shown once at creation).
- `GET /admin/staff` + `POST /admin/staff` — create `{ username (unique), password, role: instructor|volunteer }`.
- `POST /admin/links` — instructor-only link override for passive participants: `{ participant_id, hw_id, device_token }`; same verification + 409 rules as `/api/links`. `POST /admin/links/unlink` — instructor-only `{ device_id }`.
- All instructor-only; `403` for volunteer/participant.

---

## 4. Volunteer (staff-cookie, role=volunteer, read-only)

### `GET /volunteer`
- Auth: volunteer (instructor may also view). Ranked "who needs help now" list sorted by attention score desc. No write controls rendered.

### `GET /volunteer/{id}`
- Auth: volunteer (instructor may also view). Read-only tap-through HTML page (Product §5.4): code, assigned exercise/target, flag reason, attention, last-seen only. No forms, no controls. `404` unknown id.

### `GET /volunteer/stream`
- Auth: volunteer or instructor (preview). SSE, same framing as §5 but ranked read-only list payload. No `card` writes.

Role enforcement: volunteer cookie on ANY staff `POST` (`/sessions*`, `/participants/*/assign|zone`, `/sessions/*/assignments/bulk`, `/admin/*`) → `403 { code:"forbidden" }`.

---

## 5. Live Stream — SSE

### `GET /stream`
- Auth: instructor cookie. `Content-Type: text/event-stream`, keepalive comment every 15–30s.
- On connect: `event: snapshot\ndata: <full grid HTML>` (always full snapshot, no replay/IDs).
- Per tick (1s broadcaster, coalesced to newest per participant):
  - `event: card\ndata: <HTML fragment with element id per participant>` — sent when activity OR attention score changed; client OOB-swaps by id, never full-grid rerender.
  - `event: location\ndata: {"participant_id":7,"fixes":[...],"ts":...}` — one per participant with known location (dashboard may ignore until map island exists).
- Empty ticks send nothing (except keepalive). Tick uses `MissedTickBehavior::Skip`. Lagged/dropped broadcast → server sends fresh `snapshot`. Client rule: patch cards only (preserve hover/focus/scroll + Vue islands).
- Stale: no frame for 15s → card shows stale style. Dashboard latency ≈ window (5s) + 1s tick; over-zone `cue` does NOT wait for tick.

---

## 6. JSON for Vue Islands + Review (staff-cookie)

### `GET /api/participants/{id}/records?from=&to=&type=&limit=`
- Auth: instructor (volunteer: `403`). Query: `from,to` ms epoch (default: open session window), `type=activity|location` (default both), `limit` (default 500, max 5000).
- `200`: `{ "participant_id":7, "records":[ { "seq":41,"boot_id":...,"ts":1790000000000,"dur":5000,"v":2,"type":"activity","data":{...} } ] }` ordered by `ts` asc.

### `GET /api/participants/{id}/latest`
- Auth: instructor. `200`: `{ "participant_id":7,"code":"P-0142","last_frame_at":...,"stale":false,"activity":{...,"rpe":5},"battery":82,"battery_low":false,"location":{...},"attention":0.73,"assignment":{"exercise":"goblet_squat","target_reps":15,...},"zone":{"low_bpm":96,"high_bpm":120} }` (`battery` = last reported frame-level value, nullable; `battery_low` = battery ≤20).

### `GET /api/sessions/{id}/summary`
- Auth: instructor. Per-participant totals: `{ "session_id":3,"participants":[ { "participant_id":7,"code":"P-0142","frames":120,"avg_hr":112,"time_in_zone_s":{"below":300,"in":240,"above":60},"total_reps":45,"avg_quality":{"consistency":0.8,...},"rpe":{"count":2,"max":6,"last":5},"battery_low":false,"assigned":{"exercise":"...","target_reps":15},"done_vs_assigned":"45/15 reps" } ] }`.

### `GET /api/sessions/{id}/advisory`
- Auth: instructor. Rule-based highlights (no clinical inference): `{ "session_id":3,"highlights":[ "P-0142 spent 70% below zone", "P-0007 went above zone 14:02–14:09", "P-0009 quality trend dropped", "P-0011 did 8/15 assigned reps" ] }`. Advisory only; never mutates plan.

### `GET /api/sessions/{id}/export?format=json|csv`
- Auth: instructor only. Read-only dump for CCCARE integration: per-participant time-in-zone, reps, quality, RPE (count/max/last), assigned-vs-done. `format=json` (default) or `csv` (`Content-Type: text/csv`, `Content-Disposition: attachment`). `400` bad format.

---

## 7. Participant — Phone App (app-bearer unless noted)

### `POST /api/auth/register`
- Auth: none. Body `{ "username","password","turnstile_token" }`. Verifies Turnstile via `siteverify` (single-use; test keys in dev; offline flag may disable for demos). Creates `users(role=participant)` + `participants{code}` + `auth_tokens(kind=app, 30d)`. `409` username taken, `400` bad Turnstile. Rate-limited.

### `POST /api/auth/login`
- Auth: none. Body `{ username, password, turnstile_token }`. Verifies Turnstile via `siteverify` first, then password. Returns `{ "token":"<opaque, store hashed>","expires_at":"..." }`. `400` on bad Turnstile. Rate-limited.

### `POST /api/auth/logout`
- Auth: app-bearer. Revokes token. `204`.

### `DELETE /api/account`
- Auth: app-bearer. Deletes user, revokes tokens, unlinks device (`unlinked_at=now()`; records keep history with resolved `participant_id`). `204`. Retention of records: TBD (currently kept).

### `GET /api/me`
- Auth: app-bearer. `200`: `{ "username":"...","code":"P-0142","rest_hr":60,"max_hr":190,"device":{"hw_id":"...","linked_at":"..."}|null }`.

### `GET /api/me/assignment`
- Auth: app-bearer. Current assignment for open session: `{ "exercise":"goblet_squat","category":"squat_lunge","target_reps":15,"target_note":"...","assigned_at":"..." }` or `null` if none / no open session. Shown in app.

### `POST /api/links`
- Auth: app-bearer. Body `{ "hw_id":"...","device_token":"..." }`. Verifies token hash (proves possession via bonded BLE `info` read). `201 { device_id, participant_id, linked_at }`. `401` bad device token, `404` unknown hw_id, `409` device already linked OR participant already linked (partial unique indexes). No staff override in v1 (TBD).

### `POST /api/links/unlink`
- Auth: app-bearer. Unlinks caller's active link (`unlinked_at=now()`). `404` if none. Only owner may unlink.

---

## 8. Auth Summary Matrix

| Route group | instructor | volunteer | participant (app) | device | none |
|---|---|---|---|---|---|
| `GET /health`, `GET /api/time` | ✓ | ✓ | ✓ | ✓ | ✓ |
| `POST /api/ingest`, `WS /ws/device` | — | — | — | ✓ | — |
| `GET /, /participants/*, /sessions*, POST /sessions*, /participants/*/assign\|zone, POST /sessions/*/assignments/bulk, /admin/*, /stream, /api/participants/*, /api/sessions/*/summary\|advisory\|export` | ✓ | — (403) | — (403/401) | — | — |
| `GET /volunteer(+/stream)`, `GET /volunteer/{id}` | ✓ (view) | ✓ | — | — | — |
| `POST /api/auth/register\|login` | — | — | — | — | ✓ |
| `GET /api/me*, POST /api/links*, DELETE /api/account` | — | — | ✓ (own only) | — | — |

Every write route checks role server-side (UI hiding is not enforcement).
