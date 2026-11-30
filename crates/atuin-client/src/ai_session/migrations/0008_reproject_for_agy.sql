-- Builds from before Antigravity CLI read its records as an unknown harness
-- (`HarnessKind::Unknown`), and a replay never rewrites a row it already has, so empty the
-- projection (as migrations 5 to 7 did for Kiro, Hermes and Vibe) and let the next reprojection
-- rebuild it from the record store with Antigravity's rows named.
INSERT INTO messages_fts (messages_fts) VALUES ('delete-all');
DELETE FROM messages;
DELETE FROM calls;
DELETE FROM regrouped;
DELETE FROM sessions;
DELETE FROM reproject_watermark;
UPDATE projection_state SET generation = generation + 1;
