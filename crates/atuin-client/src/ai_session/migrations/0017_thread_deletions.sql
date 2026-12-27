-- These keys also cover rows that arrive after their deletion, including a fresh import.
CREATE TABLE deleted_threads (
    harness INTEGER NOT NULL,
    session_id TEXT NOT NULL,
    PRIMARY KEY (harness, session_id)
) WITHOUT ROWID;

CREATE TABLE deleted_messages (
    harness INTEGER NOT NULL,
    session_id TEXT NOT NULL,
    source_id TEXT NOT NULL,
    parent_source_id TEXT,
    PRIMARY KEY (harness, session_id, source_id)
) WITHOUT ROWID;

-- Search identifies a message by seq. A deletion consumes a revision so that SQLite cannot
-- reuse a deleted tail's seq while a reader still has its postings. Each whole thread needs
-- only one pending removal, regardless of how many messages it held.
ALTER TABLE projection_state ADD COLUMN last_removal INTEGER NOT NULL DEFAULT 0;
CREATE VIEW thread_search_head AS
SELECT max(last_removal, (SELECT coalesce(max(seq), 0) FROM messages)) AS seq
FROM projection_state WHERE id = 0;

CREATE TABLE search_removals (
    changed INTEGER NOT NULL,
    session INTEGER NOT NULL,
    message INTEGER,
    PRIMARY KEY (changed, session)
) WITHOUT ROWID;
