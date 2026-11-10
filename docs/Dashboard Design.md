# Dashboard Design

Status: draft v1.1 — companion to `Server API Specification.md` (endpoints), `ARCHITECTURE.md` (runtime), `Server Backend Design.md` v0.3 §4–5, `Product Design.md` v1.0 §4–5.
Stack: Askama (server HTML) + htmx + SSE extension + Tailwind CSS + petite-vue + Chart.js islands (charts only). No SPA, no map in v1.

## 1. Goals / Non-goals

Goals: live grid for ~30 participants within the Product ~10s SLO (budget: 5s window + 1s tick ≈ 6s); per-card patch (no full rerender); instructor assign/zone in ≤2 clicks with command feedback; volunteer ranked read-only view; detail charts without breaking SSE; works over HTTP/2 + Caddy TLS, fully offline except Turnstile.
Non-goals: map UI (location streamed but only listed), multi-session view, clinical UI, offline PWA, custom CSS system (Tailwind utilities only).

## 2. Template Tree (Askama)

```
templates/
  _tw.html           # shared head: compiled-CSS link (/static/app.css, build.rs); <body hx-ext="sse"> on grid
  login.html         # extends base; Turnstile widget div + username/password; POST /login
  grid.html          # GET / — session bar + sort toggle + bulk bar + <div id="grid" sse-connect="/stream" sse-swap="...">
  card.html          # fragment per participant, element id="card-{id}", OOB swap; also used for snapshot loop
  detail.html        # GET /participants/{id} — profile + zone/assign forms + <div id="chart" data-pid> petite-vue + Chart.js island (outside hx-swap)
  sessions.html      # GET /sessions list + start form
  session.html       # GET /sessions/{id} — summary table (incl. RPE) + advisory box + export links
  volunteer.html     # GET /volunteer — ranked <ol id="vol-list" sse-connect="/volunteer/stream">
  volunteer_detail.html # GET /volunteer/{id} — read-only code + assignment + flag reason only
  admin_*.html       # participants/devices/staff tables + create forms (fragment responses)
```

Base head (compiled CSS link plus pinned JS; shared partial `templates/_tw.html`):
```html
<link rel="stylesheet" href="/static/app.css?v=<content-hash>" />
<script src="/static/vendor/htmx.min.js"></script>
<script src="/static/vendor/htmx-ext-sse.js"></script>
<script src="/static/vendor/chart.umd.min.js" defer></script>
<script src="/static/vendor/petite-vue.iife.js" defer></script>
```
CSS pipeline: `assets/app.css` (Tailwind v4 `@theme` + `@layer` source) is compiled by `build.rs` into gitignored `static/app.css` via the standalone Tailwind CLI (one-time setup: `scripts/fetch-tailwind.sh`, or a global `tailwindcss` / `$TAILWIND_BIN`); the `?v=` hash is the bundle fingerprint, so deploys never serve stale CSS. Rebuild triggers on stylesheet, template, Rust-source, or client-JS changes. `scripts/vendor.sh` pins the JS versions into `static/vendor/`; server serves `/static/*` via `ServeDir`.

## 3. Pages

### 3.1 `GET /login` (public)
Centered Tailwind card (`max-w-sm mx-auto mt-24 p-6 rounded-xl shadow bg-white`): username + password inputs, `<div class="cf-turnstile" data-sitekey="...">`, submit `hx-post="/login" hx-target="body"` (non-JS fallback: plain form POST → 303). When the Turnstile verifier is disabled (tests, `OFFLINE_DEMO=1`) the widget and Cloudflare SDK are omitted entirely. Error → re-rendered `login.html` with `error` banner (401 bad creds, 400 bad Turnstile). Success → 303 to `/` (instructor) or `/volunteer`.

