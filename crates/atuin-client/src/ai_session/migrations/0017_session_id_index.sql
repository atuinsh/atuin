-- `threads status`, `show` and `resume` resolve a harness session id to one session. Without this
-- index that lookup scans every captured session, which takes seconds once a store holds tens of
-- thousands of them, and the harness integrations resolve an id on every turn.
CREATE INDEX sessions_session_id ON sessions (session_id);
