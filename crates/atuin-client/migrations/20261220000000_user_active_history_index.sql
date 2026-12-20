-- Interactive search excludes agent commands by default. A partial index over
-- live history where `author_kind` is null or not an agent lets
-- timestamp-ordered queries skip rows recorded with `author_kind = 2`.
create index if not exists idx_history_user_active_timestamp on history(timestamp)
where deleted_at is null and (author_kind is null or author_kind != 2);
