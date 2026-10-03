# Server Backend Design

Created by: Heyan Zhu
Created time: September 29, 2026 2:40 PM
Category: Specification
Last edited by: Heyan Zhu
Last updated time: September 30, 2026 12:31 AM

# Server Backend Design

*Category: Specification*

## Server Specification: Exercise Activity Tracking (ECE 198, Sub Problem 2)

**Status: draft v0.3**
Scope: the central server only. Message formats, transports, BLE, and delivery rules are in **Server Client Data Protocol**. The band firmware, the phone app, and the activity metrics (ENMO and quality measures) are specified separately.

Items marked **[default]** are proposed values that are not yet confirmed. Items marked **TBD** are open questions (see the last section).

> **What changed in v0.3:** the instructor can now **assign an individual workout to each participant**, pushed to the band via the `command` channel (Data Protocol §3.2). A **`volunteer`** role gets a read-only "who needs help" view driven by a server-computed **attention score**. An **advisory session summary** is added. A **read-only data export** is added as the integration seam for Sub Problem 1. The single global session assumption is kept for this version.
> 

---

## 1. Overview

The server is the single source of truth for the system. It:

- Receives frames of activity (and location) data from devices, over WebSocket or HTTP, as defined in **Server Client Data Protocol**.
- Stores everything in PostgreSQL.
- Serves an **instructor dashboard** (live activity + per-person workout assignment + review) and a **read-only volunteer view** (who needs help now).
- **Pushes commands to devices** (set HR zone, set assigned exercise, cue) over the WebSocket, or via the app over BLE.
- Manages staff, volunteer, and participant accounts, and the link between a participant and a device.

### Goals

- Reliable ingest: no lost data, safe retries, and tolerance for duplicates and out-of-order delivery.
- A live dashboard with a few seconds of latency for roughly 30 participants.
- A metrics payload that can change (new fields, new versions) without database migrations.
- Let the instructor **assign and adjust each participant's workout** with minimal effort, while keeping the instructor in sole control of every decision.
- Give volunteers a simple, **advisory** ranking of who needs help, and give the instructor an **advisory** end-of-session summary — both inform, neither decides.
- Small and simple enough to build and demo within the course timeline.

### Non-goals (this version)

- A map UI. Location data is accepted, stored, and streamed, but no map is built for v0.1.
- Redis or any second data store.
- Multi-instance or horizontally scaled deployment.
- **Multiple concurrent sessions.** One open session at a time is assumed (see §3, §11).
- **Storing full clinical prescriptions or replacing CCCARE's records (Sub Problem 1).** The server holds a lightweight per-session *assignment* and offers a read-only *export*; the prescription system stays CCCARE's. This is the seam, not the system.
- Clinical decision support. The server **displays, recommends, and summarizes**; it never makes a clinical decision. The advisory summary and attention score inform the instructor, who decides.

---

## 2. Architecture

```mermaid
flowchart LR
    %% Nodes
    band["band"]
    phone["phone app"]
    server["server (Rust + axum)"]
    pg["PostgreSQL"]
    
    dash["instructor dashboard<br/>(htmx + Tailwind + Vue islands)"]
    vol["volunteer view<br/>(read-only, ranked)"]
    cmd["command pushes to bands<br/>(set_zone, set_exercise, cue)"]
    phoneAuth["phone app<br/>(participant auth, linking, assigned exercise)"]

    %% Connections
    band -- "WebSocket (primary)" --> server
    band -- "BLE" --> phone
    phone -- "HTTPS" --> server
    server --> pg
    
    server -- "SSE" --> dash
    server -- "SSE" --> vol
    server -- "WS" --> cmd
    server -- "HTTPS" --> phoneAuth
```

### Stack

