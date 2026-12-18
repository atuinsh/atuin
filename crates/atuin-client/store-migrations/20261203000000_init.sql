-- The schema of `store.db`, the single local store of every record tag.
--
-- `store.db` is created by importing `records.db`, which earlier versions used. The import copies
-- every row of the old `store` table into the log table `store`, and the ciphertext of each row
-- into `legacy_store_payloads`. The import converts each id and host from hyphenated UUID text to
-- UUID bytes. `records.db` stays as it was.
--
-- Every column that holds a record id holds the 16 bytes of the record's UUID, so that the tables
-- of each tag join `store` on equal types.

-- The hosts of the logged records. A log row refers to its host by `id`, so that each row of
-- `store` and of its indexes holds a small integer in place of the host's UUID.
CREATE TABLE record_hosts (
    id INTEGER PRIMARY KEY,
    -- The 16 bytes of the host's UUID.
    host BLOB NOT NULL UNIQUE
);

-- The tags of the logged records, which a log row refers to by `id`. Records of tags that this
-- build doesn't know are logged too, so the table holds any tag that a record carries.
CREATE TABLE record_tags (
    id INTEGER PRIMARY KEY,
    tag TEXT NOT NULL UNIQUE
);

-- The record log: one row per record that this machine created, downloaded, or imported.
-- A record's payload lives in the table of its tag, keyed by the record's id.
--
-- A write inserts the row's host into `record_hosts` and the row's tag into `record_tags` if they
-- are missing, in the transaction of the log row. A read of one series looks up the ids of the
-- series' host and tag, so that `record_uniq` serves it.
CREATE TABLE store (
    -- The 16 bytes of the record's UUID.
    id BLOB NOT NULL PRIMARY KEY,
    -- The record's index in its `(host, tag)` series.
    idx INTEGER,
    -- The `record_hosts.id` of the record's host.
    host INTEGER NOT NULL,
    -- The `record_tags.id` of the record's tag.
    tag INTEGER NOT NULL,
    timestamp INTEGER NOT NULL,
    version TEXT NOT NULL,
    -- Why the record has no decoded payload, if it has none. For example, `unknown_version`.
    skipped TEXT
);

CREATE UNIQUE INDEX record_uniq ON store (host, tag, idx);
-- `all_tagged` and `len_tag` select by tag ordered by timestamp.
CREATE INDEX idx_store_tag_timestamp ON store (tag, timestamp);
CREATE INDEX idx_store_skipped ON store (skipped) WHERE skipped IS NOT NULL;

-- The ciphertext of imported records that are not decoded yet. A decode that skips a record
-- deletes the record's ciphertext, so that a retry deletes the skipped row and sync downloads the
-- record again.
CREATE TABLE legacy_store_payloads (
    record_id BLOB NOT NULL PRIMARY KEY,
    data BLOB NOT NULL,
    cek BLOB NOT NULL
);

CREATE TABLE store_meta (
    id INTEGER PRIMARY KEY CHECK (id = 0),
    -- `unknown_version` rows are retried when this build's decode fingerprint changes.
    last_decode_fingerprint TEXT,
    last_key_id TEXT,
    -- The id of the key that the remote's records have confirmed. Sync uploads only under this
    -- key, or under a key that a probe of the remote confirms.
    verified_key_id TEXT,
    threads_schema_version INTEGER NOT NULL DEFAULT 1,
    threads_revision INTEGER NOT NULL DEFAULT 0,
    -- Every operation that queues retries takes a new generation from here and stamps the
    -- generation on its `retry_series` rows.
    retry_generation INTEGER NOT NULL DEFAULT 0,
    -- Whether the rows of the legacy `history.db` were imported.
    history_db_imported INTEGER NOT NULL DEFAULT 0,
    -- Whether the checkpoints of the legacy threads databases were imported.
    threads_dbs_imported INTEGER NOT NULL DEFAULT 0
);

INSERT INTO store_meta (id) VALUES (0);

