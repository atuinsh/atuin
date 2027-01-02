//! Fast full-text search over the ai-session sidecar on a read-only `rusqlite` connection pool.
//!
//! Why a synchronous read-only `rusqlite` reader beside the `sqlx` pool (matching [`super::write`]):
//! - Streaming thousands of candidate posting hits over `sqlx` pays an async channel round-trip per
//!   row; stepping a prepared statement directly on a blocking thread takes microseconds.
//! - Early stopping in Rust by distinct matching groups (sessions or roots) avoids SQLite's
//!   `MATERIALIZED` + temp B-tree `GROUP BY` and avoids evaluating O(N) `bm25()` across hundreds of
//!   thousands or millions of rows.
//! - Small filtered sets can be checked directly. Global queries join candidate ids in batches
//!   so that filtering, ranking and hydration see a single snapshot.

use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use atuin_common::db::sqlite::fts::TextHighlighter;
use jiff::Timestamp;
use parking_lot::Mutex;
use rusqlite::types::Value;
use rusqlite::{Connection, OpenFlags, Row, Statement, params_from_iter};
use tracing::warn;

use super::damage::CheckDamage as _;
use super::index::{Cache, Candidates, IndexDir, Scope, Snapshot};
use super::{
    AiSessionDatabase, Bind, DAY_MILLIS, Damage, DbError, QueryTerms, RECENCY_DAYS, SNIPPET_TOKENS,
    SessionRow, TITLE_WEIGHT, fts_tokens,
};
use crate::ai_session::{
    HarnessSession, MatchedSession, NativeSessionId, SearchTerms, SessionFilter, SessionMatch,
};

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const STATEMENT_CACHE: usize = 64;
const MAX_POOLED_CONNS: usize = 4;

/// If session-level filters match at most this many sessions, drive the search from those sessions
/// into the stored bodies.
const SELECTIVE_SESSION_LIMIT: usize = 250;

/// Minimum candidate body rows scanned before stopping early on distinct group count, so top
/// sessions accumulate meaningful hit counts without paying O(N) scan cost.
const MIN_SCAN_ROWS: usize = 2_000;

/// Maximum hits from any single group that count toward the scan budget. Because hit-count scoring
/// (`1 + 1.2c / (c + 1.2)`) is already ~94% saturated at `c = 20`, capping per-group budget keeps
/// one or a few chatty sessions from exhausting `max_rows` and hiding other matching threads.
const PER_GROUP_BUDGET_CAP: u32 = 20;

/// Per-term scan cap for `SearchTerms::Any` (MCP loose fallback) when `limit > 0`.
const ANY_TERM_SCAN_LIMIT: usize = 1_000;

/// Maximum session rows scanned when `limit > 0`.
const META_SCAN_CAP: usize = 2_000;

/// Maximum partial-title sessions inspected for multi-term title boost.
const PARTIAL_TITLE_CAP: usize = 250;

/// Limit how many new messages a typed search decodes during a large import. Decoding every
/// message would hold up the picker for seconds on each keystroke.
const TYPED_DECODE_LIMIT: usize = 10_000;

/// Base score for a full title match (matching `TITLE_WEIGHT = 5.0` vs single-hit body ~1.55).
const TITLE_MATCH_SCORE: f64 = TITLE_WEIGHT * 1.5;

/// Bonus added to a body match whose session title matches at least one term of a multi-term query.
const PARTIAL_TITLE_BONUS: f64 = 3.0;

/// Base score for a session metadata-only (`cwd`, `git_branch`, `model`) match.
const META_MATCH_SCORE: f64 = 1.0;

/// A small pool of read-only `rusqlite` connections for fast synchronous search on blocking
/// threads.
#[derive(Debug, Clone)]
pub(super) struct Reader {
    pub(super) index: Cache,
    location: Arc<str>,
    is_uri: bool,
    pool: Arc<Mutex<Vec<Connection>>>,
    damage: Damage,
}

impl Reader {
    pub(super) fn new(location: String, is_uri: bool, damage: Damage) -> Self {
        Self {
            index: Cache::default(),
            location: Arc::from(location),
            is_uri,
            pool: Arc::default(),
            damage,
        }
    }

    fn open_conn(&self) -> Result<Connection, DbError> {
        let mut flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        if self.is_uri {
            flags |= OpenFlags::SQLITE_OPEN_URI;
        }
        let conn = Connection::open_with_flags(&*self.location, flags)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE);
        // 64 MiB page cache for `msg_meta`, `sessions` and `session_terms`
        // + in-memory temp store + 256 MiB mmap where supported (safely ignored for `:memory:`).
        let _ = conn.pragma_update(None, "cache_size", -65_536i64);
        let _ = conn.pragma_update(None, "temp_store", "MEMORY");
        if !self.is_uri {
            let _ = conn.pragma_update(None, "mmap_size", 268_435_456i64);
        }
        Ok(conn)
    }

    pub(super) async fn run<T, F>(&self, f: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, DbError> + Send + 'static,
    {
        let this = self.clone();
        let task = tokio::task::spawn_blocking(move || {
            let pooled = this.pool.lock().pop();
            let conn = match pooled {
                Some(conn) => conn,
                None => this.open_conn()?,
            };
            let result = f(&conn);
            if result.is_ok() {
                let mut pool = this.pool.lock();
                if pool.len() < MAX_POOLED_CONNS {
                    pool.push(conn);
                }
            }
            result
        });
        match task.await {
            Ok(result) => result.checked(&self.damage),
            Err(err) => match err.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                Err(_) => Err(DbError::WriterCancelled),
            },
        }
    }
}

/// Grouping key for deduplicating search hits into returned sessions (either the root of a group
/// when `roots_only` is set, or the matched session itself).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct GroupKey {
    harness: i64,
    session_id: String,
}

/// Accumulated match evidence for one group during `All` / `Typed` search.
#[derive(Default)]
struct GroupAcc {
    /// Newest matching message `seq` (and the session id holding it), if any body matched.
    best_msg: Option<(i64, i64)>,
    /// Number of matching messages observed in this group.
    msg_hits: u32,
    /// The session whose title matched.
    title_session: Option<i64>,
    /// The session whose metadata matched.
    meta_session: Option<i64>,
    /// Whether any individual query term matched a session title in this group (multi-term boost).
    partial_title: bool,
}