- **Language and framework:** Rust, axum, tokio.
- **Database:** PostgreSQL 18 (persistence for everything).
- **Live state:** in memory inside the server process (latest state per participant, plus attention score).
- **Dashboard:** server-rendered HTML (askama), htmx with the SSE extension, Tailwind CSS (vendored browser build `static/vendor/tailwind-browser.js`, no build step).
- **Interactive parts:** Vue "islands" mounted outside any `hx-swap` target, fed by JSON endpoints. All JS vendored under `static/vendor` (no runtime CDN, offline-demo safe).
- **Bot protection:** Cloudflare Turnstile on `POST /login`, `POST /api/auth/register`, and `POST /api/auth/login`.

### In-process components

- **Ingest core:** one function shared by both device endpoints (WebSocket and HTTP). It authenticates, validates, resolves the participant and session, writes to Postgres, and updates live state. The transport only decides how the packet arrives and how the ack is returned.
- **Live state:** a map keyed by `(participant_id, type)` holding the latest state, the time the last frame arrived per participant, and a computed **attention score**.
- **Attention scorer:** on each live-state update, computes a per-participant score from over-zone, idle, quality drop, and weak/stale signal (battery excluded — low battery is a badge/flag only, never ranked). The server computes the score for both views; the volunteer list is always ranked by it, while the instructor grid defaults to stable order with an opt-in "By need" toggle (client-side reorder, so nothing jumps while reading). **[default]** weighting **TBD**.
- **Command dispatcher:** sends `command` messages to a band over its WebSocket, or queues them for delivery over BLE via the app when the band is on the fallback path. Used for `set_zone`, `set_exercise`, and `cue` kinds `over_zone|assignment|ease_off`.
- **Broadcaster:** a task on a 1 second interval that drains dirty entries and publishes one message per change on a `tokio::sync::broadcast` channel. Both dashboards subscribe.
- **SSE handlers:** on connect, send a full snapshot, then forward broadcast messages. The volunteer handler sends the ranked subset only.

---

## 3. Data model

