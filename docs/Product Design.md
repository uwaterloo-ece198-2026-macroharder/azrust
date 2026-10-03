# Product Design

Created by: Heyan Zhu
Created time: September 29, 2026 3:33 PM
Category: Specification
Last edited by: Heyan Zhu
Last updated time: September 30, 2026 12:20 PM

# Product Design — CCCARE Activity Band

**ECE 198 Project · Sub Problem 2: Exercise Tracking & Measurement**

*Status: draft v1.0 · Category: Specification*

---

## 1. Overview

### 1.1 Problem

CCCARE runs group exercise sessions for older adults, including people recovering from cancer treatment and stroke survivors. A single instructor supervises 10–12 participants in a regular session and up to 30 in a graduate session. Each participant follows an individually prescribed **dose** of exercise (a target intensity and a set of movements), but with that little supervision the instructor cannot see, in the moment:

- who is **below** their dose and coasting,
- who is **above** it and at risk of overexertion, or
- **how well** each person is actually moving.

Sub Problem 2 asks for a system that **tracks and measures the quality of patient activity during exercise** so the instructor can keep everyone safe and evaluate real progress.

### 1.2 Product summary

Each participant wears a small **band on the upper arm (bicep)**. The band reads **heart rate** and **movement**, and every few seconds sends a compact activity summary to a server. The instructor watches a **live dashboard** where every participant is a card showing, at a glance, whether they are inside their prescribed heart-rate zone, whether they are actively moving, and — during strength blocks — how consistent their movement quality is. The instructor can **assign an individual workout to each participant from the dashboard**; that assignment appears on the participant's **phone app**, and the band gives a simple cue. **Student volunteers** carry a stripped-down view that ranks who most needs help right now, so they can go straight to that person. After the session, the instructor can review each participant's time-in-zone, reps, and quality trend across sessions, aided by an **advisory summary**.

Everything the system does is **advisory**: it recommends and surfaces, the instructor assigns and decides. The instructor always has the final say.

The design solves the two halves of the challenge together:

- **Tracking (are they doing their dose?)** → heart-rate zone state + active/idle detection.
- **Quality (how well are they moving?)** → movement smoothness, rep consistency, and range-of-motion, measured per labelled exercise.

### 1.3 Why the upper arm (bicep)

Upper-arm placement is the key design decision and it does real work:

- **Better heart rate during motion.** Optical heart-rate sensors are notably more accurate on the upper arm than the wrist, because the arm has more stable tissue contact and less motion artefact. This is where clinical and sport armband monitors are worn.
- **Out of the way.** It does not interfere with gripping machine handles, weights, or bands, and it survives treadmills, recumbent bikes, and ellipticals where a hand/wrist sensor would be knocked around.
- **Comfortable and inclusive.** One soft strap, no clip, nothing to hold or operate — suitable for reduced dexterity, fatigue, and cognitive impairment.
- **Captures upper-body movement.** The accelerometer on the arm sees pushes, pulls, presses, curls, rows, and carries directly, and registers whole-body activity for squats, lunges, and cardio.

### 1.4 Goals

- Give the instructor a **live, at-a-glance** view of every participant's exertion and activity.
- Measure **how hard** (heart-rate zone), **how much** (active time, reps), and **how well** (movement quality) each person exercises.
- Require **almost nothing** of the participant: put the band on, exercise.
- Stay reliable when the network is poor, and keep participant identity pseudonymous.
- Flag **overexertion in real time** so the instructor can intervene before it becomes a safety issue.

### 1.5 Non-goals (this version)

- **At-home or remote care (Sub Problem 3).** *Not built in v1, but the architecture is ready for it:* because the band can relay data through a participant's phone over the internet, an at-home participant is technically the same as an in-facility one. We deliberately leave this off until the safety question (no instructor watching) is addressed. See §10.
- **Storing or prescribing full dosages (Sub Problem 1).** *Not built in v1, but bridged:* the per-session workout assignment (§4) is a lightweight entry point, and a read-only data export (§5.5) lets CCCARE's own systems consume our activity data. We design the *seam*, not their prescription system. See §10.
- Any diagnosis or clinical decision. The system **displays and recommends**; it never assigns or decides on its own. All judgement stays with the instructor.
- A location/map view.

