//! Apply a deletion and repair the summaries, groups and usage that the removed rows contributed.
//! All of this runs in the same transaction as the tombstones.

use std::collections::{BTreeMap, BTreeSet};

use atuin_common::harnesstools::session::{Role, TitleChange, ToolCallId};
use rusqlite::{Connection, params};

use super::{AiSessionDatabase, ContentBlocks, DbError, IdKey, Message, ThreadDeletion};
use crate::ai_session::database::query::{query, query_as, query_scalar};
use crate::ai_session::{HarnessSession, SourceId};

impl AiSessionDatabase {
    /// Whether the line is deleted, its session has been edited and an edit recorded a thread id.
    /// A late copy can carry a lower id that other devices never receive once its slot is empty.
    /// After an edit the lowest id on a deletion is the one every device can recover.
    pub(super) fn deletion_state(
        conn: &Connection,
        msg: &Message,
    ) -> Result<(bool, bool, bool), DbError> {
        let (thread_deleted, line_deleted, edited, pinned) = query_as(
            "SELECT EXISTS (SELECT 1 FROM deleted_threads WHERE harness = ?1 AND session_id = ?2),
                    EXISTS (SELECT 1 FROM deleted_messages WHERE harness = ?1 AND session_id = ?2
                            AND source_id = ?3),
                    EXISTS (SELECT 1 FROM deleted_messages WHERE harness = ?1 AND session_id = ?2),
                    EXISTS (SELECT 1 FROM deleted_messages WHERE harness = ?1 AND session_id = ?2
                            AND atuin_id IS NOT NULL)",
        )
        .bind(msg.session.harness as i64)
        .bind(msg.session.session.as_ref())
        .bind(msg.source_id.as_ref())
        .fetch_one(conn)?;
        if line_deleted
            && Self::preserve_context(
                conn,
                &msg.session,
                &msg.source_id,
                msg.cwd.as_ref().map(|_| Self::millis(msg.timestamp)),
                &Self::tool_call_ids(&msg.content),
            )?
        {
            // Invalidate any cached judgments that a late copy just made unsafe.
            Self::removal_revision(conn)?;
        }
        Ok((thread_deleted || line_deleted, edited, pinned))
    }

    /// Independent copies can disagree on the directory and tool calls. Keep the facts
    /// from the deletion and from each copy we encounter, in either order.
    fn preserve_context(
        conn: &Connection,
        thread: &HarnessSession,
        source: &SourceId,
        cwd_at: Option<i64>,
        calls: &[ToolCallId],
    ) -> Result<bool, DbError> {
        let mut changed = if let Some(at) = cwd_at {
            query(
                "UPDATE deleted_messages SET cwd_at = ?1
                 WHERE harness = ?2 AND session_id = ?3 AND source_id = ?4
                   AND (cwd_at IS NULL OR cwd_at < ?1)",
            )
            .bind(at)
            .bind(thread.harness as i64)
            .bind(thread.session.as_ref())
            .bind(source.as_ref())
            .execute(conn)?
            .rows_affected()
                > 0
        } else {
            false
        };
        if !calls.is_empty() {
            changed |= query(
                "INSERT OR IGNORE INTO deleted_tool_calls(harness, session_id, call_id)
                 SELECT ?, ?, value FROM json_each(?)",
            )
            .bind(thread.harness as i64)
            .bind(thread.session.as_ref())
            .bind(serde_json::to_string(calls)?)
            .execute(conn)?
            .rows_affected()
                > 0;
        }
        Ok(changed)
    }