```sql
CREATE TABLE users (
  id            BIGSERIAL PRIMARY KEY,
  username      TEXT UNIQUE NOT NULL,
  password_hash TEXT NOT NULL,                 -- argon2
  role          TEXT NOT NULL CHECK (role IN ('instructor','volunteer','participant')),
  created_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE auth_tokens (
  id         BIGSERIAL PRIMARY KEY,
  user_id    BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  token_hash TEXT UNIQUE NOT NULL,             -- store a hash, never the token
  kind       TEXT NOT NULL CHECK (kind IN ('web','app')),
  expires_at TIMESTAMPTZ NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- pseudonymous: no real names are stored
CREATE TABLE participants (
  id          BIGSERIAL PRIMARY KEY,
  user_id     BIGINT UNIQUE REFERENCES users(id) ON DELETE SET NULL,
  code        TEXT UNIQUE NOT NULL,            -- e.g. "P-0142"
  rest_hr     INTEGER,                         -- for HR-reserve zone calc (optional)
  max_hr      INTEGER,                         -- for HR-reserve zone calc (optional)
  created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
  archived_at TIMESTAMPTZ
);

CREATE TABLE devices (
  id         BIGSERIAL PRIMARY KEY,
  hw_id      TEXT UNIQUE NOT NULL,             -- chip ID
  token_hash TEXT NOT NULL,                    -- device token, provisioned at flash time
  created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- link history, so old data keeps its owner
CREATE TABLE device_links (
  id             BIGSERIAL PRIMARY KEY,
  device_id      BIGINT NOT NULL REFERENCES devices(id),
  participant_id BIGINT NOT NULL REFERENCES participants(id),
  linked_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
  unlinked_at    TIMESTAMPTZ
);
CREATE UNIQUE INDEX one_active_link_per_device
  ON device_links(device_id) WHERE unlinked_at IS NULL;
CREATE UNIQUE INDEX one_active_link_per_participant
  ON device_links(participant_id) WHERE unlinked_at IS NULL;

CREATE TABLE sessions (
  id         BIGSERIAL PRIMARY KEY,
  started_at TIMESTAMPTZ NOT NULL,
  ended_at   TIMESTAMPTZ,
  created_by BIGINT REFERENCES users(id),
  block      TEXT,                             -- current block: warmup/cardio/strength/cooldown
  notes      TEXT
);
-- at most one open session at a time
CREATE UNIQUE INDEX one_open_session ON sessions((true)) WHERE ended_at IS NULL;

-- per-participant HR zone for a session (the target the band checks against)
CREATE TABLE session_zones (
  id             BIGSERIAL PRIMARY KEY,
  session_id     BIGINT NOT NULL REFERENCES sessions(id),
  participant_id BIGINT NOT NULL REFERENCES participants(id),
  low_bpm        INTEGER NOT NULL,
  high_bpm       INTEGER NOT NULL,
  set_by         BIGINT REFERENCES users(id),
  set_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
  UNIQUE (session_id, participant_id)
);

-- the instructor's workout assignment for a participant, within a session.
-- history is kept (append-only); the latest row per participant is the current one.
CREATE TABLE assignments (
  id             BIGSERIAL PRIMARY KEY,
  session_id     BIGINT NOT NULL REFERENCES sessions(id),
  participant_id BIGINT NOT NULL REFERENCES participants(id),
  exercise       TEXT NOT NULL,                -- e.g. "goblet_squat" or "cardio"
  category       TEXT,                         -- CCCARE functional category, optional
  target_reps    INTEGER,                      -- optional
  target_note    TEXT,                         -- free text, e.g. "stay in zone 12 min"
  assigned_by    BIGINT NOT NULL REFERENCES users(id),
  assigned_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX assignments_latest
  ON assignments (session_id, participant_id, assigned_at DESC);

-- one row per frame section (activity, location)
CREATE TABLE records (
  id             BIGSERIAL PRIMARY KEY,
  device_id      BIGINT NOT NULL REFERENCES devices(id),
  participant_id BIGINT REFERENCES participants(id),  -- resolved at ingest
  session_id     BIGINT REFERENCES sessions(id),      -- open session at ingest, may be null
  boot_id        BIGINT NOT NULL,                      -- changes each time the device reboots
  seq            BIGINT NOT NULL,
  ts             TIMESTAMPTZ NOT NULL,                 -- window start (device time, synced)
  dur_ms         INTEGER NOT NULL,                     -- window length
  received_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
  type           TEXT NOT NULL,                        -- 'activity' or 'location'
  schema_version SMALLINT NOT NULL DEFAULT 1,          -- the frame's v
  data           JSONB NOT NULL,                       -- the section's contents
  UNIQUE (device_id, boot_id, seq, type)
);
CREATE INDEX records_participant_ts ON records (participant_id, ts DESC);
CREATE INDEX records_session_ts     ON records (session_id, ts);
-- perf additions (see ARCHITECTURE §5.1): resume + admin lookups
CREATE INDEX records_device_boot_seq ON records (device_id, boot_id, seq DESC);
CREATE INDEX auth_tokens_user ON auth_tokens(user_id);
CREATE INDEX device_links_history ON device_links(device_id, participant_id, linked_at);
```

### Design notes

- Dedupe key is `(device_id, boot_id, seq, type)`. A reboot resets `seq`, so `boot_id` prevents collisions. Inserts use `ON CONFLICT DO NOTHING`.
- A frame becomes one row per section. An `activity` section and a `location` section of the same frame share `seq`, and differ by `type`. A frame with no sections stores nothing but still counts as a sign of life (§5.1).
- `ts` vs `received_at`: buffered frames arrive late, so device time drives charts and server time helps debugging. The wire format uses epoch milliseconds, and the server converts.
- `participant_id` on each row is resolved from the active link at ingest. Unlinking later never changes history.
- JSONB `data` holds the section contents as sent. The server does not interpret metrics beyond rendering the dashboard card and computing the attention score. If a metric becomes something queried constantly, promote it to a column later.
- **Assignments are append-only history.** The latest row per `(session_id, participant_id)` is the current assignment. This keeps a record of what was asked, for the review and export.
- **`session_zones`** holds the target zone the band checks against; setting it sends a `set_zone` command (§4.6).
- Sessions are global: one open session at a time, and all ingested data attaches to it. **[default]**

