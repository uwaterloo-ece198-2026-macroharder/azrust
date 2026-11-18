-- Azrust schema migration 05: per-assignment tracking mode.
-- How the band measures an exercise: reps, hold, timed or none.
-- NULL means "use the category default" (MacroBand ACTIVITY_SCORING §5.3),
-- which is also what every assignment stored before this migration means.
ALTER TABLE assignments ADD COLUMN tracking TEXT
  CHECK (tracking IN ('reps', 'hold', 'timed', 'none'));