### 1.6 Success criteria

- The dashboard reflects a participant's exertion within about **10 seconds** of it changing.
- Heart-rate readings agree with a reference monitor (chest strap or manual pulse) within a small error during light-to-moderate exercise.
- The instructor can identify, **at a glance**, an idle participant, one above their safe zone, and one whose movement quality is degrading.
- A demo session with at least 2 real bands plus simulated participants runs end to end.

---

## 2. Users

| User | Who | What they need | Constraints |
| --- | --- | --- | --- |
| **Participant** | Older adult, possibly stroke, cancer recovery, or dementia | Wear the band comfortably; nothing to operate during exercise | Limited tech comfort, reduced dexterity, possible cognitive impairment, fatigue |
| **Instructor** | Kinesiologist or exercise professional leading 10–30 people | See everyone at once, **assign each person's workout**, notice who needs attention, review progress. Stays in control of every decision. | Attention is on the room, not a screen — needs glanceable, low-interaction views |
| **Student volunteer** | Assists specific participants one-on-one | A **simple, read-only view that ranks who most needs help right now**, so they can go straight to that person. Help fit the band. | Limited training — must not be able to change anything |
| **Facility staff** | Prepares devices | Provision, charge, and clean bands; register them | Small team, setup must be simple |

The **instructor** is the primary user and the sole decision-maker: the volunteer view only *recommends* who to help, and every automated flag is *advisory*. The instructor assigns workouts and has the final say on everything. The **participant's** only required action is wearing the band; their phone shows them their assigned workout.

---

## 3. System components

| Component | Role |
| --- | --- |
| **Band** (worn on the bicep) | ESP32-based. Reads heart rate and motion, computes per-window summaries (zone, activity, quality), buffers and uploads them. Gives a simple on-body cue via LED / haptic (and a short OLED line), including an over-zone warning pushed from the server. |
| **Server** | Receives and stores data, resolves participants, streams live updates to the dashboards, holds session state, per-participant HR zones, and **per-participant workout assignments**. Computes each participant's **attention score**. |
| **Instructor dashboard** | The instructor's live grid, per-person **workout assignment**, participant detail, and session review, on a tablet or laptop. Full control. |
| **Volunteer view** | A stripped-down, **read-only** screen (phone or tablet) that ranks participants by who most needs help right now. Cannot change anything. |
| **Participant phone app** | One-time account/link, and shows the participant **their currently assigned exercise and target**. Also relays band data when the band cannot reach the server directly. |
| **Setup console** *(optional)* | Used once by staff to register a band to a participant code and set their HR zone; can also be a page on the dashboard. |

---

## 4. Workflows

### 4.1 One-time setup (facility staff)

1. Register each band on the server (hardware ID + token) and label it with an easy identifier (e.g., "Band 7").
2. Create a **pseudonymous participant code** (e.g., `P-0142`). No real name is stored; the instructor matches codes to people through CCCARE's own records.
3. Record each participant's **resting** and **estimated maximum** heart rate so their prescribed zone (e.g., 40–60% of heart-rate reserve) can be turned into a bpm range.
4. Charge and store the bands.

### 4.2 Starting a session

1. The instructor logs into the dashboard and **starts a session**.
2. Each participant is handed a band and puts it on the upper arm; a volunteer helps if needed.
3. The band is associated with the participant's code and confirms its HR zone from the server.
4. The participant appears as a **card** on the dashboard, going **live** once data arrives.

### 4.3 Assigning workouts (instructor)

