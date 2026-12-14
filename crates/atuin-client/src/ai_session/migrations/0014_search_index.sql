-- What `messages_fts` and `msg_meta` hold of each message, as `SearchIndex` bits: what the
-- daemon's `threads.search_index` said when they were last rebuilt. Before the setting, they held
-- every message's text and reasoning, and every tool call, which are bits 1, 2, 4 and 8. The
-- daemon sets its own when it starts, and marks the index for a rebuild when it differs.
ALTER TABLE projection_state ADD COLUMN search_index INTEGER NOT NULL DEFAULT 15;
