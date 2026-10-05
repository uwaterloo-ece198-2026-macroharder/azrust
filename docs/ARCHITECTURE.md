# Architecture — Azrust Server

Derived from `Server Backend Design.md` v0.3, `Server Client Data Protocol.md` v0.2, `Server API Specification.md` v1.0.
Stack: Rust + axum + tokio, PostgreSQL 18, Askama + htmx (SSE ext) + Tailwind CSS + Vue islands. Single process + single PG 18.

## 1. System Context

```mermaid
flowchart LR
    band["band (ESP32)"]
    phone["phone app"]
    server["server (Rust + axum)"]
    pg["PostgreSQL"]
    dash["instructor dashboard<br/>(Askama + htmx SSE + Tailwind + Vue islands)"]
    vol["volunteer view (read-only, ranked)"]

    band -- "WS /ws/device (primary)" --> server
    band -- "BLE (frames/ack/command/time/info)" --> phone
    phone -- "POST /api/ingest, /api/links, /api/me/*" --> server
    server --> pg
    server -- "SSE /stream" --> dash
    server -- "SSE /volunteer/stream" --> vol
    server -- "WS command push" --> band
```

Deployment: Caddy (HTTP/2, TLS, WS upgrade) → server → PG. No Redis, no multi-instance. One open session at a time.

## 2. Runtime Components (all in-process)

| Component | Lives in | Responsibility |
|---|---|---|
| Router | `main.rs`, `routes/` | axum routing, middleware (body limit 64KB, trace, rate limit), static `/static` via `ServeDir` |
| `AppState` | `state.rs` | `PgPool`, `LiveState`, `ConnRegistry`, `broadcast::Sender`, `CommandQueue`, Turnstile secret, config |
| Ingest core | `ingest.rs` | shared by WS + HTTP: device-auth → validate → resolve participant/session → txn insert `ON CONFLICT DO NOTHING` → ack → live update + rescore + dirty-mark |
| `LiveState` | `live.rs` | `RwLock<HashMap<ParticipantId, LiveEntry{activity, location, last_frame_at, attention}>>` |
| Scorer | `scorer.rs` | pure fn per update: over-zone, idle, quality-drop, weak/stale → `f32`. Over-zone path triggers `cue` immediately (no tick wait) |
| Broadcaster | `broadcaster.rs` | 1s `interval` with `MissedTickBehavior::Skip`; drain dirty, coalesce to newest, `broadcast::channel` one msg/change; empty tick silent |
| `ConnRegistry` | `commands.rs` | `HashMap<DeviceId, WsSink>`; one-conn-per-device (new closes old 4409); `cmd_id` counter; WS push or BLE-queue fallback |
| SSE handlers | `routes/stream.rs`, `routes/volunteer.rs` | snapshot on connect, then forward broadcast; lagged receiver → fresh snapshot; keepalive comment 15–30s |
| Auth | `auth/` | argon2 passwords, opaque tokens (hash-only store, `web` 12h cookie / `app` 30d bearer), role guard middleware, Turnstile `siteverify` via `reqwest` |
| Advisory/Export | `advisory.rs`, `export.rs` | rules over `records`+`assignments`; JSON/CSV dump |

## 3. Crate / Module Map

```
src/
  main.rs            # tokio::main, tracing, PgPool, AppState, router, serve
  config.rs          # env: DATABASE_URL, COOKIE_SECRET, TURNSTILE_*, OFFLINE_DEMO flag
  db.rs              # pool builder
  error.rs           # AppError → (status, error body) mapping (§0 codes)
  protocol/          # wire types: messages.rs (hello/welcome/frames/ack/command/ack/error),
                     # frames.rs (v2 + v3 delta battery/rpe structs), validation.rs (Protocol §7 + zone/rpe/battery checks, whole-packet 422)
  ingest.rs          # ingest core (see §4)
  state.rs           # AppState definition
  live.rs            # LiveState + dirty set
  scorer.rs          # attention score
  commands.rs        # dispatcher + registry + BLE queue
  broadcaster.rs     # tick task
  advisory.rs        # summary rules
  export.rs          # json/csv
  auth/              # passwords.rs, tokens.rs, guard.rs (role check), turnstile.rs
  routes/            # mod.rs, health.rs, time.rs, ingest_http.rs, device_ws.rs,
                     # staff.rs, volunteer.rs, stream.rs, api.rs, auth.rs, admin.rs
  templates/         # Askama: _tw.html (shared Tailwind-browser + @apply head),
                      # grid.html, card.html (OOB-swap id), volunteer.html, login.html (+Turnstile widget)
static/              # served at /static/* via ServeDir; no build step
  vendor/            # pinned via scripts/vendor.sh: htmx, htmx-ext-sse, vue, tailwind-browser
  chart.js           # Vue history island for the detail page
migrations/
  01_schema.sql      # 9 tables + partial unique indexes (see §5)
```