---

## 4. API Endpoints

### 4.1 Staff — instructor (browser, cookie auth)

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/login` | Login page (Turnstile widget) |
| POST | `/login` | Verify Turnstile + credentials, set session cookie |
| POST | `/logout` | Clear cookie |
| GET | `/` | Live grid for the open session. Session bar source: `sessions.started_at/block` + live count (participants with recent frames). |
| GET | `/participants/{id}` | Participant detail page (Vue chart island: this-session + across-sessions tabs) |
| GET | `/sessions` | Session list |
| GET | `/sessions/{id}` | Past session view |
| POST | `/sessions` | Start a session |
| POST | `/sessions/{id}/end` | End a session |
| POST | `/sessions/{id}/block` | Set the current block (warmup/cardio/strength/cooldown) |
| POST | `/participants/{id}/assign` | **Assign or change a participant's workout** (exercise, target). Pushes `set_exercise` to the band. |
| POST | `/sessions/{id}/assignments/bulk` | **Group assign** (Product §4.3): same body as single assign plus `participant_ids[]` (1–30); one txn, N rows, per-device `set_exercise` dispatch (failures reported, never roll back stored rows). |
| POST | `/participants/{id}/zone` | **Set a participant's HR zone.** Pushes `set_zone` to the band. |
| GET | `/admin/participants`, POST | Create participants, set rest/max HR |
| GET | `/admin/devices`, POST | Register devices |
| GET | `/admin/staff`, POST | Create instructor and **volunteer** accounts |
| POST | `/admin/links` | Instructor-only device link override `{ participant_id, hw_id, device_token }` |
| POST | `/admin/links/unlink` | Instructor-only unlink `{ device_id }` |

Admin and assignment forms return HTML fragments so htmx swaps updated rows in place. Until these pages exist, participants and devices can be seeded with a SQL script.

### 4.2 Volunteer (browser, cookie auth, read-only)

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/volunteer` | Read-only, ranked "who needs help now" list for the open session |
| GET | `/volunteer/{id}` | Read-only tap-through: code + assigned exercise/target + flag reason + last-seen only |
| GET | `/volunteer/stream` | SSE feed of the ranked list (volunteer or instructor cookie) |

The volunteer role has **no write endpoints**. Any attempt to reach a staff POST route (`/sessions*`, `/participants/*/assign|zone`, `/sessions/*/assignments/bulk`, `/admin/*`) is rejected by role check. This is how "the instructor keeps the final say" is enforced in the API, not just the UI.

### 4.3 Live stream

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/stream` | SSE for the instructor dashboard (instructor cookie required) |

Events:

- `snapshot`: full grid HTML, sent first on every connect.
- `location`: one JSON event per participant with a known location (the dashboard may ignore it until a map island exists).
- `card`: one HTML fragment per participant whose activity **or attention score** changed, targeted by element ID (out-of-band swap).

The `/volunteer/stream` sends the same underlying state but rendered as a ranked, read-only list.

Keepalive comment every 15 to 30 seconds. **[default]**

### 4.4 JSON for Vue islands (instructor cookie auth only)

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/participants/{id}/records?from=&to=&type=&limit=` | Time series for charts (or location history with `type=location`) |
| GET | `/api/participants/{id}/latest` | Current state, including attention score, battery/RPE, and current assignment |
| GET | `/api/sessions/{id}/summary` | Per-participant totals for a session, **assigned vs. done** (incl. RPE count/max/last, battery-low flag) |
| GET | `/api/sessions/{id}/advisory` | **Advisory summary** (see §5.4) — plain-language highlights for the instructor |
| GET | `/api/sessions/{id}/export?format=json|csv` | **Read-only data export, instructor only** (integration seam, §5.5) |

Volunteer cookies are rejected on all §4.4 routes (403).

### 4.5 Participant (phone app, bearer token)