    pub(in crate::ai_session::database) fn delete_in(
        conn: &Connection,
        deletion: &ThreadDeletion,
    ) -> Result<(), DbError> {
        if !deletion.is_valid() {
            return Err(DbError::InvalidDeletion);
        }
        match deletion {
            ThreadDeletion::Threads(threads) => {
                let keys = threads
                    .iter()
                    .map(|t| (t.harness as i64, t.session.as_ref()))
                    .collect::<Vec<_>>();
                let keys = serde_json::to_string(&keys)?;
                query(
                    "INSERT OR IGNORE INTO deleted_threads(harness, session_id)
                       SELECT value ->> 0, value ->> 1 FROM json_each(?)",
                )
                .bind(&keys)
                .execute(conn)?;
                let going: String = query_scalar(
                    "SELECT json_group_array(s.id) FROM json_each(?) t CROSS JOIN sessions s
                     ON s.harness = t.value ->> 0 AND s.session_id = t.value ->> 1",
                )
                .bind(&keys)
                .fetch_one(conn)?;
                if going != "[]" {
                    Self::remove_sessions(conn, &going)?;
                }
            }
            ThreadDeletion::Message {
                session,
                source_id,
                parent_source_id,
                atuin_id,
                cwd_at,
                calls,
            } => {
                // Two hosts can delete the same line independently. Merge in either order.
                let saved = query(
                    "INSERT INTO deleted_messages(harness, session_id, source_id, \
                     parent_source_id, atuin_id)
                     VALUES (?, ?, ?, ?, ?)
                     ON CONFLICT(harness, session_id, source_id) DO UPDATE SET
                     parent_source_id = coalesce(min(parent_source_id, excluded.parent_source_id), \
                     parent_source_id, excluded.parent_source_id),
                     atuin_id = coalesce(min(atuin_id, excluded.atuin_id), atuin_id, \
                     excluded.atuin_id)
                     WHERE excluded.parent_source_id < parent_source_id OR excluded.atuin_id < \
                     atuin_id
                        OR (parent_source_id IS NULL AND excluded.parent_source_id IS NOT NULL)
                        OR (atuin_id IS NULL AND excluded.atuin_id IS NOT NULL)",
                )
                .bind(session.harness as i64)
                .bind(session.session.as_ref())
                .bind(source_id.as_ref())
                .bind(parent_source_id.as_ref().map(SourceId::as_ref))
                .bind(atuin_id.as_ref().map(|id| id.as_bytes().as_slice()))
                .execute(conn)?;
                let changed = Self::preserve_context(conn, session, source_id, *cwd_at, calls)?;
                if changed || saved.rows_affected() > 0 {
                    Self::remove_message(conn, session, source_id)?;
                }
            }
        }
        Ok(())
    }

    fn removal_revision(conn: &Connection) -> Result<i64, DbError> {
        Ok(query_scalar(
            "UPDATE projection_state SET last_removal = (SELECT seq + 1 FROM thread_search_head)
             WHERE id = 0 RETURNING last_removal",
        )
        .fetch_one(conn)?)
    }

    pub(super) fn usage_turns(
        conn: &Connection,
        going: &str,
    ) -> Result<BTreeSet<(i64, String)>, DbError> {
        Ok(query_as(
            "SELECT DISTINCT m.harness, m.turn_id FROM json_each(?) g
             CROSS JOIN messages m ON m.session = g.value
             WHERE m.turn_id IS NOT NULL AND m.usage_present = 1",
        )
        .bind(going)
        .fetch_all(conn)?
        .into_iter()
        .collect())
    }

    /// Remove the sessions in a JSON array of local ids. The selection is exact. An unselected
    /// fork, continuation or subagent keeps its own rows and may acquire a new group.
    fn remove_sessions(conn: &Connection, going: &str) -> Result<(), DbError> {
        let changed = Self::removal_revision(conn)?;
        query(
            "INSERT OR IGNORE INTO search_removals(changed, session)
               SELECT ?, value FROM json_each(?)",
        )
        .bind(changed)
        .bind(going)
        .execute(conn)?;

        let turns = Self::usage_turns(conn, going)?;
        let copies: Vec<(i64, String)> = query_as(
            "SELECT c.harness, c.session_id FROM json_each(?1) g
             CROSS JOIN sessions s ON s.id = g.value
             CROSS JOIN sessions c ON c.harness = s.harness AND c.copy_of_session_id = s.session_id
             WHERE c.id NOT IN (SELECT value FROM json_each(?1))",
        )
        .bind(going)
        .fetch_all(conn)?;

        Self::mark_descendants(conn, going)?;
        for sql in [
            "DELETE FROM msg_meta WHERE session IN (SELECT value FROM json_each(?))",
            "DELETE FROM session_terms WHERE session IN (SELECT value FROM json_each(?))",
            "DELETE FROM messages WHERE session IN (SELECT value FROM json_each(?))",
            "DELETE FROM sessions WHERE id IN (SELECT value FROM json_each(?))",
        ] {
            query(sql).bind(going).execute(conn)?;
        }
        let children: bool = query_scalar(
            "SELECT EXISTS (SELECT 1 FROM regrouped r CROSS JOIN sessions s ON s.id = r.session)",
        )
        .fetch_one(conn)?;
        for (harness, id) in &copies {
            Self::relink(conn, *harness, id)?;
        }
        Self::finish_removal(conn, children || !copies.is_empty(), turns)
    }

