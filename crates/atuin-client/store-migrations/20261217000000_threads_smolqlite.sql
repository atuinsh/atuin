-- Message content moves from per-row zstd into smolqlite, which packs the rows of a session into
-- shared zstd chunks. One message compresses poorly on its own, and the messages of a session
-- repeat each other.
--
-- `content` becomes a generated column that reads each row from its chunk. Writers write rows to
-- `content_inline`, where the rows stay until `smolqlite_service` packs them. A session is packed
-- into 256 KiB chunks once it has gone an hour without a new message, and it's repacked into 1 MiB
-- chunks after a week. `seq` is the rowid, so smolqlite takes (session, seq) as unique without
-- another index.
SELECT smolqlite_column('thread_messages', 'content', '{
  "group": "session",
  "order": "seq",
  "tiers": [
    {"idle_time_ms": 3600000, "chunk_size_bytes": 262144, "level": 3},
    {"idle_time_ms": 604800000, "chunk_size_bytes": 1048576, "level": 9}
  ]
}');

-- smolqlite counts idle time from its own `smolqlite_service` calls, so it would treat every message
-- that is already here as new. Record a call from a week ago that saw them all, so that later
-- calls treat each session that gets no new message as a week idle.
INSERT INTO _smolqlite_1_checkpoints (time_ms, counter)
SELECT (unixepoch() - 604800) * 1000, max(seq) FROM thread_messages HAVING max(seq) IS NOT NULL;

-- The rows below `threads_content_z_below` can still hold per-row zstd content in `content_z`.
-- Maintenance moves that content into `content_inline` in batches, so that smolqlite can pack it.
-- Each batch lowers the bound.
ALTER TABLE store_meta ADD COLUMN threads_content_z_below INTEGER NOT NULL DEFAULT 0;

-- If the table holds messages, maintenance packs every message and then compacts the store once,
-- because packing frees most of the space that the messages held. The flag stays set until that
-- compaction succeeds.
ALTER TABLE store_meta ADD COLUMN threads_compaction_pending INTEGER NOT NULL DEFAULT 0;

UPDATE store_meta
SET
    threads_content_z_below = coalesce((SELECT max(seq) + 1 FROM thread_messages), 0),
    threads_compaction_pending = EXISTS (SELECT 1 FROM thread_messages),
    threads_schema_version = 3
WHERE id = 0;