1. From any participant's card, the instructor **assigns an exercise and a target** (e.g., "Goblet squat, 2×15" or "Cardio, stay in zone"). Assignments can be set per person or applied to a group at once, then individually overridden — the instructor stays in full control.
2. The assignment is pushed to the participant's **phone app**, which shows them what to do next and their target. The **band** gives a light cue that a new assignment has arrived.
3. The assignment also tells the band **which exercise to measure against**, so rep counting and quality are judged against the right movement instead of guessed.
4. The instructor can change or advance a participant's assignment at any time; the participant's phone updates live.

### 4.4 During the session

1. The instructor sets the **current block** on the dashboard: *warm-up → cardio → strength → cool-down*. Combined with per-person assignments, the band measures against the right movement and zone for each participant at that moment.
2. Participants exercise with **no interaction required** beyond glancing at their phone for the next exercise. Every few seconds the band sends a summary: heart rate and zone state, active/idle, and (in strength blocks) a movement-quality reading.
3. Each card updates about once a second, in place, so nothing moves while the instructor is reading it.
4. The instructor glances at the grid to see who is **idle**, who is **above their safe zone**, and whose **quality is slipping**, and walks over — or points a volunteer (via the volunteer view, §5.4) — to those who need help.

### 4.5 Overexertion / safety flag

If a participant's heart rate rises **above their prescribed ceiling**, their card flags for attention immediately and they rise to the top of the volunteer view. This is advisory: the system surfaces the number and lets the instructor decide. The server also **pushes a gentle cue to the band** (LED / haptic buzz) so the participant knows to ease off — this uses the reserved server-to-device command channel.

### 4.6 Effort check (one button)

A single press on the band logs a **Rate of Perceived Exertion (RPE)** on a simple scale. This is a standard clinical measure, is friendly for older adults, complements the sensor data, and helps calibrate for people who move slowly or with small movements.

### 4.8 Ending a session

1. The instructor **ends the session** on the dashboard.
2. Participants return their bands.
3. Staff wipe-clean and charge them for the next group.

### 4.9 Reviewing progress

1. The instructor opens a past session for a **per-participant summary**: time in each HR zone, active time, reps, and a quality score by block, alongside what was assigned versus what was done.
2. A participant's detail page charts **heart rate and quality over time**, both within a session and **across sessions**, so progress (or regression) is visible.
3. An **advisory summary** highlights, in plain language, who under- or over-shot their assignment and whose quality trend is changing — a starting point for the instructor's notes, never a decision. The instructor edits and owns the final record.

### 4.10 Exception cases

| Situation | Behaviour |
| --- | --- |
| Participant cannot use any controls | Fully passive — wearing the band is enough; a volunteer handles setup |
| Band loses network | It buffers at least an hour of data and uploads later; the card shows a **stale** state after ~15 s |
| Band reboots mid-session | Resumes with a new boot identifier; no data lost or double-counted |
| Poor heart-rate contact | Card shows a "signal weak" state instead of a wrong number; volunteer re-seats the band |
| Battery low | Shown on the dashboard and on the band |
| Participant forgets to wear one | Their card is absent; instructor or volunteer prompts them |

---

## 5. Instructor dashboard

### 5.1 Live grid

One card per active participant, arranged to fit up to ~30 on one screen.

Each card shows:

- The **participant code**.
- The **currently assigned exercise and target** (what the instructor set).
- **Zone state:** below / in-zone / above, with the current heart rate.
- **Activity:** active or idle, and reps in the current block during strength work.
- **Quality:** a simple good / check indicator during strength blocks.
- An **attention flag** when the participant is above their safe zone, idle, quality is dropping, or signal is weak.

Behaviour:

- Each card has an **assign** control (§4.3) so the instructor can set or change that person's workout without leaving the grid.
- Cards can be **sorted by attention score** so whoever needs help most floats to the top.
- Cards update **in place**; nothing moves while being read.
- Designed for a **tablet or laptop at arm's length** — large text, high contrast, and status **never conveyed by colour alone** (icons + text as well).
- A session bar shows start time, elapsed time, current block, and the number of live participants.

### 5.2 Participant detail

Time-series charts for heart rate and quality within the session, plus the same metrics across past sessions, shown against what was assigned.

### 5.3 Session review