### 3.2 `GET /` — instructor live grid (role=instructor)
Session bar (`#session-header`, Product §5.1): start time, elapsed time (server-rendered at snapshot, ticked client-side), current block badge, live count (`N live`). Block buttons (`warmup/cardio/strength/cooldown` → `hx-post="/sessions/{id}/block" hx-swap="outerHTML" hx-target="#session-header"`), end-session button (confirm), link to `/sessions`, `/admin/*`, `/volunteer` (preview).
Controls row: sort toggle (`Stable | By need`, client-side `<select id="sort">` persisted in `localStorage`; `By need` reorders cards by `data-attention` desc without server round-trip; default `Stable` so nothing jumps while reading) + bulk-select (`checkbox` per card, `Select visible` helper) + bulk assign form (`exercise/category/reps/note` → `hx-post="/sessions/{id}/assignments/bulk"` with checked ids, `hx-target="#grid"` refresh + result toast `assigned N · delivered D · queued Q · stored S`).
Grid: `<div id="grid" class="grid gap-3 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4" sse-connect="/stream" sse-swap="snapshot,card,location">`.
- `snapshot` event: `innerHTML` of `#grid` replaced by full `card.html` loop.
- `card` event: payload has `id="card-{pid}"` + `hx-swap-oob="true"` → patches single card, preserves hover/focus/scroll + Vue islands elsewhere.
- `location` event: JSON ignored by grid (no map); detail page island optionally consumes.
Empty (no open session): empty-state panel + `Start session` form (`POST /sessions`). Stale: no frame 15s → card gets `opacity-60 ring-amber-400` + "stale · Ns ago" line (server renders class; client does no timers).

### 3.3 Card fragment (`card.html`, per participant)
Fixed structure (so OOB swap is stable):
```html
<div id="card-7" hx-swap-oob="true" data-attention="0.73" class="p-4 rounded-xl shadow bg-white ring-1 ...">
  <div class="flex justify-between"><span class="font-mono text-lg">P-0142</span><span class="attention-badge">▲ 0.73 needs help</span></div>
  <div class="text-3xl font-bold">118 <span class="text-sm">bpm</span></div>
  <div class="zone zone-in">● in zone</div>  <!-- icon + text, never color alone -->
  <div class="text-sm">reps 3 · 😴 resting</div> <!-- only the fields that are present -->
  <div class="metrics"> <!-- two meters: volume and quality, number always in text -->
    <div class="metric"><span class="metric-label">activity</span><span class="meter"><span class="meter-fill" style="width: 42%"></span></span><span class="metric-value">0.42</span></div>
    <div class="metric metric-good" title="consistency 0.97 · rom 1.00 · smoothness 1.00"><span class="metric-label">quality</span><span class="meter"><span class="meter-fill" style="width: 99%"></span></span><span class="metric-value">✓ good 0.99</span></div>
  </div> <!-- good/check per Product §6.3; the title carries the three subscores -->
  <div class="text-sm">RPE 5 · 🔋 82%</div> <!-- RPE omitted if none; battery badge amber "low battery" when ≤20 -->
  <div class="text-xs text-gray-500"> goblet_squat 15 reps · 96–120 bpm</div>
  <div class="flex gap-2 mt-2">
    <a class="btn btn-ghost" href="/participants/7">Detail</a> <!-- full-page nav: keeps the app header bar -->
    <button hx-post="/participants/7/zone" ...>Zone</button>   <!-- opens inline form -->
    <button hx-post="/participants/7/assign" ...>Assign</button>
  </div>
  <form class="zone-form hidden" hx-post="/participants/7/zone" hx-target="#card-7" hx-swap="outerHTML">low/high inputs</form>
  <form class="assign-form hidden" hx-post="/participants/7/assign" hx-target="#card-7" hx-swap="outerHTML">exercise/category/reps/note</form>
  <div class="cmd-status text-xs"></div> <!-- "command sent · acked applied" or error -->
</div>
```
Zone + quality (Tailwind, icon + text always): zone `below → sky ● below`, `in → emerald ● in zone`, `above → rose ▲ above zone`, `no HR → gray ○ signal weak`, `HR without zone → gray ○ no zone` (zone only ships after `set_zone`, so a missing zone must never read as weak signal); quality `good → emerald ✓ good`, `check → amber ! check form`, plus a 6px meter whose fill is the aggregate — **one definition**, `crate::quality::Quality::average` (geometric), shared with the attention scorer, the chart API and the review table, so a card can never label a window "good" while its own badge says "needs help"; activity is the same meter in brand blue, amber below the 0.05 idle threshold that the scorer uses; stale adds amber ring + "stale · Ns ago". Battery `≤20 → amber "low battery"` badge (flag reason, not attention rank). Type scale arm's-length: code `text-lg`, HR `text-3xl`, min touch target 44px. Attention badge sorted desc on server for volunteer; instructor grid default stable order, `By need` toggle reorders client-side by `data-attention`.

