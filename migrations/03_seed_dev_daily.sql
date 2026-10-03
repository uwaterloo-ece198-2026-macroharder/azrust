-- DEV-ONLY SEED, PART 2. NEVER RUN IN PRODUCTION.
-- A complete day-in-the-life fixture on top of 02_seed_dev.sql: everything
-- below is the kind of data daily usage generates — staff logins, app
-- registrations, device links (active + history), past sessions, HR zones,
-- assignments (group + individual overrides, append-only history) and
-- ingested activity/location frames. It exists so a fresh dev database has
-- a lively dashboard, review, advisory and export pages with zero clicks.
--
-- Why a separate file: sqlx checksums applied migrations, so 02 must stay
-- byte-identical for databases that already ran it; this file applies cleanly
-- on top of both old and fresh databases.
--
-- Logins (dev only, documented here because the hashes below are real):
--   instructor / dev-instructor-pw   (staff browser login -> /)
--   volunteer  / dev-volunteer-pw    (staff browser login -> /volunteer)
--   demo-01..06 / dev-participant-pw (participant app logins)
-- Password hashes are argon2id, generated with the project's own
-- auth::password::hash.
--
-- Idempotency: every statement is re-runnable by hand (conflict guards keyed
-- on natural keys; the notes column is the identity for past sessions).
-- Guard: apply only to a scratch/dev database, never prod.

-- Staff users with working dev passwords (DO UPDATE heals the 02
-- placeholders on databases seeded before this file existed).
INSERT INTO users (username, password_hash, role) VALUES
  ('instructor', '$argon2id$v=19$m=19456,t=2,p=1$k0NuAOfnVqQgxyLpVNh/Wg$WOHRyu9rqClLnFnN6rZlDQmqXDzi87VVAMrT0QG9RXw', 'instructor'),
  ('volunteer',  '$argon2id$v=19$m=19456,t=2,p=1$6CpM8JGwFNJnx4iwxVuETg$bkngCRc4RAcX/T0QjV8xSeJ9vZHvyg8iwZju1lMd4k8',  'volunteer')
ON CONFLICT (username) DO UPDATE SET password_hash = EXCLUDED.password_hash;

-- Demo participant logins, as created by POST /api/auth/register
-- (shared dev password dev-participant-pw; linked to P-0001..P-0006 below).
INSERT INTO users (username, password_hash, role) VALUES
  ('demo-01', '$argon2id$v=19$m=19456,t=2,p=1$YWj0bfEosJRvztAy/yZCcw$O+/BG63qjh49jI9TcKc+q0G6oejKkv00oZmBY8dujUM', 'participant'),
  ('demo-02', '$argon2id$v=19$m=19456,t=2,p=1$YWj0bfEosJRvztAy/yZCcw$O+/BG63qjh49jI9TcKc+q0G6oejKkv00oZmBY8dujUM', 'participant'),
  ('demo-03', '$argon2id$v=19$m=19456,t=2,p=1$YWj0bfEosJRvztAy/yZCcw$O+/BG63qjh49jI9TcKc+q0G6oejKkv00oZmBY8dujUM', 'participant'),
  ('demo-04', '$argon2id$v=19$m=19456,t=2,p=1$YWj0bfEosJRvztAy/yZCcw$O+/BG63qjh49jI9TcKc+q0G6oejKkv00oZmBY8dujUM', 'participant'),
  ('demo-05', '$argon2id$v=19$m=19456,t=2,p=1$YWj0bfEosJRvztAy/yZCcw$O+/BG63qjh49jI9TcKc+q0G6oejKkv00oZmBY8dujUM', 'participant'),
  ('demo-06', '$argon2id$v=19$m=19456,t=2,p=1$YWj0bfEosJRvztAy/yZCcw$O+/BG63qjh49jI9TcKc+q0G6oejKkv00oZmBY8dujUM', 'participant')
ON CONFLICT (username) DO NOTHING;

-- Six regulars registered via the app (user_id link); vitals for zone calc.
UPDATE participants p SET user_id = u.id
FROM users u
WHERE p.user_id IS NULL AND (
  (p.code = 'P-0001' AND u.username = 'demo-01') OR
  (p.code = 'P-0002' AND u.username = 'demo-02') OR
  (p.code = 'P-0003' AND u.username = 'demo-03') OR
  (p.code = 'P-0004' AND u.username = 'demo-04') OR
  (p.code = 'P-0005' AND u.username = 'demo-05') OR
  (p.code = 'P-0006' AND u.username = 'demo-06'));

