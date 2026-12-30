-- `messages.id` is the id of the record a row came from. Nothing looks a row up by it: rows are
-- deduplicated by `(session, source_key)`, and readers only sort by it to break ties between rows
-- with the same timestamp. Its UNIQUE constraint kept an index that every append updated anyway.
-- The record store keeps record ids unique, and one record holds one message, so no constraint is
-- needed to keep them unique here.
--
-- SQLite cannot drop the index of a constraint, so this rebuilds the table without it. Every
-- column, `seq` included, is copied as it is: `messages_fts` and `msg_meta` refer to rows by
-- `seq`. The new table is written before the old one is freed, so the file grows by about the size
-- of `messages`, and keeps that space free inside it until it is vacuumed.
CREATE TABLE messages_new (
    seq INTEGER PRIMARY KEY,
    id BLOB NOT NULL,
    harness INTEGER NOT NULL,
    session INTEGER NOT NULL,
    source_key TEXT NOT NULL,
    parent_harness INTEGER,
    parent_session_key TEXT,
    parent_source_key TEXT,
    timestamp INTEGER NOT NULL,
    -- The role as its JSON (`interned`).
    role INTEGER NOT NULL,
    content TEXT NOT NULL,
    content_z BLOB,
    -- These and `host` are `interned` ids.
    cwd INTEGER,
    git_branch INTEGER,
    model INTEGER,
    -- The usage this row reported, as the harness reported it. Every row of one model call may
    -- repeat (or grow) the same figures, so these are never summed directly: see `calls`.
    usage_input INTEGER NOT NULL DEFAULT 0,
    usage_output INTEGER NOT NULL DEFAULT 0,
    usage_cache_read INTEGER NOT NULL DEFAULT 0,
    usage_cache_write INTEGER NOT NULL DEFAULT 0,
    -- Reasoning tokens, part of output; NULL when the row did not break them out.
    usage_reasoning INTEGER,
    -- Distinguishes "no usage reported" from "zero tokens".
    usage_present INTEGER NOT NULL DEFAULT 0,
    stop_reason TEXT,
    -- The model call this row came from; groups the rows one response is split into, across
    -- every session a harness copied them into.
    turn_id TEXT,
    -- The title the row's own line set or cleared (JSON TitleChange), replayed on resume.
    title_change TEXT,
    -- The host the row was captured on (the record's host id, hyphenated), for the host filter
    -- and to tell a session recorded elsewhere from a local one.
    host INTEGER,
    -- Which kinds of content block the row holds (`ContentBlocks`).
    blocks INTEGER NOT NULL DEFAULT 0,
    -- Who served the row's model (an `interned` id).
    provider INTEGER,
    -- The ids as text, as migration 11 presents them.
    source_id TEXT GENERATED ALWAYS AS (
        CASE typeof(source_key)
            WHEN 'blob' THEN lower(substr(hex(source_key), 1, 8) || '-' || substr(hex(source_key), 9, 4)
                || '-' || substr(hex(source_key), 13, 4) || '-' || substr(hex(source_key), 17, 4) || '-'
                || substr(hex(source_key), 21))
            ELSE source_key
        END
    ) VIRTUAL CONSTRAINT source_key_packed CHECK (
        typeof(source_key) = 'blob'
        OR source_key NOT GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
    ),
    parent_source_id TEXT GENERATED ALWAYS AS (
        CASE typeof(parent_source_key)
            WHEN 'blob' THEN lower(substr(hex(parent_source_key), 1, 8) || '-'
                || substr(hex(parent_source_key), 9, 4) || '-' || substr(hex(parent_source_key), 13, 4)
                || '-' || substr(hex(parent_source_key), 17, 4) || '-'
                || substr(hex(parent_source_key), 21))
            ELSE parent_source_key
        END
    ) VIRTUAL CONSTRAINT parent_source_key_packed CHECK (
        typeof(parent_source_key) = 'blob'
        OR parent_source_key NOT GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
    ),
    parent_session_id TEXT GENERATED ALWAYS AS (
        CASE typeof(parent_session_key)
            WHEN 'blob' THEN lower(substr(hex(parent_session_key), 1, 8) || '-'
                || substr(hex(parent_session_key), 9, 4) || '-'
                || substr(hex(parent_session_key), 13, 4) || '-'
                || substr(hex(parent_session_key), 17, 4) || '-' || substr(hex(parent_session_key), 21))
            ELSE parent_session_key
        END
    ) VIRTUAL CONSTRAINT parent_session_key_packed CHECK (
        typeof(parent_session_key) = 'blob'
        OR parent_session_key NOT GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
    ),
    UNIQUE (session, source_key)
);

INSERT INTO messages_new (
    seq, id, harness, session, source_key, parent_harness, parent_session_key, parent_source_key,
    timestamp, role, content, content_z, cwd, git_branch, model, usage_input, usage_output,
    usage_cache_read, usage_cache_write, usage_reasoning, usage_present, stop_reason, turn_id,
    title_change, host, blocks, provider
)
SELECT
    seq, id, harness, session, source_key, parent_harness, parent_session_key, parent_source_key,
    timestamp, role, content, content_z, cwd, git_branch, model, usage_input, usage_output,
    usage_cache_read, usage_cache_write, usage_reasoning, usage_present, stop_reason, turn_id,
    title_change, host, blocks, provider
FROM messages;

DROP TABLE messages;
ALTER TABLE messages_new RENAME TO messages;

CREATE INDEX messages_session_timestamp ON messages (session, timestamp);
CREATE INDEX messages_harness_turn_session ON messages (harness, turn_id, session);

-- Dropping the old table dropped its planner statistics too, and the pool only gathers them again
-- when it next closes a connection. Gather them now, as that does, so every query keeps its plan.
PRAGMA optimize;
