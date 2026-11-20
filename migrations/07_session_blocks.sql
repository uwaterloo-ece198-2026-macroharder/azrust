-- Track session phase transitions (Warm-up, Cardio, Strength, Cool-down)
-- so charts, session reviews, and exports show when each class phase occurred.
CREATE TABLE IF NOT EXISTS session_blocks (
    id BIGSERIAL PRIMARY KEY,
    session_id BIGINT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    block TEXT NOT NULL CHECK (block IN ('warmup', 'cardio', 'strength', 'cooldown')),
    started_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    set_by BIGINT REFERENCES users(id)
);

CREATE INDEX IF NOT EXISTS session_blocks_session_started_idx
    ON session_blocks (session_id, started_at);

-- Backfill existing sessions that already have a block set.
INSERT INTO session_blocks (session_id, block, started_at, set_by)
SELECT s.id, s.block, s.started_at, s.created_by
FROM sessions s
WHERE s.block IN ('warmup', 'cardio', 'strength', 'cooldown')
  AND NOT EXISTS (
      SELECT 1 FROM session_blocks sb WHERE sb.session_id = s.id
  );
