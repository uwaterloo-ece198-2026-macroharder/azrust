-- Azrust schema migration 01.
-- Source of truth: docs/ARCHITECTURE.md §5.1 (authoritative DDL),
-- cross-checked against docs/Server Backend Design.md §3.
-- Target: PostgreSQL 18, stable syntax only (no version-gated features).
-- Applied once via sqlx::migrate! at startup. No destructive statements.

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