Dependency direction: `routes → ingest → (db, live, scorer, commands)`; `broadcaster/stream` read `live` only; `auth` used by all routes; `protocol` has no deps on db/state. `scorer` is pure (no IO) for testability.

New deps beyond current `Cargo.toml`: `sqlx, serde/serde_json, chrono, uuid, argon2, rand, tower-http, tracing, tokio-stream, futures, axum-extra, cookie, csv`.

## 4. Key Data Flows

### 4.1 Ingest (HTTP + WS share core)
1. Auth device token (header or `hello.token`) → `devices` lookup (hash compare).
2. Validate packet (Protocol §7 + v3 delta: `battery` 0–100, `activity.rpe` 1–10, `activity.zone` ∈ below|in|above); any failure → whole-packet reject (HTTP 422 / WS `error`), no partial write.
3. Resolve `participant_id` (active `device_links`, nullable) + `session_id` (open session, nullable).
4. Single txn: one row per section (`activity`/`location` split, shared `seq`, differ by `type`); `ON CONFLICT (device_id,boot_id,seq,type) DO NOTHING`. Frame-level `battery` and `activity.rpe` stored as-sent inside `data` JSONB (no extra columns in v1; see §5.2).
5. Ack with max `seq` + `server_time`; device drops `seq ≤ acked_seq`.
6. Update `LiveState` (even section-less frames count for liveness; cache last `battery` + last `rpe` per participant), rescore (low battery ≤20 feeds stale/flag input, not attention rank), mark dirty. Unlinked data stored but never broadcast.

WS extras: `hello` ≤10s else 4401 → `welcome{server_time, acked_seq}` (resume: device drops `≤acked_seq`); ping 15s / close 60s idle; `command_ack` recorded; second conn closes first (4409).

### 4.2 Stream (SSE)
Connect → `snapshot` (full grid HTML) → per-tick `card` (OOB HTML per changed participant) + `location` JSON. Tick 1s, coalesced, `Skip` on stall. Slow consumer → fresh snapshot. Client patches cards only (preserves focus/scroll/Vue islands). Stale style after 15s silence. Volunteer stream: same state, ranked read-only render.

### 4.3 Assign / Zone → Command
`POST /participants/{id}/assign|zone` (single, instructor only) and `POST /sessions/{id}/assignments/bulk` (group, one txn, N rows same timestamp) → write `assignments` (append-only) / upsert `session_zones` → `commands.send(device, cmd)` per device → live WS push now, else BLE-queue for app relay / next WS connect → `command_ack` recorded (bulk: per-device failures reported, never roll back stored rows). Over-zone `cue` fires on ingest path directly.

### 4.4 Auth / Linking / Turnstile
Register + both logins verify Turnstile `siteverify` first (single-use; test keys dev; offline flag for demos), then passwords/tokens. Staff `POST /login` sets `HttpOnly Secure SameSite=Lax` cookie; app login returns opaque bearer. `POST /api/links{hw_id,device_token}` proves BLE-bonded possession → `409` if device or participant already linked. Role guard on every write route (volunteer → 403).

## 5. Database Design (PostgreSQL 18 — system of record)

