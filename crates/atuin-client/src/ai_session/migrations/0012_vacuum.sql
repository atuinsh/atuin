-- no-transaction
-- Give back the space that migration 11 freed when it packed the UUIDs into bytes.
--
-- VACUUM can't run inside a transaction, so it is a migration of its own, and the line above tells
-- sqlx to run it outside one. VACUUM needs room for a copy of the database. When it fails, sqlx
-- records nothing, so the next open runs it again.
VACUUM;

-- VACUUM wrote the whole database to the WAL. Give that space back too.
PRAGMA wal_checkpoint(TRUNCATE);
