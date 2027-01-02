-- A selector can match either a harness id or an Atuin id. SQLite needs an
-- index for both sides of the OR. Migration 22 covers the harness id.
CREATE INDEX sessions_atuin_id ON sessions (atuin_id);

-- Match the full listing order so that "latest" can stop at the first row.
DROP INDEX sessions_updated_at;
CREATE INDEX sessions_updated_at ON sessions (updated_at DESC, session_id);

-- Exclude roots so that ANALYZE measures the number of children per parent.
-- Otherwise the many NULL keys can make SQLite scan the table for each parent.
DROP INDEX sessions_parent;
CREATE INDEX sessions_parent ON sessions (parent_harness, parent_session_id)
WHERE parent_session_id IS NOT NULL;
