-- Preserve the thread id when its earliest copy disappears. A deleted directory change
-- leaves a point in time after which capture needs an explicit directory again.
ALTER TABLE deleted_messages ADD COLUMN atuin_id BLOB;
ALTER TABLE deleted_messages ADD COLUMN cwd_at INTEGER;
CREATE INDEX deleted_directory_changes ON deleted_messages(harness, session_id, cwd_at)
    WHERE cwd_at IS NOT NULL;

-- When a parent changes, the remaining rows decide the relationship after a deletion.
ALTER TABLE messages ADD COLUMN parent_kind INTEGER;
