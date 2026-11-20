-- Azrust schema migration 06: add 'admin' staff role.
-- Admins have full control over staff, roles, and password resets; instructors
-- run sessions and classes; volunteers have read-only floor-support access.
ALTER TABLE users DROP CONSTRAINT IF EXISTS users_role_check;
ALTER TABLE users ADD CONSTRAINT users_role_check
  CHECK (role IN ('admin', 'instructor', 'volunteer', 'participant'));
