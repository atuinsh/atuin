-- Message content moves from per-row zstd into smolqlite, which packs a session's rows into shared
-- zstd chunks: one message compresses poorly on its own, and a session's messages repeat each
-- other. `AiSessionDatabase::open` inflates every `content_z` into `content` before this runs, so
-- the column holds nothing.
ALTER TABLE messages DROP COLUMN content_z;

-- `content` becomes a generated column that reads the row from its chunk, and rows are written to
-- `content_inline`, where they stay until `smolqlite_service` packs them. A session is packed into
-- 256 KiB chunks once it has gone an hour without a new message, and repacked into 1 MiB chunks
-- after a week. `seq` is the rowid, so smolqlite takes (session, seq) as unique without another
-- index.
SELECT smolqlite_column('messages', 'content', '{
  "group": "session",
  "order": "seq",
  "tiers": [
    {"idle_time_ms": 3600000, "chunk_size_bytes": 262144, "level": 3},
    {"idle_time_ms": 604800000, "chunk_size_bytes": 1048576, "level": 9}
  ]
}');

-- smolqlite counts idle time from its own `smolqlite_service` calls, so it would take every message
-- that is already here for a new one. Record a call from a week ago that saw them all, so that the
-- next call packs them into both tiers.
INSERT INTO _smolqlite_1_checkpoints (time_ms, counter)
SELECT (unixepoch() - 604800) * 1000, max(seq) FROM messages HAVING max(seq) IS NOT NULL;
