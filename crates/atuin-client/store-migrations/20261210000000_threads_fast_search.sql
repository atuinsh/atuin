-- The tables that the thread search index is built from, and that tell a search what the index
-- covers. The daemon builds the index in the `store.db.search` directory beside the database.
--
-- `msg_meta` holds the session, role and content blocks of each message whose body holds text,
-- keyed by `thread_messages.seq`. The index holds the body of each of these messages, and search
-- reads these columns without touching the wide `thread_messages` rows.
CREATE TABLE msg_meta (
    seq INTEGER PRIMARY KEY,
    session INTEGER NOT NULL,
    role INTEGER NOT NULL,
    blocks INTEGER NOT NULL
);

CREATE INDEX msg_meta_session ON msg_meta (session);

-- The directories, branches and models that the messages of each session recorded, with the
-- `seq` of the message that last changed them or the title of the session. A search reads the
-- current title and values of a session that changed after the last message that the index
-- covers.
CREATE TABLE session_terms (
    session INTEGER PRIMARY KEY,
    changed INTEGER NOT NULL,
    meta TEXT NOT NULL
);

CREATE INDEX session_terms_changed ON session_terms (changed);

-- The index that the daemon published last. A search uses the index only if the index was built
-- for the current `threads_search_generation`, and reads the messages after `through_seq` from
-- the tables. An empty table means that search reads every message while the daemon builds the
-- index.
CREATE TABLE search_commit (
    id INTEGER PRIMARY KEY CHECK (id = 0),
    directory TEXT NOT NULL,
    version TEXT NOT NULL,
    generation INTEGER NOT NULL,
    through_seq INTEGER NOT NULL
);

-- Whether the search tables cover every stored thread. The daemon rebuilds the derived thread
-- tables at startup when the tables don't.
ALTER TABLE store_meta ADD COLUMN threads_search_index_ready INTEGER NOT NULL DEFAULT 0;

-- Rises when the search tables are rebuilt, which makes the daemon build a new search index.
ALTER TABLE store_meta ADD COLUMN threads_search_generation INTEGER NOT NULL DEFAULT 0;

UPDATE store_meta
SET
    threads_search_index_ready = NOT EXISTS (SELECT 1 FROM sessions),
    threads_schema_version = 2
WHERE id = 0;
