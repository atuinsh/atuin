-- `calls` was a rowid table with a PRIMARY KEY, so SQLite stored each key twice: once in the row
-- and once in the index that enforced the key. Every statement on `calls` looks rows up by that
-- key or reads the whole table, and nothing reads its rowid. A WITHOUT ROWID table keeps its rows
-- in one b-tree ordered by the key, so each key is stored once.
--
-- SQLite cannot change how an existing table stores its rows, so this rebuilds it. The rows are
-- copied in key order, which fills each page of the new table instead of splitting them.
CREATE TABLE calls_new (
    harness INTEGER NOT NULL,
    turn_id TEXT NOT NULL,
    scope TEXT NOT NULL,
    session_id TEXT NOT NULL,
    usage_input INTEGER NOT NULL,
    usage_output INTEGER NOT NULL,
    usage_cache_read INTEGER NOT NULL,
    usage_cache_write INTEGER NOT NULL,
    usage_reasoning INTEGER NOT NULL,
    PRIMARY KEY (harness, turn_id, scope)
) WITHOUT ROWID;

INSERT INTO calls_new (
    harness, turn_id, scope, session_id, usage_input, usage_output, usage_cache_read,
    usage_cache_write, usage_reasoning
)
SELECT
    harness, turn_id, scope, session_id, usage_input, usage_output, usage_cache_read,
    usage_cache_write, usage_reasoning
FROM calls
ORDER BY harness, turn_id, scope;

DROP TABLE calls;
ALTER TABLE calls_new RENAME TO calls;

-- Dropping the old table dropped its planner statistics too, and the pool only gathers them again
-- when it next closes a connection. Gather them now, as that does, so every query keeps its plan.
PRAGMA optimize;