-- A download pass clears a `retry_series` row only if the row still holds the generation that the
-- pass observed before downloading. `host` and `tag` hold the ids of the series' host and tag in
-- `record_hosts` and `record_tags`, as `store` does.
CREATE TABLE retry_series (
    host INTEGER NOT NULL,
    tag INTEGER NOT NULL,
    generation INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (host, tag)
);

-- For each series that a retry deleted rows from, the index after the highest index that the
-- series held before the deletion. Appends never allocate an index below it, because the server
-- already holds the deleted indexes. `host` and `tag` hold the ids of the series' host and tag in
-- `record_hosts` and `record_tags`, as `store` does.
CREATE TABLE series_high_water (
    host INTEGER NOT NULL,
    tag INTEGER NOT NULL,
    next_idx INTEGER NOT NULL,
    PRIMARY KEY (host, tag)
);

-- Sessions use an INTEGER PRIMARY KEY so VACUUM preserves rowids.
-- `thread_messages.session` references `sessions.id`, and `messages_fts` is keyed by
-- `thread_messages.seq`.
CREATE TABLE sessions (
    id INTEGER PRIMARY KEY,
    harness INTEGER NOT NULL,
    session_id TEXT NOT NULL,
    -- The `AtuinSessionId` that identifies this session across hosts and harnesses.
    atuin_id BLOB NOT NULL,
    parent_harness INTEGER,
    parent_session_id TEXT,
    -- Encoded `ParentKind` discriminant: 0 is subagent, 1 is fork, and 2 is continuation.
    parent_kind INTEGER,
    -- The top-most stored ancestor that this session groups under, following parent or copy links.
    root_harness INTEGER,
    root_session_id TEXT,
    -- The lowest-ranked parentless session that shares a harness-given call turn id with this
    -- session.
    copy_of_session_id TEXT,
    cwd TEXT,
    git_branch TEXT,
    model TEXT,
    -- The host that captured the earliest row of this session.
    host_id TEXT,
    started_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    message_count INTEGER NOT NULL DEFAULT 0,
    -- Usage attributed to this session from its ungrouped rows and the calls that it owns.
    usage_input INTEGER NOT NULL DEFAULT 0,
    usage_output INTEGER NOT NULL DEFAULT 0,
    usage_cache_read INTEGER NOT NULL DEFAULT 0,
    usage_cache_write INTEGER NOT NULL DEFAULT 0,
    usage_reasoning INTEGER NOT NULL DEFAULT 0,
    -- The newest title and its `TitleSource` discriminant: 0 summary, 1 generated, 2 named,
    -- 3 agent.
    title TEXT,
    title_source INTEGER,
    preview TEXT,
    -- The most recent assistant reply and its timestamp so out-of-order arrivals stay ordered.
    last_reply TEXT,
    last_reply_at INTEGER,
    UNIQUE (harness, session_id)
);

CREATE INDEX sessions_harness_updated_at ON sessions (harness, updated_at);
CREATE INDEX sessions_updated_at ON sessions (updated_at);
CREATE INDEX sessions_root ON sessions (root_harness, root_session_id);
CREATE INDEX sessions_parent ON sessions (parent_harness, parent_session_id);
CREATE INDEX sessions_copy_of ON sessions (harness, copy_of_session_id)
WHERE copy_of_session_id IS NOT NULL;

-- Interned strings that repeat across many message rows, including roles, directories, branches,
-- models, providers, and hosts.
CREATE TABLE interned (
    id INTEGER PRIMARY KEY,
    value TEXT NOT NULL UNIQUE
);

-- The session values that a message carried when it was captured. Every message repeats them,
-- so the messages that carried the same values share one row.
CREATE TABLE session_snapshots (
    id INTEGER PRIMARY KEY,
    -- The raw 16-byte `AtuinSessionId`.
    atuin_id BLOB,
    parent_harness INTEGER,
    parent_session_id TEXT,
    -- Encoded `ParentKind` discriminant: 0 is subagent, 1 is fork, and 2 is continuation.
    parent_kind INTEGER,
    title TEXT,
    -- Encoded `TitleSource` discriminant.
    title_source INTEGER
);