UPDATE participants SET rest_hr = 64, max_hr = 172 WHERE code = 'P-0001';
UPDATE participants SET rest_hr = 62, max_hr = 178 WHERE code = 'P-0002';
UPDATE participants SET rest_hr = 68, max_hr = 170 WHERE code = 'P-0003';
UPDATE participants SET rest_hr = 66, max_hr = 175 WHERE code = 'P-0004';
UPDATE participants SET rest_hr = 70, max_hr = 168 WHERE code = 'P-0005';
UPDATE participants SET rest_hr = 63, max_hr = 176 WHERE code = 'P-0006';
UPDATE participants SET rest_hr = 65, max_hr = 174 WHERE code = 'P-0007';
UPDATE participants SET rest_hr = 67, max_hr = 171 WHERE code = 'P-0008';

-- One archived graduate (admin list filters these out).
UPDATE participants SET archived_at = now() - interval '30 days'
WHERE code = 'P-0030' AND archived_at IS NULL;

-- Past sessions (notes column is their stable identity for the rows below).
-- Exactly one session stays open (partial unique index one_open_session).
INSERT INTO sessions (started_at, ended_at, created_by, block, notes)
SELECT now() - interval '7 days', now() - interval '7 days' + interval '45 minutes',
  (SELECT id FROM users WHERE username = 'instructor'), 'cardio', 'dev seed: past cardio session'
WHERE NOT EXISTS (SELECT 1 FROM sessions WHERE notes = 'dev seed: past cardio session');

INSERT INTO sessions (started_at, ended_at, created_by, block, notes)
SELECT now() - interval '3 days', now() - interval '3 days' + interval '60 minutes',
  (SELECT id FROM users WHERE username = 'instructor'), 'strength', 'dev seed: past strength session'
WHERE NOT EXISTS (SELECT 1 FROM sessions WHERE notes = 'dev seed: past strength session');

INSERT INTO sessions (started_at, ended_at, created_by, block, notes)
SELECT now() - interval '1 day', now() - interval '1 day' + interval '20 minutes',
  (SELECT id FROM users WHERE username = 'instructor'), 'cooldown', 'dev seed: past cooldown session'
WHERE NOT EXISTS (SELECT 1 FROM sessions WHERE notes = 'dev seed: past cooldown session');

-- Today's links: the six regulars picked up DEV-0001..0006 at the door.
INSERT INTO device_links (device_id, participant_id, linked_at)
SELECT d.id, p.id, now() - interval '2 hours'
FROM devices d, participants p
WHERE (d.hw_id, p.code) IN (
  ('DEV-0001','P-0001'), ('DEV-0002','P-0002'), ('DEV-0003','P-0003'),
  ('DEV-0004','P-0004'), ('DEV-0005','P-0005'), ('DEV-0006','P-0006'))
AND NOT EXISTS (
  SELECT 1 FROM device_links l
  WHERE l.device_id = d.id AND l.participant_id = p.id);

-- History: P-0001 used DEV-0009 last week, then swapped to DEV-0001;
-- P-0007 returned DEV-0007 yesterday (unlinked, device back in the pool).
INSERT INTO device_links (device_id, participant_id, linked_at, unlinked_at)
SELECT d.id, p.id,
  now() - interval '8 days', now() - interval '7 days' + interval '1 hour'
FROM devices d, participants p
WHERE d.hw_id = 'DEV-0009' AND p.code = 'P-0001'
AND NOT EXISTS (
  SELECT 1 FROM device_links l
  WHERE l.device_id = d.id AND l.participant_id = p.id);

INSERT INTO device_links (device_id, participant_id, linked_at, unlinked_at)
SELECT d.id, p.id,
  now() - interval '3 days', now() - interval '1 day'
FROM devices d, participants p
WHERE d.hw_id = 'DEV-0007' AND p.code = 'P-0007'
AND NOT EXISTS (
  SELECT 1 FROM device_links l
  WHERE l.device_id = d.id AND l.participant_id = p.id);

-- HR zones (40 <= low < high <= 220, mirrors POST /participants/{id}/zone).
-- Open session: all six regulars.
INSERT INTO session_zones (session_id, participant_id, low_bpm, high_bpm, set_by)
SELECT s.id, p.id, z.lo, z.hi, (SELECT id FROM users WHERE username = 'instructor')
FROM (SELECT id FROM sessions WHERE ended_at IS NULL) s,
     participants p,
     (VALUES ('P-0001',95,125), ('P-0002',100,130), ('P-0003',90,120),
             ('P-0004',105,135), ('P-0005',98,128), ('P-0006',92,122)) AS z(code, lo, hi)