### 3.4 `GET /participants/{id}` — detail (instructor)
Profile line (code, rest/max HR), current zone + assignment, zone/assign forms (same POSTs, `hx-target` = inline panel). Chart island: `<div id="chart-{id}" data-pid="7" v-scope="HistoryChart({ pid: 7, cutoff: 0.6 })">` mounted by petite-vue (`/static/chart.js` + vendored `chart.umd.min.js`), fetches `GET /api/participants/{id}/records?type=activity&limit=500` + `/latest` for header. Tabs: `This session | Across sessions` (Product §5.2 — across-sessions passes `from=0`, same endpoint, no session filter). Quality cutoff comes from the server (`scorer::QUALITY_CHECK_BELOW`, single source of truth with cards/advisory). Header shows assigned exercise/target + zone range (assigned-vs-done context). HR line is zone-segmented, quality is a 0–1 line with good/check colors, RPE presses are triangle markers with tooltips. Island stays live via native `EventSource("/stream")`: `card` events for its pid trigger a debounced (5s) re-fetch, so the chart and header track the session without a reload. Island sits outside any `hx-swap` target. Location history link (`type=location`) listed as table (no map).

**Session metrics panel** (`templates/metrics.html`, `GET /participants/{id}/metrics`): a server-rendered key/value grid, loaded with `hx-trigger="load"` and then refreshed by `every 10s` — the fragment carries its own polling attributes so the swap keeps working. Rows are assembled in Rust (`pages::metrics`), not in the template, and always come from the same aggregates as everywhere else: reps done vs target, time in/below/above zone, session quality and its three parts, RPE `max · last · n`, help-request counts, frame count, then the live values (reps and quality for the last window, activity, battery, time since the last frame) and the attention score with its plain-word reasons. Unknown numbers render as `—`, never as `0`; that distinction is the whole point of the panel. Polling rather than SSE because the page already has one SSE consumer (the chart island) and a second wouldn't buy anything: these are aggregates, and ten seconds is well inside the instructor's reaction time.

**Acknowledging a help request.** The band sends `call`/`urgent` on one frame and the server latches it so it cannot vanish before a human reads it (protocol §2.2). The latch is released only by an instructor: `POST /participants/{id}/ack` clears it, re-scores the participant (a call was worth 0.7, an urgent 0.9) and returns the card — or the metrics panel when the request came from there (`hx-target="#metrics"`). The button renders only while a request is latched, inside the banner, so it inherits the alarm styling and cannot be mistaken for a card action. Volunteers get no button: resolving someone is the instructor's judgement. The stored `records` row is untouched — the acknowledgement changes the live view, not the record of what the band sent.

### 3.5 `GET /sessions`, `GET /sessions/{id}`
List: table (id, started, ended, block, counts) + start form (disabled while a session is open) + per-row Cancel on the open session (scoped hard delete: open + zero records/assignments/zones, else 409). Past view: per-participant summary table (from `/api/sessions/{id}/summary` — columns time-in-zone, reps, quality, RPE count/max/last, assigned-vs-done), advisory box (from `/advisory`, prose list + instructor notes textarea — notes are local-only in v1), export buttons (`/export?format=json|csv` as plain links with `download`).

### 3.6 `GET /volunteer` + `GET /volunteer/{id}` (role=volunteer, instructor preview allowed)
Ranked `<ol id="vol-list" sse-connect="/volunteer/stream">`: each `<li id="vol-{id}">` is a link to `/volunteer/{id}`, shows rank #, code, one-line reason (e.g. "above zone 3 min · quality dropping · low battery"), attention bar (inline `width:N%` + `role="progressbar"` with `aria-valuenow`). Detail page: code + assigned exercise/target + flag reason + last-seen only — no buttons, no forms. Any direct POST attempt → server 403 (UI hiding is not the guard).

