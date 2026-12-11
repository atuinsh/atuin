-- Message content moves from per-row zstd into smolqlite, which packs a session's rows into shared
-- zstd chunks: one message compresses poorly on its own, and a session's messages repeat each
-- other. `AiSessionDatabase::open` inflates every `content_z` into `content` before this runs, so
-- the column holds nothing.
ALTER TABLE messages DROP COLUMN content_z;

-- `content` becomes a generated column that reads the row from its chunk, and rows are written to
-- `content_inline`, where they stay until `smolqlite_service` packs them. A session is packed into
-- 256 KiB chunks once it has gone an hour without a new message. The second tier asks for 1 MiB
-- chunks after a week, for when smolqlite repacks into later tiers. `seq` is the rowid, so
-- smolqlite takes (session, seq) as unique without another index.
SELECT smolqlite_column('messages', 'content', '{
  "group": "session",
  "order": "seq",
  "tiers": [
    {"idle_time_ms": 3600000, "chunk_size_bytes": 262144, "level": 3},
    {"idle_time_ms": 604800000, "chunk_size_bytes": 1048576, "level": 9}
  ]
}');
