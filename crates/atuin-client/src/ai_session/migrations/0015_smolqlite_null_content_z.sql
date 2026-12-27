-- A database whose content smolqlite packs runs this and migration 14, and a database that
-- compresses each row alone runs neither (`ContentFormat`). That one keeps `content_z`, so this
-- gives both the same columns to read. The column is always NULL here and takes no space.
ALTER TABLE messages ADD COLUMN content_z BLOB GENERATED ALWAYS AS (NULL) VIRTUAL;