WHERE p.code = z.code
ON CONFLICT (session_id, participant_id)
DO UPDATE SET low_bpm = EXCLUDED.low_bpm, high_bpm = EXCLUDED.high_bpm;

-- Past sessions: whoever showed up that day.
INSERT INTO session_zones (session_id, participant_id, low_bpm, high_bpm, set_by)
SELECT s.id, p.id, z.lo, z.hi, (SELECT id FROM users WHERE username = 'instructor')
FROM (SELECT id FROM sessions WHERE notes = 'dev seed: past cardio session') s,
     participants p,
     (VALUES ('P-0001',95,125), ('P-0002',100,130), ('P-0003',90,120), ('P-0004',105,135)) AS z(code, lo, hi)
WHERE p.code = z.code
ON CONFLICT (session_id, participant_id)
DO UPDATE SET low_bpm = EXCLUDED.low_bpm, high_bpm = EXCLUDED.high_bpm;

INSERT INTO session_zones (session_id, participant_id, low_bpm, high_bpm, set_by)
SELECT s.id, p.id, z.lo, z.hi, (SELECT id FROM users WHERE username = 'instructor')
FROM (SELECT id FROM sessions WHERE notes = 'dev seed: past strength session') s,
     participants p,
     (VALUES ('P-0003',90,120), ('P-0004',105,135), ('P-0005',98,128), ('P-0006',92,122)) AS z(code, lo, hi)
WHERE p.code = z.code
ON CONFLICT (session_id, participant_id)
DO UPDATE SET low_bpm = EXCLUDED.low_bpm, high_bpm = EXCLUDED.high_bpm;

-- Assignments (append-only; latest per (session, participant) wins).
-- Open session: group cardio for five (as one bulk assign would store them),
-- then an individual override for P-0003 and a solo plan for P-0006.
INSERT INTO assignments (session_id, participant_id, exercise, category, target_reps, target_note, assigned_by, assigned_at)
SELECT s.id, p.id, a.ex, a.cat, a.reps, a.note,
  (SELECT id FROM users WHERE username = 'instructor'), now() - interval '50 minutes'
FROM (SELECT id FROM sessions WHERE ended_at IS NULL) s,
     participants p,
     (VALUES ('P-0001','cardio','endurance',12,'stay in zone 12 min'),
             ('P-0002','cardio','endurance',12,'stay in zone 12 min'),
             ('P-0003','cardio','endurance',12,'stay in zone 12 min'),
             ('P-0004','cardio','endurance',12,'stay in zone 12 min'),
             ('P-0005','cardio','endurance',12,'stay in zone 12 min')) AS a(code, ex, cat, reps, note)
WHERE p.code = a.code
AND NOT EXISTS (
  SELECT 1 FROM assignments x
  WHERE x.session_id = s.id AND x.participant_id = p.id AND x.exercise = a.ex);

INSERT INTO assignments (session_id, participant_id, exercise, category, target_reps, target_note, assigned_by, assigned_at)
SELECT s.id, p.id, 'goblet_squat', 'strength', 15, '2nd set - form check',
  (SELECT id FROM users WHERE username = 'instructor'), now() - interval '10 minutes'
FROM (SELECT id FROM sessions WHERE ended_at IS NULL) s,
     participants p
WHERE p.code = 'P-0003'
AND NOT EXISTS (
  SELECT 1 FROM assignments x
  WHERE x.session_id = s.id AND x.participant_id = p.id AND x.exercise = 'goblet_squat');

INSERT INTO assignments (session_id, participant_id, exercise, category, target_reps, target_note, assigned_by, assigned_at)
SELECT s.id, p.id, 'bodyweight_rows', 'strength', 10, 'slow tempo',
  (SELECT id FROM users WHERE username = 'instructor'), now() - interval '45 minutes'
FROM (SELECT id FROM sessions WHERE ended_at IS NULL) s,
     participants p
WHERE p.code = 'P-0006'
AND NOT EXISTS (
  SELECT 1 FROM assignments x
  WHERE x.session_id = s.id AND x.participant_id = p.id AND x.exercise = 'bodyweight_rows');

-- Past cardio: group cardio; P-0001 got a stretch target they missed.
INSERT INTO assignments (session_id, participant_id, exercise, category, target_reps, target_note, assigned_by, assigned_at)
SELECT s.id, p.id, a.ex, 'endurance', a.reps, 'stay in zone 12 min',
  (SELECT id FROM users WHERE username = 'instructor'), s.started_at + interval '5 minutes'