impl GroupAcc {
    fn raw_score(&self) -> f64 {
        let body = if self.msg_hits == 0 {
            0.0
        } else {
            let c = f64::from(self.msg_hits);
            1.0 + (1.2 * c) / (c + 1.2)
        };
        let mut score = body;
        if self.partial_title && self.msg_hits > 0 {
            score += PARTIAL_TITLE_BONUS;
        }
        if self.title_session.is_some() {
            score = score.max(TITLE_MATCH_SCORE);
        }
        if self.meta_session.is_some() {
            let meta = if self.partial_title {
                META_MATCH_SCORE + PARTIAL_TITLE_BONUS
            } else {
                META_MATCH_SCORE
            };
            score = score.max(meta);
        }
        score
    }

    /// The best message and its session. A title or metadata hit may have only a session.
    fn best_match(&self) -> (Option<i64>, Option<i64>) {
        match self.best_msg {
            Some((seq, sid)) => (Some(seq), Some(sid)),
            None => (None, self.title_session.or(self.meta_session)),
        }
    }
}

/// Accumulated match evidence for one group during `SearchTerms::Any` (per-term estimated IDF).
#[derive(Default)]
struct AnyGroupAcc {
    /// `(term_idx -> body_hit_count)`
    body_hits: HashMap<usize, u32>,
    title_terms: HashSet<usize>,
    meta_terms: HashSet<usize>,
    /// Best matched message `(best_idf, seq, session_id)` — prefers messages from the rarest term.
    best_msg: Option<(f64, i64, i64)>,
    /// Best session-only match `(best_idf, session_id)`.
    best_meta_session: Option<(f64, i64)>,
}

struct RankedGroup {
    key: GroupKey,
    score: f64,
    sort_updated_at: i64,
    best_msg_seq: Option<i64>,
    matched_session_id: Option<i64>,
}

fn bind_values(binds: &[Bind]) -> Vec<Value> {
    binds
        .iter()
        .map(|b| match b {
            Bind::Text(s) => Value::Text(s.clone()),
            Bind::Int(n) => Value::Integer(*n),
        })
        .collect()
}

fn has_session_filter(filter: &SessionFilter) -> bool {
    filter.host.is_some()
        || filter.workspace.is_some()
        || filter.directory.is_some()
        || filter.branch.is_some()
        || filter.harness.is_some()
        || filter.session_id.is_some()
        || filter.model.is_some()
        || filter.updated_since.is_some()
        || filter.exclude_subagents
}

/// Split loose search terms at NUL boundaries.
fn any_parts(terms: &[String]) -> Vec<String> {
    terms
        .iter()
        .flat_map(|t| t.split('\0'))
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect()
}

fn matches_session(terms: &QueryTerms, scope: Scope, title: &str, meta: &str) -> bool {
    match scope {
        Scope::Title => terms.matched_by(title),
        Scope::Meta => terms.matched_by(meta),
        Scope::Session => {
            let title: Vec<_> = fts_tokens(title).collect();
            let meta: Vec<_> = fts_tokens(meta).collect();
            terms.phrases.iter().all(|(phrase, prefix)| {
                QueryTerms::phrase_matches(phrase, *prefix, &title).next().is_some()
                    || QueryTerms::phrase_matches(phrase, *prefix, &meta).next().is_some()
            })
        }
        Scope::Body => unreachable!(),
    }
}

/// The filters and index come from the same SQLite snapshot as the rows they select.
struct Scan<'a> {
    conn: &'a Connection,
    index: Snapshot,
    /// The sessions that pass the filter, if there is one.
    sessions: Option<Arc<HashSet<i64>>>,
    /// The whole query, whose phrases the passes of a search look for in turn.
    query: &'a QueryTerms,
    /// Which phrases of the query each decoded message holds, so that a message is decoded once.
    decoded: RefCell<HashMap<i64, Vec<usize>>>,
    /// The most messages that this search decodes to look for matches.
    decode_limit: usize,
    session_clause: &'a str,
    session_binds: &'a [Bind],
    roles_clause: &'a str,
    role_binds: &'a [Bind],
    group: &'a str,
}

