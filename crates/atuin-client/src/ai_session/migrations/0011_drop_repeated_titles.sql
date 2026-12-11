-- Delete the rows that only repeat a title. Claude Code writes the same `ai-title` line again and
-- again, and capture stored a row for each.
--
-- A row goes when it only sets or clears its session's title, from a line its harness gave no id,
-- and the row before it from the same source set the same title. That's `Message::is_bare_title`,
-- and the check the sidecar makes before it stores such a row. Codex (2) and Grok (7) chain their
-- rows, so the next row names each of their rows as its parent, and those rows stay.
DELETE FROM messages
WHERE rowid IN (
    SELECT rowid FROM (
        SELECT
            rowid,
            title_change,
            lag(title_change) OVER (
                PARTITION BY session, title_change ->> 'source'
                ORDER BY timestamp, rowid
            ) AS previous
        FROM messages
        WHERE title_change IS NOT NULL
    )
    WHERE title_change = previous
)
AND substr(source_id, 1, 4) = 'syn-'
AND harness NOT IN (2, 7)
AND content = '[]'
AND content_z IS NULL
AND parent_source_id IS NULL
AND turn_id IS NULL
AND usage_present = 0
AND stop_reason IS NULL
AND model IS NULL
AND provider IS NULL
AND cwd IS NULL
AND git_branch IS NULL;
