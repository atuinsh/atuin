-- Index the messages again, now that a call that writes files is indexed by their paths and not
-- by what it writes into them.
--
-- A contentless index can't be rebuilt in place, so this makes a new one, the same as the old.
-- As in migration 10, `search_index_ready = 0` makes the next start fill it from the stored
-- messages.
DROP TABLE messages_fts;

CREATE VIRTUAL TABLE messages_fts USING fts5(
    body,
    tokenize = 'unicode61',
    prefix = '2 3',
    content = '',
    contentless_delete = 1
);

UPDATE projection_state
SET search_index_ready = CASE
    WHEN EXISTS (SELECT 1 FROM sessions LIMIT 1) THEN 0
    ELSE 1
END
WHERE id = 0;
