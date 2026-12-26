-- Split session metadata (title, cwd, git_branch, model) out of `messages_fts` into a compact
-- `sessions_fts` index, add prefix indexes (`2 3` on `messages_fts`, `1 2 3` on `sessions_fts`)
-- for instant search-as-you-type, skip indexing empty/tool-result-only messages, and store
-- lightweight `msg_meta` keyed by dense `messages.seq` so search never scans the multi-hundred-MB
-- `messages` blob table or evaluates O(N) full-corpus `bm25()`.
--
-- Unlike migrations 2 and 4-9, `sessions`, `messages`, `calls`, `interned`, and
-- `reproject_watermark` do not change. Keep them intact and mark `search_index_ready = 0` when
-- sessions exist so startup recovery backfills `sessions_fts`, `msg_meta`, and `messages_fts`
-- in place from `threads.db` in seconds instead of replaying `records.db`.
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

ALTER TABLE projection_state ADD COLUMN search_index_ready INTEGER NOT NULL DEFAULT 0;

UPDATE projection_state
SET search_index_ready = CASE
    WHEN EXISTS (SELECT 1 FROM sessions LIMIT 1) THEN 0
    ELSE 1
END
WHERE id = 0;
