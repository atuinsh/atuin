-- Antigravity CLI 1.5.20's `conversation_summaries.db`, trimmed to the table atuin reads. The CLI
-- keeps it in WAL mode beside `brain/`, and adds a conversation's row once its first turn ends.
CREATE TABLE `conversation_summaries` (
    `conversation_id` text,
    `title` text NOT NULL DEFAULT "",
    `preview` text NOT NULL DEFAULT "",
    `step_count` integer NOT NULL DEFAULT 0,
    `last_modified_time` datetime NOT NULL,
    `workspace_uris` text NOT NULL,
    `status` text NOT NULL DEFAULT "",
    `source` text NOT NULL DEFAULT "",
    `project_id` text NOT NULL DEFAULT "",
    `agent_name` text NOT NULL DEFAULT "",
    `parent_conversation_id` text NOT NULL DEFAULT "",
    `nesting_depth` integer NOT NULL DEFAULT 0,
    `battle_id` text NOT NULL DEFAULT "",
    `winning_conversation_id` text NOT NULL DEFAULT "",
    `not_fully_idle` numeric NOT NULL DEFAULT false,
    `killed` numeric NOT NULL DEFAULT false,
    `last_user_input_time` datetime NOT NULL,
    `last_user_input_step_index` integer NOT NULL DEFAULT -1,
    `app_data_dir` text NOT NULL DEFAULT "",
    `raw_summary` blob,
    `group_id` text NOT NULL DEFAULT "",
    PRIMARY KEY (`conversation_id`)
);

-- An interactive conversation, which the CLI titled, and two print-mode (`agy -p`) ones, which it
-- leaves untitled.
INSERT INTO conversation_summaries
    (conversation_id, title, preview, step_count, last_modified_time, workspace_uris, status,
     project_id, last_user_input_time, last_user_input_step_index, app_data_dir)
VALUES
    ('8141ce0a-5f2f-4a67-8f3b-3247c78f09fb', 'Project Mascot And Secret Word',
     'Project Mascot And Secret Word', 11, '2026-11-30 03:35:43.152881909+00:00',
     '["file:///tmp/agy-play/work"]', 'CASCADE_RUN_STATUS_IDLE', 'default-cli-project',
     '2026-11-30 03:35:40.882005298+00:00', 8, 'antigravity-cli'),
    ('92b5bf1a-b490-485c-a98e-ae2965d1a41b', '', '', 10, '2026-11-30 03:49:02.000000000+00:00',
     '["file:///tmp/agy-play/work"]', 'CASCADE_RUN_STATUS_IDLE', 'default-cli-project',
     '2026-11-30 03:48:52.000000000+00:00', -1, 'antigravity-cli'),
    ('4d1a4e7c-7306-4edc-a958-76539bb0996b', '', '', 8, '2026-11-30 03:49:57.000000000+00:00',
     '["file:///tmp/agy-play/work%20dir"]', 'CASCADE_RUN_STATUS_IDLE', 'default-cli-project',
     '2026-11-30 03:49:56.000000000+00:00', -1, 'antigravity-cli');
