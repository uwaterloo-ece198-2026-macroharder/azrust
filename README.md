# Azrust

**Server for the CCCARE Activity Band — ECE 198, Sub Problem 2 (Exercise Tracking & Measurement).**

CCCARE runs group exercise sessions for older adults. Each participant wears a band on the upper arm that streams heart rate and movement; this server ingests that data, keeps a live picture of every participant, and gives the instructor a dashboard to see at a glance who is inside their prescribed zone, who is idle, and—during strength blocks—how well they are moving. Volunteers get a stripped-down, ranked view of who needs help next.

Everything the system does is **advisory**: it surfaces and recommends, the instructor decides.

This repository is the Rust server, derived from the design documents in [`docs/`](docs/).

---

## What it does

- **Ingest** — devices upload frames over WebSocket (`/ws/device`, primary) or HTTP (`POST /api/ingest`). Both share one ingest core: authenticate → validate → resolve participant/session → transactional insert → ack. Bad packets are rejected whole (HTTP 422 / WS `error`), never partially written.
- **Live view** — an in-memory `LiveState` tracks each participant's activity, location, and attention score. A 1 Hz broadcaster coalesces changes onto SSE streams.
- **Dashboard** — Askama + htmx (SSE extension) + Tailwind + petite-vue/Chart.js islands. Grid, participant detail, sessions, review, export, advisory summary.
- **Volunteer view** — read-only ranked list with its own SSE stream.
- **Assignments & commands** — the instructor assigns workouts/zones from the dashboard; the server pushes commands to the band over WS, falling back to a BLE-queue the phone app relays.
- **Participant app API** — opaque-bearer endpoints for register/login, `/api/me`, linking a device, and session summary.

---

## Architecture at a glance

Single process, single PostgreSQL 18 instance. No Redis, no multi-instance; one open session at a time. In production: Caddy (TLS, HTTP/2, WS upgrade) → this server → Postgres.

```mermaid
flowchart TD
    band["band (ESP32)"]
    phone["phone app"]
    server["server (Rust + axum)"]
    pg["PostgreSQL 18"]
    dash["instructor dashboard"]
    vol["volunteer view"]

    band -- "WS /ws/device" --> server
    band -- "BLE frames/ack/command" --> phone
    phone -- "POST /api/ingest, /api/links, /api/me" --> server
    server --> pg
    server -- "SSE /stream" --> dash
    server -- "SSE /volunteer/stream" --> vol
    server -- "WS command push" --> band
```

See [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) for the full component map, data flows, and the authoritative database schema.

---

## Tech stack

| Layer | Choice |
|---|---|
| Runtime | Rust (edition 2024), `tokio`, `axum` 0.8 |
| Data | PostgreSQL 18 via `sqlx` (migrations run at startup) |
| Templates | `askama` + htmx 2 (SSE extension) |
| Styling | Tailwind CSS v4, compiled at build time by `build.rs` |
| Client islands | petite-vue + Chart.js (vendored or CDN) |
| Auth | argon2 passwords, sha256-hashed opaque tokens, Cloudflare Turnstile |

---

## Prerequisites

- **Rust** with edition-2024 support (stable ≥ 1.85).
- **PostgreSQL 18** running and reachable (`postgres:18` is a fine local choice).
- The **standalone Tailwind CLI v4**. `build.rs` needs it to compile CSS; install it once with:

  ```sh
  scripts/fetch-tailwind.sh        # downloads tools/tailwindcss
  # or put `tailwindcss` on PATH, or set TAILWIND_BIN to an explicit path
  ```

- Python 3 + `websockets` (only for the fake-device simulator).

---

## Quick start

```sh
# 1. Install the Tailwind CLI (one-time)
scripts/fetch-tailwind.sh

# 2. Configure the environment
cp .env.example .env          # then edit DATABASE_URL (see Configuration)

# 3. Create a database and run the server (migrations apply automatically)
createdb azrust_dev
cargo run
```

