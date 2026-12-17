-- Builds from before the Gemini app read its records as an unknown harness (`HarnessKind::Unknown`,
-- stored as 0), and a replay never rewrites a row it already has. This deletes only the sessions
-- that are grouped with an unknown one, and replays only the record series that hold their rows.
-- Every other session keeps its rows, and every other series keeps its watermark.
CREATE TEMP TABLE unknown_sessions AS
SELECT id, harness, session_id FROM sessions
WHERE harness = 0 OR parent_harness = 0 OR root_harness = 0;

-- The hosts that wrote the rows of those sessions. A row without a host can't name its series, so
-- such a row makes every series replay.
CREATE TEMP TABLE unknown_hosts AS
SELECT interned.value AS host FROM interned
WHERE interned.id IN (
    SELECT host FROM messages WHERE session IN (SELECT id FROM unknown_sessions)
)
UNION
SELECT host_id FROM sessions
WHERE id IN (SELECT id FROM unknown_sessions) AND host_id IS NOT NULL;

DELETE FROM reproject_watermark
WHERE host IN (SELECT host FROM unknown_hosts)
    OR EXISTS (
        SELECT 1 FROM messages
        WHERE host IS NULL AND session IN (SELECT id FROM unknown_sessions)
    );

DELETE FROM messages_fts
WHERE rowid IN (SELECT seq FROM msg_meta WHERE session IN (SELECT id FROM unknown_sessions));
DELETE FROM msg_meta WHERE session IN (SELECT id FROM unknown_sessions);
DELETE FROM sessions_fts WHERE rowid IN (SELECT id FROM unknown_sessions);
DELETE FROM messages WHERE session IN (SELECT id FROM unknown_sessions);
DELETE FROM calls WHERE (harness, session_id) IN (SELECT harness, session_id FROM unknown_sessions);
DELETE FROM regrouped WHERE session IN (SELECT id FROM unknown_sessions);
DELETE FROM sessions WHERE id IN (SELECT id FROM unknown_sessions);

UPDATE projection_state SET generation = generation + 1
WHERE EXISTS (SELECT 1 FROM unknown_sessions);

DROP TABLE unknown_hosts;
DROP TABLE unknown_sessions;
