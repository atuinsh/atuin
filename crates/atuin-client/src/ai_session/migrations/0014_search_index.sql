-- What `messages_fts` and `msg_meta` hold of each message, as `SearchIndex` bits: what the
-- daemon's `threads.search_index` said when they were last rebuilt. Before the setting, they held
-- every message's text and reasoning and every tool call, subagents' too, which are bits 1, 2, 4,
-- 8 and 16.
ALTER TABLE projection_state ADD COLUMN search_index INTEGER NOT NULL DEFAULT 31;
-- What the next rebuild indexes, when the daemon set another value. NULL keeps `search_index`. The
-- rebuild moves it into `search_index` as it commits, so search reads what the index holds.
ALTER TABLE projection_state ADD COLUMN search_index_next INTEGER;