-- The writer finds a snapshot by all of its values. A UNIQUE constraint treats NULLs as distinct
-- and would accept two equal snapshots, so the writer looks a snapshot up before it adds one.
CREATE INDEX session_snapshots_values ON session_snapshots (
    atuin_id, title, parent_session_id, parent_harness, parent_kind, title_source
);

-- The ids that harnesses gave model calls. The rows that a call is split into, and the copies of
-- the call in other sessions, share one row.
CREATE TABLE turn_ids (
    id INTEGER PRIMARY KEY,
    value TEXT NOT NULL UNIQUE
);

-- Lossless storage for decoded `ai-session` message records, with one row per decoded record.
-- When multiple hosts copy the same `(session, source_id)`, one row sets `canonical = 1` for
-- derived aggregates and queries. Duplicate copies set `canonical = 0` and can point
-- `content_ref` at the canonical row's `seq`.
CREATE TABLE thread_messages (
    seq INTEGER PRIMARY KEY,
    record_id BLOB NOT NULL UNIQUE,
    -- Set when the message payload's `id` differs from the record envelope's `record_id`.
    msg_id BLOB,
    canonical INTEGER NOT NULL,
    -- References the canonical row's `seq` when a duplicate copy shares identical content.
    content_ref INTEGER,
    harness INTEGER NOT NULL,
    session INTEGER NOT NULL,
    -- The message's `source_id` and `parent_source_id` as `IdKey` stores them: a UUID in its
    -- canonical text form as its 16 bytes, and any other id as text.
    source_key TEXT NOT NULL,
    -- The `session_snapshots` row of the session values that this message carried, or NULL when
    -- the message carried none of them.
    snapshot INTEGER,
    parent_source_key TEXT,
    -- Clamped Unix milliseconds for session ordering and query filters.
    timestamp INTEGER NOT NULL,
    -- Exact `jiff::Timestamp` seconds and subsecond nanoseconds for lossless re-encoding.
    timestamp_sec INTEGER NOT NULL,
    timestamp_nsec INTEGER NOT NULL,
    -- Interned id of the JSON-encoded `Role`.
    role INTEGER NOT NULL,
    content TEXT NOT NULL,
    content_z BLOB,
    -- Interned ids for path, branch, model, and provider strings.
    cwd INTEGER,
    git_branch INTEGER,
    model INTEGER,
    provider INTEGER,
    -- Per-row usage counts, clamped to `MAX_ROW_TOKENS` and nullable to separate `None` from `0`.
    usage_input INTEGER,
    usage_output INTEGER,
    usage_cache_read INTEGER,
    usage_cache_write INTEGER,
    usage_reasoning INTEGER,
    -- JSON object holding exact `u64` usage values when any count exceeds `MAX_ROW_TOKENS`.
    usage_overflow TEXT,
    -- Distinguishes an absent `Usage` from a present `Usage` whose fields are all `None`.
    usage_present INTEGER NOT NULL DEFAULT 0,
    stop_reason TEXT,
    -- The `turn_ids` row of the model call that this message came from.
    turn INTEGER,
    title_change TEXT,
    -- Interned id of the hyphenated capturing host UUID.
    host INTEGER,
    -- `ContentBlocks` bit set classifying the content blocks that this message holds.
    blocks INTEGER NOT NULL DEFAULT 0,
    -- The ids as the harness gave them. Each CHECK refuses a UUID in its canonical text form as
    -- text, so that every id has one stored form.
    source_id TEXT GENERATED ALWAYS AS (
        CASE typeof(source_key)
            WHEN 'blob' THEN lower(
                substr(hex(source_key), 1, 8) || '-' || substr(hex(source_key), 9, 4) || '-'
                || substr(hex(source_key), 13, 4) || '-' || substr(hex(source_key), 17, 4) || '-'
                || substr(hex(source_key), 21)
            )
            ELSE source_key
        END
    ) VIRTUAL CONSTRAINT source_key_packed CHECK (
        typeof(source_key) = 'blob'
        OR source_key NOT GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
    ),
    parent_source_id TEXT GENERATED ALWAYS AS (
        CASE typeof(parent_source_key)
            WHEN 'blob' THEN lower(
                substr(hex(parent_source_key), 1, 8) || '-' || substr(hex(parent_source_key), 9, 4)
                || '-' || substr(hex(parent_source_key), 13, 4) || '-'
                || substr(hex(parent_source_key), 17, 4) || '-' || substr(hex(parent_source_key), 21)
            )
            ELSE parent_source_key
        END
    ) VIRTUAL CONSTRAINT parent_source_key_packed CHECK (
        typeof(parent_source_key) = 'blob'
        OR parent_source_key NOT GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
    )
);

