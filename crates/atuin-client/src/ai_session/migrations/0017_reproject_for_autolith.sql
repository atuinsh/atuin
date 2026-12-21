-- Builds from before Autolith read its records as an unknown harness (`HarnessKind::Unknown`),
-- and a replay never rewrites a row it already has. Migrations 5 through 9 emptied the whole
-- projection for a full rebuild; this one is targeted. It deletes only the rows of `Unknown`
-- sessions and forgets only the `ai-session` record-series watermarks of the hosts those sessions
-- came from, so the next reprojection replays those hosts' records (appending a row that is still
-- there is a no-op) while every other host's and tag's watermark stays. A session with no recorded
-- host cannot be tied to a series, so in that case every `ai-session` watermark is forgotten.
--
-- Migration 16 dropped `messages_fts` and `sessions_fts`, so the derived search rows to delete are
-- the sessions' `msg_meta` and `session_terms` rows. Bumping `projection_state.generation` makes
-- the published search index stale (its commit names the old generation), and the index worker
-- rebuilds it from the remaining projection. `messages` rows hold their session's harness, and
-- `regrouped` is a transient marker, so it is emptied.
CREATE TEMP TABLE autolith_going AS
SELECT id, host_id FROM sessions WHERE harness = 0;

CREATE TEMP TABLE autolith_unknown_ids AS
SELECT session_id FROM sessions WHERE id IN (SELECT id FROM autolith_going);

CREATE TEMP TABLE autolith_hosts AS
SELECT host_id AS host FROM autolith_going WHERE host_id IS NOT NULL
UNION
SELECT i.value AS host
FROM messages m JOIN interned i ON i.id = m.host
WHERE m.session IN (SELECT id FROM autolith_going) AND i.value IS NOT NULL;

CREATE TEMP TABLE autolith_hostless AS
SELECT (
    EXISTS (SELECT 1 FROM autolith_going WHERE host_id IS NULL)
    OR EXISTS (
        SELECT 1 FROM messages
        WHERE session IN (SELECT id FROM autolith_going) AND host IS NULL
    )
) AS flag;

DELETE FROM msg_meta WHERE session IN (SELECT id FROM autolith_going);
DELETE FROM session_terms WHERE session IN (SELECT id FROM autolith_going);
DELETE FROM messages WHERE session IN (SELECT id FROM autolith_going);
DELETE FROM calls WHERE (harness, session_id) IN (
    SELECT harness, session_id FROM sessions WHERE id IN (SELECT id FROM autolith_going)
);
DELETE FROM regrouped;
DELETE FROM sessions WHERE id IN (SELECT id FROM autolith_going);

-- A surviving session or row whose parent (or group root) was one of the Unknown sessions names
-- harness 0. Its parent replays as Autolith (13), and a link still naming 0 never joins it:
-- replaying the child's messages cannot repair the link either, because a duplicate row is
-- skipped. Relabel those links to Autolith; the root update fires the regrouped trigger, so the
-- groups and their content-derived calls are attributed again. A link to a parent that was
-- unknown only in its harness -- the child's own harness is known -- is repaired the same way.
UPDATE messages SET parent_harness = 13
WHERE parent_harness = 0
  AND parent_session_id IN (SELECT session_id FROM autolith_unknown_ids);

UPDATE sessions SET parent_harness = 13
WHERE parent_harness = 0
  AND parent_session_id IN (SELECT session_id FROM autolith_unknown_ids);

UPDATE sessions SET root_harness = 13
WHERE root_harness = 0
  AND root_session_id IN (SELECT session_id FROM autolith_unknown_ids);

DELETE FROM reproject_watermark
WHERE tag = 'ai-session'
  AND (
    EXISTS (SELECT 1 FROM autolith_hostless WHERE flag = 1)
    OR host IN (SELECT host FROM autolith_hosts)
  );

UPDATE projection_state SET generation = generation + 1
WHERE id = 0 AND EXISTS (SELECT 1 FROM autolith_going);

DROP TABLE autolith_hostless;
DROP TABLE autolith_hosts;
DROP TABLE autolith_unknown_ids;
DROP TABLE autolith_going;
