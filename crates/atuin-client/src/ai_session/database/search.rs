//! Fast full-text search over the ai-session sidecar on a read-only `rusqlite` connection pool.
//!
//! Why a synchronous read-only `rusqlite` reader beside the `sqlx` pool (matching [`super::write`]):
//! - Streaming thousands of candidate posting hits over `sqlx` pays an async channel round-trip per
//!   row; stepping a prepared statement directly on a blocking thread takes microseconds.
//! - Early stopping in Rust by distinct matching groups (sessions or roots) avoids SQLite's
//!   `MATERIALIZED` + temp B-tree `GROUP BY` and avoids evaluating O(N) `bm25()` across hundreds of
//!   thousands or millions of rows.
//! - Adaptive query planning flips selective session filters (`<= SELECTIVE_SESSION_LIMIT`) to a
//!   session-driven `INDEX 0:=M1` lookup while keeping unfiltered/broad queries strictly O(K) via
//!   reverse-rowid scans (`ORDER BY messages_fts.rowid DESC`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use atuin_common::db::sqlite::fts::{TextHighlighter, match_expression, prefix_match_expression};
use jiff::Timestamp;
use parking_lot::Mutex;
use rusqlite::types::Value;
use rusqlite::{Connection, OpenFlags, Row, params_from_iter};
use tracing::warn;

use super::index::IndexedText;
use super::{
    AiSessionDatabase, Bind, DAY_MILLIS, DbError, QueryTerms, RECENCY_DAYS, SNIPPET_TOKENS,
    SessionRow, TITLE_WEIGHT,
};
use crate::ai_session::{
    HarnessSession, MatchedSession, NativeSessionId, SearchTerms, SessionFilter, SessionMatch,
};

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const STATEMENT_CACHE: usize = 64;
const MAX_POOLED_CONNS: usize = 4;

/// If session-level filters match at most this many sessions, drive the search from those sessions
/// into `messages_fts` (`rowid = seq`) instead of scanning the global FTS posting list.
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

/// Maximum `sessions_fts` rows scanned when `limit > 0`.
const META_SCAN_CAP: usize = 2_000;

/// Maximum partial-title sessions inspected for multi-term title boost.
const PARTIAL_TITLE_CAP: usize = 250;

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
    location: Arc<str>,
    is_uri: bool,
    pool: Arc<Mutex<Vec<Connection>>>,
}

