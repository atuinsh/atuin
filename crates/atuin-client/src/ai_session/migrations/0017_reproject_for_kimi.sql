-- Older builds stored Kimi Code sessions as Unknown. Only the record store knows
-- which harness each Unknown record names. Queue those records in capture order
-- so replay can reach them below the watermarks and leave other sessions alone.
CREATE TABLE harness_replay (seq INTEGER PRIMARY KEY, id BLOB NOT NULL);
INSERT INTO harness_replay
SELECT seq, id FROM messages WHERE session IN (SELECT id FROM sessions WHERE harness = 0);

DELETE FROM msg_meta WHERE session IN (SELECT id FROM sessions WHERE harness = 0);
DELETE FROM session_terms WHERE session IN (SELECT id FROM sessions WHERE harness = 0);
DELETE FROM messages WHERE session IN (SELECT id FROM sessions WHERE harness = 0);
DELETE FROM calls WHERE harness = 0;
DELETE FROM regrouped WHERE session IN (SELECT id FROM sessions WHERE harness = 0);
DELETE FROM sessions WHERE harness = 0;

-- The published search index still refers to the old session and message ids.
UPDATE projection_state SET generation = generation + 1 WHERE EXISTS (SELECT 1 FROM harness_replay);