To get a populated dashboard immediately, apply the dev seeds too (see [Migrations](#migrations)):

```sh
# from the project root, after the schema has been created
DATABASE_URL=postgres://USER@127.0.0.1:5432/azrust_dev cargo run
# then, in another shell, load 02_seed_dev.sql + 03_seed_dev_daily.sql via psql
```

The server listens on `0.0.0.0:$PORT` (default `3000`). Health check: `curl localhost:3000/health`.

Dev logins created by the seeds (dev only — never use in production):

| Username | Password | Lands on |
|---|---|---|
| `instructor` | `dev-instructor-pw` | `/` |
| `volunteer` | `dev-volunteer-pw` | `/volunteer` |
| `demo-01` … `demo-06` | `dev-participant-pw` | participant app API |

Seeded devices are `DEV-000<n>` with plaintext token `dev-token-<n>`.

---

## Configuration

All knobs are read and validated once at startup; an invalid value is fatal with a one-line reason (secrets are never logged). Put them in `.env` (loaded via `dotenvy`) or export them.

| Variable | Required | Default | Notes |
|---|---|---|---|
| `DATABASE_URL` | **yes** | — | `postgres://…`; other schemes are rejected |
| `PORT` | no | `3000` | must be 1–65535 |
| `TURNSTILE_ENABLED` | no | derived | `1`/`0`/`true`/`false`. Enabling requires a secret + hostnames |
| `TURNSTILE_SECRET` | if enabled | — | Cloudflare Turnstile secret; setting it auto-enables verification |
| `TURNSTILE_HOSTNAMES` | if enabled | — | Comma-separated allowlist for the `siteverify` hostname check |
| `ASSET_CDN` | no | `1` | `0` serves vendored `/static/vendor/*`; `1` uses pinned CDN URLs |
| `SECURE_COOKIES` | no | auto | `1`/`0`/`true`/`false`; unset = infer from `X-Forwarded-Proto` |
| `RUST_LOG` | no | `ece198_macroharder_azrust=info,tower_http=info` | tracing filter |
| `OFFLINE_DEMO` | no | — | **Deprecated.** `OFFLINE_DEMO=1` still means "verification off, local assets"; prefer `TURNSTILE_ENABLED=0` and `ASSET_CDN=0` |

---

## Common tasks

```sh
scripts/fetch-tailwind.sh     # install the pinned Tailwind CLI -> tools/tailwindcss
scripts/vendor.sh             # refresh pinned browser JS -> static/vendor/
cargo run                     # compile CSS + start the server
cargo build --release         # release binary: target/release/ece198-macroharder-azrust
```

### Testing

Unit tests need no database:

```sh
cargo test --lib
```

The integration suite in `tests/` is DB-backed and uses `TEST_DATABASE_URL` (default `postgres://anson@127.0.0.1:5432/azrust_test`). Create that database first; tests migrate it themselves:

```sh
createdb azrust_test
TEST_DATABASE_URL=postgres://USER@127.0.0.1:5432/azrust_test cargo test
```

### Simulating devices

`scripts/fake_device.py` drives real protocol flows against a running server:

```sh
# acceptance: WS hello/ack, duplicate resend, reboot, HTTP relay parity, 422 on bad frame
python3 scripts/fake_device.py --server http://127.0.0.1:3000 --devices 3 --frames 6

# continuous live simulation with random-walking data (Ctrl-C to stop)
python3 scripts/fake_device.py --live --devices 6 --interval 2 --seed 42
python3 scripts/fake_device.py --live --devices 1 --transport http --interval 5
```

It expects the dev seed (devices `DEV-000<n>` / `dev-token-<n>`).

### Migrations

Migrations live in `migrations/` and are applied with `sqlx::migrate!` at server startup. `sqlx` checksums applied files, so never edit one that has already run.

| File | Purpose |
|---|---|
| `01_schema.sql` | Core schema (users, tokens, participants, devices, links, sessions, records, …) |
| `02_seed_dev.sql` | Dev-only fixtures: staff/participants/devices + one open session |
| `03_seed_dev_daily.sql` | Dev-only "day in the life" data for a lively dashboard |
| `04_retire_devices.sql` | Device retirement support |

The `*_seed_dev*.sql` files are **dev only** — never apply them to production.

---

## Project layout

```
src/
  main.rs           # tokio::main: dotenv, tracing, config, pool, migrate, serve
  config.rs         # env parsing + fail-fast validation
  db.rs             # pool builder + startup migrations
  error.rs          # AppError -> (status, JSON error envelope)
  protocol/         # wire types + validation (whole-packet reject)
  ingest.rs         # shared ingest core (WS + HTTP)
  live.rs           # LiveState + dirty set
  scorer.rs         # attention score (pure)
  broadcaster.rs    # 1 Hz coalescing tick task
  commands.rs       # command dispatcher + device registry + BLE queue
  auth/             # passwords, opaque tokens, role guards, Turnstile
  routes/           # all HTTP/WS/SSE handlers
  summary.rs        # advisory/summary rules
  dashboard.rs      # page shell + rendering helpers
templates/          # Askama templates
assets/app.css      # Tailwind v4 source (@theme + component layers)
static/             # served at /static/* (app.css is generated, gitignored)
migrations/         # SQL migrations
scripts/            # tailwind install, JS vendoring, fake device
docs/               # design + specification documents
tests/              # DB-backed integration tests
build.rs            # compiles assets/app.css -> static/app.css
```

---

## API surface

Full contract in [`docs/Server API Specification.md`](docs/Server API Specification.md). Error responses use a JSON envelope `{ "type": "error", "code", "message" }`.

**Health & time**

| Method | Path | Auth |
|---|---|---|
| `GET` | `/health` | none |
| `GET` | `/api/time` | none |

**Device upload**

| Method | Path | Auth |
|---|---|---|
| `GET` | `/ws/device` | device token (`hello.token` or `Authorization: Bearer`) |
| `POST` | `/api/ingest` | device token |
| `GET` | `/api/device/commands` | device token (HTTP relay queue) |
| `POST` | `/api/device/ack` | device token |

**Dashboard & sessions** (staff cookie; writes are instructor-only)

| Method | Path |
|---|---|
| `GET` | `/` (live grid), `/stream` (SSE) |
| `GET` | `/participants/{id}`, `/participants/{id}/location` |
| `GET`/`POST` | `/sessions`, `/sessions/{id}`, `/sessions/{id}/end`, `/cancel`, `/block` |
| `POST` | `/participants/{id}/assign`, `/participants/{id}/zone`, `/sessions/{id}/assignments/bulk` |
| `GET`/`POST` | `/admin/participants`, `/admin/devices`, `/admin/staff` (+ per-id archive/link/retire/rotate actions) |
| `GET`/`POST` | `/login`, `/logout` |

**Volunteer view**

| Method | Path |
|---|---|
| `GET` | `/volunteer`, `/volunteer/{id}`, `/volunteer/stream` |

**Participant app** (bearer; `kind='app'`)

| Method | Path |
|---|---|
| `POST` | `/api/auth/register`, `/api/auth/login`, `/api/auth/logout` |
| `GET` | `/api/me`, `/api/me/assignment` |
| `POST` | `/api/links`, `/api/links/unlink` |
| `DELETE` | `/api/account` |

**Reads** (instructor)

| Method | Path |
|---|---|
| `GET` | `/api/participants/{id}/records`, `/api/participants/{id}/latest` |
| `GET` | `/api/sessions/{id}/summary`, `/advisory`, `/export` |

---

## Documentation

| Document | Contents |
|---|---|
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) | System context, component map, data flows, authoritative DB schema |
| [`docs/Product Design.md`](docs/Product%20Design.md) | The problem, goals, and product shape |
| [`docs/Server API Specification.md`](docs/Server%20API%20Specification.md) | Every HTTP/WS/SSE endpoint (the buildable contract) |
| [`docs/Server Backend Design.md`](docs/Server%20Backend%20Design.md) | Storage & dashboard behavior |
| [`docs/Server Client Data Protocol.md`](docs/Server%20Client%20Data%20Protocol.md) | Wire frames, BLE GATT, buffering |
| [`docs/Data Protocol v3 Delta.md`](docs/Data%20Protocol%20v3%20Delta.md) | RPE / battery additions |
| [`docs/Dashboard Design.md`](docs/Dashboard%20Design.md) | Instructor & volunteer UI design |

---

## Release

Pushing to `main` triggers [`.github/workflows/release.yml`](.github/workflows/release.yml), which installs the Tailwind CLI, runs `cargo test --lib`, builds release, and uploads a Linux x64 bundle (binary + `static/`) as the `azrust-linux-x64` artifact. Templates and migrations are compiled into the binary; keep the `dist/` layout intact when deploying — the server serves `./static` from its working directory.

---

## License

Azrust is released under the **GNU General Public License v3.0** (GPL-3.0).
The full text is in [`LICENSE`](LICENSE).

In short: you may use, study, modify, and redistribute this server, including
commercially, provided derivative works keep the same license and ship their
source. It comes with no warranty — the server is advisory by design and the
system is not a medical device.

---

Last update: Dec. 2, 2026
