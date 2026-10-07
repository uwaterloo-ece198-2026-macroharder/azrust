-- Azrust schema migration 04: device retirement.
-- Retired bands (lost/broken) stop authenticating but keep all history:
-- records, links, and assignments still reference the device row.
-- Active-device queries exclude retired rows explicitly.
ALTER TABLE devices ADD COLUMN retired_at TIMESTAMPTZ;