impl Reader {
    pub(super) fn new(location: String, is_uri: bool) -> Self {
        Self {
            location: Arc::from(location),
            is_uri,
            pool: Arc::default(),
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
        // 64 MiB page cache (covers `msg_meta`, `sessions`, `sessions_fts` and hot posting pages)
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
            Ok(result) => result,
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
    /// Matched session id if `sessions_fts` title matched.
    title_session: Option<i64>,
    /// Matched session id if `sessions_fts` metadata matched.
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

    /// The matched message `seq` (if any) and the session id that matched (for `matched` / fallback
    /// preview when only `sessions_fts` matched).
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
        || filter.model.is_some()
        || filter.updated_since.is_some()
        || filter.exclude_subagents
}

/// Quote a single NUL-cleaned term as a prefix FTS5 expression (`"term"*`).
fn quoted_prefix(term: &str) -> String {
    let mut out = String::with_capacity(term.len() + 3);
    out.push('"');
    for (i, part) in term.split('"').enumerate() {
        if i > 0 {
            out.push_str("\"\"");
        }
        out.push_str(part);
    }
    out.push_str("\"*");
    out
}

/// Quote a single NUL-cleaned term as an exact FTS5 expression (`"term"`).
fn quoted_exact(term: &str) -> String {
    let mut out = String::with_capacity(term.len() + 2);
    out.push('"');
    for (i, part) in term.split('"').enumerate() {
        if i > 0 {
            out.push_str("\"\"");
        }
        out.push_str(part);
    }
    out.push('"');
    out
}

/// Extract the individual non-empty FTS parts of `SearchTerms::Any` (matching `join_quoted`).
fn any_parts(terms: &[String]) -> Vec<String> {
    terms
        .iter()
        .flat_map(|t| t.split('\0'))
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Individual term parts `(raw_term, fts_expr, is_prefix)` for `All` / `Typed`, used for
/// multi-term partial-title boosting and cross-(sessions_fts, messages_fts) completion.
fn individual_term_parts(terms: &SearchTerms) -> Vec<(String, String, bool)> {
    match terms {
        SearchTerms::All(items) => items
            .iter()
            .flat_map(|t| t.split('\0'))
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(|p| (p.to_owned(), quoted_exact(p), false))
            .collect(),
        SearchTerms::Typed(line) => {
            let parts: Vec<&str> = line
                .split_whitespace()
                .flat_map(|w| w.split('\0'))
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .collect();
            let prefix_last = QueryTerms::prefixes_last(line);
            parts
                .iter()
                .enumerate()
                .map(|(i, part)| {
                    let is_prefix = prefix_last && i + 1 == parts.len();
                    let fts = if is_prefix {
                        quoted_prefix(part)
                    } else {
                        quoted_exact(part)
                    };
                    ((*part).to_owned(), fts, is_prefix)
                })
                .collect()
        }
        SearchTerms::Any(items) => any_parts(items)
            .into_iter()
            .map(|p| {
                let fts = quoted_prefix(&p);
                (p, fts, true)
            })
            .collect(),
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
        terms: &SearchTerms,
        filter: &SessionFilter,
        limit: u32,
        detail_limit: Option<usize>,
    ) -> Result<Vec<SessionMatch>, DbError> {
        let now_ms = Self::millis(Timestamp::now());
        // Hold one read-only WAL snapshot across ranking and hydration so a concurrent daemon
        // reset/replay cannot mix `messages.seq` rows from different generations.
        let tx = conn.unchecked_transaction()?;
        let text = IndexedText::of(&tx)?;
        let (session_clause, session_binds) = Self::filter_clause(filter);
        let (roles_clause, role_binds) = Self::roles_clause(&filter.roles)?;

        // Check whether session-level filters narrow the corpus to a small set (`<= 250`).
        // If so, driving from those sessions into FTS5 (`INDEX 0:=M1`) is O(filtered_docs) instead
        // of scanning the global posting list — critical at 10x/100x for rare workspaces/branches.
        let has_prefix = match terms {
            SearchTerms::Any(_) => true,
            SearchTerms::Typed(line) => QueryTerms::prefixes_last(line),
            SearchTerms::All(_) => false,
        };
        let selective =
            Self::try_selective_sessions(&tx, filter, &session_clause, &session_binds, has_prefix)?;
        if let Some(ref sessions) = selective
            && sessions.is_empty()
        {
            return Ok(Vec::new());
        }

        let mut ranked = match terms {
            SearchTerms::Any(raw_terms) => {
                let parts = any_parts(raw_terms);
                if parts.is_empty() {
                    return Ok(Vec::new());
                }
                Self::rank_any(
                    &tx,
                    &parts,
                    filter,
                    limit,
                    now_ms,
                    &session_clause,
                    &session_binds,
                    &roles_clause,
                    &role_binds,
                    selective.as_deref(),
                )?
            }
            SearchTerms::All(_) | SearchTerms::Typed(_) => {
                let expr = match terms {
                    SearchTerms::All(items) => match_expression(items),
                    SearchTerms::Typed(line) if QueryTerms::prefixes_last(line) => {
                        prefix_match_expression(line)
                    }
                    SearchTerms::Typed(line) => match_expression(line.split_whitespace()),
                    SearchTerms::Any(_) => unreachable!(),
                };
                let Some(expr) = expr else {
                    return Ok(Vec::new());
                };
                let term_parts = individual_term_parts(terms);
                let is_typed = matches!(terms, SearchTerms::Typed(_));
                Self::rank_all(
                    &tx,
                    text,
                    &expr,
                    &term_parts,
                    is_typed,
                    filter,
                    limit,
                    now_ms,
                    &session_clause,
                    &session_binds,
                    &roles_clause,
                    &role_binds,
                    selective.as_deref(),
                )?
            }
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

        Self::hydrate_matches(
            &tx,
            text,
            &ranked,
            terms,
            filter,
            &roles_clause,
            &role_binds,
            detail_limit,
        )
    }

    /// If `filter` has session-level constraints and matches at most `SELECTIVE_SESSION_LIMIT`
    /// sessions (and at most `SELECTIVE_MSG_LIMIT` total indexed messages), return them; otherwise
    /// return `None` to use the general FTS-driven path.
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
        if out.is_empty() {
            return Ok(Some(out));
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

    #[allow(clippy::too_many_arguments)]
    fn rank_all(
        conn: &Connection,
        text: IndexedText,
        expr: &str,
        term_parts: &[(String, String, bool)],
        is_typed: bool,
        filter: &SessionFilter,
        limit: u32,
        now_ms: i64,
        session_clause: &str,
        session_binds: &[Bind],
        roles_clause: &str,
        role_binds: &[Bind],
        selective: Option<&[FilteredSession]>,
    ) -> Result<Vec<RankedGroup>, DbError> {
        let mut groups: HashMap<GroupKey, GroupAcc> = HashMap::new();
        let (gh, gs) = if filter.roots_only {
            ("s.root_harness", "s.root_session_id")
        } else {
            ("s.harness", "s.session_id")
        };

        let meta_limit = if limit == 0 {
            None
        } else {
            Some((limit as usize * 4).clamp(2_000, META_SCAN_CAP))
        };

        // 1. Session title & combined (title + metadata) matches (`sessions_fts`). Matching `expr`
        // across all columns catches mixed queries with one term in `title` and another in `meta`.
        if let Some(sessions) = selective {
            Self::scan_sessions_fts_selective(
                conn,
                sessions,
                &format!("title : ({expr})"),
                roles_clause,
                role_binds,
                |group, sid| {
                    groups.entry(group).or_default().title_session.get_or_insert(sid);
                },
            )?;
            Self::scan_sessions_fts_selective(
                conn,
                sessions,
                expr,
                roles_clause,
                role_binds,
                |group, sid| {
                    groups.entry(group).or_default().meta_session.get_or_insert(sid);
                },
            )?;
        } else {
            Self::scan_sessions_fts_global(
                conn,
                &format!("title : ({expr})"),
                gh,
                gs,
                session_clause,
                session_binds,
                roles_clause,
                role_binds,
                meta_limit,
                |group, sid| {
                    groups.entry(group).or_default().title_session.get_or_insert(sid);
                },
            )?;
            Self::scan_sessions_fts_global(
                conn,
                expr,
                gh,
                gs,
                session_clause,
                session_binds,
                roles_clause,
                role_binds,
                meta_limit,
                |group, sid| {
                    groups.entry(group).or_default().meta_session.get_or_insert(sid);
                },
            )?;
        }

        // Collect per-term `sessions_fts` hits for multi-term queries (`term_parts.len() >= 2`) so:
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
            for (ti, (_, texpr, _)) in term_parts.iter().enumerate() {
                let bit = 1u64 << ti;
                let title_expr = format!("title : ({texpr})");
                let meta_expr = format!("meta : ({texpr})");
                if let Some(sessions) = selective {
                    Self::scan_sessions_fts_selective(
                        conn,
                        sessions,
                        &title_expr,
                        roles_clause,
                        role_binds,
                        |group, sid| {
                            partial_title_groups.insert(group.clone());
                            let entry =
                                session_term_masks.entry(sid).or_insert_with(|| (group, 0, 0));
                            entry.1 |= bit;
                            entry.2 |= bit;
                        },
                    )?;
                    Self::scan_sessions_fts_selective(
                        conn,
                        sessions,
                        &meta_expr,
                        roles_clause,
                        role_binds,
                        |group, sid| {
                            let entry =
                                session_term_masks.entry(sid).or_insert_with(|| (group, 0, 0));
                            entry.2 |= bit;
                        },
                    )?;
                } else {
                    Self::scan_sessions_fts_global(
                        conn,
                        &title_expr,
                        gh,
                        gs,
                        session_clause,
                        session_binds,
                        roles_clause,
                        role_binds,
                        partial_cap,
                        |group, sid| {
                            partial_title_groups.insert(group.clone());
                            let entry =
                                session_term_masks.entry(sid).or_insert_with(|| (group, 0, 0));
                            entry.1 |= bit;
                            entry.2 |= bit;
                        },
                    )?;
                    Self::scan_sessions_fts_global(
                        conn,
                        &meta_expr,
                        gh,
                        gs,
                        session_clause,
                        session_binds,
                        roles_clause,
                        role_binds,
                        partial_cap,
                        |group, sid| {
                            let entry =
                                session_term_masks.entry(sid).or_insert_with(|| (group, 0, 0));
                            entry.2 |= bit;
                        },
                    )?;
                }
            }
        }

        // Cross-(sessions_fts, messages_fts) completion: for sessions whose title/meta held a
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
                let rem_expr = term_parts
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| (missing & (1u64 << i)) != 0)
                    .map(|(_, (_, e, _))| e.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                let title_by_sid: HashMap<i64, bool> =
                    candidates.iter().map(|(sid, _, has_t)| (*sid, *has_t)).collect();
                let small_candidates = candidates.len() <= 32
                    && Self::count_msg_meta_for_sessions(
                        conn,
                        candidates.iter().map(|(sid, _, _)| *sid),
                        256,
                    )? <= 256;
                if small_candidates && !rem_expr.contains('*') {
                    // Exact non-prefix remaining terms: fast `INDEX 0:=M1` point lookups.
                    let filtered: Vec<FilteredSession> = candidates
                        .into_iter()
                        .map(|(sid, group, _)| FilteredSession { id: sid, group })
                        .collect();
                    Self::scan_messages_fts_selective(
                        conn,
                        &filtered,
                        &rem_expr,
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
                } else if small_candidates {
                    // Prefix wildcard on a small candidate set: check the candidate sessions'
                    // indexed message bodies directly in Rust so neither FTS5 per-row prefix
                    // expansion nor unrelated newer messages can starve the match.
                    let rem_terms = QueryTerms::from_parts(
                        term_parts
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| (missing & (1u64 << i)) != 0)
                            .map(|(_, (raw, _, is_prefix))| (raw.as_str(), *is_prefix)),
                        false,
                    );
                    let filtered: Vec<FilteredSession> = candidates
                        .into_iter()
                        .map(|(sid, group, _)| FilteredSession { id: sid, group })
                        .collect();
                    Self::scan_messages_body_selective(
                        conn,
                        text,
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
                    // Drive from chronological `messages_fts` once and filter by `candidate_groups`
                    // in O(1), avoiding repeated FTS5 prefix expansions or large session scans.
                    let candidate_groups: HashMap<i64, GroupKey> =
                        candidates.into_iter().map(|(sid, group, _)| (sid, group)).collect();
                    let scan_cap = if limit == 0 {
                        usize::MAX
                    } else if is_typed {
                        3_000
                    } else {
                        (limit as usize * 20).clamp(2_000, 6_000)
                    };
                    let sql = format!(
                        "SELECT m.seq, m.session FROM messages_fts f JOIN msg_meta m ON m.seq = \
                         f.rowid WHERE f.messages_fts MATCH ?{roles_clause} ORDER BY f.rowid DESC"
                    );
                    let mut params = Vec::with_capacity(1 + role_binds.len());
                    params.push(Value::Text(rem_expr));
                    params.extend(bind_values(role_binds));
                    let mut stmt = conn.prepare_cached(&sql)?;
                    let mut rows = stmt.query(params_from_iter(params))?;
                    let mut scanned = 0usize;
                    while let Some(row) = rows.next()? {
                        let seq: i64 = row.get(0)?;
                        let sid: i64 = row.get(1)?;
                        if let Some(group) = candidate_groups.get(&sid) {
                            let acc = groups.entry(group.clone()).or_default();
                            acc.msg_hits = acc.msg_hits.saturating_add(1);
                            if title_by_sid.get(&sid).copied().unwrap_or(false) {
                                acc.partial_title = true;
                            }
                            acc.best_msg.get_or_insert((seq, sid));
                        }
                        scanned += 1;
                        if scanned >= scan_cap {
                            break;
                        }
                    }
                }
            }
        }

        // 2. Message body matches (`messages_fts` joined through lightweight `msg_meta`).
        if let Some(sessions) = selective {
            Self::scan_messages_fts_selective(
                conn,
                sessions,
                expr,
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
            let sql = format!(
                "SELECT m.seq, m.session, {gh}, {gs} FROM messages_fts f JOIN msg_meta m ON m.seq \
                 = f.rowid JOIN sessions s ON s.id = m.session WHERE f.messages_fts MATCH \
                 ?{session_clause}{roles_clause} ORDER BY f.rowid DESC"
            );
            let mut params = Vec::with_capacity(1 + session_binds.len() + role_binds.len());
            params.push(Value::Text(expr.to_owned()));
            params.extend(bind_values(session_binds));
            params.extend(bind_values(role_binds));

            let mut stmt = conn.prepare_cached(&sql)?;
            let mut rows = stmt.query(params_from_iter(params))?;
            let mut budget_scanned = 0usize;
            let mut total_scanned = 0usize;
            while let Some(row) = rows.next()? {
                let seq: i64 = row.get(0)?;
                let sid: i64 = row.get(1)?;
                let group = GroupKey {
                    harness: row.get(2)?,
                    session_id: row.get(3)?,
                };
                let acc = groups.entry(group).or_default();
                acc.msg_hits = acc.msg_hits.saturating_add(1);
                // Reverse `seq` order yields newest matching message first.
                acc.best_msg.get_or_insert((seq, sid));
                total_scanned += 1;
                if acc.msg_hits <= PER_GROUP_BUDGET_CAP {
                    budget_scanned += 1;
                }
                if limit != 0
                    && ((budget_scanned >= min_rows && groups.len() >= target_groups)
                        || budget_scanned >= max_rows
                        || total_scanned >= hard_max_rows)
                {
                    break;
                }
            }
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
    #[allow(clippy::too_many_arguments)]
    fn rank_any(
        conn: &Connection,
        parts: &[String],
        filter: &SessionFilter,
        limit: u32,
        now_ms: i64,
        session_clause: &str,
        session_binds: &[Bind],
        roles_clause: &str,
        role_binds: &[Bind],
        selective: Option<&[FilteredSession]>,
    ) -> Result<Vec<RankedGroup>, DbError> {
        let (gh, gs) = if filter.roots_only {
            ("s.root_harness", "s.root_session_id")
        } else {
            ("s.harness", "s.session_id")
        };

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
            let expr = quoted_prefix(part);
            // Per-group `(hit_count, best_seq, best_sid)` for this term: keeps full hit counts for
            // ranking while capping each group's contribution to `budget_scanned`.
            let mut term_hits: HashMap<GroupKey, (u32, i64, i64)> = HashMap::new();
            let mut total_seen = 0usize;
            let mut budget_scanned = 0usize;
            let mut oldest_seq = 0i64;
            let mut hit_cap = false;

            if let Some(sessions) = selective {
                Self::scan_messages_fts_selective(
                    conn,
                    sessions,
                    &expr,
                    roles_clause,
                    role_binds,
                    |group, seq, sid| {
                        let entry = term_hits.entry(group).or_insert((0, seq, sid));
                        entry.0 = entry.0.saturating_add(1);
                        if seq > entry.1 {
                            entry.1 = seq;
                            entry.2 = sid;
                        }
                        total_seen += 1;
                    },
                )?;
            } else {
                let hard_cap = term_scan_cap.saturating_mul(4);
                let sql = format!(
                    "SELECT m.seq, m.session, {gh}, {gs} FROM messages_fts f JOIN msg_meta m ON \
                     m.seq = f.rowid JOIN sessions s ON s.id = m.session WHERE f.messages_fts \
                     MATCH ?{session_clause}{roles_clause} ORDER BY f.rowid DESC"
                );
                let mut params = Vec::with_capacity(1 + session_binds.len() + role_binds.len());
                params.push(Value::Text(expr.clone()));
                params.extend(bind_values(session_binds));
                params.extend(bind_values(role_binds));

                let mut stmt = conn.prepare_cached(&sql)?;
                let mut rows = stmt.query(params_from_iter(params))?;
                while let Some(row) = rows.next()? {
                    let seq: i64 = row.get(0)?;
                    let sid: i64 = row.get(1)?;
                    let group = GroupKey {
                        harness: row.get(2)?,
                        session_id: row.get(3)?,
                    };
                    total_seen += 1;
                    oldest_seq = seq;
                    let entry = term_hits.entry(group).or_insert((0, seq, sid));
                    entry.0 = entry.0.saturating_add(1);
                    if entry.0 <= PER_GROUP_BUDGET_CAP {
                        budget_scanned += 1;
                    }
                    if budget_scanned >= term_scan_cap || total_seen >= hard_cap {
                        hit_cap = true;
                        break;
                    }
                }
            }

            let est_df = if total_seen == 0 {
                1.0
            } else if !hit_cap || selective.is_some() {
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

            // Session title & metadata hits for this term.
            let title_expr = format!("title : ({expr})");
            let meta_expr = format!("meta : ({expr})");
            if let Some(sessions) = selective {
                Self::scan_sessions_fts_selective(
                    conn,
                    sessions,
                    &title_expr,
                    roles_clause,
                    role_binds,
                    |group, sid| {
                        let acc = groups.entry(group).or_default();
                        acc.title_terms.insert(ti);
                        if acc.best_meta_session.is_none_or(|(prev_idf, _)| idf > prev_idf) {
                            acc.best_meta_session = Some((idf, sid));
                        }
                    },
                )?;
                Self::scan_sessions_fts_selective(
                    conn,
                    sessions,
                    &meta_expr,
                    roles_clause,
                    role_binds,
                    |group, sid| {
                        let acc = groups.entry(group).or_default();
                        acc.meta_terms.insert(ti);
                        if acc.best_meta_session.is_none_or(|(prev_idf, _)| idf > prev_idf) {
                            acc.best_meta_session = Some((idf, sid));
                        }
                    },
                )?;
            } else {
                Self::scan_sessions_fts_global(
                    conn,
                    &title_expr,
                    gh,
                    gs,
                    session_clause,
                    session_binds,
                    roles_clause,
                    role_binds,
                    meta_limit,
                    |group, sid| {
                        let acc = groups.entry(group).or_default();
                        acc.title_terms.insert(ti);
                        if acc.best_meta_session.is_none_or(|(prev_idf, _)| idf > prev_idf) {
                            acc.best_meta_session = Some((idf, sid));
                        }
                    },
                )?;
                Self::scan_sessions_fts_global(
                    conn,
                    &meta_expr,
                    gh,
                    gs,
                    session_clause,
                    session_binds,
                    roles_clause,
                    role_binds,
                    meta_limit,
                    |group, sid| {
                        let acc = groups.entry(group).or_default();
                        acc.meta_terms.insert(ti);
                        if acc.best_meta_session.is_none_or(|(prev_idf, _)| idf > prev_idf) {
                            acc.best_meta_session = Some((idf, sid));
                        }
                    },
                )?;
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

    #[allow(clippy::too_many_arguments)]
    fn scan_sessions_fts_global(
        conn: &Connection,
        expr: &str,
        gh: &str,
        gs: &str,
        session_clause: &str,
        session_binds: &[Bind],
        roles_clause: &str,
        role_binds: &[Bind],
        scan_limit: Option<usize>,
        mut on_hit: impl FnMut(GroupKey, i64),
    ) -> Result<(), DbError> {
        let role_exists = if roles_clause.is_empty() {
            String::new()
        } else {
            format!(" AND EXISTS (SELECT 1 FROM messages m WHERE m.session = s.id{roles_clause})")
        };
        let limit_sql = match scan_limit {
            Some(n) => format!(" LIMIT {n}"),
            None => String::new(),
        };
        let sql = format!(
            "SELECT s.id, {gh}, {gs} FROM sessions_fts f JOIN sessions s ON s.id = f.rowid WHERE \
             f.sessions_fts MATCH ?{session_clause}{role_exists} ORDER BY f.rowid DESC{limit_sql}"
        );
        let mut params = Vec::with_capacity(1 + session_binds.len() + role_binds.len());
        params.push(Value::Text(expr.to_owned()));
        params.extend(bind_values(session_binds));
        params.extend(bind_values(role_binds));

        let mut stmt = conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(params))?;
        while let Some(row) = rows.next()? {
            let sid: i64 = row.get(0)?;
            let group = GroupKey {
                harness: row.get(1)?,
                session_id: row.get(2)?,
            };
            on_hit(group, sid);
        }
        Ok(())
    }

    fn scan_sessions_fts_selective(
        conn: &Connection,
        sessions: &[FilteredSession],
        expr: &str,
        roles_clause: &str,
        role_binds: &[Bind],
        mut on_hit: impl FnMut(GroupKey, i64),
    ) -> Result<(), DbError> {
        let role_exists = if roles_clause.is_empty() {
            String::new()
        } else {
            format!(
                " AND EXISTS (SELECT 1 FROM messages m WHERE m.session = f.rowid{roles_clause})"
            )
        };
        let sql = format!(
            "SELECT 1 FROM sessions_fts f WHERE f.rowid = ? AND f.sessions_fts MATCH \
             ?{role_exists}"
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let role_vals = bind_values(role_binds);
        for s in sessions {
            let mut params = Vec::with_capacity(2 + role_vals.len());
            params.push(Value::Integer(s.id));
            params.push(Value::Text(expr.to_owned()));
            params.extend(role_vals.iter().cloned());
            if stmt.exists(params_from_iter(params))? {
                on_hit(s.group.clone(), s.id);
            }
        }
        Ok(())
    }

    fn scan_messages_fts_selective(
        conn: &Connection,
        sessions: &[FilteredSession],
        expr: &str,
        roles_clause: &str,
        role_binds: &[Bind],
        mut on_hit: impl FnMut(GroupKey, i64, i64),
    ) -> Result<(), DbError> {
        let sql = format!(
            "SELECT m.seq FROM msg_meta m CROSS JOIN messages_fts f ON f.rowid = m.seq WHERE \
             m.session = ? AND f.messages_fts MATCH ?{roles_clause}"
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let role_vals = bind_values(role_binds);
        for s in sessions {
            let mut params = Vec::with_capacity(2 + role_vals.len());
            params.push(Value::Integer(s.id));
            params.push(Value::Text(expr.to_owned()));
            params.extend(role_vals.iter().cloned());
            let mut rows = stmt.query(params_from_iter(params))?;
            while let Some(row) = rows.next()? {
                let seq: i64 = row.get(0)?;
                on_hit(s.group.clone(), seq, s.id);
            }
        }
        Ok(())
    }

    /// Check indexed message bodies of a small set of candidate sessions directly against
    /// `query_terms` in Rust, avoiding FTS5's per-row prefix expansion and global scan starvation.
    fn scan_messages_body_selective(
        conn: &Connection,
        text: IndexedText,
        sessions: &[FilteredSession],
        query_terms: &QueryTerms,
        roles_clause: &str,
        role_binds: &[Bind],
        mut on_hit: impl FnMut(GroupKey, i64, i64),
    ) -> Result<(), DbError> {
        let sql = format!(
            "SELECT m.seq, m.role, msg.content, msg.content_z FROM msg_meta m JOIN messages msg \
             ON msg.seq = m.seq WHERE m.session = ?{roles_clause} ORDER BY m.seq DESC"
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
                let role: i64 = row.get(1)?;
                let content: String = row.get(2)?;
                let content_z: Option<Vec<u8>> = row.get(3)?;
                let Ok(body) = text.body(role, content, content_z) else {
                    continue;
                };
                if query_terms.matched_by(&body) {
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
    #[allow(clippy::too_many_arguments)]
    fn hydrate_matches(
        conn: &Connection,
        text: IndexedText,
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
                              ms.session_id, ms.title, m.role FROM messages m JOIN sessions ms ON \
                              ms.id = m.session WHERE m.seq = ?";

        let fallback_msg_sql = format!(
            "SELECT m.content, m.content_z, (SELECT count(*) FROM messages p WHERE p.session = \
             m.session AND p.timestamp < m.timestamp) + (SELECT count(*) FROM messages p WHERE \
             p.session = m.session AND p.timestamp = m.timestamp AND p.id < m.id) AS match_index, \
             ms.harness, ms.session_id, ms.title, m.role FROM messages m JOIN sessions ms ON \
             ms.id = m.session WHERE m.session = ?{roles_clause} ORDER BY m.timestamp, m.id LIMIT \
             1"
        );
        let session_handle_sql = "SELECT harness, session_id, title FROM sessions WHERE id = ?";

        let role_vals = bind_values(role_binds);
        let mut session_stmt = conn.prepare_cached(&session_sql)?;
        let mut msg_stmt = conn.prepare_cached(msg_by_seq_sql)?;
        let mut fallback_stmt = conn.prepare_cached(&fallback_msg_sql)?;
        let mut handle_stmt = conn.prepare_cached(session_handle_sql)?;
        // The text the index holds of a matched message, read from a row of either statement.
        let matched_body = |row: &Row<'_>| -> rusqlite::Result<String> {
            let content: String = row.get(0)?;
            let content_z: Option<Vec<u8>> = row.get(1)?;
            if content.is_empty() && content_z.is_none() {
                return Ok(String::new());
            }
            Ok(text.body(row.get(6)?, content, content_z).unwrap_or_else(|err| {
                warn!(?err, "failed to decode matched ai-session message; empty preview");
                String::new()
            }))
        };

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

            let (body, match_index, match_harness, match_session_id, match_title) =
                if let Some(seq) = entry.best_msg_seq {
                    let mut mrows = msg_stmt.query([seq])?;
                    if let Some(mrow) = mrows.next()? {
                        (
                            matched_body(mrow)?,
                            mrow.get::<_, i64>(2)?,
                            mrow.get::<_, i64>(3)?,
                            mrow.get::<_, String>(4)?,
                            mrow.get::<_, Option<String>>(5)?,
                        )
                    } else {
                        (
                            String::new(),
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
                            matched_body(frow)?,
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
                                0,
                                hrow.get::<_, i64>(0)?,
                                hrow.get::<_, String>(1)?,
                                hrow.get::<_, Option<String>>(2)?,
                            )
                        } else {
                            (
                                String::new(),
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
                        0,
                        entry.key.harness,
                        entry.key.session_id.clone(),
                        session.title.clone(),
                    )
                };

            let title_text = session.title.clone().unwrap_or_default();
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