| Method | Path | Purpose |
| --- | --- | --- |
| POST | `/api/auth/register` | Create account (Turnstile token in body) |
| POST | `/api/auth/login` | Returns a session token (Turnstile token in body) |
| POST | `/api/auth/logout` | Revoke token |
| DELETE | `/api/account` | Delete account and unlink the device |
| GET | `/api/me` | Profile and current device link |
| GET | `/api/me/assignment` | **The participant's current assigned exercise and target** (shown in the app) |
| POST | `/api/links` | Link a device (see 6.3) |
| POST | `/api/links/unlink` | Unlink the current device |

### 4.6 Device upload and commands (device token)

| Method | Path | Purpose |
| --- | --- | --- |
| WS | `/ws/device` | Persistent connection, used by the band; also carries `command` pushes |
| POST | `/api/ingest` | Stateless upload, used by the app relay (and as a band fallback) |
| GET | `/api/time` | Server time, no auth |
| GET | `/health` | Health check |

Both upload endpoints call the same ingest core (§5.1). Message formats, authentication headers, status codes, and retry rules are defined in **Server Client Data Protocol**.

**WebSocket handling on the server:**

- Expect a `hello` within 10 seconds, then reply with the server time and the highest stored `seq` for that `boot_id`.
- Send a WebSocket ping every 15 seconds, and close after 60 seconds without traffic. **[default]**
- One active connection per device: a newer authenticated connection closes the older one with code 4409.
- **`command` push:** when the instructor sets a zone or assignment, or the attention scorer detects over-zone, the command dispatcher sends the matching `command` (Data Protocol §3.2) on the band's socket and records the `command_ack`. When the band is on the HTTP/BLE fallback path, the command is queued for delivery over BLE via the app, or applied on the band's next WebSocket connection.

---

## 5. Ingest and streaming behavior

### 5.1 Ingest

1. Authenticate the device token (from the header, or from `hello` on the WebSocket).
2. Validate the packet according to the validation rules in **Server Client Data Protocol** plus v3 delta (`battery` 0–100 frame-level, optional, omission = unknown; `activity.rpe` 1–10, optional). Reject the whole packet on any failure.
3. Resolve `participant_id` from the active `device_links` row and `session_id` from the open session (either may be null).
4. In one transaction, insert one row per section per frame with `ON CONFLICT DO NOTHING`. Frame-level `battery` is stored on the `activity` row's `data` (or the sole row if only `location` present); `rpe` stored as-sent in `data`.
5. Reply with an `ack` carrying the highest `seq` in the packet and the current server time. An ack means "stored", so the device may drop those frames from its buffer.
6. Update the in-memory live state for the participant (latest `activity`, last `battery` + last `rpe`, latest `location` fixes, the time of the last frame even if a frame had no sections), **recompute the attention score (battery excluded — badge/flag only, never ranked)**, and mark it dirty.

Data from a device with no active link is still stored (with null `participant_id`) but does not appear on the dashboard.

### 5.2 Streaming

- **Snapshot on every connect [default]:** no event IDs or replay. The payload is small (about 30 participants).
- **1 second batching:** persistence happens at ingest time. Only the broadcast is batched.
- **Coalescing:** if a participant's state changed several times within a tick, only the newest state is broadcast. Updates carry the latest state, not increments, so a duplicate or missed update is corrected by the next one.
- Empty ticks send nothing.
- **Tick behavior:** the interval uses `MissedTickBehavior::Skip` so a stall does not produce a burst of catch-up ticks.
- **Slow consumers:** if a subscriber lags and the broadcast channel drops messages, send a fresh snapshot.
- **Stale indicator:** a card is shown as stale if its participant has sent no frame for 15 seconds (three windows). **[default]**
- **Latency:** devices upload once per window (5 seconds by default), so the dashboard lags by up to one window plus the 1 second tick. The **over-zone cue** to the band is pushed as soon as the scorer sees an over-zone frame, so it does not wait on the display tick.

### 5.3 Client rendering rules

