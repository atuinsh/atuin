-- A reader uses the published index only in the projection that produced it. An empty
-- table means that search has to read the projection while the daemon builds the index.
CREATE TABLE search_commit (
    id INTEGER PRIMARY KEY CHECK (id = 0),
    directory TEXT NOT NULL,
    version TEXT NOT NULL,
    generation INTEGER NOT NULL,
    through_seq INTEGER NOT NULL
);

-- Only the most recent change of each session matters. A rename or new branch after
-- through_seq overrides the indexed session until the next commit.
CREATE TABLE session_terms (
    session INTEGER PRIMARY KEY,
    changed INTEGER NOT NULL,
    meta TEXT NOT NULL
);
CREATE INDEX session_terms_changed ON session_terms (changed);

-- Recover the historical directory, model and branch values once. A subsequent release
-- can rebuild the index directly from the projection, including these small summaries.
WITH recorded AS MATERIALIZED (
    SELECT DISTINCT session, cwd, git_branch, model FROM messages
), terms AS (
    SELECT session, i.value AS value FROM recorded r JOIN interned i ON i.id = r.cwd
    UNION SELECT session, i.value FROM recorded r JOIN interned i ON i.id = r.git_branch
    UNION SELECT session, i.value FROM recorded r JOIN interned i ON i.id = r.model
    UNION SELECT id, cwd FROM sessions
    UNION SELECT id, git_branch FROM sessions
    UNION SELECT id, model FROM sessions
), summaries AS (
    SELECT session, group_concat(value, char(10) ORDER BY value) AS meta
    FROM terms WHERE value IS NOT NULL AND value != '' GROUP BY session
)
INSERT INTO session_terms(session, changed, meta)
SELECT s.id, (SELECT coalesce(max(seq), 1) FROM messages), coalesce(m.meta, '')
FROM sessions s LEFT JOIN summaries m ON m.session = s.id;

DROP TABLE messages_fts;
DROP TABLE sessions_fts;