A list of sessions, and for each a summary table by participant (time in zone, reps, quality, RPE, assigned vs. done), plus the advisory summary from §4.9.

### 5.4 Volunteer view

A separate, **read-only** screen for student volunteers — on a phone or tablet — that answers one question: *who needs help right now?*

- A single list of participants **ranked by attention score** (over-zone, idle, quality slipping, or weak signal), highest need first, with the reason shown in plain words ("above zone", "not moving").
- Tapping a participant shows only what a volunteer needs: the code, the assigned exercise, and why they were flagged.
- **No controls that change anything** — volunteers cannot assign workouts, end sessions, or edit data. They observe and go help. This keeps the instructor in sole control while making volunteers far more effective.

### 5.5 Data export (integration seam)

A **read-only** export of a participant's or session's activity data (time in zone, reps, quality, assigned vs. done) as a simple file or API response. This is the seam that lets CCCARE's own systems consume our data without us building their prescription or records software. See §10.

---

## 6. Measurement

The band turns raw heart-rate and motion signals into per-window summaries.

### 6.1 How hard — intensity (primary)

Heart rate is compared against the participant's prescribed **target zone** (from 40–60% of heart-rate reserve, converted to a bpm range at setup). The band reports the current heart rate and a zone state (below / in / above). This maps **directly** onto how CCCARE prescribes cardio, and drives the overexertion safety flag.

### 6.2 How much — volume

- **Active time:** the fraction of each window with meaningful movement, from the accelerometer.
- **Reps:** during strength blocks, repetitive arm-driven motion is counted per labelled exercise.

### 6.3 How well — quality (this is the core Sub-Problem-2 ask)

Because the instructor labels the current exercise, the band can assess movement quality against that specific movement rather than guessing:

- **Consistency:** how similar each rep is to the last (tempo and amplitude) — declining consistency signals fatigue or breakdown in form.
- **Range of motion:** the movement amplitude per rep, compared to the participant's own baseline for that exercise.
- **Smoothness:** jerky vs. controlled movement, a useful cue for stroke participants.

These combine into a simple **good / check** quality indicator on the live grid, with the detail available on review.

### 6.4 Personal calibration

Older adults often move slowly and with small amplitudes. A short **baseline** at the start of a session (or the first time an exercise is performed) lets the band judge each person against **themselves**, so fixed thresholds do not misread a small, deliberate movement as inactivity.

### 6.5 Validation

Rep counts, zone states, and quality readings are checked against **video-labelled** sessions of volunteers, and heart rate is checked against a **reference monitor** early in development.

---

## 7. Requirements

### 7.1 Functional

**Band**

- F1. Read heart rate and motion, and produce one summary per short window (including idle windows).
- F2. Compare heart rate to the participant's zone and detect over-zone.
- F3. Count reps and compute a quality reading for the **assigned** exercise during strength blocks.
- F4. Buffer at least one hour of summaries until acknowledged.
- F5. Upload to the server, with a fallback path (via the phone) when the server is unreachable.
- F6. Give a simple on-body cue (in-zone / over-zone, new assignment, low battery), including a warning **pushed from the server**.
- F7. Log an RPE value on button press.

**Participant phone app**

- F8. Account, one-time link, and logout.
- F9. Show the participant their **currently assigned exercise and target**.
- F10. Relay band data to the server when the band cannot reach it directly.

**Server & dashboards**

