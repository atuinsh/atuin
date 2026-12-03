-- Builds from before Antigravity read its records as an unknown harness (`HarnessKind::Unknown`),
-- and a replay never rewrites a row that it already has. Mark the records of the sessions that
-- name an unknown harness in their own rows or as their parent's harness. The next startup
-- recovery will forget those sessions and will replay only the marked records. See
-- `AiSessionStore::reload_marked`.
CREATE TABLE reload_records (id BLOB PRIMARY KEY);

INSERT OR IGNORE INTO reload_records (id)
SELECT id FROM messages
WHERE session IN (
    SELECT id FROM sessions WHERE harness = 0 OR parent_harness = 0
    UNION
    SELECT session FROM messages WHERE harness = 0 OR parent_harness = 0
);
