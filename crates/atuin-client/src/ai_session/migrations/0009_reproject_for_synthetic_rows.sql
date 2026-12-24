-- Replay skipped Claude Code rows atuin wrote itself with a synthetic id and no parent (a thread
-- continued from another harness), taking them for `api-request-blob` rows, and a replay never
-- revisits a record behind its watermark. Builds that already ran migration 8 kept them out, so
-- empty the projection again and let the next reprojection rebuild it with them.
INSERT INTO messages_fts (messages_fts) VALUES ('delete-all');
DELETE FROM messages;
DELETE FROM calls;
DELETE FROM regrouped;
DELETE FROM sessions;
DELETE FROM reproject_watermark;
UPDATE projection_state SET generation = generation + 1;
