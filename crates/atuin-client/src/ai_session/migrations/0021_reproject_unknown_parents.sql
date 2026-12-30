-- A known harness can continue a session whose harness was unknown. Replay the
-- child so the record supplies the parent's harness even when native ids collide.
INSERT INTO harness_replay
SELECT seq, id FROM messages WHERE session IN (SELECT id FROM sessions WHERE parent_harness = 0);

UPDATE projection_state SET generation = generation + 1
WHERE EXISTS (SELECT 1 FROM sessions WHERE parent_harness = 0);

DELETE FROM msg_meta WHERE session IN (SELECT id FROM sessions WHERE parent_harness = 0);
DELETE FROM session_terms WHERE session IN (SELECT id FROM sessions WHERE parent_harness = 0);
DELETE FROM messages WHERE session IN (SELECT id FROM sessions WHERE parent_harness = 0);
DELETE FROM calls WHERE (harness, session_id) IN (
    SELECT harness, session_id FROM sessions WHERE parent_harness = 0
);
DELETE FROM regrouped WHERE session IN (SELECT id FROM sessions WHERE parent_harness = 0);
DELETE FROM sessions WHERE parent_harness = 0;
