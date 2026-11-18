# Server Client Data Protocol

Created by: Heyan Zhu
Created time: September 29, 2026 3:02 PM
Category: Specification
Last edited by: Heyan Zhu
Last updated time: September 30, 2026 12:14 PM

# Server Client Data Protocol

*Category: Specification*

## Data Protocol: Band, App, and Server (ECE 198, Sub Problem 2)

**Status: draft v0.2**
Related: [Server Backend Design](https://app.notion.com/p/Server-Backend-Design-3ea64a496c49804480ebe555b7399707?pvs=21) (server behavior, storage, dashboards).

This document defines what is sent, in which format, over which transport, and how delivery is confirmed. It covers:

- The frame format (one 5 second window of data).
- The two upload transports to the server: WebSocket and HTTP.
- Delivery rules (buffering, acks, fallback through the phone).
- The BLE link between the band and the app.
- **Server-to-device commands** (over-zone cue, assigned exercise).
- Validation limits.

Items marked **[default]** are proposed values that are not yet confirmed. Items marked **TBD** are open (see the last section).

> **What changed in v0.2:** the device is confirmed as an **ESP32** (Wi-Fi + BLE). The `activity` payload now carries **heart rate, zone state, and quality** fields. The previously reserved **`command`** message is now defined for server-to-device pushes (set zone, set assigned exercise, and cues). Everything else is unchanged.
> 

---

## 1. Conventions

- **Encoding:** UTF-8 JSON for all messages sent to or from the server.
- **Time:** integers, milliseconds since the Unix epoch, UTC (for example `1790000000000`). The server converts to timestamps for storage.
- **Field names** are lowercase with no spaces. **Unknown fields must be ignored by the receiver**, so fields can be added without breaking older clients. Unknown message `type` values must be ignored by devices.
- A device must not produce frames until its clock is synced (see section 6.4 and the `server_time` field in acks).
- The device is an **ESP32**, which sets the practical BLE MTU (~247 bytes, section 5.2) and means Wi-Fi is the primary transport.

---

## 2. Frame format

A frame holds everything a device collected during one window (default 5 seconds).

```json
{
  "seq": 41,
  "ts": 1790000000000,
  "dur": 5000,
  "v": 2,
  "activity": {
    "hr": 118,
    "zone": "in",
    "reps": 3,
    "intensity": 0.42,
    "quality": { "consistency": 0.88, "rom": 0.72, "smoothness": 0.80 }
  }
}
```

### 2.1 Fields

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `seq` | integer | yes | Starts at 0 after each boot and increases by 1 per frame |
| `ts` | integer (ms) | yes | Start of the window |
| `dur` | integer (ms) | yes | Window length. Default 5000 |
| `v` | integer | yes | Frame format version. Currently **2** |
| `activity` | object | no | Activity summary for the window (2.2) |
| `location` | object | no | Location fixes for the window (2.3) |

The device does not send participant or session identifiers. The server resolves them from the device link and the open session.

### 2.2 `activity` (v2)

| Field | Type | Meaning |
| --- | --- | --- |
| `hr` | integer | **Heart rate in bpm (primary signal).** Omit if the sensor has no valid reading this window |
| `zone` | string | `below`, `in`, or `above` the participant's target HR zone. Set by the band when it knows its zone (see the `set_zone` command, 3.2); otherwise omitted and the server derives it |
| `reps` | integer | Repetitions completed in the window for the currently assigned exercise. Omitted when no exercise is assigned or the band is not worn |
| `intensity` | number | Motion intensity for the window, 0.0–1.0 (ENMO, calibrated — see `MacroBand/docs/ACTIVITY_SCORING.md`) |
| `quality` | object | Movement quality for the assigned exercise (see below). Present mainly during strength blocks |
| `timed_s` | number | Seconds of the window spent holding still (plank, wall sit, stretch) or moving (carry), 0 to `dur`/1000. Sent only for hold/timed exercises (additive; MacroBand ACTIVITY_SCORING §5.5) |
| `alg` | string | Definition tag for `intensity`/`quality`, e.g. `q1` (additive; see **Data Protocol v3 Delta**) |

`quality` object (all values 0.0–1.0, higher is better; definitions in `MacroBand/docs/ACTIVITY_SCORING.md` §6):

| Field | Type | Meaning |
| --- | --- | --- |
| `consistency` | number | How similar each rep is to the last (tempo and amplitude) |
| `rom` | number | Range of motion this window, relative to the participant's own baseline |
| `smoothness` | number | Controlled vs. jerky movement |

New metrics are added as **new fields**, with `v` incremented only if the meaning of an existing field changes. A receiver that does not understand a field ignores it.

**Signal quality:** if the heart-rate sensor has poor contact, omit `hr` rather than sending a wrong value. The server then shows a "signal weak" state instead of a misleading number.

### 2.3 `location`

`fixes` is an array (at most 20 per frame **[default]**). Each fix:

| Field | Type | Meaning |
| --- | --- | --- |
| `dt` | integer (ms) | Offset from the frame's `ts` |
| `lat`, `lon` | number | Decimal degrees, at least 5 decimals |
| `acc` | number | Estimated accuracy in metres (optional) |
| `src` | string | `gps` or `dr` (dead reckoning, which drifts) |

### 2.4 Rules

- **Send a frame for every window, even when idle.** If nothing was measured, send `activity` with zeros / omitted `hr`. Without this, the dashboard cannot tell "not moving" from "offline".
- Omit `location` when there is no fix. Omit `activity` only if there is nothing to report at all.
- Align windows to the synced clock: `ts` should be a multiple of `dur`. This is a *should*, not a hard rule, and the server does not reject unaligned frames.
- Frames within a packet must be in increasing `seq` order. Gaps are allowed (they mean the device dropped frames because its buffer overflowed).

### 2.5 `boot_id`

Each device chooses a random 63-bit integer at every boot. It must differ between boots with overwhelming probability. Together with `seq` it identifies a frame: `(device, boot_id, seq)` is unique, which is how the server removes duplicates.

---

## 3. Messages

### 3.1 Device to server

**`hello`** (WebSocket only):

```json
{ "type": "hello", "boot_id": 7731902845112, "token": "<device token, optional>" }
```

The `token` field is only used if the WebSocket client cannot set an `Authorization` header (section 4.1).

**`frames`** (both transports):

```json
{
  "type": "frames",
  "boot_id": 7731902845112,
  "frames": [ { "seq": 41, "ts": 1790000000000, "dur": 5000, "v": 2, "activity": { "hr": 118, "zone": "in", "reps": 3, "intensity": 0.42 } } ]
}
```

**`command_ack`** (WebSocket only, reply to a server `command`, see 3.2):

```json
{ "type": "command_ack", "cmd_id": 55, "status": "applied" }
```

`status` is `applied` (the device acted on it), `ignored` (unknown command, safely dropped), or `error`.

### 3.2 Server to device

**`welcome`** (WebSocket only, reply to `hello`):

```json
{ "type": "welcome", "server_time": 1790000001120, "acked_seq": 40 }
```

`acked_seq` is the highest `seq` the server has already stored for this device and `boot_id`, or `null` if none. After a reconnect the device drops frames up to that seq and resends the rest.

**`ack`** (reply to every `frames` message, on both transports):

```json
{ "type": "ack", "boot_id": 7731902845112, "acked_seq": 41, "server_time": 1790000005130 }
```

**`command`** (WebSocket push, or delivered over BLE via the app — see section 5). New in v0.2. The server sends a command to change what the device measures or to cue the wearer. Each has a `cmd_id` the device echoes in `command_ack`.

```json
{ "type": "command", "cmd_id": 54, "cmd": "set_block",    "block": "strength" }
{ "type": "command", "cmd_id": 55, "cmd": "set_zone",     "low_bpm": 96,  "high_bpm": 120 }
{ "type": "command", "cmd_id": 56, "cmd": "set_exercise", "exercise": "goblet_squat", "category": "squat_lunge", "target_reps": 15 }
{ "type": "command", "cmd_id": 57, "cmd": "cue",          "kind": "over_zone" }
```

Defined commands:

| `cmd` | Fields | Device behavior |
| --- | --- | --- |
| `set_block` | `block` = `warmup` \| `cardio` \| `strength` \| `cooldown` | Store the session phase; show it on the band status screen. Pushed to every linked band when the instructor changes block, and queued for a freshly linked band |
| `set_zone` | `low_bpm`, `high_bpm` | Store the target HR zone; use it to set the `zone` field and to fire a local over-zone cue |
| `set_exercise` | `exercise`, `category`, optional `tracking`, optional `target_reps` | Select the rep-count / quality algorithm for that movement. `category` is one of the clinic functional categories (`squat_lunge`, `push`, `pull`, `hinge`, `core`, `carry`, `mobility`, `stretch`, or `cardio` for machine work). `tracking` (`reps`, `hold`, `timed`, `none`) overrides the category default; omitted means the default. Blank values are omitted, never sent as `""`. Additive: older bands ignore `tracking`; give a short "new assignment" cue (LED / OLED line) |
| `cue` | `kind` = `over_zone` | `assignment` | `ease_off` | Fire the corresponding LED / haptic buzz without changing measurement |

A device that receives an **unknown `cmd`** must ignore it and reply `command_ack` with `status: "ignored"`. This keeps older firmware safe as new commands are added.

**`error`**:

```json
{ "type": "error", "code": "invalid_frame", "message": "frames[2].seq is not increasing" }
```

### 3.3 Error codes

| Code | HTTP status | Meaning |
| --- | --- | --- |
| `bad_request` | 400 | Not valid JSON or missing fields |
| `unauthorized` | 401 | Missing or wrong device token |
| `too_large` | 413 | Message exceeds the size limit |
| `invalid_frame` | 422 | A frame failed validation (the whole packet is rejected) |
| `rate_limited` | 429 | Too many requests (with a `Retry-After` header on HTTP) |
| `internal` | 5xx | Server problem, retry later |
|  |  |  |

---

## 4. Upload transports

The server offers two endpoints. Both carry the same `frames` and `ack` messages and behave identically for storage. Devices can use either, and the server treats a frame the same way regardless of how it arrived.

| Endpoint | Used by | Notes |
| --- | --- | --- |
| `WS /ws/device` | Band (primary) | Persistent connection. Carries server-to-device `command` pushes |
| `POST /api/ingest` | App relay, band fallback | Stateless request and response |
| `GET /api/time` | Band, app | Server time for the first clock sync, no auth |

### 4.1 Authentication

- **HTTP:** `Authorization: Bearer <device token>` on every request.
- **WebSocket:** the same header on the upgrade request. If the client library cannot set headers, send the token in the `hello` message. **Never put the token in the URL**, because URLs get logged.
- The token is provisioned onto the band at flash time. The app obtains it over the bonded BLE link (section 5) and relays with it, so the server cannot tell a relayed upload from a direct one.

### 4.2 WebSocket flow (`/ws/device`)

1. Connect (TLS). The server expects a `hello` within 10 seconds **[default]** or closes with code 4401.
2. Device sends `hello`. Server replies `welcome`, including `server_time` for clock sync and `acked_seq`.
3. Device sends `frames` every window, or several frames at once when catching up. Server replies `ack` for each.
4. **The server may push a `command` at any time; the device replies `command_ack`.**
5. Keepalive: the server sends a WebSocket ping every 15 seconds **[default]**, and the device replies with a pong. The server closes the connection after 60 seconds without any traffic.
6. On disconnect, the device reconnects with exponential backoff (1 s up to 30 s **[default]**), sending `hello` again.
7. A device has one active connection. If a second one authenticates, the server closes the first with code 4409.

Close codes: **4401** unauthorized or hello timeout, **4409** replaced by a newer connection, **4429** rate limited.

### 4.3 HTTP flow (`POST /api/ingest`)

- Request body: a `frames` message. Response body: an `ack` (or an `error`), with the status from section 3.3.
- `server_time` in every response keeps the clock synced without a separate request. `GET /api/time` is only for the very first sync.
- Use HTTP keep-alive so one TLS connection carries many requests.
- **Retry rules:** retry on 429 (after `Retry-After`) and on 5xx or network errors, with exponential backoff. Do not retry on 400, 401, 413, or 422, because the same packet will never succeed. Discard the packet, log the error, and continue with later frames, so one bad frame cannot block the buffer forever.
- **Commands on the HTTP path:** a stateless request cannot receive a push. When the band is uploading over HTTP (or being relayed by the app), commands are delivered over **BLE via the app** (section 5), or picked up when the band next has a WebSocket connection.

---

## 5. BLE link (band and app)

The app reads frames from the band and relays them to the server, provides the band with a clock, and **relays commands from the server to the band**.

### 5.1 GATT service

UUIDs are **TBD**.

| Characteristic | Access | Content |
| --- | --- | --- |
| `frames` | Notify (band to app) | A `frames` message (framed as in 5.2) |
| `ack` | Write (app to band) | The `ack` received from the server (framed as in 5.2) |
| `command` | Write (app to band) | A `command` received from the server (framed as in 5.2). *New in v0.2* |
| `time` | Write (app to band) | 8-byte unsigned big-endian integer, epoch milliseconds |
| `info` | Read | `{"hw_id": "...", "token": "..."}` |

### 5.2 Message framing over BLE

BLE payloads are small, so a message is split into chunks:

- Prefix the UTF-8 JSON with a 2-byte big-endian length.
- Send it in slices no larger than the negotiated MTU minus 3 bytes.
- The receiver concatenates slices until it has the announced length.

Request the largest MTU the band supports (about 247 bytes on ESP32). A frame is roughly 200 to 400 bytes, so most fit in one or two slices.

### 5.3 Security

- The `info` characteristic (which contains the device token) is readable only over an encrypted, bonded connection (LE Secure Connections). It must never be exposed on an unencrypted link.
- The app stores the token in the platform secure storage.
- The same token is what the participant presents to the server to link the device.

---

## 6. Delivery rules

### 6.1 Buffering and acks

- The band keeps every frame in a ring buffer until an ack covers its `seq`.
- Capacity: at least one hour of frames (720 at 5 s windows) **[default]**. On overflow the oldest frames are dropped, which produces a `seq` gap.
- An ack for `acked_seq = N` means every frame in the acknowledged packet is stored or was already stored. The device then drops all buffered frames with `seq <= N` for that `boot_id`.
- Packets are stored atomically on the server: they are all stored or none are.
- Duplicates are harmless. The server ignores frames it already has.

### 6.2 Path selection and fallback

1. The band uploads to the server, over the WebSocket or HTTP. An attempt has failed if no ack arrives within 5 seconds **[default]**.
2. On failure, if the phone is connected over BLE, the band sends the same unacked frames over the BLE `frames` characteristic.
3. The app relays them with `POST /api/ingest` and writes the resulting `ack` back over BLE, so the band can free its buffer.
4. The band keeps trying the server path in the background. If both paths deliver a frame, the server removes the duplicate.

The app forwards frames unchanged and does not need to interpret them. The same is true in reverse for **commands**: the app writes them to the band's `command` characteristic without interpreting them.

### 6.3 Empty windows

Frames are sent every window even when idle (2.4). A device that is connected but reports nothing looks different from an offline device, since the server tracks the time the last frame arrived.

### 6.4 Clock sync

The band's clock is set by any of:

- the app writing the BLE `time` characteristic,
- `server_time` in a `welcome` or `ack`,
- `GET /api/time` on the first connection.

Until the clock is synced, the band does not generate frames. After that, it keeps the clock disciplined using `server_time` in acks and corrects gradually, so window boundaries do not jump.

---

## 7. Validation rules

The server checks each packet, and rejects the whole packet (422) if any check fails. All limits are **[default]**.

- Valid JSON, and `type` is `frames`, with an integer `boot_id`.
- At most 100 frames per packet, and at most 64 KB per message.
- Each frame has integer `seq`, `ts`, `dur`, and `v`, and `seq` strictly increases within the packet.
- `dur` between 1000 and 60000.
- `ts` no more than 60 seconds in the future. Older values are accepted, because buffered frames arrive late.
- At most 20 `fixes` per frame, with `lat` in [-90, 90] and `lon` in [-180, 180].
- `activity` and `location`, if present, must be objects. `activity.hr`, if present, is a positive integer; `activity.quality`, if present, is an object of numbers in [0, 1].
- An unknown `v` is stored and forwarded but flagged in the logs.

Rate limiting is applied per device by the server (see Server Backend Design).

---

## 8. Examples

### 8.1 WebSocket session with a command

```
device -> {"type":"hello","boot_id":7731902845112}
server -> {"type":"welcome","server_time":1790000001120,"acked_seq":null}
server -> {"type":"command","cmd_id":1,"cmd":"set_zone","low_bpm":96,"high_bpm":120}
device -> {"type":"command_ack","cmd_id":1,"status":"applied"}
device -> {"type":"frames","boot_id":7731902845112,"frames":[{"seq":0,"ts":1790000000000,"dur":5000,"v":2,"activity":{"hr":88,"zone":"below","reps":0,"intensity":0.02]}
server -> {"type":"ack","boot_id":7731902845112,"acked_seq":0,"server_time":1790000005130}
server -> {"type":"command","cmd_id":2,"cmd":"cue","kind":"over_zone"}
device -> {"type":"command_ack","cmd_id":2,"status":"applied"}
```

### 8.2 HTTP relay by the app

```
POST /api/ingest
Authorization: Bearer <device token>
Content-Type: application/json

{"type":"frames","boot_id":7731902845112,"frames":[
  {"seq":1,"ts":1790000005000,"dur":5000,"v":2,"activity":{"hr":112,"zone":"in","reps":2,"intensity":0.31}},
  {"seq":2,"ts":1790000010000,"dur":5000,"v":2,"activity":{"hr":121,"zone":"above","reps":3,"intensity":0.44]}

200 OK
{"type":"ack","boot_id":7731902845112,"acked_seq":2,"server_time":1790000012080}
```

---

## 9. Open questions

- **Activity payload:** the final definitions and units for `intensity` (ENMO) and the `quality` fields (consistency, rom, smoothness).
- **Local vs. server zone detection:** whether the band computes `zone` itself (needs `set_zone` first) or the server derives it from `hr`. Both are supported; confirm which drives the over-zone cue for lowest latency.
- **Encoding:** JSON is used everywhere for now. If frame size is a problem over BLE, the band-to-app leg could use CBOR, with the app converting to JSON.
- **GATT UUIDs** for the BLE service, including the new `command` characteristic.
- **Command set:** whether more commands are needed beyond `set_zone`, `set_exercise`, and `cue` (for example a session-end signal).
- **Window length:** whether 5 seconds is right once the dashboard latency and battery use have been measured on the ESP32.