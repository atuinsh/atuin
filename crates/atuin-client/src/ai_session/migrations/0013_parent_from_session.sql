-- A message's parent is its session's, which `sessions` already holds, so readers take it from
-- there and every row stops storing a copy. A generated column must go before the column it reads.
ALTER TABLE messages DROP COLUMN parent_session_id;
ALTER TABLE messages DROP COLUMN parent_session_key;
ALTER TABLE messages DROP COLUMN parent_harness;
