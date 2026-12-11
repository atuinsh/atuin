-- Index the prefixes of message words at two characters alone. A typed search for a longer prefix
-- reads every word that starts with it from the index. On a sidecar of 1.5M messages, that took at
-- most 30 ms for a common three-character prefix, and the three-character index took 96 MiB.
--
-- A contentless index can't be rebuilt in place, so this makes a new one. As in migration 10,
-- `search_index_ready = 0` makes the next start fill it from the stored messages.
DROP TABLE messages_fts;

CREATE VIRTUAL TABLE messages_fts USING fts5(
    body,
    tokenize = 'unicode61',
    prefix = '2',
    content = '',
    contentless_delete = 1
);

UPDATE projection_state
SET search_index_ready = CASE
    WHEN EXISTS (SELECT 1 FROM sessions LIMIT 1) THEN 0
    ELSE 1
END
WHERE id = 0;
