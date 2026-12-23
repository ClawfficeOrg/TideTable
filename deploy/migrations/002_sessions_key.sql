-- 002_sessions_key.sql: one session row per agent and project, not per agent.
-- For a database made with the first 001_init.sql; harmless on one made with the current file.
-- Rows are presence only (the next heartbeat writes them again), so one without a slug is dropped.

BEGIN;
DELETE FROM sessions WHERE slug IS NULL;
ALTER TABLE sessions DROP CONSTRAINT IF EXISTS sessions_pkey;
ALTER TABLE sessions ALTER COLUMN slug SET NOT NULL;
ALTER TABLE sessions ADD CONSTRAINT sessions_pkey PRIMARY KEY (slug, agent_id);
COMMIT;