### 3.7 Admin (`/admin/participants|devices|staff`, instructor only)
Plain tables + create forms; POST returns `<tr>` fragment appended via `hx-swap="beforeend"`. Device token shown once in a dismissible banner. No SSE on these pages.
Task operations (no generic CRUD): participants offer inline rest/max edit (blank = no change) per row, archive into a separate Archived table with Restore, and per-row link/unlink band forms; devices offer unlink, retire (lost/broken bands stop authenticating everywhere, history kept; active link auto-closed) with a Retired table + Restore, and token rotation (shown once like registration; live sockets on the old token drain naturally). Cross-table moves (restore/retire) remove the source row and OOB-append the destination row plus a toast. Ended sessions and sessions with data can only be ended, never edited or erased — except Cancel, which hard-deletes open sessions with zero records/assignments/zones (confirm dialog, 409 otherwise).

## 4. htmx / SSE Contract

- Extension: `hx-ext="sse"`; `sse-connect` on container; server sends `event: snapshot|card|location` + `data: <html|json>`.
- `snapshot`: full grid innerHTML (first message every connect, plus whenever the participant set changes so newcomers/removals converge without refresh). `card`: single OOB fragment (`hx-swap-oob="true"`) — also re-emitted when a card flips fresh→stale with no new frames, so disconnects render stale within a tick. `location`: JSON, ignored unless detail island subscribes.
- Keepalive comment 15–30s (htmx ignores). Lagged broadcast → server sends fresh `snapshot` (client needs no logic).
- Forms: `hx-post` + `hx-target` = card/panel + `hx-swap="outerHTML"`; server returns the updated fragment on 200. Failures NEVER use 4xx (htmx drops those bodies silently via `responseError`): they return `200 + HX-Reswap: none` — target untouched — with the message via an `HX-Trigger` toast event plus an OOB `#toast` patch. Success returns the fragment plus a toast trigger (the toast outlives the next SSE re-render). Single implementation in `src/routes/htmx.rs`; every fragment endpoint (assign, zone, block, admin writes) follows it. Detect htmx via the `HX-Request` header.
- Edit-safe swaps: `htmx:sseBeforeMessage` + `preventDefault()` drops `card` swaps for cards with an open zone/assign form, focused field, or dirty inputs — a stale card beats a wiped form. Dropped `snapshot`s are deferred (newest wins) and applied on the next `htmx:afterSettle` once nothing is edited, so convergence updates are never lost; the `#live-count` header is recomputed from the rendered cards on every settle. Bulk checkbox selections are tracked by pid and re-applied after any grid swap.
- petite-vue + Chart.js islands: never inside `hx-swap` target; if unavoidable, `hx-preserve` + stable `id`. All JS vendored under `/static/vendor` (pinned versions via `scripts/vendor.sh`).

## 5. Styling (Tailwind CSS only)

- Styling: compiled Tailwind bundle (`assets/app.css` → `static/app.css` via `build.rs`, no runtime browser build, no CDN CSS); app classes composed with `@apply` in the stylesheet source. No custom stylesheet except chart canvas tweaks.
- Tokens: default palette; zone `below=sky-600`, `in=emerald-600`, `above=rose-600`, `weak=gray-400`, stale ring `amber-400`; cards `rounded-xl shadow bg-white p-4`; header `sticky top-0 backdrop-blur bg-white/80`.
- Dark mode: not in v1 (light only). Responsive: 1→2→3→4 col grid breakpoints above. Focus-visible rings on all buttons for keyboard volunteers.

## 6. States & Copy

Empty: no session ("No active session — start one to see live data"); no assignment ("—"); weak signal ("○ signal weak" gray, only when no HR reading — never a fake number) / missing zone ("○ no zone" gray when HR streams without an assigned zone); low battery ("low battery" amber badge); RPE absent (line omitted, never 0); unlinked devices never appear. Errors: 403 volunteer-on-write ("Instructors only"); command NACK (`command_ack error/ignored`) shows inline `cmd-status` amber text, card data unchanged. Bulk result toast lists per-device queued vs failed. All copy plain-language; advisory text prefixed "Advisory — instructor decides".
