-- Splits thread search into a body index and a session index so that typing a query stays fast.
--
-- `messages_fts` indexes only message bodies, with prefix indexes for search-as-you-type, and
-- skips messages whose bodies are empty. `sessions_fts` indexes each session's title and its
-- directories, branches and models once. `msg_meta` holds the session, role and content blocks of
-- each indexed message, keyed by `thread_messages.seq`, so that search reads these columns without
-- touching the wide `thread_messages` rows.
DROP TABLE messages_fts;

CREATE VIRTUAL TABLE messages_fts USING fts5(
    body,
    tokenize = 'unicode61',
    prefix = '2 3',
    content = '',
    contentless_delete = 1
);

CREATE VIRTUAL TABLE sessions_fts USING fts5(
    title,
    meta,
    tokenize = 'unicode61',
    prefix = '1 2 3',
    content = '',
    contentless_delete = 1
);

CREATE TABLE msg_meta (
    seq INTEGER PRIMARY KEY,
    session INTEGER NOT NULL,
    role INTEGER NOT NULL,
    blocks INTEGER NOT NULL
);

CREATE INDEX msg_meta_session ON msg_meta (session);

-- Whether the search indexes cover every stored thread. The daemon rebuilds the derived thread
-- tables at startup when the indexes don't.
ALTER TABLE store_meta ADD COLUMN threads_search_index_ready INTEGER NOT NULL DEFAULT 0;

UPDATE store_meta
SET
    threads_search_index_ready = NOT EXISTS (SELECT 1 FROM sessions),
    threads_schema_version = 2
WHERE id = 0;