Target: PostgreSQL 18 only (`postgres:18` image locally / prod; `sqlx` with `postgres` feature). Schema uses stable SQL only — no version-gated syntax — so PG 18 runs it as-is. Single PG instance, no second store. All writes go through `PgPool` (`sqlx`, `runtime-tokio`, `postgres` + `chrono` + `json` features). Pool: `max_connections = 10–20` (single process, ~30 devices + dashboards; ingest is short txns, SSE holds no conn). Migrations via `sqlx::migrate!` at startup (`migrations/01_schema.sql`, `02_seed.sql` dev-only). Epoch-ms on wire ↔ `TIMESTAMPTZ` at the ingest boundary only.

### 5.1 Schema (authoritative DDL)

```sql
CREATE TABLE users (
  id BIGSERIAL PRIMARY KEY,
  username TEXT UNIQUE NOT NULL,
  password_hash TEXT NOT NULL, -- argon2
  role TEXT NOT NULL CHECK (role IN ('instructor','volunteer','participant')),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE auth_tokens (
  id BIGSERIAL PRIMARY KEY,
  user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  token_hash TEXT UNIQUE NOT NULL, -- sha256 of opaque token, never plaintext
  kind TEXT NOT NULL CHECK (kind IN ('web','app')),
  expires_at TIMESTAMPTZ NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX auth_tokens_user ON auth_tokens(user_id);
CREATE TABLE participants (
  id BIGSERIAL PRIMARY KEY,
  user_id BIGINT UNIQUE REFERENCES users(id) ON DELETE SET NULL,
  code TEXT UNIQUE NOT NULL,       -- "P-0142", pseudonymous, shown in UI
  rest_hr INTEGER, max_hr INTEGER, -- optional, for zone calc
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  archived_at TIMESTAMPTZ
);
CREATE TABLE devices (
  id BIGSERIAL PRIMARY KEY,
  hw_id TEXT UNIQUE NOT NULL,
  token_hash TEXT NOT NULL,        -- sha256 of provisioned token
  created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE device_links (
  id BIGSERIAL PRIMARY KEY,
  device_id BIGINT NOT NULL REFERENCES devices(id),
  participant_id BIGINT NOT NULL REFERENCES participants(id),
  linked_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  unlinked_at TIMESTAMPTZ
);
-- one active link per device / per participant (history preserved)
CREATE UNIQUE INDEX one_active_link_per_device
  ON device_links(device_id) WHERE unlinked_at IS NULL;
CREATE UNIQUE INDEX one_active_link_per_participant
  ON device_links(participant_id) WHERE unlinked_at IS NULL;
CREATE INDEX device_links_history ON device_links(device_id, participant_id, linked_at);
CREATE TABLE sessions (
  id BIGSERIAL PRIMARY KEY,
  started_at TIMESTAMPTZ NOT NULL,
  ended_at TIMESTAMPTZ,
  created_by BIGINT REFERENCES users(id),
  block TEXT, -- warmup/cardio/strength/cooldown
  notes TEXT
);
CREATE UNIQUE INDEX one_open_session ON sessions((true)) WHERE ended_at IS NULL;
CREATE TABLE session_zones (
  id BIGSERIAL PRIMARY KEY,
  session_id BIGINT NOT NULL REFERENCES sessions(id),
  participant_id BIGINT NOT NULL REFERENCES participants(id),
  low_bpm INTEGER NOT NULL, high_bpm INTEGER NOT NULL,
  set_by BIGINT REFERENCES users(id),
  set_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  UNIQUE (session_id, participant_id)
);
CREATE TABLE assignments ( -- append-only; latest per (session,participant) = current
  id BIGSERIAL PRIMARY KEY,
  session_id BIGINT NOT NULL REFERENCES sessions(id),
  participant_id BIGINT NOT NULL REFERENCES participants(id),
  exercise TEXT NOT NULL, category TEXT,
  target_reps INTEGER, target_note TEXT,
  assigned_by BIGINT NOT NULL REFERENCES users(id),
  assigned_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX assignments_latest
  ON assignments (session_id, participant_id, assigned_at DESC);
CREATE TABLE records ( -- one row per frame section
  id BIGSERIAL PRIMARY KEY,
  device_id BIGINT NOT NULL REFERENCES devices(id),
  participant_id BIGINT REFERENCES participants(id), -- resolved at ingest, frozen
  session_id BIGINT REFERENCES sessions(id),         -- open session at ingest, nullable
  boot_id BIGINT NOT NULL,
  seq BIGINT NOT NULL,
  ts TIMESTAMPTZ NOT NULL,        -- window start (device time)
  dur_ms INTEGER NOT NULL,
  received_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  type TEXT NOT NULL,             -- 'activity' | 'location'
  schema_version SMALLINT NOT NULL DEFAULT 1,
  data JSONB NOT NULL,            -- section contents as sent
  UNIQUE (device_id, boot_id, seq, type)
);
CREATE INDEX records_participant_ts ON records (participant_id, ts DESC);
CREATE INDEX records_session_ts ON records (session_id, ts);
CREATE INDEX records_device_boot_seq ON records (device_id, boot_id, seq DESC);
```