FROM (SELECT id, started_at FROM sessions WHERE notes = 'dev seed: past cardio session') s,
     participants p,
     (VALUES ('P-0001','cardio',20), ('P-0002','cardio',24),
             ('P-0003','cardio',12), ('P-0004','cardio',12)) AS a(code, ex, reps)
WHERE p.code = a.code
AND NOT EXISTS (
  SELECT 1 FROM assignments x
  WHERE x.session_id = s.id AND x.participant_id = p.id AND x.exercise = a.ex);

-- Past strength: group goblet squats, then a knee-friendly swap for P-0005.
INSERT INTO assignments (session_id, participant_id, exercise, category, target_reps, target_note, assigned_by, assigned_at)
SELECT s.id, p.id, 'goblet_squat', 'strength', 15, '3 sets',
  (SELECT id FROM users WHERE username = 'instructor'), s.started_at + interval '5 minutes'
FROM (SELECT id, started_at FROM sessions WHERE notes = 'dev seed: past strength session') s,
     participants p
WHERE p.code IN ('P-0003','P-0004','P-0005','P-0006')
AND NOT EXISTS (
  SELECT 1 FROM assignments x
  WHERE x.session_id = s.id AND x.participant_id = p.id AND x.exercise = 'goblet_squat');

INSERT INTO assignments (session_id, participant_id, exercise, category, target_reps, target_note, assigned_by, assigned_at)
SELECT s.id, p.id, 'step_ups', 'strength', 12, 'knee-friendly swap',
  (SELECT id FROM users WHERE username = 'instructor'), s.started_at + interval '25 minutes'
FROM (SELECT id, started_at FROM sessions WHERE notes = 'dev seed: past strength session') s,
     participants p
WHERE p.code = 'P-0005'
AND NOT EXISTS (
  SELECT 1 FROM assignments x
  WHERE x.session_id = s.id AND x.participant_id = p.id AND x.exercise = 'step_ups');

-- Past cooldown: easy walk, no rep target (done_vs_assigned stays null).
INSERT INTO assignments (session_id, participant_id, exercise, category, target_reps, target_note, assigned_by, assigned_at)
SELECT s.id, p.id, 'walking', 'cooldown', NULL, 'cool-down lap',
  (SELECT id FROM users WHERE username = 'instructor'), s.started_at + interval '2 minutes'
FROM (SELECT id, started_at FROM sessions WHERE notes = 'dev seed: past cooldown session') s,
     participants p
WHERE p.code IN ('P-0001','P-0007')
AND NOT EXISTS (
  SELECT 1 FROM assignments x
  WHERE x.session_id = s.id AND x.participant_id = p.id AND x.exercise = 'walking');

-- Ingested frames, shaped exactly as store_packet writes them: one row per
-- section, activity data carrying hr/zone/reps/intensity/quality (+rpe when
-- reported, +battery), location rows without battery when the frame also has
-- activity. boot_ids 31xx/32xx/33xx/34xx never collide with test boots.
-- Past cardio, P-0001: coasting below zone (8 below / 2 in / 2 above).
INSERT INTO records (device_id, participant_id, session_id, boot_id, seq, ts, dur_ms, type, schema_version, data)
SELECT
  (SELECT id FROM devices WHERE hw_id = 'DEV-0001'),
  (SELECT id FROM participants WHERE code = 'P-0001'),
  (SELECT id FROM sessions WHERE notes = 'dev seed: past cardio session'),
  3101, g,
  (SELECT started_at + interval '5 minutes' + (g * interval '5 seconds')
     FROM sessions WHERE notes = 'dev seed: past cardio session'),
  5000, 'activity', 2,
  jsonb_build_object(
    'hr', 108 + (g % 5),
    'zone', CASE WHEN g < 8 THEN 'below' WHEN g < 10 THEN 'in' ELSE 'above' END,
    'reps', 1, 'intensity', 0.25 + (g % 4) * 0.05,
    'quality', jsonb_build_object('consistency', 0.85, 'rom', 0.8, 'smoothness', 0.82),
    'battery', 80)
FROM generate_series(0, 11) AS g
ON CONFLICT (device_id, boot_id, seq, type) DO NOTHING;