    fn remove_message(
        conn: &Connection,
        thread: &HarnessSession,
        source_id: &SourceId,
    ) -> Result<(), DbError> {
        let harness = thread.harness as i64;
        let id = thread.session.as_ref();
        let Some(before) = Self::session_key(conn, harness, id)? else {
            return Ok(());
        };
        let session = before.id;
        let here = format!("[{session}]");
        type Removed = (i64, Option<String>, Option<i64>, Option<String>, Option<Vec<u8>>);
        let row: Option<Removed> = query_as(
            "SELECT seq, turn_id, CASE WHEN cwd IS NOT NULL THEN timestamp END,
                    CASE WHEN blocks & ?3 THEN content END, CASE WHEN blocks & ?3 THEN content_z \
             END
             FROM messages WHERE session = ?1 AND source_key = ?2",
        )
        .bind(session)
        .bind(IdKey::from(source_id))
        .bind(ContentBlocks::TOOL_USE)
        .fetch_optional(conn)?;
        let Some((seq, turn, cwd_at, content, compressed)) = row else {
            // A peer may have sent an empty slot for this line. A surviving row can
            // still have inherited its title, and the thread id can come from this host.
            Self::refresh_edited_session(conn, session)?;
            let changed = Self::removal_revision(conn)?;
            query("UPDATE session_terms SET changed = ? WHERE session = ?")
                .bind(changed)
                .bind(session)
                .execute(conn)?;
            return Ok(());
        };
        Self::preserve_context(
            conn,
            thread,
            source_id,
            cwd_at,
            &Self::stored_call_ids(content, compressed)?,
        )?;
        let has_other: bool =
            query_scalar("SELECT EXISTS (SELECT 1 FROM messages WHERE session = ? AND seq <> ?)")
                .bind(session)
                .bind(seq)
                .fetch_one(conn)?;
        if !has_other {
            return Self::remove_sessions(conn, &here);
        }

        let changed = Self::removal_revision(conn)?;
        query("INSERT INTO search_removals(changed, session, message) VALUES (?, ?, ?)")
            .bind(changed)
            .bind(session)
            .bind(seq)
            .execute(conn)?;
        // A row outside a model call contributes exactly its own usage.
        if turn.is_none() {
            let usage: (i64, i64, i64, i64, i64) = query_as(
                "SELECT usage_input, usage_output, usage_cache_read, usage_cache_write,
                 coalesce(usage_reasoning, 0) FROM messages WHERE seq = ?",
            )
            .bind(seq)
            .fetch_one(conn)?;
            Self::add_usage(conn, harness, id, usage.into(), -1)?;
        }
        query("DELETE FROM msg_meta WHERE seq = ?").bind(seq).execute(conn)?;
        query("DELETE FROM messages WHERE seq = ?").bind(seq).execute(conn)?;
        Self::refresh_summary(conn, session)?;
        let after =
            Self::session_key(conn, harness, id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        let meta = Self::all_session_meta_text(conn, session, &after)?;
        query("UPDATE session_terms SET changed = ?, meta = ? WHERE session = ?")
            .bind(changed)
            .bind(meta)
            .bind(session)
            .execute(conn)?;

        // The deleted row might have supplied the only link between two copies. A change
        // of start time can also move ownership of any call still held by this session.
        let mut regroup = false;
        if turn.is_some() || before.rank() != after.rank() {
            regroup |= Self::unlink(conn, harness, id)?;
        }
        let mut turns = BTreeSet::new();
        if let Some(turn) = turn {
            turns.insert((harness, turn));
        }
        if before.rank() != after.rank() {
            regroup |= Self::relink_sharers(conn, harness, id)?;
            if before.parent_session_id != after.parent_session_id
                || before.parent_harness != after.parent_harness
            {
                Self::mark_descendants(conn, &here)?;
                regroup = true;
            }
            turns.extend(Self::usage_turns(conn, &here)?);
        }
        Self::finish_removal(conn, regroup, turns)
    }

    pub(super) fn finish_removal(
        conn: &Connection,
        regroup: bool,
        mut turns: BTreeSet<(i64, String)>,
    ) -> Result<(), DbError> {
        if regroup {
            Self::regroup_all(conn)?;
        }
        turns.extend(Self::take_regrouped_calls(conn)?);
        for (harness, turn) in turns {
            Self::attribute_call(conn, harness, &turn)?;
        }
        Ok(())
    }

    /// Reconstruct the listing from the retained lines of this session. Only the first prompt
    /// and last reply require reading a message body.
    fn refresh_summary(conn: &Connection, session: i64) -> Result<(), DbError> {
        let preview = Self::summary_text(conn, session, &Role::User)?;
        let reply = Self::summary_text(conn, session, &Role::Assistant)?;
        query(
            "UPDATE sessions SET
                (started_at, updated_at, message_count) =
                    (SELECT min(timestamp), max(timestamp), sum(blocks <> 0) FROM messages WHERE \
             session = ?1),
                (parent_harness, parent_session_id, parent_kind) =
                    (SELECT m.parent_harness, m.parent_session_id, coalesce(m.parent_kind,
                        CASE WHEN m.parent_session_id = sessions.parent_session_id
                                 AND m.parent_harness = sessions.parent_harness THEN \
             sessions.parent_kind END)
                     FROM messages m WHERE m.session = ?1 AND m.parent_session_id IS NOT NULL
                     ORDER BY m.seq DESC LIMIT 1),
                cwd = (SELECT i.value FROM messages m JOIN interned i ON i.id = m.cwd
                       WHERE m.session = ?1 ORDER BY m.seq DESC LIMIT 1),
                git_branch = (SELECT i.value FROM messages m JOIN interned i ON i.id = m.git_branch
                              WHERE m.session = ?1 ORDER BY m.seq DESC LIMIT 1),
                model = (SELECT i.value FROM messages m JOIN interned i ON i.id = m.model
                         WHERE m.session = ?1 ORDER BY m.seq DESC LIMIT 1),
                host_id = NULL, preview = ?2, last_reply = ?3, last_reply_at = ?4
             WHERE id = ?1",
        )
        .bind(session)
        .bind(preview.map(|(text, _)| text))
        .bind(reply.as_ref().map(|(text, _)| text))
        .bind(reply.as_ref().map(|(_, time)| *time))
        .execute(conn)?;
        Self::refresh_session_host(conn, session)?;
        Self::refresh_edited_session(conn, session)
    }

    fn summary_text(
        conn: &Connection,
        session: i64,
        role: &Role,
    ) -> Result<Option<(String, i64)>, DbError> {
        let first = *role == Role::User;
        let order = if first {
            "seq"
        } else {
            "timestamp DESC, seq DESC"
        };
        let mut query = conn.prepare_cached(&format!(
            "SELECT content, content_z, timestamp FROM messages
             WHERE session = ? AND role = (SELECT id FROM interned WHERE value = ?) AND blocks & ?
             ORDER BY {order}",
        ))?;
        let mut rows =
            query.query(params![session, serde_json::to_string(role)?, ContentBlocks::TEXT])?;
        while let Some(row) = rows.next()? {
            let content = Self::read_content(row.get(0)?, row.get(1)?)?;
            let text = if first {
                Self::user_text(&content)
            } else {
                Self::assistant_text(&content)
            };
            if let Some(text) = text {
                return Ok(Some((text, row.get(2)?)));
            }
        }
        Ok(None)
    }

    pub(super) fn refresh_edited_session(conn: &Connection, session: i64) -> Result<(), DbError> {
        let changes: Vec<String> = query_scalar(
            "SELECT title_change FROM messages WHERE session = ? AND title_change IS NOT NULL
             ORDER BY timestamp, seq",
        )
        .bind(session)
        .fetch_all(conn)?;
        let mut titles = BTreeMap::new();
        for json in changes {
            let change: TitleChange = serde_json::from_str(&json)?;
            match change.text {
                Some(title) => titles.insert(change.source, title),
                None => titles.remove(&change.source),
            };
        }
        let title = titles.pop_last();
        query(
            "UPDATE sessions SET title = ?, title_source = ?,
               atuin_id = coalesce((SELECT min(d.atuin_id) FROM deleted_messages d
                 WHERE d.harness = sessions.harness AND d.session_id = sessions.session_id), \
             atuin_id)
               WHERE id = ?",
        )
        .bind(title.as_ref().map(|(_, text)| text))
        .bind(title.as_ref().map(|(src, _)| Self::title_source_repr(*src)))
        .bind(session)
        .execute(conn)?;
        Ok(())
    }
}