### 5.2 Design Rules

- Dedupe key `(device_id, boot_id, seq, type)`; `boot_id` disambiguates `seq` reset on reboot. Ingest uses `INSERT ... ON CONFLICT DO NOTHING` so duplicates + dual-path (WS + BLE relay) deliveries are harmless.
- Frame → N rows: `activity` and `location` sections of one frame share `seq`, differ by `type`. Frame-level `battery` is stored on the `activity` row's `data` (or the sole row if only `location` present). Section-less frame stores nothing but still updates `LiveState.last_frame_at` + battery cache.
- `participant_id` / `session_id` frozen at ingest; unlink or session-end never rewrites history. Unlinked rows (`participant_id NULL`) stored, never broadcast.
- `data JSONB` is opaque: server renders card + scorer from it but never filters on inner fields in v1 — including `rpe` and `battery` (aggregated in Rust after fetching `data`, not via SQL `->>` filters). If a metric becomes hot (e.g. `hr`), promote to a generated column later — no migration now (see Backend §1 goal).
- RPE semantics: `activity.rpe` 1–10, at most one meaningful value per button press; repeated identical `rpe` across consecutive windows is treated as one log (dedupe by `(participant_id, rpe, ts)` window in summary code, not in SQL).
- Time: wire ms → `to_timestamp(ms/1000.0)` on write; `extract(epoch from ts)*1000` on read. Charts use `ts`; `received_at` is debug/lag only.
- Pseudonymity: no real names; UI shows `code` only. Account delete unlinks (`unlinked_at=now()`) + deletes `users`/`auth_tokens`; `records` kept (TBD retention — currently kept, see §5.5).

### 5.3 Access Patterns (query per endpoint)

| Endpoint | Queries (all indexed) |
|---|---|
| `POST /api/ingest`, `WS /ws/device` ingest | `SELECT id FROM devices WHERE token_hash=$1` → `SELECT participant_id FROM device_links WHERE device_id=$1 AND unlinked_at IS NULL` → `SELECT id FROM sessions WHERE ended_at IS NULL` → `SELECT max(seq) FROM records WHERE device_id=$1 AND boot_id=$2` (welcome/resume only) → one txn `INSERT ... ON CONFLICT DO NOTHING` (≤200 rows: 100 frames × 2 sections) |
| `GET /stream`, `/volunteer/stream` snapshot | `SELECT p.id, p.code, sz.low_bpm, sz.high_bpm, latest assignment per participant (DISTINCT ON)` + read `LiveState` (no `records` scan — snapshot is live + assignment/zone metadata only) |
| `GET /api/participants/{id}/records` | `SELECT ts,dur_ms,type,data FROM records WHERE participant_id=$1 AND ts BETWEEN $2 AND $3 [AND type=$4] ORDER BY ts ASC LIMIT $5` (uses `records_participant_ts`) |
| `GET /api/.../latest` | `LiveState` read (activity, battery, last RPE) + `SELECT ... ORDER BY assigned_at DESC LIMIT 1` + `session_zones` lookup |
| `.../summary`, `.../advisory`, `.../export` | `SELECT type,data,ts FROM records WHERE session_id=$1` (uses `records_session_ts`, streamed/cursor for CSV) + `assignments` history scan; RPE count/max/last + battery-low flag computed in Rust from `data` |
| `POST /sessions/{id}/assignments/bulk` | one txn, N `INSERT INTO assignments` same timestamp; then per-device `SELECT device_id FROM device_links` for dispatch (failures reported, no rollback) |
| `GET /volunteer/{id}` | `LiveState` read + latest assignment + zone (no `records` scan) |
| Auth/linking | PK/unique lookups only; `INSERT device_links` relies on partial uniques for 409 (catch `unique_violation`) |