- Update only changed cards, not the whole grid, so hover, focus, scroll position, and Vue islands are not reset.
- Vue islands live outside any `hx-swap` target. If one must sit inside, use `hx-preserve` with a stable `id`.
- Serve over HTTP/2 (any TLS reverse proxy) so several SSE streams do not hit the browser's per-origin connection cap. (Two dashboard streams plus device sockets makes this matter.)

### 5.4 Advisory summary

> As **advisory** text that informs the instructor, never a decision the system makes.
> 

`GET /api/sessions/{id}/advisory` returns plain-language highlights computed from stored records and assignments, for example: who spent most of the session **below** their zone, who went **above** it and when, whose **quality trend** dropped within the session, and who did not meet their **assigned** reps. It is generated by simple rules over the data (no clinical inference). The instructor reads it, edits their own notes, and decides — the summary never changes a participant's plan on its own.

### 5.5 Data export (integration seam — Sub Problem 1)

`GET /api/sessions/{id}/export` returns a read-only, structured dump (JSON or CSV) of each participant's activity for the session: time in zone, reps, quality, RPE (count/max/last), and assigned vs. done. This lets CCCARE's own systems consume the data that today lives in paper logs, without this server storing clinical prescriptions or replacing their records. Export is read-only and instructor-only.

---

## 6. Authentication and security

### 6.1 Accounts

- Passwords hashed with argon2.
- Staff (instructor and volunteer) use cookie sessions (`auth_tokens.kind = 'web'`). Participants use bearer tokens (`kind = 'app'`). Tokens are random, stored only as hashes, and expire.
- Lifetime: 12 hours for web, 30 days for app. **[default]**
- **Role enforcement:** every write route checks the role. `instructor` may assign (single + bulk), set zones, start/end sessions, link/unlink any device (§6.3 override), and manage accounts. `volunteer` may only read the volunteer view, volunteer detail, and streams — all §4.4 JSON routes reject volunteers (403). `participant` may only touch their own account, link, and read their assignment. This is where "the instructor has the final say" is enforced server-side.
- Login routes are rate limited.
- Cloudflare Turnstile is required on `POST /login`, `POST /api/auth/register`, and `POST /api/auth/login` (token in body/form, verified server-side with the `siteverify` endpoint). Tokens are single use. Cloudflare's published test keys are used in development, and an environment flag can disable verification for offline demos.

### 6.2 Device tokens

- Each band is provisioned with a random token at flash time. The server stores only its hash in `devices.token_hash`.
- The token is accepted on the `Authorization` header for both upload endpoints, or in the WebSocket `hello` message. It is never accepted in a URL.

### 6.3 Linking a device

`POST /api/links` requires the participant's bearer token and a body of `{ "hw_id": "...", "device_token": "..." }`.

1. The server verifies the device token against `devices.token_hash`. This proves the caller holds the device, because the token is only available to the phone over the band's bonded BLE connection (see **Server Client Data Protocol**).
2. If the device already has an active link, or the participant already has one, the server returns 409 (enforced by the partial unique indexes).
3. Otherwise a `device_links` row is created.

Unlinking is allowed only for the participant who owns the active link. Deleting an account unlinks its device.

**Instructor override (passive participants, Product §4.10):** volunteers stay read-only; an instructor may link/unlink any device via `POST /admin/links { participant_id, hw_id, device_token }` and `POST /admin/links/unlink { device_id }` (same token verification + 409 rules). This covers participants who cannot manage the app — a volunteer helps physically, the instructor performs the link.

### 6.4 Privacy

- Participants are identified by a pseudonymous code. No real names are stored on the server. Assignments reference the pseudonymous participant, not a person.
- TLS is required for all traffic outside local development.
- Data retention and account deletion behavior are **TBD**.

---

## 7. Server-side limits

Wire-level validation (batch size, message size, timestamp and field checks) is defined in **Server Client Data Protocol**. The server also applies:

