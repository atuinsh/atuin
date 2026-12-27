-- A result can arrive after its call was deleted. A surviving call can reuse that id.
CREATE TABLE deleted_tool_calls (
    harness INTEGER NOT NULL,
    session_id TEXT NOT NULL,
    call_id TEXT NOT NULL,
    PRIMARY KEY (harness, session_id, call_id)
) WITHOUT ROWID;