-- Past cardio, P-0002: textbook outdoor run (activity + gps location rows).
INSERT INTO records (device_id, participant_id, session_id, boot_id, seq, ts, dur_ms, type, schema_version, data)
SELECT
  (SELECT id FROM devices WHERE hw_id = 'DEV-0002'),
  (SELECT id FROM participants WHERE code = 'P-0002'),
  (SELECT id FROM sessions WHERE notes = 'dev seed: past cardio session'),
  3102, g,
  (SELECT started_at + interval '5 minutes' + (g * interval '5 seconds')
     FROM sessions WHERE notes = 'dev seed: past cardio session'),
  5000, 'activity', 2,
  jsonb_build_object(
    'hr', 122 + (g % 4),
    'zone', 'in',
    'reps', 2, 'intensity', 0.45,
    'quality', jsonb_build_object('consistency', 0.9, 'rom', 0.85, 'smoothness', 0.88),
    'battery', 77)
  || CASE WHEN g >= 10 THEN '{"rpe": 5}'::jsonb ELSE '{}'::jsonb END
FROM generate_series(0, 11) AS g
ON CONFLICT (device_id, boot_id, seq, type) DO NOTHING;

INSERT INTO records (device_id, participant_id, session_id, boot_id, seq, ts, dur_ms, type, schema_version, data)
SELECT
  (SELECT id FROM devices WHERE hw_id = 'DEV-0002'),
  (SELECT id FROM participants WHERE code = 'P-0002'),
  (SELECT id FROM sessions WHERE notes = 'dev seed: past cardio session'),
  3102, g,
  (SELECT started_at + interval '5 minutes' + (g * interval '5 seconds')
     FROM sessions WHERE notes = 'dev seed: past cardio session'),
  5000, 'location', 2,
  jsonb_build_object('fixes', jsonb_build_array(jsonb_build_object(
    'dt', g * 5000, 'lat', 43.4723 + g * 0.0001, 'lon', -80.5449 + g * 0.0001,
    'acc', 5.0, 'src', 'gps')))
FROM generate_series(0, 11) AS g
ON CONFLICT (device_id, boot_id, seq, type) DO NOTHING;

-- Past cardio, P-0003: over-zone with fading form (above + quality advisories).
INSERT INTO records (device_id, participant_id, session_id, boot_id, seq, ts, dur_ms, type, schema_version, data)
SELECT
  (SELECT id FROM devices WHERE hw_id = 'DEV-0003'),
  (SELECT id FROM participants WHERE code = 'P-0003'),
  (SELECT id FROM sessions WHERE notes = 'dev seed: past cardio session'),
  3103, g,
  (SELECT started_at + interval '5 minutes' + (g * interval '5 seconds')
     FROM sessions WHERE notes = 'dev seed: past cardio session'),
  5000, 'activity', 2,
  jsonb_build_object(
    'hr', CASE WHEN g < 4 THEN 128 + g ELSE 150 + (g % 4) END,
    'zone', CASE WHEN g < 4 THEN 'in' ELSE 'above' END,
    'reps', 2, 'intensity', 0.55,
    'quality', CASE WHEN g < 4
      THEN jsonb_build_object('consistency', 0.8, 'rom', 0.78, 'smoothness', 0.81)
      ELSE jsonb_build_object('consistency', 0.3, 'rom', 0.32, 'smoothness', 0.28) END,
    'battery', 64)
  || CASE WHEN g = 11 THEN '{"rpe": 8}'::jsonb ELSE '{}'::jsonb END
FROM generate_series(0, 11) AS g
ON CONFLICT (device_id, boot_id, seq, type) DO NOTHING;

-- Past cardio, P-0004: left after six frames (sparse data, missed reps).
INSERT INTO records (device_id, participant_id, session_id, boot_id, seq, ts, dur_ms, type, schema_version, data)
SELECT
  (SELECT id FROM devices WHERE hw_id = 'DEV-0004'),
  (SELECT id FROM participants WHERE code = 'P-0004'),
  (SELECT id FROM sessions WHERE notes = 'dev seed: past cardio session'),
  3104, g,
  (SELECT started_at + interval '5 minutes' + (g * interval '5 seconds')
     FROM sessions WHERE notes = 'dev seed: past cardio session'),
  5000, 'activity', 2,
  jsonb_build_object(
    'hr', 100 + (g % 3),
    'zone', 'below',
    'reps', 1, 'intensity', 0.2,
    'quality', jsonb_build_object('consistency', 0.75, 'rom', 0.7, 'smoothness', 0.72),
    'battery', 88)
FROM generate_series(0, 5) AS g
ON CONFLICT (device_id, boot_id, seq, type) DO NOTHING;