### 5.4 Transactions & Concurrency

- Ingest: single txn per packet (`BEGIN; INSERT...; COMMIT`); validation + auth before `BEGIN` so 422s hold no conn. `ON CONFLICT DO NOTHING` → no serialization failures on dup delivery.
- Assign/zone: short txn (insert/upsert + read device id for dispatch); command send happens after commit. Bulk assign: single txn for all N rows (≤30), then dispatch loop outside txn.
- Session start/end: single-row txn; `one_open_session` violation → map to `409`.
- Tx isolation: default `READ COMMITTED` is sufficient (no counters; latest-row-wins reads). No advisory locks (single process).
- Pool checkout discipline: handlers hold a conn only for the query/txn, never across SSE lifetime or WS lifetime (WS holds `PgPool` clone, checks out per packet).

### 5.5 Retention, Seed, Evolvability

- Retention TBD (Backend §6.4 open question): current stance — keep `records` on account delete (anonymized via `participant_id` + archived `participants` row). No retention endpoint in v1; add one only when CCCARE confirms policy.
- Seeds (`02_seed_dev.sql` + `03_seed_dev_daily.sql`, never in prod): day-in-the-life fixture — 30 participants `P-0001..P-0030` (six linked to demo app logins, vitals, one archived), 30 devices + known tokens (hashes), instructor + volunteer with working dev passwords, six demo participant logins, 6 active + 2 historical device links, one open session + three ended sessions, zones, group + override assignments (append-only history), ~200 activity/location frames driving summary/advisory/export.
- Evolvability: new metrics = new JSONB keys, `schema_version` bump only on breaking meaning change; unknown keys ignored. Promote-to-column migration template kept ready (`ALTER TABLE records ADD COLUMN hr INT GENERATED ...`) but not applied in v1.

## 6. Frontend Architecture

- Rendering: Askama server HTML; htmx + SSE extension swaps `card` fragments by element id; Tailwind utilities for all styling (`app.css` built offline, no runtime CDN CSS).
- Islands: petite-vue + Chart.js mounted outside any `hx-swap` target (or `hx-preserve` + stable id), fed by `/api/participants/{id}/records|latest` JSON.
- Login pages embed Turnstile widget; token submitted with form/JSON.
- Static served by axum `ServeDir` at `/static/*`, including vendored `/static/vendor/{htmx.min.js,htmx-ext-sse.js,petite-vue.iife.js,chart.umd.min.js,tailwind-browser.js}` (pinned via `scripts/vendor.sh`). Browser JS loads from pinned jsDelivr URLs when online, vendored files when `OFFLINE_DEMO=1` (`src/assets.rs`; versions kept in sync with `vendor.sh`). Caddy handles HTTP/2 + TLS (avoids SSE per-origin cap issues).

## 7. Cross-Cutting

- Limits: 64KB msg / 100 frames / 20 fixes (wire) + 20 pkt/s/device + per-IP/user auth limits; `429 + Retry-After`, WS 4429.
- Errors: typed `AppError` → correct status + `{type:error,code,message}`; WS errors as `error` messages; no retries on 400/401/413/422.
- Observability: tracing spans on ingest/broadcast/command; log unknown `v` + `ignored` acks.
- Testing: fake-device script over WS + HTTP (dup, reorder, reboot, unlinked, late, bad-packet incl. bad rpe/battery, resume, replace-conn, mid-session connect, assign/zone→ack, bulk assign + per-device report, over-zone cue, volunteer 403 + volunteer detail read-only, advisory/export assigned-vs-done + RPE, fallback parity).