- **Rate limiting per device:** 20 packets per second on either endpoint. **[default]** The WebSocket closes with code 4429 and HTTP returns 429 with `Retry-After`.
- **Rate limiting on auth routes:** login and registration are limited per IP address and per username. **[default]**
- **Body size limit** enforced before parsing, so oversized requests are rejected cheaply.

---

## 8. Testing

- **Fake-device script:** authenticates as a device and streams synthetic frames (now including `hr`, `zone`, `quality`, `rpe`, and `battery`) for several simulated participants, over both the WebSocket and `POST /api/ingest`. It is the acceptance test for ingest, acks, the stream, and the dashboards together.
- Cases to cover: duplicate packets, out-of-order sequences, a device reboot (new `boot_id`, restarting at `seq` 0), an unlinked device, late buffered frames, a packet with one invalid frame (whole packet rejected, incl. bad `rpe`/`battery`), a WebSocket reconnect with resume, a second connection replacing the first, and a dashboard opened mid-session.
- **Command path:** assign an exercise / set a zone and confirm the `command` reaches the (simulated) band and a `command_ack` is recorded; confirm an over-zone frame triggers a `cue` push. Cover bulk assign (one txn, per-device report) and `cue` kinds `over_zone|assignment|ease_off`.
- **Role enforcement:** confirm a volunteer token is rejected on every write route and every §4.4 JSON route.
- **Advisory + export:** confirm the summary and export reflect assigned vs. done (incl. RPE) for a scripted session.
- **Fallback path:** send the same frames through both endpoints and confirm identical stored results.

---

## 9. Deployment

- Single server process and a single PostgreSQL 18 instance.
- HTTP/2 and TLS via a reverse proxy (for example Caddy). The proxy must allow WebSocket upgrades. All dashboard JS/CSS is vendored (`static/vendor`) so the demo works offline; only Turnstile needs internet (use the offline flag otherwise).
- HTTP/2 and TLS via a reverse proxy (for example Caddy). The proxy must allow WebSocket upgrades.
- Turnstile needs internet access from the browser and the server. **The venue network must be tested before the demo;** use the offline flag and a local deployment if the room's network is unreliable. **TBD** where the server runs (laptop on site or cloud host).

---

## 10. Suggested build order

1. Schema and seed script (participants, devices).
2. Ingest core, `POST /api/ingest`, and the fake-device script.
3. `/ws/device`, reusing the ingest core.
4. In-memory state, attention scorer, 1 second broadcaster, `/stream`, and the dashboard grid (`/`).
5. **Assignments + zones:** the assign/zone routes and the `command` dispatcher (`set_exercise`, `set_zone`, `cue`).
6. **Volunteer view** (`/volunteer`) and its stream.
7. JSON endpoints, participant detail page, participant `assignment` endpoint for the app.
8. Advisory summary and data export.
9. Staff/volunteer/participant auth and device linking.
10. Turnstile and admin pages.

---

## 11. Open questions

- **Activity payload:** the final metrics (ENMO, rep quality, smoothness) are tracked in **Server Client Data Protocol**.
- **Dose plans:** the per-session `assignment` is a lightweight version of this. Confirm it should stay session-scoped (not a full stored prescription), with CCCARE's systems consuming the export for anything clinical.
- **Attention score:** the exact inputs and weighting for the score that ranks the volunteer view and sorts the grid.
- **Zone source:** whether the band or the server decides `zone` (both supported — see Data Protocol §9); affects over-zone cue latency.
- **Account deletion:** delete the participant's records or anonymize them? Retention period?
- **Staff override:** do instructors or volunteers need to link/unlink devices for participants who cannot manage the app? (Volunteers are read-only today; an instructor-only override could be added.)
- **Deployment:** where the server runs at the demo, and whether the venue network allows Cloudflare.
- **Multiple concurrent sessions:** the single open session assumption is kept for v1; per-participant assignments cover most of the need for variety within one session. Revisit if CCCARE runs parallel groups.
- **Server commands:** whether more `command` types are needed beyond `set_zone`, `set_exercise`, and `cue`.