- F11. Store all data and remove duplicates.
- F12. Hold session state, the current block, each participant's HR zone, and **per-participant workout assignments**.
- F13. Let the instructor **assign/change a workout per participant** and push it to their phone and band.
- F14. Compute an **attention score** per participant and expose it to both dashboards.
- F15. Show the instructor a live grid; show volunteers a **read-only, ranked "who needs help" view**.
- F16. Start/end sessions, review past sessions, and produce an **advisory session summary**.
- F17. Provide a **read-only data export** (integration seam for CCCARE's systems).
- F18. Manage staff, volunteer, and participant accounts (pseudonymous codes); enforce that volunteers cannot change anything.

### 7.2 Non-functional

- **Latency:** live view within about 10 seconds of a change.
- **Reliability:** no data loss across a network outage of up to an hour; no double counting across retries or reboots.
- **Battery:** lasts at least one full session (assume 2 hours) on a charge.
- **Wearability:** light, secure on the upper arm with a single soft strap, wipeable between users, safe for skin contact.
- **Privacy:** pseudonymous codes only, all traffic over TLS; design checked against health-information privacy expectations before real use.
- **Usability:** participant's steps limited to wearing the band; instructor view is glanceable.
- **Scale:** at least 30 simultaneous bands per session.

---

## 8. Hardware

The band moves to an **ESP32** because it is small, wearable, and has **Wi-Fi and BLE built in** — exactly what the dual-transport design (direct upload + phone relay) needs, and what the data protocol already assumes. Motion sensing uses a **BNO055**, which does sensor fusion on-chip and outputs absolute orientation directly, so range-of-motion and smoothness are readable without writing fusion math — a big win for the quality metric on a first-year build. Heart rate stays on the **MAX30102**, so the band carries both sensors and HR remains the primary clinical signal.

| Part | Role | Source |
| --- | --- | --- |
| ESP32 dev board | Device brain, Wi-Fi + BLE | Buy (cost-efficient, ~$8–12) |
| GY-MAX30102 pulse-oximeter | **Heart-rate sensing (primary)** | Borrow list |
| BNO055 9-axis IMU (fused orientation) | Movement, reps, range-of-motion, smoothness | Buy (~$25–30 — the priciest part) |
| Small OLED | Short on-body line (assignment / status) | Base kit / borrow |
| Vibration motor + LEDs [TBD] | Over-zone / new-assignment cue | Buy (motor ~$2) / base kit |
| Pushbutton | RPE effort log | Base kit |
| Breadboard, resistors, wires | Prototyping | Base kit |
| LiPo battery + charging circuit + upper-arm strap enclosure | Wearable mount | To confirm |
| Laptop / host + display | Server and dashboards | Team-supplied |

**Cost note:** the BNO055 is the one expensive item. For 2–3 demo bands the cost is negligible; do **not** spec 30 fused IMUs — the fleet can use a cheaper raw IMU later if scale matters, with the BNO055 reserved for the demo units. All other parts are cheap or already on hand.

**Battery note:** ESP32 + Wi-Fi draws more than a bare microcontroller, so *summarise on-device, send once per window, and sleep between reads* is a firm requirement (F1, §10), not just good practice.

*Wireless vs. a wired/serial relay for the prototype is a choice for the hardware team; the demo can fall back to wired if wireless proves unreliable in time.*

---

## 9. Milestones

| Milestone | Date | Deliverable |
| --- | --- | --- |
| Project pitch video | Oct. 19 | 5-minute pre-recorded pitch: the problem, two concept solutions, and required hardware |
| In-person project update | Week of Nov. 9 | 5-minute progress presentation + Q&A, with the prototype |
| Final symposium | Nov. 23 (8-stream) / Nov. 25 (4-stream) | Prototype demonstration in the Ideas Clinic |

### 9.1 Suggested build order

1. Server core + fake-device script: ingest, storage, live stream, dashboard grid.
2. Band (ESP32) reading heart rate on the upper arm and uploading zone/activity.
3. Motion (BNO055): rep counting and a quality reading for one assigned exercise.
4. Per-person **workout assignment** — dashboard control, push to phone, band cue.
5. **Attention score** + the read-only **volunteer view**.
6. Overexertion push-cue to the band, RPE button.
7. Personal baseline + validation against video and a reference HR monitor.
8. Advisory session summary, data export seam, polish, and rehearsal.

### 9.2 Demo scenario

The instructor starts a session and **assigns each of a few participants a workout** (a cardio target for one, a strength exercise for another); their **phones show the assignment**. 2–3 volunteers wear real bands while the dashboard also shows simulated participants. During the cardio block one wearer is pushed **above their zone**, triggering the card flag *and* a **buzz on their band**, and they jump to the top of the **volunteer view** — a volunteer walks over. A strength block shows **rep counts and a quality drop** as a wearer fatigues. One participant logs an **RPE**. The network is dropped briefly to show buffering and phone-relay catch-up. The session ends and is reviewed, with the **advisory summary** shown.

---

## 10. Integration with Sub Problems 1 and 3

This system solves Sub Problem 2, but it is deliberately designed so it could **make the other two easier** without taking them on. We build the *seams*, and keep both as explicit non-goals for v1.

**Sub Problem 1 (scaling personalized care / dosages).** The per-participant **workout assignment** (§4.3) is already a lightweight place to enter what a person should do, and the **data export** (§5.5) hands their actual activity back out in a clean, structured form. Together these let CCCARE's own systems prescribe into, and read results from, this system — instead of the current paper logs and Access database that "cannot be integrated or visualize data." What we do *not* do is store full clinical prescriptions, medical history, or replace their intake system. The seam is the assignment + export; the prescription system stays theirs.

**Sub Problem 3 (remote / at-home care).** The band's **phone-relay path** (band → phone over BLE → server over the internet) means an at-home participant is technically identical to an in-facility one — the data arrives the same way. So the architecture is **remote-ready**. We hold it back for v1 because the real blocker is not technical but safety: at home there is no instructor watching the grid. The pieces that would extend to remote (participant phone view, assignments, HR-zone safety flags, the advisory summary) are all present; enabling remote would mean adding a participant-facing safety view and an escalation path, not new hardware.

Framing for the pitch: *"We solve tracking and measurement, and we leave clean hooks so CCCARE can grow into dosage-scaling and at-home care."*

---

## 11. Risks

| Risk | Mitigation |
| --- | --- |
| Optical heart rate is noisy during motion | Upper-arm placement (best consumer site); validate against a reference early; show "signal weak" instead of a wrong number |
| Rep/quality reading inaccurate for slow, small movements | BNO055 fused orientation + per-person baseline calibration; validate against video; the **assigned** exercise tells the band what to expect |
| Many wireless devices / Wi-Fi congestion in one room | Test with several ESP32 bands early; keep the wireless footprint small; wired fallback for the demo |
| ESP32 + Wi-Fi drains the battery | Summarise on-device, send once per window, deep-sleep between reads; measure early |
| BNO055 cost if scaled | Fine for 2–3 demo units; use a cheaper raw IMU for a larger fleet |
| Participants cannot manage any setup | Fully passive wear; volunteer assistance; assignment shows on the phone, not required to act on |
| Volunteer view lets someone change data by accident | Volunteer role is **strictly read-only**, enforced server-side |
| Assignment feature grows into a full prescription system (scope creep into SP1) | Keep assignments session-scoped; anything clinical stays in CCCARE's systems via the export seam |
| Too much time on server/dashboard polish | Follow the build order; keep admin features minimal |
| Health-data privacy expectations | Pseudonymous IDs, TLS, a retention rule agreed with the stakeholder |
| Venue network blocks the server / Turnstile | Test the room's network beforehand; use the offline flag and a local deployment for the demo |

---

## 12. Open questions

- Final definitions and accuracy targets for the quality metrics (consistency, range of motion, smoothness).
- Best way to obtain each participant's resting/max heart rate for the zone calculation.
- How strength **load** (weight/band used) is captured, since the band cannot see it — likely a quick log by the participant or volunteer, or entered with the assignment.
- The assignment vocabulary: a free-text target, or a fixed list drawn from CCCARE's functional exercise categories?
- Exactly which signals feed the **attention score** and how they are weighted.
- Device ownership: facility pool handed out per session, or a personal band.
- How instructors map a pseudonymous code to a person.
- Exact upper-arm mount and strap design for comfort across body sizes.
- Data retention and deletion policy.
- Single global session is assumed for v1; confirm CCCARE does not need concurrent group sessions.

---