-- Index only the rows that came from a model call. Every lookup of a call's rows compares
-- `turn_id`, which SQLite takes to mean `turn_id IS NOT NULL`, so the rows without one only made the
-- index bigger.
DROP INDEX messages_harness_turn_session;
CREATE INDEX messages_harness_turn_session ON messages (harness, turn_id, session)
WHERE turn_id IS NOT NULL;
