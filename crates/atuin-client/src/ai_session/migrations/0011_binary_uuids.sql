-- READ THE DOCUMENTATION IN THIS MIGRATION. YOU WON'T UNDERSTAND THIS OTHERWISE. IT'S GNARLY!
--
-- This migration takes our string UUIDs and migrates them to bytes.
--
-- The `source_id` column is the harness' ID. If the thread came from opencode, then this is
-- opencode's ID. If it came from Claude, then it's Claude ID.
--
-- Atuin also has synthetic IDs which are computed as `syn-<content-hash>`.

-- In order for all existing queries to work as they did before, this migration will create a
-- synthetic generated column `source_id`. To make room for that, we rename the existing columns.
ALTER TABLE messages RENAME COLUMN source_id TO source_key;
ALTER TABLE messages RENAME COLUMN parent_source_id TO parent_source_key;
ALTER TABLE messages RENAME COLUMN parent_session_id TO parent_session_key;

UPDATE messages SET
    -- Gnarly stuff here, but we're effectively just taking anything that's a UUID and removing
    -- dashes from it, and then unhexing it to go to 16B storage.
    source_key = CASE
        WHEN source_key GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
        THEN unhex(replace(source_key, '-', ''))
        ELSE source_key
    END,

    parent_source_key = CASE
        WHEN parent_source_key GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
        THEN unhex(replace(parent_source_key, '-', ''))
        ELSE parent_source_key
    END,

    parent_session_key = CASE
        WHEN parent_session_key GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
        THEN unhex(replace(parent_session_key, '-', ''))
        ELSE parent_session_key
    END;

-- The generated columns here are here to present a view that looks exactly as things did before
-- this migration.
ALTER TABLE messages ADD COLUMN source_id TEXT GENERATED ALWAYS AS (
    CASE typeof(source_key)
        WHEN 'blob' THEN lower(substr(hex(source_key), 1, 8) || '-' || substr(hex(source_key), 9, 4)
            || '-' || substr(hex(source_key), 13, 4) || '-' || substr(hex(source_key), 17, 4) || '-'
            || substr(hex(source_key), 21))
        ELSE source_key
    END
) VIRTUAL CONSTRAINT source_key_packed CHECK (
    typeof(source_key) = 'blob'
    OR source_key NOT GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
);

ALTER TABLE messages ADD COLUMN parent_source_id TEXT GENERATED ALWAYS AS (
    CASE typeof(parent_source_key)
        WHEN 'blob' THEN lower(substr(hex(parent_source_key), 1, 8) || '-'
            || substr(hex(parent_source_key), 9, 4) || '-' || substr(hex(parent_source_key), 13, 4)
            || '-' || substr(hex(parent_source_key), 17, 4) || '-'
            || substr(hex(parent_source_key), 21))
        ELSE parent_source_key
    END
) VIRTUAL CONSTRAINT parent_source_key_packed CHECK (
    typeof(parent_source_key) = 'blob'
    OR parent_source_key NOT GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
);

ALTER TABLE messages ADD COLUMN parent_session_id TEXT GENERATED ALWAYS AS (
    CASE typeof(parent_session_key)
        WHEN 'blob' THEN lower(substr(hex(parent_session_key), 1, 8) || '-'
            || substr(hex(parent_session_key), 9, 4) || '-'
            || substr(hex(parent_session_key), 13, 4) || '-'
            || substr(hex(parent_session_key), 17, 4) || '-' || substr(hex(parent_session_key), 21))
        ELSE parent_session_key
    END
) VIRTUAL CONSTRAINT parent_session_key_packed CHECK (
    typeof(parent_session_key) = 'blob'
    OR parent_session_key NOT GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
);