-- Past strength, P-0003..P-0006: steady controlled sets, RPE on the last rep.
INSERT INTO records (device_id, participant_id, session_id, boot_id, seq, ts, dur_ms, type, schema_version, data)
SELECT
  (SELECT id FROM devices WHERE hw_id = 'DEV-000' || (3 + n)),
  (SELECT id FROM participants WHERE code = 'P-000' || (3 + n)),
  (SELECT id FROM sessions WHERE notes = 'dev seed: past strength session'),
  3203 + n, g,
  (SELECT started_at + interval '10 minutes' + (g * interval '5 seconds')
     FROM sessions WHERE notes = 'dev seed: past strength session'),
  5000, 'activity', 2,
  jsonb_build_object(
    'hr', 118 + ((g + n) % 6),
    'zone', 'in',
    'reps', 3 + ((g + n) % 3), 'intensity', 0.5,
    'quality', jsonb_build_object('consistency', 0.88, 'rom', 0.84, 'smoothness', 0.86),
    'battery', CASE WHEN n = 2 THEN 15 ELSE 70 + n END)
  || CASE WHEN g = 15 THEN jsonb_build_object('rpe', 6 + (n % 2)) ELSE '{}'::jsonb END
FROM generate_series(0, 3) AS n, generate_series(0, 15) AS g
ON CONFLICT (device_id, boot_id, seq, type) DO NOTHING;

-- Past cooldown, P-0001 + P-0007: easy walk, no RPE, full battery.
INSERT INTO records (device_id, participant_id, session_id, boot_id, seq, ts, dur_ms, type, schema_version, data)
SELECT
  (SELECT id FROM devices WHERE hw_id = d.hw),
  (SELECT id FROM participants WHERE code = d.pc),
  (SELECT id FROM sessions WHERE notes = 'dev seed: past cooldown session'),
  d.boot, g,
  (SELECT started_at + interval '2 minutes' + (g * interval '5 seconds')
     FROM sessions WHERE notes = 'dev seed: past cooldown session'),
  5000, 'activity', 2,
  jsonb_build_object(
    'hr', 96 + (g % 4),
    'zone', CASE WHEN g % 3 = 2 THEN 'below' ELSE 'in' END,
    'reps', 0, 'intensity', 0.15,
    'quality', jsonb_build_object('consistency', 0.92, 'rom', 0.9, 'smoothness', 0.91),
    'battery', 90)
FROM (VALUES ('DEV-0001','P-0001',3301), ('DEV-0007','P-0007',3307)) AS d(hw, pc, boot),
     generate_series(0, 7) AS g
ON CONFLICT (device_id, boot_id, seq, type) DO NOTHING;

-- Open session, P-0001..P-0006: class in progress, frames from the last minute
-- (anchored to now() so the board always looks alive; they predate the
-- session start on a just-migrated database, which summary/advisory ignore
-- since those scope by session_id, not by timestamp).
INSERT INTO records (device_id, participant_id, session_id, boot_id, seq, ts, dur_ms, type, schema_version, data)
SELECT
  (SELECT id FROM devices WHERE hw_id = 'DEV-000' || (1 + n)),
  (SELECT id FROM participants WHERE code = 'P-000' || (1 + n)),
  (SELECT id FROM sessions WHERE ended_at IS NULL),
  3401 + n, g,
  now() - interval '70 seconds' + (g * interval '5 seconds'),
  5000, 'activity', 2,
  jsonb_build_object(
    'hr', 102 + ((g * 3 + n * 5) % 38),
    'zone', CASE WHEN (g + n) % 5 = 4 THEN 'above' WHEN (g + n) % 5 = 0 THEN 'below' ELSE 'in' END,
    'reps', 1 + ((g + n) % 3), 'intensity', 0.3 + ((g + n) % 5) * 0.05,
    'quality', jsonb_build_object(
      'consistency', 0.7 + ((g + n) % 6) * 0.05,
      'rom', 0.68 + ((g + n) % 6) * 0.05,
      'smoothness', 0.72 + ((g + n) % 6) * 0.05),
    'battery', 60 + ((n * 7 + g) % 36))
  || CASE WHEN g = 11 AND n IN (1, 4) THEN jsonb_build_object('rpe', 5 + (n % 3)) ELSE '{}'::jsonb END
FROM generate_series(0, 5) AS n, generate_series(0, 11) AS g
ON CONFLICT (device_id, boot_id, seq, type) DO NOTHING;
