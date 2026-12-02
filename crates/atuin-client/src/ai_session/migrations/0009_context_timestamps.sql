-- The timestamp of the row each context column and the preview came from, as `last_reply_at` is
-- for `last_reply`: rows arrive out of timestamp order (a reprojection replays one host's records
-- at a time), so a session keeps the newest row's cwd, branch and model, and the oldest preview,
-- whatever order they were stored in.
ALTER TABLE sessions ADD COLUMN cwd_at INTEGER;
ALTER TABLE sessions ADD COLUMN git_branch_at INTEGER;
ALTER TABLE sessions ADD COLUMN model_at INTEGER;
ALTER TABLE sessions ADD COLUMN preview_at INTEGER;

-- Sessions already stored took whichever row came last, so empty the projection (as migrations
-- 5 to 8 do) and let the next reprojection rebuild it from the record store.
INSERT INTO messages_fts (messages_fts) VALUES ('delete-all');
DELETE FROM messages;
DELETE FROM calls;
DELETE FROM regrouped;
DELETE FROM sessions;
DELETE FROM reproject_watermark;
UPDATE projection_state SET generation = generation + 1;