impl Scan<'_> {
    fn sessions(
        &self,
        terms: &QueryTerms,
        scope: Scope,
        limit: Option<usize>,
        mut on_hit: impl FnMut(GroupKey, i64),
    ) -> Result<(), DbError> {
        if terms.phrases.is_empty() {
            return Ok(());
        }
        let Candidates {
            through,
            hits,
            verify,
        } = self.index.candidates(terms, scope, self.sessions.as_ref());
        let mut hits = hits.peekable();
        // A session can be renamed before the new index commits. Merge changed ids in
        // the same order as indexed hits and check the current text for those sessions.
        // SQLite prefers scanning the entire table in rowid order to sorting the few
        // pending revisions. Only scan in rowid order during a full fallback.
        let mut revisions = self.conn.prepare_cached(if through == 0 {
            "SELECT session FROM session_terms WHERE changed > ? ORDER BY session DESC"
        } else {
            "SELECT session FROM session_terms INDEXED BY session_terms_changed
             WHERE changed > ? ORDER BY session DESC"
        })?;
        let mut changed = revisions.query_map([through], |row| row.get::<_, i64>(0))?;
        // During a rebuild, only search published rows. Walking the backlog stalls the picker.
        let mut next = if self.index.reindexing {
            None
        } else {
            changed.next().transpose()?
        };
        let roles = if self.roles_clause.is_empty() {
            String::new()
        } else {
            format!(
                " AND EXISTS (SELECT 1 FROM messages m WHERE m.session = s.id{})",
                self.roles_clause
            )
        };
        let sql = format!(
            "SELECT s.id, {}, CASE WHEN t.session IS NOT NULL THEN coalesce(s.title, '') END, \
             t.meta
             FROM sessions s LEFT JOIN session_terms t ON t.session = s.id AND t.changed > ?
             WHERE s.id IN (SELECT value FROM json_each(?)){}{} ORDER BY s.id DESC",
            self.group, self.session_clause, roles
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut remaining = limit.unwrap_or(usize::MAX);
        let mut batch = Vec::with_capacity(256);
        while remaining > 0 {
            batch.clear();
            while batch.len() < 256 {
                if let Some(sid) = next
                    && hits.peek().is_none_or(|&id| id <= sid)
                {
                    // An unpublished change always supersedes the indexed session.
                    hits.next_if_eq(&sid);
                    batch.push(sid);
                    next = changed.next().transpose()?;
                } else if let Some(id) = hits.next() {
                    batch.push(id);
                } else {
                    break;
                }
            }
            if batch.is_empty() {
                break;
            }
            let checked_after = if verify {
                0
            } else {
                through
            };
            let mut params =
                vec![Value::Integer(checked_after), Value::Text(serde_json::to_string(&batch)?)];
            params.extend(bind_values(self.session_binds));
            params.extend(bind_values(self.role_binds));
            let mut rows = stmt.query(params_from_iter(params))?;
            while let Some(row) = rows.next()? {
                if let Some(meta) = row.get::<_, Option<String>>(4)? {
                    let title: String = row.get(3)?;
                    if !matches_session(terms, scope, &title, &meta) {
                        continue;
                    }
                }
                on_hit(
                    GroupKey {
                        harness: row.get(1)?,
                        session_id: row.get(2)?,
                    },
                    row.get(0)?,
                );
                remaining -= 1;
                if remaining == 0 {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// Visit matching messages newest first. Returning false stops the scan after a verified hit.
    fn bodies(
        &self,
        terms: &QueryTerms,
        mut on_hit: impl FnMut(GroupKey, i64, i64) -> bool,
    ) -> Result<(), DbError> {
        if terms.phrases.is_empty() {
            return Ok(());
        }
        let Candidates {
            through,
            mut hits,
            verify: verify_hits,
        } = self.index.candidates(terms, Scope::Body, self.sessions.as_ref());
        let mut read =
            self.conn.prepare_cached("SELECT content,content_z FROM messages WHERE seq=?")?;
        let mut visit = |condition: &str, param: Value, verify: bool| -> Result<bool, DbError> {
            let sql = format!(
                "SELECT m.seq, m.session, {} FROM msg_meta m
                     CROSS JOIN sessions s ON s.id = m.session
                     WHERE {condition}{}{} ORDER BY m.seq DESC",
                self.group, self.session_clause, self.roles_clause
            );
            let mut params = vec![param];
            params.extend(bind_values(self.session_binds));
            params.extend(bind_values(self.role_binds));
            let mut stmt = self.conn.prepare_cached(&sql)?;
            let mut rows = stmt.query(params_from_iter(params))?;
            while let Some(row) = rows.next()? {
                let seq: i64 = row.get(0)?;
                if verify {
                    match self.message_holds(&mut read, seq, terms)? {
                        Some(true) => {}
                        Some(false) => continue,
                        None => break,
                    }
                }
                let group = GroupKey {
                    harness: row.get(2)?,
                    session_id: row.get(3)?,
                };
                if !on_hit(group, seq, row.get(1)?) {
                    return Ok(false);
                }
            }
            Ok(true)
        };
        if !self.index.reindexing && !visit("m.seq > ?", Value::Integer(through), true)? {
            return Ok(());
        }
        let mut chunk = Vec::with_capacity(1024);
        loop {
            chunk.clear();
            chunk.extend(hits.by_ref().take(1024));
            if chunk.is_empty() {
                break;
            }
            if !visit(
                "m.seq IN (SELECT value FROM json_each(?))",
                Value::Text(serde_json::to_string(&chunk)?),
                verify_hits,
            )? {
                break;
            }
        }
        Ok(())
    }
}

impl Scan<'_> {
    /// Whether a message holds every phrase of `terms`, which are phrases of the query. `None` if
    /// this search has decoded as many messages as it may.
    fn message_holds(
        &self,
        read: &mut Statement<'_>,
        seq: i64,
        terms: &QueryTerms,
    ) -> Result<Option<bool>, DbError> {
        let mut decoded = self.decoded.borrow_mut();
        let full = decoded.len() >= self.decode_limit;
        let held = match decoded.entry(seq) {
            Entry::Occupied(held) => held.into_mut(),
            Entry::Vacant(_) if full => return Ok(None),
            Entry::Vacant(entry) => {
                let (content, z) = read.query_row([seq], |r| Ok((r.get(0)?, r.get(1)?)))?;
                // The index leaves out a message that can't be read.
                let held = AiSessionDatabase::phrases_in_message(content, z, self.query);
                entry.insert(held.unwrap_or_default())
            }
        };
        let holds =
            |phrase: &(Vec<String>, bool)| held.iter().any(|&i| self.query.phrases[i] == *phrase);
        Ok(Some(terms.phrases.iter().all(holds)))
    }
}

fn session_row_from_rusqlite(row: &Row<'_>) -> rusqlite::Result<SessionRow> {
    Ok(SessionRow {
        harness: row.get("harness")?,
        session_id: row.get("session_id")?,
        parent_harness: row.get("parent_harness")?,
        parent_session_id: row.get("parent_session_id")?,
        cwd: row.get("cwd")?,
        git_branch: row.get("git_branch")?,
        model: row.get("model")?,
        started_at: row.get("started_at")?,
        updated_at: row.get("updated_at")?,
        message_count: row.get("message_count")?,
        usage_input: row.get("usage_input")?,
        usage_output: row.get("usage_output")?,
        usage_cache_read: row.get("usage_cache_read")?,
        usage_cache_write: row.get("usage_cache_write")?,
        usage_reasoning: row.get("usage_reasoning")?,
        title: row.get("title")?,
        title_source: row.get("title_source")?,
        preview: row.get("preview")?,
        last_reply: row.get("last_reply")?,
        parent_kind: row.get("parent_kind")?,
        host_id: row.get("host_id")?,
        root_harness: row.get("root_harness")?,
        root_session_id: row.get("root_session_id")?,
        copy_of_session_id: row.get("copy_of_session_id")?,
        atuin_id: row.get("atuin_id")?,
        parent_atuin_id: row.get("parent_atuin_id")?,
        root_atuin_id: row.get("root_atuin_id")?,
        child_atuin_ids: row.get("child_atuin_ids")?,
        child_count: row.get("child_count")?,
        group_updated_at: row.get("group_updated_at")?,
    })
}

/// Metadata about a single session passing the session-level filter (for the selective-filter fast
/// path).
struct FilteredSession {
    id: i64,
    group: GroupKey,
}

impl AiSessionDatabase {
    /// Execute a non-empty full-text search synchronously on a read-only `rusqlite` connection.
    ///
    /// When `detail_limit` is `Some(n)`, only the top `n` ranked sessions decode their matched
    /// message snippet and compute exact `message_index`; remaining rows still carry full session
    /// metadata and highlighted titles (for the interactive picker's 500-row list where only the
    /// visible/selected rows show a match snippet).
    pub(super) fn search_sync(
        conn: &Connection,
        index: &Cache,
        terms: &SearchTerms,
        filter: &SessionFilter,
        limit: u32,
        detail_limit: Option<usize>,
        allow_partial: bool,
    ) -> Result<Vec<SessionMatch>, DbError> {
        let search = |index| {
            Self::search_with(conn, index, terms, filter, limit, detail_limit, allow_partial)
        };
        // Tantivy trusts its files between two checks by the daemon, and panics on some damage.
        let _on_abort = conn.path().map(|path| IndexDir::of(Path::new(path)).retire_on_abort());
        panic::catch_unwind(AssertUnwindSafe(|| search(Some(index)))).unwrap_or_else(|_| {
            warn!("the thread search index is damaged; searching without it");
            index.clear();
            search(None)
        })
    }

    fn search_with(
        conn: &Connection,
        index: Option<&Cache>,
        terms: &SearchTerms,
        filter: &SessionFilter,
        limit: u32,
        detail_limit: Option<usize>,
        allow_partial: bool,
    ) -> Result<Vec<SessionMatch>, DbError> {
        let now_ms = Self::millis(Timestamp::now());
        // Hold one read-only WAL snapshot across ranking and hydration so a concurrent daemon
        // reset/replay cannot mix `messages.seq` rows from different generations.
        let tx = conn.unchecked_transaction()?;
        let (session_clause, session_binds) = Self::filter_clause(filter);
        let (roles_clause, role_binds) = Self::roles_clause(&filter.roles)?;

        let sessions = if has_session_filter(filter) {
            let sessions = Self::filtered_sessions(&tx, &session_clause, &session_binds)?;
            if sessions.is_empty() {
                return Ok(Vec::new());
            }
            Some(Arc::new(sessions))
        } else {
            None
        };

        let query = QueryTerms::parse(terms);
        let mut index = index.map(|index| index.snapshot(&tx)).transpose()?.unwrap_or_default();
        index.reindexing &= allow_partial;
        let scan = Scan {
            conn: &tx,
            index,
            sessions,
            query: &query,
            decoded: RefCell::default(),
            decode_limit: match terms {
                SearchTerms::Typed(_) => TYPED_DECODE_LIMIT,
                SearchTerms::All(_) | SearchTerms::Any(_) => usize::MAX,
            },
            session_clause: &session_clause,
            session_binds: &session_binds,
            roles_clause: &roles_clause,
            role_binds: &role_binds,
            group: if filter.roots_only {
                "s.root_harness, s.root_session_id"
            } else {
                "s.harness, s.session_id"
            },
        };
        let has_prefix = match terms {
            SearchTerms::Any(_) => true,
            SearchTerms::Typed(line) => QueryTerms::prefixes_last(line),
            SearchTerms::All(_) => false,
        };
        let selective = if scan.index.reindexing {
            None
        } else {
            Self::try_selective_sessions(&tx, filter, &session_clause, &session_binds, has_prefix)?
        };

        let mut ranked = match terms {
            SearchTerms::Any(raw_terms) => {
                let parts = any_parts(raw_terms);
                Self::rank_any(&scan, &parts, filter, limit, now_ms)?
            }
            SearchTerms::All(_) | SearchTerms::Typed(_) => Self::rank_all(
                &scan,
                &query,
                matches!(terms, SearchTerms::Typed(_)),
                filter,
                limit,
                now_ms,
                selective.as_deref(),
            )?,
        };

        if ranked.is_empty() {
            return Ok(Vec::new());
        }

        ranked.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| b.sort_updated_at.cmp(&a.sort_updated_at))
                .then_with(|| a.key.session_id.cmp(&b.key.session_id))
        });
        if limit != 0 {
            ranked.truncate(limit as usize);
        }

        Self::hydrate_matches(&tx, &ranked, terms, filter, &roles_clause, &role_binds, detail_limit)
    }

    /// Every session that passes the filter.
    fn filtered_sessions(
        conn: &Connection,
        session_clause: &str,
        session_binds: &[Bind],
    ) -> Result<HashSet<i64>, DbError> {
        let sql = format!("SELECT s.id FROM sessions s WHERE 1 = 1{session_clause}");
        let mut stmt = conn.prepare_cached(&sql)?;
        let ids = stmt.query_map(params_from_iter(bind_values(session_binds)), |row| row.get(0))?;
        Ok(ids.collect::<rusqlite::Result<_>>()?)
    }

    /// If `filter` has session-level constraints and matches at most `SELECTIVE_SESSION_LIMIT`
    /// sessions (and at most `SELECTIVE_MSG_LIMIT` total indexed messages), return them; otherwise
    /// return `None` to search the index.
    fn try_selective_sessions(
        conn: &Connection,
        filter: &SessionFilter,
        session_clause: &str,
        session_binds: &[Bind],
        has_prefix: bool,
    ) -> Result<Option<Vec<FilteredSession>>, DbError> {
        if !has_session_filter(filter) || has_prefix {
            return Ok(None);
        }
        let (gh, gs) = if filter.roots_only {
            ("s.root_harness", "s.root_session_id")
        } else {
            ("s.harness", "s.session_id")
        };
        let cap = i64::try_from(SELECTIVE_SESSION_LIMIT + 1).unwrap_or(i64::MAX);
        let sql = format!(
            "SELECT s.id, {gh}, {gs} FROM sessions s WHERE 1 = 1{session_clause} LIMIT {cap}"
        );
        let params = bind_values(session_binds);
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(params), |row| {
            Ok(FilteredSession {
                id: row.get(0)?,
                group: GroupKey {
                    harness: row.get(1)?,
                    session_id: row.get(2)?,
                },
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
            if out.len() > SELECTIVE_SESSION_LIMIT {
                return Ok(None);
            }
        }
        if Self::count_msg_meta_for_sessions(conn, out.iter().map(|s| s.id), 1_000)? > 1_000 {
            return Ok(None);
        }
        Ok(Some(out))
    }

    /// Count indexed messages across `sessions`, stopping early once `cap` is exceeded.
    fn count_msg_meta_for_sessions(
        conn: &Connection,
        sessions: impl IntoIterator<Item = i64>,
        cap: usize,
    ) -> Result<usize, DbError> {
        let mut stmt = conn.prepare_cached("SELECT count(*) FROM msg_meta WHERE session = ?")?;
        let mut total = 0usize;
        for sid in sessions {
            let n: i64 = stmt.query_row([sid], |r| r.get(0))?;
            total = total.saturating_add(usize::try_from(n).unwrap_or(0));
            if total > cap {
                break;
            }
        }
        Ok(total)
    }

    fn rank_all(
        scan: &Scan<'_>,
        terms: &QueryTerms,
        is_typed: bool,
        filter: &SessionFilter,
        limit: u32,
        now_ms: i64,
        selective: Option<&[FilteredSession]>,
    ) -> Result<Vec<RankedGroup>, DbError> {
        let conn = scan.conn;
        let roles_clause = scan.roles_clause;
        let role_binds = scan.role_binds;
        let mut groups: HashMap<GroupKey, GroupAcc> = HashMap::new();
        let term_parts = &terms.phrases;
        let meta_limit = if limit == 0 {
            None
        } else {
            Some((limit as usize * 4).clamp(2_000, META_SCAN_CAP))
        };

        scan.sessions(terms, Scope::Title, meta_limit, |group, sid| {
            groups.entry(group).or_default().title_session.get_or_insert(sid);
        })?;
        scan.sessions(terms, Scope::Session, meta_limit, |group, sid| {
            groups.entry(group).or_default().meta_session.get_or_insert(sid);
        })?;

        // Collect per-term session hits for multi-term queries (`term_parts.len() >= 2`) so:
        // 1. Body/meta matches whose session title matches a query term get a partial-title boost.
        // 2. Sessions where some terms appear in `title`/`meta` and the remaining terms appear in
        //    a single message body still match (preserving exact parity with the combined index).
        let mut partial_title_groups: HashSet<GroupKey> = HashSet::new();
        // Per session: `(group, title_mask, any_meta_or_title_mask)` across `term_parts`.
        let mut session_term_masks: HashMap<i64, (GroupKey, u64, u64)> = HashMap::new();
        if term_parts.len() >= 2 && term_parts.len() <= 64 {
            let partial_cap = if limit == 0 {
                None
            } else {
                Some(PARTIAL_TITLE_CAP)
            };
            for (ti, part) in term_parts.iter().enumerate() {
                let bit = 1u64 << ti;
                let single = QueryTerms {
                    phrases: vec![part.clone()],
                    any: false,
                };
                scan.sessions(&single, Scope::Title, partial_cap, |group, sid| {
                    partial_title_groups.insert(group.clone());
                    let entry = session_term_masks.entry(sid).or_insert_with(|| (group, 0, 0));
                    entry.1 |= bit;
                    entry.2 |= bit;
                })?;
                scan.sessions(&single, Scope::Meta, partial_cap, |group, sid| {
                    let entry = session_term_masks.entry(sid).or_insert_with(|| (group, 0, 0));
                    entry.2 |= bit;
                })?;
            }
        }

        // Cross-field completion: for sessions whose title/meta held a
        // proper non-empty subset of the query terms, check if a message in that session holds the
        // remaining terms.
        if !session_term_masks.is_empty() {
            let full_mask = if term_parts.len() == 64 {
                u64::MAX
            } else {
                (1u64 << term_parts.len()) - 1
            };
            let mut by_missing: HashMap<u64, Vec<(i64, GroupKey, bool)>> = HashMap::new();
            for (sid, (group, title_mask, any_mask)) in session_term_masks {
                let missing = full_mask & !any_mask;
                if missing != 0 && any_mask != 0 {
                    by_missing.entry(missing).or_default().push((sid, group, title_mask != 0));
                }
            }
            for (missing, candidates) in by_missing {
                let rem_terms = QueryTerms {
                    phrases: term_parts
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| missing & (1u64 << i) != 0)
                        .map(|(_, p)| p.clone())
                        .collect(),
                    any: false,
                };
                let title_by_sid: HashMap<i64, bool> =
                    candidates.iter().map(|(sid, _, has_t)| (*sid, *has_t)).collect();
                let small_candidates = !scan.index.reindexing
                    && candidates.len() <= 32
                    && Self::count_msg_meta_for_sessions(
                        conn,
                        candidates.iter().map(|(sid, _, _)| *sid),
                        256,
                    )? <= 256;
                if small_candidates {
                    let filtered: Vec<FilteredSession> = candidates
                        .into_iter()
                        .map(|(sid, group, _)| FilteredSession { id: sid, group })
                        .collect();
                    Self::scan_messages_body_selective(
                        conn,
                        &filtered,
                        &rem_terms,
                        roles_clause,
                        role_binds,
                        |group, seq, sid| {
                            let acc = groups.entry(group).or_default();
                            acc.msg_hits = acc.msg_hits.saturating_add(1);
                            if title_by_sid.get(&sid).copied().unwrap_or(false) {
                                acc.partial_title = true;
                            }
                            if acc.best_msg.is_none_or(|(prev_seq, _)| seq > prev_seq) {
                                acc.best_msg = Some((seq, sid));
                            }
                        },
                    )?;
                } else {
                    // A single newest-first scan serves all sessions missing these terms.
                    let candidate_groups: HashMap<i64, GroupKey> =
                        candidates.into_iter().map(|(sid, group, _)| (sid, group)).collect();
                    let scan_cap = if limit == 0 {
                        usize::MAX
                    } else if is_typed {
                        3_000
                    } else {
                        (limit as usize * 20).clamp(2_000, 6_000)
                    };
                    let mut scanned = 0;
                    scan.bodies(&rem_terms, |_, seq, sid| {
                        if let Some(group) = candidate_groups.get(&sid) {
                            let acc = groups.entry(group.clone()).or_default();
                            acc.msg_hits = acc.msg_hits.saturating_add(1);
                            if title_by_sid.get(&sid).copied().unwrap_or(false) {
                                acc.partial_title = true;
                            }
                            acc.best_msg.get_or_insert((seq, sid));
                        }
                        scanned += 1;
                        scanned < scan_cap
                    })?;
                }
            }
        }

        // 2. Message body matches (the index joined through lightweight `msg_meta`).
        if let Some(sessions) = selective {
            Self::scan_messages_body_selective(
                conn,
                sessions,
                terms,
                roles_clause,
                role_binds,
                |group, seq, sid| {
                    let acc = groups.entry(group).or_default();
                    acc.msg_hits = acc.msg_hits.saturating_add(1);
                    if acc.best_msg.is_none_or(|(prev_seq, _)| seq > prev_seq) {
                        acc.best_msg = Some((seq, sid));
                    }
                },
            )?;
        } else {
            let (target_groups, min_rows, max_rows, hard_max_rows) = if limit == 0 {
                (usize::MAX, usize::MAX, usize::MAX, usize::MAX)
            } else if is_typed {
                ((limit as usize).clamp(64, 200), 1_500, 4_000, 20_000)
            } else {
                let max_rows = (limit as usize * 200).clamp(2_000, 10_000);
                (
                    (limit as usize * 4).clamp(24, 150),
                    MIN_SCAN_ROWS.min((limit as usize * 100).max(500)),
                    max_rows,
                    (max_rows * 4).min(30_000),
                )
            };
            let mut budget_scanned = 0usize;
            let mut total_scanned = 0usize;
            scan.bodies(terms, |group, seq, sid| {
                let acc = groups.entry(group).or_default();
                acc.msg_hits = acc.msg_hits.saturating_add(1);
                // Reverse `seq` order yields newest matching message first.
                acc.best_msg.get_or_insert((seq, sid));
                total_scanned += 1;
                if acc.msg_hits <= PER_GROUP_BUDGET_CAP {
                    budget_scanned += 1;
                }
                limit == 0
                    || !((budget_scanned >= min_rows && groups.len() >= target_groups)
                        || budget_scanned >= max_rows
                        || total_scanned >= hard_max_rows)
            })?;
        }

        // Apply partial-title boost only to groups that actually matched.
        for group in partial_title_groups {
            if let Some(acc) = groups.get_mut(&group) {
                acc.partial_title = true;
            }
        }

        // 3. Apply recency decay against each group's activity time.
        let mut out = Vec::with_capacity(groups.len());
        for (key, acc) in groups {
            let raw = acc.raw_score();
            if raw <= 0.0 {
                continue;
            }
            let Some((recency_ms, sort_updated_at)) =
                Self::group_timestamps(conn, &key, filter.roots_only)?
            else {
                continue;
            };
            let age_days = now_ms.saturating_sub(recency_ms).max(0) as f64 / DAY_MILLIS;
            let score = raw / (1.0 + age_days / RECENCY_DAYS);
            let (best_msg_seq, matched_session_id) = acc.best_match();
            out.push(RankedGroup {
                key,
                score,
                sort_updated_at,
                best_msg_seq,
                matched_session_id,
            });
        }
        Ok(out)
    }

    /// Rank `SearchTerms::Any` by scanning each term with a bounded reverse-`seq` scan and
    /// estimating each term's IDF from the `seq` span it covered in O(1), so rare terms
    /// (`flaky`, `tantivy`) strongly outrank common terms (`test`, `search`) without ever paying
    /// O(N) `bm25()`.
    fn rank_any(
        scan: &Scan<'_>,
        parts: &[String],
        filter: &SessionFilter,
        limit: u32,
        now_ms: i64,
    ) -> Result<Vec<RankedGroup>, DbError> {
        let conn = scan.conn;
        // Two O(log N) B-tree endpoint seeks on `msg_meta` (avoiding a full-index `count(*)`
        // scan) to estimate corpus size and span for IDF weighting.
        let (min_seq, max_seq): (Option<i64>, Option<i64>) = conn.query_row(
            "SELECT (SELECT min(seq) FROM msg_meta), (SELECT max(seq) FROM msg_meta)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let (seq_span, n_docs) = match (min_seq, max_seq) {
            (Some(lo), Some(hi)) if hi >= lo => {
                ((hi - lo).max(1) as f64, (hi - lo + 1).max(1) as f64)
            }
            _ => (1.0, 1.0),
        };
        let max_seq_id = max_seq.unwrap_or(0);

        let term_scan_cap = if limit == 0 {
            usize::MAX
        } else {
            ANY_TERM_SCAN_LIMIT.max(limit as usize * 4)
        };
        let meta_limit = if limit == 0 {
            None
        } else {
            Some(ANY_TERM_SCAN_LIMIT.max(limit as usize * 4))
        };

        let mut term_idfs = Vec::with_capacity(parts.len());
        let mut groups: HashMap<GroupKey, AnyGroupAcc> = HashMap::new();

        for (ti, part) in parts.iter().enumerate() {
            let terms = QueryTerms::from_parts([(part.as_str(), true)], false);
            // Per-group `(hit_count, best_seq, best_sid)` for this term: keeps full hit counts for
            // ranking while capping each group's contribution to `budget_scanned`.
            let mut term_hits: HashMap<GroupKey, (u32, i64, i64)> = HashMap::new();
            let mut total_seen = 0usize;
            let mut budget_scanned = 0usize;
            let mut oldest_seq = 0i64;
            let mut hit_cap = false;

            let hard_cap = term_scan_cap.saturating_mul(4);
            scan.bodies(&terms, |group, seq, sid| {
                total_seen += 1;
                oldest_seq = seq;
                let entry = term_hits.entry(group).or_insert((0, seq, sid));
                entry.0 = entry.0.saturating_add(1);
                if entry.0 <= PER_GROUP_BUDGET_CAP {
                    budget_scanned += 1;
                }
                hit_cap = budget_scanned >= term_scan_cap || total_seen >= hard_cap;
                !hit_cap
            })?;

            let est_df = if total_seen == 0 {
                1.0
            } else if !hit_cap {
                total_seen as f64
            } else {
                let covered = (max_seq_id - oldest_seq).max(1) as f64;
                ((total_seen as f64) * (seq_span / covered)).clamp(total_seen as f64, n_docs)
            };
            let idf = (((n_docs - est_df + 0.5) / (est_df + 0.5)) + 1.0).max(1.0).ln().max(0.5);
            term_idfs.push(idf);

            for (group, (count, seq, sid)) in term_hits {
                let acc = groups.entry(group).or_default();
                *acc.body_hits.entry(ti).or_insert(0) += count;
                if acc.best_msg.is_none_or(|(prev_idf, prev_seq, _)| {
                    idf.total_cmp(&prev_idf).then_with(|| seq.cmp(&prev_seq)).is_gt()
                }) {
                    acc.best_msg = Some((idf, seq, sid));
                }
            }

            for scope in [Scope::Title, Scope::Meta] {
                scan.sessions(&terms, scope, meta_limit, |group, sid| {
                    let acc = groups.entry(group).or_default();
                    if matches!(scope, Scope::Title) {
                        acc.title_terms.insert(ti);
                    } else {
                        acc.meta_terms.insert(ti);
                    }
                    if acc.best_meta_session.is_none_or(|(prev_idf, _)| idf > prev_idf) {
                        acc.best_meta_session = Some((idf, sid));
                    }
                })?;
            }
        }

        let mut out = Vec::with_capacity(groups.len());
        for (key, acc) in groups {
            let mut raw = 0.0;
            for (ti, &idf) in term_idfs.iter().enumerate() {
                let title_hit = acc.title_terms.contains(&ti);
                let body_cnt = acc.body_hits.get(&ti).copied().unwrap_or(0);
                let meta_hit = acc.meta_terms.contains(&ti);
                if title_hit {
                    raw += idf * TITLE_MATCH_SCORE;
                } else if body_cnt > 0 {
                    let c = f64::from(body_cnt);
                    raw += idf * (1.0 + (1.2 * c) / (c + 1.2));
                } else if meta_hit {
                    raw += idf * 0.5;
                }
            }
            if raw <= 0.0 {
                continue;
            }
            let Some((recency_ms, sort_updated_at)) =
                Self::group_timestamps(conn, &key, filter.roots_only)?
            else {
                continue;
            };
            let age_days = now_ms.saturating_sub(recency_ms).max(0) as f64 / DAY_MILLIS;
            let score = raw / (1.0 + age_days / RECENCY_DAYS);
            let (best_msg_seq, matched_session_id) = match acc.best_msg {
                Some((_, seq, sid)) => (Some(seq), Some(sid)),
                None => (None, acc.best_meta_session.map(|(_, sid)| sid)),
            };
            out.push(RankedGroup {
                key,
                score,
                sort_updated_at,
                best_msg_seq,
                matched_session_id,
            });
        }
        Ok(out)
    }

    /// Check indexed message bodies of a small set of candidate sessions directly against
    /// `query_terms` so a broad query can still find an older filtered result.
    fn scan_messages_body_selective(
        conn: &Connection,
        sessions: &[FilteredSession],
        query_terms: &QueryTerms,
        roles_clause: &str,
        role_binds: &[Bind],
        mut on_hit: impl FnMut(GroupKey, i64, i64),
    ) -> Result<(), DbError> {
        if query_terms.phrases.is_empty() {
            return Ok(());
        }
        let sql = format!(
            "SELECT m.seq, msg.content, msg.content_z FROM msg_meta m JOIN messages msg ON \
             msg.seq = m.seq WHERE m.session = ?{roles_clause} ORDER BY m.seq DESC"
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let role_vals = bind_values(role_binds);
        for s in sessions {
            let mut params = Vec::with_capacity(1 + role_vals.len());
            params.push(Value::Integer(s.id));
            params.extend(role_vals.iter().cloned());
            let mut rows = stmt.query(params_from_iter(params))?;
            while let Some(row) = rows.next()? {
                let seq: i64 = row.get(0)?;
                let content: String = row.get(1)?;
                let content_z: Option<Vec<u8>> = row.get(2)?;
                let held = Self::phrases_in_message(content, content_z, query_terms);
                if held.is_ok_and(|held| held.len() == query_terms.phrases.len()) {
                    on_hit(s.group.clone(), seq, s.id);
                }
            }
        }
        Ok(())
    }

    /// Return `(recency_ms, sort_updated_at)` for a group: `(group_updated_at, root.updated_at)`
    /// when `roots_only` is set, else `(s.updated_at, s.updated_at)`.
    fn group_timestamps(
        conn: &Connection,
        key: &GroupKey,
        roots_only: bool,
    ) -> Result<Option<(i64, i64)>, DbError> {
        if roots_only {
            let mut stmt = conn.prepare_cached(
                "SELECT s.updated_at, (SELECT max(c.updated_at) FROM sessions c WHERE \
                 c.root_harness = s.harness AND c.root_session_id = s.session_id) FROM sessions s \
                 WHERE s.harness = ? AND s.session_id = ?",
            )?;
            let mut rows = stmt.query(rusqlite::params![key.harness, &key.session_id])?;
            match rows.next()? {
                Some(row) => {
                    let updated_at: i64 = row.get(0)?;
                    let group_updated_at: Option<i64> = row.get(1)?;
                    Ok(Some((group_updated_at.unwrap_or(updated_at), updated_at)))
                }
                None => Ok(None),
            }
        } else {
            let mut stmt = conn.prepare_cached(
                "SELECT updated_at FROM sessions WHERE harness = ? AND session_id = ?",
            )?;
            let mut rows = stmt.query(rusqlite::params![key.harness, &key.session_id])?;
            match rows.next()? {
                Some(row) => {
                    let updated_at: i64 = row.get(0)?;
                    Ok(Some((updated_at, updated_at)))
                }
                None => Ok(None),
            }
        }
    }

    /// Hydrate the final winning `ranked` groups into full [`SessionMatch`] structs with
    /// highlighted titles, match snippets, and exact `message_index`.
    fn hydrate_matches(
        conn: &Connection,
        ranked: &[RankedGroup],
        terms: &SearchTerms,
        filter: &SessionFilter,
        roles_clause: &str,
        role_binds: &[Bind],
        detail_limit: Option<usize>,
    ) -> Result<Vec<SessionMatch>, DbError> {
        let highlighter = TextHighlighter::default();
        let query_terms = QueryTerms::parse(terms);
        let group_select = if filter.roots_only {
            group_columns!()
        } else {
            no_group_columns!()
        };
        let session_sql = format!(
            "SELECT {}, {group_select} FROM sessions s WHERE s.harness = ? AND s.session_id = ?",
            session_columns!(),
        );
        // Split the `match_index` count into a pure covering-index `<` scan on
        // `messages_session_timestamp` plus an equality tie-breaker so SQLite avoids `MULTI-INDEX OR`.
        let msg_by_seq_sql = "\
            SELECT m.content, m.content_z, (SELECT count(*) FROM messages p WHERE p.session = \
                              m.session AND p.timestamp < m.timestamp) + (SELECT count(*) FROM \
                              messages p WHERE p.session = m.session AND p.timestamp = \
                              m.timestamp AND p.id < m.id) AS match_index, ms.harness, \
                              ms.session_id, ms.title FROM messages m JOIN sessions ms ON ms.id = \
                              m.session WHERE m.seq = ?";

        let fallback_msg_sql = format!(
            "SELECT m.content, m.content_z, (SELECT count(*) FROM messages p WHERE p.session = \
             m.session AND p.timestamp < m.timestamp) + (SELECT count(*) FROM messages p WHERE \
             p.session = m.session AND p.timestamp = m.timestamp AND p.id < m.id) AS match_index, \
             ms.harness, ms.session_id, ms.title FROM messages m JOIN sessions ms ON ms.id = \
             m.session WHERE m.session = ?{roles_clause} ORDER BY m.timestamp, m.id LIMIT 1"
        );
        let session_handle_sql = "SELECT harness, session_id, title FROM sessions WHERE id = ?";

        let role_vals = bind_values(role_binds);
        let mut session_stmt = conn.prepare_cached(&session_sql)?;
        let mut msg_stmt = conn.prepare_cached(msg_by_seq_sql)?;
        let mut fallback_stmt = conn.prepare_cached(&fallback_msg_sql)?;
        let mut handle_stmt = conn.prepare_cached(session_handle_sql)?;

        let mut out = Vec::with_capacity(ranked.len());
        for (rank_idx, entry) in ranked.iter().enumerate() {
            let mut srows =
                session_stmt.query(rusqlite::params![entry.key.harness, &entry.key.session_id])?;
            let Some(srow) = srows.next()? else {
                continue;
            };
            let session = Self::session_from_row(session_row_from_rusqlite(srow)?)?;

            let hydrate_detail = detail_limit.is_none_or(|n| rank_idx < n);
            if !hydrate_detail {
                let title_text = session.title.clone().unwrap_or_default();
                let title = if query_terms.matched_by(&title_text) {
                    query_terms.highlight(highlighter, &title_text)
                } else {
                    highlighter.as_highlighted(highlighter.sanitize(&title_text).into_owned())
                };
                out.push(SessionMatch {
                    session,
                    title,
                    preview: highlighter.as_highlighted(String::new()),
                    message_index: 0,
                    matched: None,
                    score: entry.score,
                });
                continue;
            }

            let (
                match_content,
                match_content_z,
                match_index,
                match_harness,
                match_session_id,
                match_title,
            ) = if let Some(seq) = entry.best_msg_seq {
                let mut mrows = msg_stmt.query([seq])?;
                if let Some(mrow) = mrows.next()? {
                    (
                        mrow.get::<_, String>(0)?,
                        mrow.get::<_, Option<Vec<u8>>>(1)?,
                        mrow.get::<_, i64>(2)?,
                        mrow.get::<_, i64>(3)?,
                        mrow.get::<_, String>(4)?,
                        mrow.get::<_, Option<String>>(5)?,
                    )
                } else {
                    (
                        String::new(),
                        None,
                        0,
                        entry.key.harness,
                        entry.key.session_id.clone(),
                        session.title.clone(),
                    )
                }
            } else if let Some(sid) = entry.matched_session_id {
                let mut params = Vec::with_capacity(1 + role_vals.len());
                params.push(Value::Integer(sid));
                params.extend(role_vals.iter().cloned());
                let mut frows = fallback_stmt.query(params_from_iter(params))?;
                if let Some(frow) = frows.next()? {
                    (
                        frow.get::<_, String>(0)?,
                        frow.get::<_, Option<Vec<u8>>>(1)?,
                        frow.get::<_, i64>(2)?,
                        frow.get::<_, i64>(3)?,
                        frow.get::<_, String>(4)?,
                        frow.get::<_, Option<String>>(5)?,
                    )
                } else {
                    let mut hrows = handle_stmt.query([sid])?;
                    if let Some(hrow) = hrows.next()? {
                        (
                            String::new(),
                            None,
                            0,
                            hrow.get::<_, i64>(0)?,
                            hrow.get::<_, String>(1)?,
                            hrow.get::<_, Option<String>>(2)?,
                        )
                    } else {
                        (
                            String::new(),
                            None,
                            0,
                            entry.key.harness,
                            entry.key.session_id.clone(),
                            session.title.clone(),
                        )
                    }
                }
            } else {
                (
                    String::new(),
                    None,
                    0,
                    entry.key.harness,
                    entry.key.session_id.clone(),
                    session.title.clone(),
                )
            };

            let title_text = session.title.clone().unwrap_or_default();
            let body = if match_content.is_empty() && match_content_z.is_none() {
                String::new()
            } else {
                Self::body_from_parts(match_content, match_content_z).unwrap_or_else(|err| {
                    warn!(?err, "failed to decode matched ai-session message; empty preview");
                    String::new()
                })
            };
            let preview = Self::preview_snippet(&body, &query_terms, SNIPPET_TOKENS);

            let matched_handle = HarnessSession {
                harness: Self::harness_from_repr(match_harness)?,
                session: NativeSessionId::from(match_session_id),
            };
            let (title, matched) = if matched_handle == session.handle {
                (query_terms.highlight(highlighter, &title_text), None)
            } else {
                let title = if query_terms.matched_by(&title_text) {
                    query_terms.highlight(highlighter, &title_text)
                } else {
                    highlighter.as_highlighted(highlighter.sanitize(&title_text).into_owned())
                };
                let matched_title = match_title.unwrap_or_default();
                (
                    title,
                    Some(MatchedSession {
                        handle: matched_handle,
                        title: query_terms.highlight(highlighter, &matched_title),
                    }),
                )
            };

            out.push(SessionMatch {
                session,
                title,
                preview: query_terms.highlight(highlighter, &preview),
                message_index: u64::try_from(match_index).unwrap_or(0),
                matched,
                score: entry.score,
            });
        }
        Ok(out)
    }

    /// Fetch children of many roots in one batched query (eliminating N+1 `children()` round trips
    /// in the resume TUI's `with_forks`).
    pub(super) fn children_of_many_sync(
        conn: &Connection,
        roots: &[HarnessSession],
    ) -> Result<HashMap<HarnessSession, Vec<super::Session>>, DbError> {
        if roots.is_empty() {
            return Ok(HashMap::new());
        }
        let mut by_root: HashMap<HarnessSession, Vec<super::Session>> =
            HashMap::with_capacity(roots.len());
        let sql = format!(
            "SELECT {}, {} FROM sessions s WHERE s.root_harness = ? AND s.root_session_id = ? AND \
             NOT (s.harness = ? AND s.session_id = ?) ORDER BY s.updated_at DESC, s.session_id",
            session_columns!(),
            no_group_columns!(),
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        for root in roots {
            let h = root.harness as i64;
            let sid = root.session.as_ref();
            let mut rows = stmt.query(rusqlite::params![h, sid, h, sid])?;
            let mut children = Vec::new();
            while let Some(row) = rows.next()? {
                children.push(Self::session_from_row(session_row_from_rusqlite(row)?)?);
            }
            if !children.is_empty() {
                by_root.insert(root.clone(), children);
            }
        }
        Ok(by_root)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::super::tests::{message_in, sample_handle};
    use super::*;

    #[rstest]
    #[case::bounded(2, vec![3, 2])]
    #[case::everything(usize::MAX, vec![3, 2, 1])]
    #[tokio::test]
    async fn a_pass_decodes_the_newest_unindexed_messages_first(
        #[case] decode_limit: usize,
        #[case] expected: Vec<i64>,
    ) {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        for i in 1..=3 {
            db.append(&message_in(&sample_handle(), i, "woodland")).await.unwrap();
        }
        let found = db
            .reader
            .run(move |conn| {
                let query = QueryTerms::parse(&SearchTerms::Typed("wood".into()));
                let scan = Scan {
                    conn,
                    index: Snapshot::default(),
                    sessions: None,
                    query: &query,
                    decoded: RefCell::default(),
                    decode_limit,
                    session_clause: "",
                    session_binds: &[],
                    roles_clause: "",
                    role_binds: &[],
                    group: "s.harness, s.session_id",
                };
                let mut found = Vec::new();
                // The second pass uses what the first one decoded.
                for _ in 0..2 {
                    found.clear();
                    scan.bodies(&query, |_, seq, _| {
                        found.push(seq);
                        true
                    })?;
                }
                Ok(found)
            })
            .await
            .unwrap();
        assert_eq!(found, expected);
    }
}