CREATE UNIQUE INDEX thread_messages_canonical_session_source
    ON thread_messages (session, source_key)
    WHERE canonical = 1;
CREATE INDEX thread_messages_session_timestamp
    ON thread_messages (session, timestamp)
    WHERE canonical = 1;
CREATE INDEX thread_messages_harness_turn_session
    ON thread_messages (harness, turn, session)
    WHERE canonical = 1;

-- One model call counted once per scope and attributed to one owning session.
CREATE TABLE calls (
    harness INTEGER NOT NULL,
    turn_id TEXT NOT NULL,
    scope TEXT NOT NULL,
    session_id TEXT NOT NULL,
    usage_input INTEGER NOT NULL,
    usage_output INTEGER NOT NULL,
    usage_cache_read INTEGER NOT NULL,
    usage_cache_write INTEGER NOT NULL,
    usage_reasoning INTEGER NOT NULL,
    PRIMARY KEY (harness, turn_id, scope)
);

-- Sessions whose root changed during a transaction so scoped calls can be re-attributed.
CREATE TABLE regrouped (session INTEGER PRIMARY KEY);

CREATE TRIGGER sessions_regrouped AFTER UPDATE OF root_harness, root_session_id ON sessions
WHEN OLD.root_harness IS NOT NEW.root_harness OR OLD.root_session_id IS NOT NEW.root_session_id
BEGIN
    INSERT OR IGNORE INTO regrouped (session) VALUES (NEW.id);
END;

CREATE TABLE checkpoints (
    harness INTEGER NOT NULL,
    session_id TEXT NOT NULL,
    "offset" INTEGER NOT NULL,
    digest INTEGER NOT NULL,
    PRIMARY KEY (harness, session_id)
);

-- Contentless FTS5 index keyed by `thread_messages.seq`. Storing only the inverted index keeps
-- search data small alongside the zstd-compressed `thread_messages.content_z` payloads.
CREATE VIRTUAL TABLE messages_fts USING fts5(
    title,
    body,
    tokenize = 'unicode61',
    content = '',
    contentless_delete = 1
);

CREATE TABLE kv_ops (
    record_id BLOB NOT NULL PRIMARY KEY,
    namespace TEXT NOT NULL,
    key TEXT NOT NULL,
    value TEXT
);

CREATE INDEX idx_kv_ops_ns_key ON kv_ops (namespace, key);

CREATE TABLE script_ops (
    record_id BLOB NOT NULL PRIMARY KEY,
    op INTEGER NOT NULL,
    script_id TEXT NOT NULL,
    name TEXT,
    description TEXT,
    shebang TEXT,
    tags_json TEXT,
    script TEXT
);

CREATE INDEX idx_script_ops_script_id ON script_ops (script_id);

CREATE TABLE dotfiles_alias_ops (
    record_id BLOB NOT NULL PRIMARY KEY,
    op INTEGER NOT NULL,
    name TEXT NOT NULL,
    value TEXT
);

CREATE TABLE dotfiles_var_ops (
    record_id BLOB NOT NULL PRIMARY KEY,
    op INTEGER NOT NULL,
    name TEXT NOT NULL,
    value TEXT,
    export INTEGER
);

-- Decoded `history` create payloads, keyed by `store.id`, and live commands without a record.
--
-- Live history is a flag on `history_entries`, so that store.db keeps each command once. An entry
-- with a NULL `record_id` is a live command without a record. For example, `history start` writes
-- such an entry when the daemon doesn't answer.
--
-- The `command`, `cwd`, `intent`, and `session` columns are blanked when a matching delete arrives,
-- so that deleted command text is removed from disk.
CREATE TABLE history_entries (
    record_id BLOB UNIQUE,
    history_id TEXT NOT NULL,
    live INTEGER NOT NULL,
    timestamp INTEGER NOT NULL,
    duration INTEGER NOT NULL,
    exit INTEGER NOT NULL,
    command TEXT NOT NULL,
    -- The `CommandHash` of `command`. The lookups of a command search an index of the hash, which
    -- takes a small part of the space that an index of the command would take.
    command_hash INTEGER NOT NULL,
    cwd TEXT NOT NULL,
    session TEXT NOT NULL,
    hostname TEXT NOT NULL,
    deleted_at INTEGER,
    author TEXT NOT NULL,
    intent TEXT,
    shell TEXT,
    author_kind INTEGER
);

CREATE INDEX idx_history_entries_history_id ON history_entries (history_id);

-- The lookup for a live entry that conflicts with a write must see deleted entries, and some reads
-- include deleted history, so this index keeps every live entry.
CREATE INDEX idx_history_live_timestamp ON history_entries (timestamp) WHERE live = 1;

-- The reads that skip deleted history use indexes that hold only the live entries without a
-- `deleted_at`. For example, search and the history count use these indexes. An index that is
-- partial on `live = 1` alone holds the deleted entries too, so a read through that index loads
-- each entry to test `deleted_at`.
--
-- A lookup of a command compares `command` as well as `command_hash`, so that two commands with
-- equal hashes stay apart.
CREATE INDEX idx_history_active_command_hash_timestamp
    ON history_entries (command_hash, timestamp) WHERE live = 1 AND deleted_at IS NULL;
CREATE INDEX idx_history_active_timestamp
    ON history_entries (timestamp) WHERE live = 1 AND deleted_at IS NULL;
CREATE INDEX idx_history_active_session_timestamp
    ON history_entries (session, timestamp) WHERE live = 1 AND deleted_at IS NULL;
CREATE INDEX idx_history_active_cwd_timestamp
    ON history_entries (cwd, timestamp) WHERE live = 1 AND deleted_at IS NULL;
CREATE INDEX idx_history_active_hostname_timestamp
    ON history_entries (lower(hostname), timestamp) WHERE live = 1 AND deleted_at IS NULL;

CREATE VIEW history AS
SELECT history_id AS id, timestamp, duration, exit, command, command_hash, cwd, session, hostname,
       deleted_at, author, intent, shell, author_kind
FROM history_entries
WHERE live = 1;

-- Decoded `history` delete payloads, keyed by `store.id`.
CREATE TABLE history_deletes (
    record_id BLOB NOT NULL PRIMARY KEY,
    history_id TEXT NOT NULL
);

CREATE INDEX idx_history_deletes_history_id
    ON history_deletes (history_id);

-- Decoded `packfile` manifest payloads, keyed by `store.id`.
CREATE TABLE packfile_manifests (
    record_id BLOB NOT NULL PRIMARY KEY,
    host TEXT NOT NULL,
    tag TEXT NOT NULL,
    start_idx INTEGER NOT NULL,
    end_idx INTEGER NOT NULL
);

CREATE INDEX idx_packfile_manifests_host_tag
    ON packfile_manifests (host, tag, start_idx);
