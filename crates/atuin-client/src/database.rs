use std::collections::HashSet;
use std::env;
use std::ffi::OsStr;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::time::Duration;

use atuin_common::db::sqlite::{Access, Sqlite as CommonSqlite, SqliteBuilder};
use atuin_common::filter::{self, OrFilter};
use atuin_common::path::DisplayRichExt;
use atuin_common::time::{TimeZoneSpec, TimestampExt};
use atuin_common::{db, utils};
use atuin_domain::record::{CmdOrigin, UNKNOWN_USER};
use easy_cast::{CastFloat, Conv};
use futures::stream::BoxStream;
use futures::{StreamExt as _, TryStreamExt as _, future};
use itertools::Itertools;
use jiff::Timestamp;
use sql_builder::bind::Bind;
use sql_builder::{SqlBuilder, SqlName, esc, quote};
use sqlx::sqlite::{SqlitePool, SqliteRow};
use sqlx::{FromRow as _, Result, Row};
use thiserror::Error;
use tracing::instrument;

use super::history::History;
use super::ordering;
use super::settings::{Dialect, FilterMode, SearchMode, Settings};
use crate::history::{
    AuthorKind, AuthorPattern, CommandRuns, FirstAgentCommand, HistoryId, HistoryImported,
    HistoryStats, KNOWN_AGENTS, ShellSession, all_agent_author_filter, all_user_author_filter,
    workspace_of,
};

#[derive(Clone)]
pub struct Context {
    pub session: String,
    pub cwd: String,
    pub cmd_origin: CmdOrigin,
    pub host_id: String,
    pub vcs_root: Option<PathBuf>,
    /// The [workspace](History::workspace) that [`FilterMode::Workspace`] matches.
    pub workspace: Option<String>,
}

#[derive(Clone, Default)]
pub struct OptFilters<'a> {
    /// Include any of these exit codes. An empty slice means no restriction.
    pub exit: &'a [i64],
    /// Exclude all of these exit codes. An empty slice means no restriction.
    pub exclude_exit: &'a [i64],
    /// Only commands that recorded a non-zero exit. Like `exclude_exit: &[0]`,
    /// this skips the `exit = -1` sentinel rows for commands still running
    /// (or whose end hook never fired).
    pub only_failed: bool,
    pub cwd: Option<&'a str>,
    pub exclude_cwd: Option<&'a str>,
    pub before: Option<&'a str>,
    pub after: Option<&'a str>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
    pub reverse: bool,
    pub include_duplicates: bool,
    /// Author filter.
    pub authors: OrFilter<&'a [AuthorPattern]>,
    /// Shell filter. The empty string matches commands that have no recorded shell.
    pub shells: OrFilter<&'a [String]>,
    /// Time zone that `before`/`after` strings without an explicit offset are interpreted in,
    /// and that relative phrases like "today" are anchored to. Pass `settings.timezone`; the
    /// `Default` is UTC.
    pub timezone: TimeZoneSpec,
    /// Date dialect (day/month order) for parsing `before`/`after`. Pass `settings.dialect`.
    pub dialect: Dialect,
    /// Leave out the entry with this id. `limit` and `offset` count only the entries that are
    /// left.
    pub exclude_id: Option<HistoryId>,
}

impl OptFilters<'_> {
    /// Whether a search reads the matching rows newest first and deduplicates them in Rust.
    ///
    /// SQLite deduplicates the other searches. It runs on a thread of its own, and passing each
    /// matching row to Rust is slow on a machine that has few cores. A directory or session search
    /// needs Rust because SQLite can read the whole directory or session again for each row. If the
    /// search is reversed, the newest row of a command comes last, so SQLite must find it.
    const fn dedupes_in_rust(&self, filter: FilterMode) -> bool {
        let rereads_rows = match filter {
            FilterMode::Directory | FilterMode::Session => true,
            FilterMode::Global
            | FilterMode::Host
            | FilterMode::SessionPreload
            | FilterMode::Workspace => false,
        };
        rereads_rows && !self.include_duplicates && !self.reverse
    }
}

/// Build a query [`Context`] without requiring a live shell session.
///
/// Outside of an atuin-hooked shell (e.g. when running as an MCP server),
/// `ATUIN_SESSION` is unset; the session is left empty so session-scoped
/// filters simply match nothing.
#[instrument(level = "trace", skip_all, err)]
pub async fn query_context(settings: &Settings) -> eyre::Result<Context> {
    let session = atuin_common::env::var("ATUIN_SESSION").unwrap_or_default();
    let cmd_origin = CmdOrigin::probe_current();
    let cwd = utils::get_current_dir();
    let host_id = settings.host_id().await?;
    let vcs_root = utils::in_vcs_repo(&cwd);
    let workspace = workspace_of(&cwd);

    Ok(Context {
        session,
        cmd_origin,
        cwd: cwd.to_string_lossy().into(),
        vcs_root,
        workspace,
        host_id: host_id.0.as_simple().to_string(),
    })
}

#[instrument(level = "trace", skip_all, err)]
pub async fn current_context(settings: &Settings) -> eyre::Result<Context> {
    if atuin_common::env::var("ATUIN_SESSION").is_err() {
        return Err(eyre::eyre!(
            "Failed to find $ATUIN_SESSION in the environment. Check that you have correctly set \
             up your shell."
        ));
    }

    query_context(settings).await
}

impl Context {
    /// The context that `entry` ran in.
    ///
    /// The context uses the workspace that `entry` recorded, so a command from a removed worktree
    /// still searches its repository. An entry that recorded no workspace takes the workspace of
    /// its `cwd`.
    #[must_use]
    pub fn from_history(entry: &History) -> Self {
        let cwd = Path::new(&entry.cwd);
        Self {
            session: entry.session.clone(),
            cwd: entry.cwd.clone(),
            cmd_origin: entry.cmd_origin.clone(),
            host_id: String::new(),
            vcs_root: utils::in_vcs_repo(cwd),
            workspace: entry.workspace.clone().or_else(|| workspace_of(cwd)),
        }
    }

    /// Whether [`FilterMode::Workspace`] applies in this context. It applies inside a repository,
    /// and also when the context has a [workspace](Self::workspace) but its `cwd` is no longer in a
    /// repository.
    #[must_use]
    pub const fn has_workspace(&self) -> bool {
        self.vcs_root.is_some() || self.workspace.is_some()
    }

    /// The [`FilterMode::Workspace`] prefix: repo root when there is one, cwd otherwise.
    fn workspace_root(&self) -> String {
        match &self.vcs_root {
            Some(vcs_root) => vcs_root.to_string_lossy().into_owned(),
            None => self.cwd.clone(),
        }
    }
}

/// Each entry is OR'd: [`AuthorPattern::AllUser`] → not an agent, [`AuthorPattern::AllAgent`] → an
/// agent, [`AuthorPattern::Name`] → exact match.
fn apply_author_filter(sql: &mut SqlBuilder, authors: OrFilter<&[AuthorPattern]>) {
    let authors = match authors.items() {
        filter::Items::All => return,
        filter::Items::Some(a) => a,
    };

    // The username half of `hostname`, which is what `author` falls back to when nothing set it.
    let user_expr = "CASE WHEN instr(hostname, ':') > 0 THEN substr(hostname, instr(hostname, \
                     ':') + 1) ELSE hostname END";

    let author_expr = std::fmt::from_fn(|f| {
        write!(f, "CASE WHEN author IS NULL OR trim(author) = '' THEN {user_expr} ELSE author END")
    });

    let defaulted_expr = format!(
        "CASE WHEN instr(hostname, ':') = 0 THEN hostname WHEN substr(hostname, instr(hostname, \
         ':') + 1) = {unknown} THEN substr(hostname, 1, instr(hostname, ':') - 1) ELSE \
         substr(hostname, instr(hostname, ':') + 1) END",
        unknown = quote(UNKNOWN_USER),
    );

    // Mirrors [`History::is_agent`]: a recorded kind wins, and without one a known agent name means
    // an agent, unless the author is only the name it defaulted to — a NULL/blank author *is* only
    // that name, so it is never an agent. A kind we don't recognise (written by a newer version)
    // falls through to the name heuristic, exactly like [`AuthorKind::from_repr`] mapping it to
    // `None` — and so does a NULL kind, because `NULL IN (...)` is not true.
    let is_agent = || {
        format!(
            "CASE WHEN author_kind IN ({kinds}) THEN author_kind = {agent} WHEN author IS NULL OR \
             trim(author) = '' THEN 0 ELSE author IN ({names}) AND author <> {defaulted_expr} END",
            kinds = AuthorKind::VARIANTS.iter().map(|kind| kind.as_u8()).join(", "),
            agent = AuthorKind::Agent.as_u8(),
            names = KNOWN_AGENTS.iter().map(quote).join(", "),
        )
    };

    let mut conditions = authors.iter().map(|author| match author {
        AuthorPattern::AllUser => format!("NOT ({})", is_agent()),
        AuthorPattern::AllAgent => is_agent(),
        AuthorPattern::Name(name) => {
            format!("{author_expr} = {}", quote(name))
        }
    });

    // Note: `conditions` cannot be empty; `OrFilter::items` is always non-empty.
    sql.and_where(format!("({})", conditions.join(" OR ")));

    // This predicate is implied by `NOT (is_agent())` and matches
    // `idx_history_user_active_timestamp` so SQLite can use that partial index.
    if authors.iter().all(|author| matches!(author, AuthorPattern::AllUser)) {
        sql.and_where(format!(
            "(author_kind IS NULL OR author_kind != {})",
            AuthorKind::Agent.as_u8(),
        ));
    }
}

fn apply_shell_filter(sql: &mut SqlBuilder, shells: OrFilter<&[String]>) {
    let shells = match shells.items() {
        filter::Items::All => return,
        filter::Items::Some(s) => s,
    };

    let mut include_null = false;
    let nonempty_shells = shells.iter().filter(|s| {
        let is_empty = s.is_empty();
        if is_empty {
            include_null = true;
        }
        !is_empty
    });

    let shell_list = nonempty_shells.map(quote).join(", ");
    let mut cond = (!shell_list.is_empty()).then(|| format!("shell in ({shell_list})"));

    if include_null {
        // `SqlBuilder::and_where` wraps the whole expression in parentheses; we don't need to add
        // them here.
        cond = Some(cond.map_or_else(String::new, |s| s + " OR ") + "shell IS NULL");
    }

    // `OrFilter::items` is always non-empty.
    sql.and_where(cond.expect("nonempty list of shells must result in at least one condition"));
}

/// The SQL predicate that [`workspace_sql_filter`] binds: `cwd` is `?1`, or matches the `like`
/// pattern `?2`.
macro_rules! cwd_under_root_sql {
    () => {
        "(cwd = ?1 or cwd like ?2 escape '\\')"
    };
}

/// SQL predicate and bound values for [`FilterMode::Workspace`] in `context`.
///
/// When `context` has a [workspace](Context::workspace), a row matches if it recorded that
/// workspace. A row that recorded no workspace matches if its `cwd` is under
/// [`Context::workspace_root`]. Outside a workspace, only the `cwd` match applies.
fn context_workspace_sql_filter(context: &Context) -> (&'static str, Vec<String>) {
    const SQL_FILTER: &str =
        concat!("(workspace = ?3 or (workspace is null and ", cwd_under_root_sql!(), "))");

    let (cwd_filter, [exact, prefix]) = workspace_sql_filter(&context.workspace_root());
    match &context.workspace {
        Some(workspace) => (SQL_FILTER, vec![exact, prefix, workspace.clone()]),
        None => (cwd_filter, vec![exact, prefix]),
    }
}

/// SQL predicate and bound values that match a `cwd` of `root` or below it.
fn workspace_sql_filter(root: &str) -> (&'static str, [String; 2]) {
    const WORKSPACE_SQL_FILTER: &str = cwd_under_root_sql!();

    // Bare `cwd LIKE 'root%'` also matches a sibling with that same prefix.
    // The trailing separator ensures that won't happen.
    let prefix = Path::new(root).display_rich().trailing_slash(true).to_string();

    // Keep filesystem roots intact, including Windows drive and UNC roots.
    let exact = if Path::new(root).parent().is_none() {
        root
    } else {
        prefix.strip_suffix(MAIN_SEPARATOR).unwrap_or(&prefix)
    };

    // The escape character goes first, or the later arms escape the backslashes it adds.
    let escaped = prefix.replace('\\', r"\\").replace('%', r"\%").replace('_', r"\_");
    (WORKSPACE_SQL_FILTER, [exact.to_owned(), format!("{escaped}%")])
}

/// SQL predicate to match for a [`CmdOrigin`].
fn origin_sql_filter(origin: &CmdOrigin) -> String {
    // This helper implements logic to support host-only matching against a combined host:user pair.
    // Normally, you'd think we could just do
    // `lower(hostname) = {origin.host().into_inner().to_lowercase()}`, but that does not work.
    //
    // Normally, `CmdOrigin` is intended to be serialized as a string "<host>:<user>", but, certain
    // parsing logic we historically had would parse a string "<host>", rather than
    // "<host>:unknown-user" (which other logic did). An example offender is the `nushell` importer.
    //
    // The database column `hostname` is a misnomer -- it actually refers to the `cmd_origin`. Some
    // importers, have parsed it as "<host>:<user>", others as "<host>" and others yet as "<host>:".
    //
    // In effect, there's this crappy data in the database. Another case for writing
    // application-specific types.
    //
    // You'd think that we could apply a migration and call it a day, but unfortunately that doesn't
    // work -- the `history` table is actually a cache over the `records` table, and the records
    // table only holds this information in encrypted, synced form. If we want to get it, we need to
    // decrypt all the local `records` rows, patch them up, re-encrypt them and then sync that to
    // the cloud. Recipe for disaster.
    //
    // So this function exists.
    let host = origin.host().into_inner().to_lowercase();
    format!(
        "(lower(hostname) = {eq} OR (lower(hostname) >= {lo} AND lower(hostname) < {hi}))",
        eq = quote(&host),
        lo = quote(format!("{host}:")),
        hi = quote(format!("{host};")),
    )
}

/// Controls the type of search [`Sqlite::search`] performs.
///
/// This is a narrower set of modes than [`SearchMode`], which also contains modes that apply only
/// to interactive searches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DbSearchMode {
    Prefix,
    FullText,
    Fuzzy,
}

impl From<DbSearchMode> for SearchMode {
    fn from(mode: DbSearchMode) -> Self {
        match mode {
            DbSearchMode::Prefix => Self::Prefix,
            DbSearchMode::FullText => Self::FullText,
            DbSearchMode::Fuzzy => Self::Fuzzy,
        }
    }
}

// This impl is here rather than in settings.rs where `SearchMode` is defined to avoid having
// modules that cyclicly import each other, which isn't strictly disallowed but could be confusing.
impl SearchMode {
    /// Get the [`DbSearchMode`] that most closely matches this [`SearchMode`].
    ///
    /// This maps [`SearchMode::DaemonFuzzy`], which is interactive-only, to
    /// [`DbSearchMode::Fuzzy`].
    #[must_use]
    pub fn closest_db_mode(self) -> DbSearchMode {
        match self {
            Self::Prefix => DbSearchMode::Prefix,
            Self::FullText => DbSearchMode::FullText,
            Self::Fuzzy | Self::DaemonFuzzy => DbSearchMode::Fuzzy,
        }
    }
}

pub const HISTORY_COLUMNS: &str = "id, timestamp, duration, exit, command, cwd, session, \
                                   hostname, deleted_at, author, intent, shell, author_kind, \
                                   workspace";

/// The live entries that a delete removed.
///
/// Only [`Sqlite::delete_rows`] records a deleted row. Other code can only add an entry that was
/// never saved, with [`Self::add_unsaved`].
#[derive(Debug, Default)]
pub struct DeletedLiveRows {
    ids: HashSet<HistoryId>,
    commands: HashSet<String>,
}

impl DeletedLiveRows {
    /// How many distinct live entries were deleted.
    #[must_use]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    /// Whether no live entry was deleted.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Whether the entry `id` was deleted.
    #[must_use]
    pub fn contains(&self, id: HistoryId) -> bool {
        self.ids.contains(&id)
    }

    /// The distinct commands of the deleted entries.
    #[must_use]
    pub const fn commands(&self) -> &HashSet<String> {
        &self.commands
    }

    /// Take the distinct commands of the deleted entries.
    #[must_use]
    pub fn into_commands(self) -> HashSet<String> {
        self.commands
    }

    /// Record that the entry `id` of `command` was deleted, when that entry's save to the database
    /// failed. If the entry has a row after all, it still counts once.
    pub fn add_unsaved(&mut self, id: HistoryId, command: String) {
        self.add(id, command);
    }

    /// Merge the result of another chunk of a delete into this one.
    pub fn extend(&mut self, other: Self) {
        self.ids.extend(other.ids);
        self.commands.extend(other.commands);
    }

    fn add(&mut self, id: HistoryId, command: String) {
        self.ids.insert(id);
        self.commands.insert(command);
    }
}

/// A row that [`Sqlite::delete_rows`] removed.
#[derive(sqlx::FromRow)]
struct RemovedRow {
    id: HistoryId,
    command: String,
    live: bool,
}

// Intended for use on a developer machine and not a sync server.
// TODO: implement IntoIterator
#[derive(Debug, Clone)]
pub struct Sqlite {
    sqlite: CommonSqlite,
}

impl From<CommonSqlite> for Sqlite {
    fn from(value: CommonSqlite) -> Self {
        Self { sqlite: value }
    }
}

impl<'r> ::sqlx::FromRow<'r, SqliteRow> for History {
    fn from_row(row: &'r SqliteRow) -> ::sqlx::Result<Self> {
        let deleted_at: Option<i64> = row.try_get("deleted_at")?;
        let hostname: String = row.try_get("hostname")?;
        let author: Option<String> = row.try_get("author").ok().flatten();
        let author = author.filter(|author| !author.trim().is_empty()).unwrap_or_else(|| {
            CmdOrigin::try_from(hostname.clone())
                .map_or_else(|err| err.0, |origin| origin.user().into_inner().to_owned())
        });
        let intent: Option<String> = row.try_get("intent").ok().flatten();
        let intent = intent.filter(|intent| !intent.trim().is_empty());
        let shell: Option<String> = row.try_get("shell").ok().flatten();
        let author_kind: Option<i64> = row.try_get("author_kind").ok().flatten();
        let author_kind =
            author_kind.and_then(|kind| u8::try_from(kind).ok()).and_then(AuthorKind::from_repr);
        let workspace: Option<String> = row.try_get("workspace").ok().flatten();

        Ok(Self::from_db()
            .id(row.try_get("id")?)
            .timestamp(Timestamp::from_unix_nanos_i64(row.try_get("timestamp")?))
            .duration(row.try_get("duration")?)
            .exit(row.try_get("exit")?)
            .command(row.try_get("command")?)
            .cwd(row.try_get("cwd")?)
            .session(row.try_get("session")?)
            .hostname(hostname)
            .author(author)
            .intent(intent)
            .deleted_at(deleted_at.map(Timestamp::from_unix_nanos_i64))
            .shell(shell)
            .author_kind(author_kind)
            .workspace(workspace)
            .build()
            .into())
    }
}

/// A failure while migrating a local sqlite database on startup.
#[derive(Debug, Error)]
pub enum DbSetupError {
    #[error(
        "This copy of Atuin cannot open a database likely updated by a newer version.\nYou may \
         have multiple versions of Atuin installed, and your shell is running an older \
         copy.\nRunning executable: {}\n\nCheck `atuin --version` and `which -a atuin` \
         (`where.exe atuin` on Windows).\nUpdate Atuin and remove older copies from your PATH, \
         then restart your shells and any Atuin daemon.\nDo not delete your database files or \
         migration records: this may lose your history.",
        .executable.display()
    )]
    IncompatibleVersion {
        executable: PathBuf,
        #[source]
        source: sqlx::migrate::MigrateError,
    },
    #[error(transparent)]
    Migrate(sqlx::migrate::MigrateError),
}

impl From<sqlx::migrate::MigrateError> for DbSetupError {
    fn from(error: sqlx::migrate::MigrateError) -> Self {
        match error {
            sqlx::migrate::MigrateError::VersionMissing(_) => Self::IncompatibleVersion {
                executable: env::current_exe()
                    .unwrap_or_else(|_| PathBuf::from("<unable to determine executable path>")),
                source: error,
            },
            other => Self::Migrate(other),
        }
    }
}

impl Sqlite {
    #[instrument(level = "trace", skip_all, fields(timeout = ?timeout), err)]
    pub async fn new(path: impl AsRef<OsStr>, timeout: Duration) -> eyre::Result<Self> {
        let path = path.as_ref();
        debug!("opening sqlite database at {path:?}");

        Self::from_builder(CommonSqlite::builder(path).access(Access::PreferReadWrite), timeout)
            .await
    }

    pub async fn in_memory(timeout: Duration) -> eyre::Result<Self> {
        Self::from_builder(CommonSqlite::builder_in_memory(), timeout).await
    }

    async fn from_builder(builder: SqliteBuilder<'_>, timeout: Duration) -> eyre::Result<Self> {
        let sqlite = builder.timeout(timeout).regexp().open().await?;

        Self::setup_db(sqlite.pool()).await?;

        Ok(Self { sqlite })
    }

    /// Close the underlying connection pool. Test-only: used to force query errors.
    #[cfg(test)]
    pub(crate) async fn close(&self) {
        self.sqlite.pool().close().await;
    }

    #[instrument(level = "trace", skip_all, err)]
    pub async fn sqlite_version(&self) -> eyre::Result<semver::Version> {
        Ok(self.sqlite.info().await.version?)
    }

    #[instrument(level = "trace", skip_all, err)]
    async fn setup_db(pool: &SqlitePool) -> std::result::Result<(), DbSetupError> {
        debug!("running sqlite database setup");

        db::migrate!(pool, "./migrations").await?;

        Ok(())
    }

    #[instrument(level = "trace", skip_all, fields(id = ?h.id), err)]
    async fn save_raw(tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>, h: &History) -> Result<()> {
        db::query(
            "insert or ignore into history(
                id, timestamp, duration, exit, command, cwd, session, hostname, author, intent,
                deleted_at, shell, author_kind, workspace
            ) values(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        )
        .bind(h.id)
        .bind(i64::conv(h.timestamp.as_nanosecond()))
        .bind(h.duration)
        .bind(h.exit)
        .bind(h.command.as_str())
        .bind(h.cwd.as_str())
        .bind(h.session.as_str())
        .bind(h.cmd_origin.as_str())
        .bind(h.author.as_str())
        .bind(h.intent.as_deref())
        .bind(h.deleted_at.map(|t| i64::conv(t.as_nanosecond())))
        .bind(h.shell.as_deref())
        .bind(h.author_kind.map(|kind| i64::from(kind.as_u8())))
        .bind(h.workspace.as_deref())
        .execute(&mut **tx)
        .await?;

        Ok(())
    }

    #[instrument(level = "trace", skip_all, fields(id = ?h.id), err)]
    pub async fn save(&self, h: &History) -> Result<()> {
        debug!("saving history to sqlite");
        let mut tx = self.sqlite.pool().begin().await?;
        Self::save_raw(&mut tx, h).await?;
        tx.commit().await?;

        Ok(())
    }

    #[instrument(level = "trace", skip_all, err)]
    pub async fn save_bulk<'a>(&self, h: impl IntoIterator<Item = &'a History>) -> Result<()> {
        let mut h = h.into_iter().peekable();
        if h.peek().is_none() {
            return Ok(());
        }

        debug!("saving history to sqlite");

        const HISTORY_INSERT_COLUMNS: usize = 14;
        let rows_per_insert =
            (self.sqlite.info().await.variable_number_limit() / HISTORY_INSERT_COLUMNS).max(1);

        let mut tx = self.sqlite.pool().begin().await?;

        while h.peek().is_some() {
            let mut builder = sqlx::QueryBuilder::new(
                "insert or ignore into history(
                    id, timestamp, duration, exit, command, cwd, session, hostname, author, intent,
                    deleted_at, shell, author_kind, workspace
                ) ",
            );

            builder.push_values(h.by_ref().take(rows_per_insert), |mut b, h| {
                b.push_bind(h.id)
                    .push_bind(i64::conv(h.timestamp.as_nanosecond()))
                    .push_bind(h.duration)
                    .push_bind(h.exit)
                    .push_bind(h.command.as_str())
                    .push_bind(h.cwd.as_str())
                    .push_bind(h.session.as_str())
                    .push_bind(h.cmd_origin.as_str())
                    .push_bind(h.author.as_str())
                    .push_bind(h.intent.as_deref())
                    .push_bind(h.deleted_at.map(|t| i64::conv(t.as_nanosecond())))
                    .push_bind(h.shell.as_deref())
                    .push_bind(h.author_kind.map(|kind| i64::from(kind.as_u8())))
                    .push_bind(h.workspace.as_deref());
            });

            builder.build().execute(&mut *tx).await?;
        }

        tx.commit().await?;

        Ok(())
    }

    /// Refresh SQLite's query planner statistics after a history rebuild or import.
    /// This scans the history indexes, so call it once after the last batch.
    #[instrument(level = "trace", skip_all)]
    pub async fn analyze_history(&self) {
        // The history is already committed. A failure here should still let the caller
        // update the record store or reload the daemon's search index.
        if let Err(err) = db::query("ANALYZE history").execute(self.sqlite.pool()).await {
            warn!("failed to refresh SQLite statistics for history: {err}");
        }
    }

    #[instrument(level = "trace", skip_all, fields(id = ?id), err)]
    pub async fn load(&self, id: HistoryId) -> Result<Option<History>> {
        debug!("loading history item {}", id);

        let res = db::query_as::<_, History>(sqlx::AssertSqlSafe(format!(
            "select {HISTORY_COLUMNS} from history where id = ?1"
        )))
        .bind(id)
        .fetch_optional(self.sqlite.pool())
        .await?;

        Ok(res)
    }

    #[instrument(level = "trace", skip_all, fields(id = ?h.id), err)]
    pub async fn update(&self, h: &History) -> Result<()> {
        debug!("updating sqlite history");

        db::query(
            "update history
                set timestamp = ?2, duration = ?3, exit = ?4, command = ?5, cwd = ?6, session = \
             ?7, hostname = ?8, author = ?9, intent = ?10, deleted_at = ?11, author_kind = ?12, \
             workspace = ?13
                where id = ?1",
        )
        .bind(h.id)
        .bind(i64::conv(h.timestamp.as_nanosecond()))
        .bind(h.duration)
        .bind(h.exit)
        .bind(h.command.as_str())
        .bind(h.cwd.as_str())
        .bind(h.session.as_str())
        .bind(h.cmd_origin.as_str())
        .bind(h.author.as_str())
        .bind(h.intent.as_deref())
        .bind(h.deleted_at.map(|t| i64::conv(t.as_nanosecond())))
        .bind(h.author_kind.map(|kind| i64::from(kind.as_u8())))
        .bind(h.workspace.as_deref())
        .execute(self.sqlite.pool())
        .await?;

        Ok(())
    }

    // make a unique list, that only shows the *newest* version of things
    #[instrument(level = "trace", skip_all, fields(unique, include_deleted), err)]
    pub async fn list(
        &self,
        filters: impl IntoIterator<Item = FilterMode>,
        context: &Context,
        max: Option<usize>,
        unique: bool,
        include_deleted: bool,
        range: Option<(Timestamp, Timestamp)>,
    ) -> Result<Vec<History>> {
        debug!("listing history");

        let mut query = SqlBuilder::select_from(SqlName::new("history").alias("h").baquoted());
        query.field(HISTORY_COLUMNS).order_desc("timestamp");
        if !include_deleted {
            query.and_where_is_null("deleted_at");
        }

        let mut workspace_values = None;
        let session_start = ShellSession::parse(&context.session).map(|s| s.start_unix_nanos());

        for filter in filters {
            match filter {
                FilterMode::Global => &mut query,
                FilterMode::Host => query.and_where(origin_sql_filter(&context.cmd_origin)),
                FilterMode::Session => query.and_where_eq("session", quote(&context.session)),
                FilterMode::SessionPreload => {
                    query.and_where_eq("session", quote(&context.session));
                    if let Some(session_start) = session_start {
                        query.or_where_lt("timestamp", session_start);
                    }
                    &mut query
                }
                FilterMode::Directory => query.and_where_eq("cwd", quote(&context.cwd)),
                FilterMode::Workspace => {
                    let (filter, values) = context_workspace_sql_filter(context);
                    workspace_values = Some(values);
                    query.and_where(filter)
                }
            };
        }

        if unique {
            query.group_by("command").having("max(timestamp)");
        }

        if let Some(max) = max {
            query.limit(max);
        }

        // Inclusive on both ends, matching `range()`. `stats` relies on this to count a
        // command recorded exactly on a period boundary (e.g. at midnight).
        if let Some((from, to)) = range {
            query.and_where_ge("timestamp", i64::conv(from.as_nanosecond()));
            query.and_where_le("timestamp", i64::conv(to.as_nanosecond()));
        }

        let query = query.sql().expect("bug in list query. please report");

        let mut query = db::query_as::<_, History>(sqlx::AssertSqlSafe(query));
        for value in workspace_values.into_iter().flatten() {
            query = query.bind(value);
        }
        let res = query.fetch_all(self.sqlite.pool()).await?;

        Ok(res)
    }

    #[instrument(level = "trace", skip_all, fields(from = ?from, to = ?to), err)]
    pub async fn range(&self, from: Timestamp, to: Timestamp) -> Result<Vec<History>> {
        debug!("listing history from {:?} to {:?}", from, to);

        let res = db::query_as::<_, History>(sqlx::AssertSqlSafe(format!(
            "select {HISTORY_COLUMNS} from history where timestamp >= ?1 and timestamp <= ?2 \
             order by timestamp asc"
        )))
        .bind(i64::conv(from.as_nanosecond()))
        .bind(i64::conv(to.as_nanosecond()))
        .fetch_all(self.sqlite.pool())
        .await?;

        Ok(res)
    }

    /// Whether a live row from `from` to `to`, inclusive, fails [`History::has_import_defaults`].
    ///
    /// The query stops at the first such row, so it's quick if one comes early in the range.
    #[instrument(level = "trace", skip_all, fields(from = ?from, to = ?to), err)]
    pub async fn has_row_without_import_defaults(
        &self,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<bool> {
        db::query_scalar(
            "select exists (select 1 from history where timestamp >= ?1 and timestamp <= ?2 and \
             deleted_at is null and (exit != ?3 or duration != ?4 or cwd != ?5))",
        )
        .bind(i64::conv(from.as_nanosecond()))
        .bind(i64::conv(to.as_nanosecond()))
        .bind(HistoryImported::DEFAULT_EXIT)
        .bind(HistoryImported::DEFAULT_DURATION)
        .bind(HistoryImported::UNKNOWN_CWD)
        .fetch_one(self.sqlite.pool())
        .await
    }

    #[instrument(level = "trace", skip_all, err)]
    pub async fn last(&self) -> Result<Option<History>> {
        let res = db::query_as::<_, History>(sqlx::AssertSqlSafe(format!(
            "select {HISTORY_COLUMNS} from history where duration >= 0 order by timestamp desc \
             limit 1"
        )))
        .fetch_optional(self.sqlite.pool())
        .await?;

        Ok(res)
    }

    #[instrument(level = "trace", skip_all, fields(count), err)]
    pub async fn before(&self, timestamp: Timestamp, count: i64) -> Result<Vec<History>> {
        let res = db::query_as::<_, History>(sqlx::AssertSqlSafe(format!(
            "select {HISTORY_COLUMNS} from history where timestamp < ?1 order by timestamp desc \
             limit ?2"
        )))
        .bind(i64::conv(timestamp.as_nanosecond()))
        .bind(count)
        .fetch_all(self.sqlite.pool())
        .await?;

        Ok(res)
    }

    const fn history_count_sql(include_deleted: bool) -> &'static str {
        if include_deleted {
            "select count(1) from history"
        } else {
            // Force the partial index so SQLite counts the index entries.
            "select count(1) from history indexed by idx_history_active_timestamp where deleted_at \
             is null"
        }
    }

    #[instrument(level = "trace", skip_all, fields(include_deleted), err)]
    pub async fn history_count(&self, include_deleted: bool) -> Result<i64> {
        let res: (i64,) = db::query_as(Self::history_count_sql(include_deleted))
            .fetch_one(self.sqlite.pool())
            .await?;
        Ok(res.0)
    }

    fn build_search_sql(
        search_mode: DbSearchMode,
        filter: FilterMode,
        context: &Context,
        query: &str,
        filter_options: &OptFilters<'_>,
    ) -> Result<(String, Option<Vec<String>>)> {
        // Build the inner query holding all of the user's filters (filter mode,
        // fuzzy/regex command matches, exit/cwd/date filters, author, deleted_at).
        // Deduplication, ordering and limiting are applied outside of it, so that
        // the timestamp-ordered scan can early-terminate.
        let mut sql = SqlBuilder::select_from("history");
        sql.field(HISTORY_COLUMNS);
        // Break timestamp ties by the rowid. Every index ends in the rowid, so SQLite can
        // read the rows in order from an index on the timestamp. A tie-break by id would
        // need a sort.
        sql.field("rowid AS row_id");

        let mut workspace_values = None;
        let session_start = ShellSession::parse(&context.session).map(|s| s.start_unix_nanos());

        match filter {
            FilterMode::Global => &mut sql,
            FilterMode::Host => sql.and_where(origin_sql_filter(&context.cmd_origin)),
            FilterMode::Session => sql.and_where_eq("session", quote(&context.session)),
            FilterMode::SessionPreload => {
                sql.and_where_eq("session", quote(&context.session));
                if let Some(session_start) = session_start {
                    sql.or_where_lt("timestamp", session_start);
                }
                &mut sql
            }
            FilterMode::Directory => sql.and_where_eq("cwd", quote(&context.cwd)),
            FilterMode::Workspace => {
                let (filter, values) = context_workspace_sql_filter(context);
                workspace_values = Some(values);
                sql.and_where(filter)
            }
        };

        let mut regexes = Vec::new();
        match search_mode {
            DbSearchMode::Prefix => sql.and_where_like_left("command", query.replace('*', "%")),
            DbSearchMode::FullText | DbSearchMode::Fuzzy => {
                let mut is_or = false;
                for token in QueryTokenizer::new(query) {
                    // TODO smart case mode could be made configurable like in fzf
                    let op = if token.has_uppercase() {
                        PatternOp::Glob
                    } else {
                        PatternOp::Like
                    };
                    let any = op.any();
                    let param = match token {
                        QueryToken::Regex(r) => {
                            regexes.push(String::from(r));
                            continue;
                        }
                        QueryToken::Or => {
                            if is_or {
                                format!("{any}|{any}")
                            } else {
                                is_or = true;
                                continue;
                            }
                        }
                        QueryToken::MatchStart(term, _) => {
                            format!("{}{any}", op.escape(term))
                        }
                        QueryToken::MatchEnd(term, _) => {
                            format!("{any}{}", op.escape(term))
                        }
                        QueryToken::MatchFull(term, _) => {
                            format!("{any}{}{any}", op.escape(term))
                        }
                        QueryToken::Match(term, _) => {
                            if search_mode == DbSearchMode::FullText {
                                format!("{any}{}{any}", op.escape(term))
                            } else {
                                term.split("").map(|c| op.escape(c)).join(any)
                            }
                        }
                    };

                    sql.fuzzy_condition("command", param, token.is_inverse(), op, is_or);
                    is_or = false;
                }

                &mut sql
            }
        };

        for regex in regexes {
            sql.and_where("command regexp ?".bind(&regex));
        }

        if !filter_options.exit.is_empty() {
            sql.and_where(format!("exit in ({})", filter_options.exit.iter().join(", ")));
        }

        if !filter_options.exclude_exit.is_empty() {
            sql.and_where(format!(
                "exit not in ({})",
                filter_options.exclude_exit.iter().join(", ")
            ));
            // A command that is still running (or whose end hook never fired) is
            // stored with exit -1. Excluding successes asks for failures, and an
            // unfinished command is not one of those, see `History::success`.
            if filter_options.exclude_exit.contains(&0) {
                sql.and_where_ne("exit", -1);
            }
        }

        if filter_options.only_failed {
            sql.and_where("exit != 0 AND exit != -1");
        }

        filter_options.cwd.map(|cwd| sql.and_where_eq("cwd", quote(cwd)));

        filter_options.exclude_cwd.map(|exclude_cwd| sql.and_where_ne("cwd", quote(exclude_cwd)));

        let now = Timestamp::now().to_zoned_datetime(filter_options.timezone.time_zone());
        let dialect = filter_options.dialect;

        if let Some(before) = filter_options.before {
            let parsed = dialect.parse_date(before, &now).map_err(|e| {
                sqlx::Error::Decode(format!("invalid `before` filter {before:?}: {e}").into())
            })?;
            sql.and_where_lt("timestamp", quote(i64::conv(parsed.timestamp().as_nanosecond())));
        }

        if let Some(after) = filter_options.after {
            let parsed = dialect.parse_date(after, &now).map_err(|e| {
                sqlx::Error::Decode(format!("invalid `after` filter {after:?}: {e}").into())
            })?;
            sql.and_where_gt("timestamp", quote(i64::conv(parsed.timestamp().as_nanosecond())));
        }

        apply_author_filter(&mut sql, filter_options.authors);
        apply_shell_filter(&mut sql, filter_options.shells);

        if let Some(id) = filter_options.exclude_id {
            sql.and_where_ne("id", quote(id.to_string()));
        }

        sql.and_where_is_null("deleted_at");

        // sql_builder inlines every bound value, so the inner query carries no
        // positional parameters and is safe to embed (twice) as a derived table.
        let inner = sql.sql().expect("bug in search query. please report");
        let inner = inner.trim().trim_end_matches(';');

        // `search_rows` deduplicates, skips and limits these rows.
        if filter_options.dedupes_in_rust(filter) {
            let query = format!(
                "SELECT {HISTORY_COLUMNS} FROM ({inner}) f ORDER BY f.timestamp DESC, f.row_id \
                 DESC"
            );
            return Ok((query, workspace_values));
        }

        let order = if filter_options.reverse {
            "ASC"
        } else {
            "DESC"
        };

        let tail = match (filter_options.limit, filter_options.offset) {
            (Some(limit), Some(offset)) => format!(" LIMIT {limit} OFFSET {offset}"),
            (Some(limit), None) => format!(" LIMIT {limit}"),
            // SQLite requires a LIMIT before OFFSET; -1 means "no limit".
            (None, Some(offset)) => format!(" LIMIT -1 OFFSET {offset}"),
            (None, None) => String::new(),
        };

        let query = if filter_options.include_duplicates {
            format!("SELECT {HISTORY_COLUMNS} FROM ({inner}) f ORDER BY f.timestamp {order}{tail}")
        } else {
            // An entry is shown only if its command has no newer one. The correlated
            // NOT EXISTS lets the scan stop at `limit`.
            // On its own, SQLite can look for the newer entry in the filter's
            // index, such as (cwd, timestamp), and read most of the directory for
            // each entry. `INDEXED BY` makes it read only the entries of that
            // command.
            let newer = inner.replacen(
                "FROM history",
                "FROM history INDEXED BY idx_history_command_timestamp",
                1,
            );
            format!(
                "SELECT {HISTORY_COLUMNS} FROM ({inner}) f WHERE NOT EXISTS ( SELECT 1 FROM \
                 ({newer}) f2 WHERE f2.command = f.command AND (f2.timestamp, f2.row_id) > \
                 (f.timestamp, f.row_id) ) ORDER BY f.timestamp {order}, f.row_id {order}{tail}"
            )
        };

        Ok((query, workspace_values))
    }

    #[instrument(level = "trace", skip_all, err)]
    pub async fn search(
        &self,
        search_mode: DbSearchMode,
        filter: FilterMode,
        context: &Context,
        query: &str,
        filter_options: OptFilters<'_>,
    ) -> Result<Vec<History>> {
        let rows = self.search_rows(search_mode, filter, context, query, &filter_options)?;
        let results = rows.try_collect().await?;
        Ok(ordering::reorder_fuzzy(search_mode, &ranking_terms(query), results))
    }

    /// Stream matching entries in timestamp order. Use [`Self::search`] to rank fuzzy matches.
    pub fn search_rows(
        &self,
        search_mode: DbSearchMode,
        filter: FilterMode,
        context: &Context,
        query: &str,
        filter_options: &OptFilters<'_>,
    ) -> Result<BoxStream<'_, Result<History>>> {
        let (sql, workspace_values) =
            Self::build_search_sql(search_mode, filter, context, query, filter_options)?;

        let mut db_query = db::query(sqlx::AssertSqlSafe(sql));
        for value in workspace_values.into_iter().flatten() {
            db_query = db_query.bind(value);
        }
        let rows = db_query.fetch(self.sqlite.pool());
        if !filter_options.dedupes_in_rust(filter) {
            return Ok(rows.and_then(|row| future::ready(History::from_row(&row))).boxed());
        }

        // Deduplication keeps each command's most recent entry within the
        // filtered set. If timestamps are equal, the entry that was saved last
        // counts as the most recent. Newest first, that is the first entry of each
        // command, so one ordered scan finds it and stops after `limit` distinct
        // commands.
        let mut seen = HashSet::new();
        let newest = rows.try_filter_map(move |row| {
            future::ready(row.try_get("command").and_then(|command: &str| {
                if seen.contains(command) {
                    return Ok(None);
                }
                seen.insert(command.to_owned());
                History::from_row(&row).map(Some)
            }))
        });

        // As in SQL, a negative limit means "no limit" and a negative offset means zero.
        let offset = filter_options.offset.unwrap_or(0).max(0);
        let limit = filter_options.limit.unwrap_or(-1);
        Ok(newest
            .skip(usize::try_from(offset).unwrap_or(usize::MAX))
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
            .boxed())
    }

    /// Get each distinct user-run command that was run at or after `since` and was also run before
    /// `before`.
    ///
    /// Only considers user-run commands that match the given shell filter. Returns a vector of
    /// command strings.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn commands_run_since_and_before(
        &self,
        since: Timestamp,
        before: Timestamp,
        shells: OrFilter<&[String]>,
    ) -> Result<Vec<String>> {
        let (Ok(since), Ok(before)) =
            (i64::try_from(since.as_nanosecond()), i64::try_from(before.as_nanosecond()))
        else {
            return Ok(Vec::new());
        };

        // This subquery checks whether a command `h` that was run at or after `since` was also run
        // before `before`.
        let mut earlier = SqlBuilder::select_from("history");
        earlier
            .field("1")
            .and_where("command = h.command")
            .and_where_lt("timestamp", before)
            .and_where_is_null("deleted_at");
        apply_author_filter(&mut earlier, all_user_author_filter());
        apply_shell_filter(&mut earlier, shells);
        let earlier =
            earlier.sql().expect("bug in commands_run_since_and_before query. please report");
        let earlier = earlier.trim().trim_end_matches(';');

        // `INDEXED BY` forces SQLite to read only the rows since `since`. We expect those rows to be
        // a small part of the whole DB.
        let mut sql = SqlBuilder::select_from("history h INDEXED BY idx_history_active_timestamp");
        sql.distinct()
            .field("command")
            .and_where_ge("timestamp", since)
            .and_where_is_null("deleted_at")
            .and_where(format!("EXISTS ({earlier})"));
        apply_author_filter(&mut sql, all_user_author_filter());
        apply_shell_filter(&mut sql, shells);
        let sql = sql.sql().expect("bug in commands_run_since_and_before query. please report");

        db::query_scalar::<_, String>(sqlx::AssertSqlSafe(sql)).fetch_all(self.sqlite.pool()).await
    }

    #[instrument(level = "trace", skip_all, err)]
    pub async fn query_history(&self, query: &str) -> Result<Vec<History>> {
        let res = db::query_as::<_, History>(sqlx::AssertSqlSafe(query))
            .fetch_all(self.sqlite.pool())
            .await?;

        Ok(res)
    }

    /// A bounded window of undeduplicated occurrences of this exact command.
    /// Includes up to 100 entries on either side; callers can re-center when reaching an edge.
    /// Ordering includes the ID so equal timestamps remain stable while browsing.
    pub async fn inspector_runs(&self, history: &History) -> Result<Vec<History>> {
        let query = format!(
            "select {HISTORY_COLUMNS} from (
                 select {HISTORY_COLUMNS} from history
                 where command = ?1 and deleted_at is null and (timestamp, id) <= (?2, ?3)
                 order by timestamp desc, id desc limit 101)
             union all
             select {HISTORY_COLUMNS} from (
                 select {HISTORY_COLUMNS} from history
                 where command = ?1 and deleted_at is null and (timestamp, id) > (?2, ?3)
                 order by timestamp, id limit 100)
             order by timestamp, id"
        );
        db::query_as::<_, History>(sqlx::AssertSqlSafe(query.as_str()))
            .bind(&history.command)
            .bind(i64::conv(history.timestamp.as_nanosecond()))
            .bind(history.id)
            .fetch_all(self.sqlite.pool())
            .await
    }

    /// A window of entries in this session, bounded and ordered as in [`Self::inspector_runs`].
    pub async fn inspector_session(&self, history: &History) -> Result<Vec<History>> {
        // Imported entries may have no session. Do not group unrelated imports together.
        if history.session.is_empty() {
            return Ok(vec![history.clone()]);
        }

        let query = format!(
            "select {HISTORY_COLUMNS} from (
                 select {HISTORY_COLUMNS} from history
                 where session = ?1 and deleted_at is null and (timestamp, id) <= (?2, ?3)
                 order by timestamp desc, id desc limit 101)
             union all
             select {HISTORY_COLUMNS} from (
                 select {HISTORY_COLUMNS} from history
                 where session = ?1 and deleted_at is null and (timestamp, id) > (?2, ?3)
                 order by timestamp, id limit 100)
             order by timestamp, id"
        );
        db::query_as::<_, History>(sqlx::AssertSqlSafe(query.as_str()))
            .bind(&history.session)
            .bind(i64::conv(history.timestamp.as_nanosecond()))
            .bind(history.id)
            .fetch_all(self.sqlite.pool())
            .await
    }

    /// Stream every live entry of this exact command, in no particular order.
    ///
    /// The entries come straight from the command's index as they are read, so a command that was
    /// run a million times is never held in memory at once.
    #[must_use = "the stream reads nothing until polled"]
    pub fn history_of_command<'a>(&'a self, command: &'a str) -> BoxStream<'a, Result<History>> {
        // An `order by` would make SQLite sort all of the command's rows before it returns the
        // first one.
        let query = format!(
            "select {HISTORY_COLUMNS} from history where command = ?1 and deleted_at is null"
        );
        db::query_as::<_, History>(sqlx::AssertSqlSafe(query))
            .bind(command)
            .fetch(self.sqlite.pool())
    }

    /// The time of the first live command that each agent ran, over all of history.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn first_agent_commands(&self) -> Result<Vec<FirstAgentCommand>> {
        let mut sql = SqlBuilder::select_from("history");
        sql.fields(&["author", "min(timestamp)"])
            .and_where_is_null("deleted_at")
            .group_by("author");
        apply_author_filter(&mut sql, all_agent_author_filter());
        let sql = sql.sql().expect("bug in first agent commands query. please report");

        let rows: Vec<(String, i64)> =
            db::query_as(sqlx::AssertSqlSafe(sql)).fetch_all(self.sqlite.pool()).await?;
        Ok(rows
            .into_iter()
            .map(|(author, first)| FirstAgentCommand {
                author,
                at: Timestamp::from_unix_nanos_i64(first),
            })
            .collect())
    }

    /// Every command in history run by one of `authors`, with how often and when it ran.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn command_runs(
        &self,
        authors: OrFilter<&[AuthorPattern]>,
    ) -> Result<Vec<CommandRuns>> {
        let mut sql = SqlBuilder::select_from("history");
        sql.fields(&[
            "command",
            "count(*)",
            "sum(exit != 0 AND exit != -1)",
            "min(timestamp)",
            "max(timestamp)",
            "cwd",
        ])
        .and_where_is_null("deleted_at")
        .group_by("command");
        apply_author_filter(&mut sql, authors);
        let sql = sql.sql().expect("bug in command runs query. please report");

        let rows: Vec<(String, u32, u32, i64, i64, String)> =
            db::query_as(sqlx::AssertSqlSafe(sql)).fetch_all(self.sqlite.pool()).await?;

        Ok(rows
            .into_iter()
            .map(|(command, runs, failures, first, last, cwd)| CommandRuns {
                command,
                runs,
                failures,
                first: Timestamp::from_unix_nanos_i64(first),
                last: Timestamp::from_unix_nanos_i64(last),
                cwd,
            })
            .collect())
    }

    #[must_use]
    pub fn all_paged(&self, page_size: usize, include_deleted: bool) -> Paged {
        Paged::new(self.clone(), page_size, include_deleted)
    }

    // This used to scramble the command and set deleted_at, so that sync v1 could
    // propagate the deletion. Sync v2 propagates deletions through the record store
    // instead (HistoryRecord::Delete), and the only remaining caller deletes entries
    // that were never pushed to the store - so just delete the row.
    // deleted_at is still read to keep tombstones from older versions working.
    #[instrument(level = "trace", skip_all, fields(id = ?h.id), err)]
    pub async fn delete(&self, h: History) -> Result<()> {
        self.delete_rows([h.id]).await?;
        Ok(())
    }

    /// Find which of `ids` have a row in the history table. A tombstone from an older version
    /// counts as a row.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn existing_ids(
        &self,
        ids: impl IntoIterator<Item = HistoryId>,
    ) -> Result<HashSet<HistoryId>> {
        let mut ids = ids.into_iter().peekable();
        let mut existing = HashSet::new();
        if ids.peek().is_none() {
            return Ok(existing);
        }

        let ids_per_select = self.sqlite.info().await.variable_number_limit().max(1);
        while ids.peek().is_some() {
            let mut builder = sqlx::QueryBuilder::new("select id from history where id in (");
            let mut list = builder.separated(", ");
            for id in ids.by_ref().take(ids_per_select) {
                list.push_bind(id);
            }
            builder.push(")");

            builder
                .build_query_scalar::<HistoryId>()
                .fetch(self.sqlite.pool())
                .try_for_each(|id| {
                    existing.insert(id);
                    future::ready(Ok(()))
                })
                .await?;
        }

        Ok(existing)
    }

    /// Delete the rows with these ids in one transaction.
    ///
    /// Returns the live rows that were deleted. A tombstone from an older version is not a live
    /// row. Ids that have no row are ignored.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn delete_rows(
        &self,
        ids: impl IntoIterator<Item = HistoryId>,
    ) -> Result<DeletedLiveRows> {
        let mut ids = ids.into_iter().peekable();
        let mut deleted = DeletedLiveRows::default();
        if ids.peek().is_none() {
            return Ok(deleted);
        }

        // One `in (...)` statement per chunk that fits the bind-parameter limit, not one
        // statement per id: per-row deletes made removing 200k entries take ~13s.
        let ids_per_delete = self.sqlite.info().await.variable_number_limit().max(1);

        let mut tx = self.sqlite.pool().begin().await?;

        while ids.peek().is_some() {
            let mut builder = sqlx::QueryBuilder::new("delete from history where id in (");
            let mut list = builder.separated(", ");
            for id in ids.by_ref().take(ids_per_delete) {
                list.push_bind(id);
            }
            builder.push(") returning id, command, deleted_at is null as live");

            builder
                .build_query_as::<RemovedRow>()
                .fetch(&mut *tx)
                .try_for_each(|row| {
                    if row.live {
                        deleted.add(row.id, row.command);
                    }
                    future::ready(Ok(()))
                })
                .await?;
        }

        tx.commit().await?;

        Ok(deleted)
    }

    #[instrument(level = "trace", skip_all, fields(id = ?h.id), err)]
    pub async fn stats(&self, h: &History) -> Result<HistoryStats> {
        let mut total = SqlBuilder::select_from("history");
        total.field("count(1)").and_where("command = ?1").and_where_is_null("deleted_at");

        let mut average = SqlBuilder::select_from("history");
        average
            .field("coalesce(avg(duration), 0.0)")
            .and_where("command = ?1")
            .and_where_is_null("deleted_at")
            .and_where("duration >= 0");

        let mut exits = SqlBuilder::select_from("history");
        exits
            .fields(&["exit", "count(1) as count"])
            .and_where("command = ?1")
            .and_where_is_null("deleted_at")
            .group_by("exit");

        // rewrite the following with sqlbuilder
        let mut day_of_week = SqlBuilder::select_from("history");
        day_of_week
            .fields(&[
                "strftime('%w', ROUND(timestamp / 1000000000), 'unixepoch') AS day_of_week",
                "count(1) as count",
            ])
            .and_where("command = ?1")
            .and_where_is_null("deleted_at")
            .group_by("day_of_week");

        // Intentionally format the string with 01 hardcoded. We want the average runtime for the
        // _entire month_, but will later parse it as a datetime for sorting
        // Sqlite has no datetime so we cannot do it there, and otherwise sorting will just be a
        // string sort, which won't be correct.
        let mut duration_over_time = SqlBuilder::select_from("history");
        duration_over_time
            .fields(&[
                "strftime('01-%m-%Y', ROUND(timestamp / 1000000000), 'unixepoch') AS month_year",
                "avg(duration) as duration",
            ])
            .and_where("command = ?1")
            .and_where_is_null("deleted_at")
            .and_where("duration >= 0")
            .group_by("month_year")
            .having("duration > 0");

        let total = total.sql().expect("issue in stats total query");
        let average = average.sql().expect("issue in stats average query");
        let exits = exits.sql().expect("issue in stats exits query");
        let day_of_week = day_of_week.sql().expect("issue in stats day of week query");
        let duration_over_time =
            duration_over_time.sql().expect("issue in stats duration over time query");

        // The queries are all independent, so run them concurrently on the pool.
        #[allow(clippy::type_complexity)]
        let (total, average, exits, day_of_week, duration_over_time): (
            (i64,),
            (f64,),
            Vec<(i64, i64)>,
            Vec<(String, i64)>,
            Vec<(String, f64)>,
        ) = tokio::try_join!(
            db::query_as(sqlx::AssertSqlSafe(total)).bind(&h.command).fetch_one(self.sqlite.pool()),
            db::query_as(sqlx::AssertSqlSafe(average))
                .bind(&h.command)
                .fetch_one(self.sqlite.pool()),
            db::query_as(sqlx::AssertSqlSafe(exits)).bind(&h.command).fetch_all(self.sqlite.pool()),
            db::query_as(sqlx::AssertSqlSafe(day_of_week))
                .bind(&h.command)
                .fetch_all(self.sqlite.pool()),
            db::query_as(sqlx::AssertSqlSafe(duration_over_time))
                .bind(&h.command)
                .fetch_all(self.sqlite.pool()),
        )?;

        let duration_over_time =
            duration_over_time.iter().map(|f| (f.0.clone(), f.1.cast_nearest())).collect();

        Ok(HistoryStats {
            total: u64::conv(total.0),
            average_duration: average.0.cast_trunc(),
            exits,
            day_of_week,
            duration_over_time,
        })
    }

    #[instrument(level = "trace", skip_all, fields(before, dupkeep), err)]
    pub async fn get_dups(&self, before: i64, dupkeep: u32) -> Result<Vec<History>> {
        let res = db::query_as::<_, History>(sqlx::AssertSqlSafe(format!(
            "SELECT {HISTORY_COLUMNS} FROM (
                SELECT {HISTORY_COLUMNS}, ROW_NUMBER()
                  OVER (PARTITION BY command, cwd, hostname ORDER BY timestamp DESC)
                  AS rn
                  FROM history
                ) sub
              WHERE rn > ?1 and timestamp < ?2;
            "
        )))
        .bind(dupkeep)
        .bind(before)
        .fetch_all(self.sqlite.pool())
        .await?;

        Ok(res)
    }
}

pub struct Paged {
    database: Sqlite,
    page_size: usize,
    last_id: Option<String>,
    include_deleted: bool,
}

impl Paged {
    #[must_use]
    pub fn new(database: Sqlite, page_size: usize, include_deleted: bool) -> Self {
        Self {
            database,
            page_size,
            last_id: None,
            include_deleted,
        }
    }

    #[instrument(level = "trace", skip_all, err)]
    pub async fn next(&mut self) -> Result<Option<Vec<History>>> {
        let mut query = SqlBuilder::select_from(SqlName::new("history").alias("h").baquoted());

        query.field(HISTORY_COLUMNS).order_desc("id");

        if !self.include_deleted {
            query.and_where_is_null("deleted_at");
        }

        query.limit(self.page_size);

        if let Some(last_id) = &self.last_id {
            query.and_where_lt("id", quote(last_id));
        }

        let query = query.sql().expect("bug in list query. please report");
        let res = self.database.query_history(&query).await?;

        if res.is_empty() {
            Ok(None)
        } else {
            self.last_id = Some(res.last().unwrap().id.to_string());
            Ok(Some(res))
        }
    }
}

/// The SQLite operator that matches a search term.
#[derive(Clone, Copy)]
enum PatternOp {
    /// Ignores ASCII case.
    Like,
    /// Respects case.
    Glob,
}

impl PatternOp {
    /// The wildcard that matches any sequence of characters.
    const fn any(self) -> &'static str {
        match self {
            Self::Like => "%",
            Self::Glob => "*",
        }
    }

    /// Escape `term` so that each of its characters matches literally.
    fn escape(self, term: &str) -> String {
        match self {
            // The escape character goes first, or the later replacements' backslashes get escaped.
            Self::Like => term.replace('\\', r"\\").replace('%', r"\%").replace('_', r"\_"),
            // `GLOB` has no escape character, but a wildcard is literal inside brackets. `[` goes
            // first, or the brackets that the later replacements add get escaped.
            Self::Glob => term.replace('[', "[[]").replace('*', "[*]").replace('?', "[?]"),
        }
    }
}

trait SqlBuilderExt {
    fn fuzzy_condition<S: ToString, T: ToString>(
        &mut self,
        field: S,
        mask: T,
        inverse: bool,
        op: PatternOp,
        is_or: bool,
    ) -> &mut Self;
}

impl SqlBuilderExt for SqlBuilder {
    /// adapted from the sql-builder *like functions
    fn fuzzy_condition<S: ToString, T: ToString>(
        &mut self,
        field: S,
        mask: T,
        inverse: bool,
        op: PatternOp,
        is_or: bool,
    ) -> &mut Self {
        let mut cond = field.to_string();
        if inverse {
            cond.push_str(" NOT");
        }
        cond.push_str(match op {
            PatternOp::Like => " LIKE '",
            PatternOp::Glob => " GLOB '",
        });
        cond.push_str(&esc(mask.to_string()));
        cond.push_str(match op {
            PatternOp::Like => r"' ESCAPE '\'",
            PatternOp::Glob => "'",
        });
        if is_or {
            self.or_where(cond)
        } else {
            self.and_where(cond)
        }
    }
}

/// The terms the span scorer ranks on. SQL matches on the tokenizer's plain terms, so ranking must
/// drop everything SQL never matched literally: whitespace, the `| ^ $ ' r/../` operators, and
/// negated terms, whose characters SQL excluded rather than required.
#[must_use]
pub fn ranking_terms(query: &str) -> Vec<&str> {
    QueryTokenizer::new(query)
        .filter(|token| !token.is_inverse())
        .filter_map(|token| match token {
            QueryToken::Match(term, _)
            | QueryToken::MatchStart(term, _)
            | QueryToken::MatchEnd(term, _)
            | QueryToken::MatchFull(term, _) => Some(term),
            QueryToken::Or | QueryToken::Regex(_) => None,
        })
        .collect()
}

/// Whether fuzzy and full-text search differ for `query`: only plain terms match differently
/// (spread out or as a substring); operators such as `^prefix` and `'exact` match the same.
#[must_use]
pub fn has_fuzzy_terms(query: &str) -> bool {
    QueryTokenizer::new(query).any(|token| matches!(token, QueryToken::Match(..)))
}

pub struct QueryTokenizer<'a> {
    query: &'a str,
    last_pos: usize,
}

pub enum QueryToken<'a> {
    Match(&'a str, bool),
    MatchStart(&'a str, bool),
    MatchEnd(&'a str, bool),
    MatchFull(&'a str, bool),
    Or,
    Regex(&'a str),
}

impl QueryToken<'_> {
    pub fn has_uppercase(&self) -> bool {
        match self {
            Self::Match(term, _)
            | Self::MatchStart(term, _)
            | Self::MatchEnd(term, _)
            | Self::MatchFull(term, _) => term.contains(char::is_uppercase),
            _ => false,
        }
    }

    #[must_use]
    pub fn is_inverse(&self) -> bool {
        match self {
            Self::Match(_, inv)
            | Self::MatchStart(_, inv)
            | Self::MatchEnd(_, inv)
            | Self::MatchFull(_, inv) => *inv,
            _ => false,
        }
    }
}

impl<'a> QueryTokenizer<'a> {
    #[must_use]
    pub fn new(query: &'a str) -> Self {
        Self { query, last_pos: 0 }
    }
}

impl<'a> Iterator for QueryTokenizer<'a> {
    type Item = QueryToken<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        let remaining = &self.query[self.last_pos..];
        if remaining.is_empty() {
            return None;
        }

        if let Some(remaining) = remaining.strip_prefix("r/") {
            let (regex, next_pos) = if let Some(end) = remaining.find("/ ") {
                (&remaining[..end], self.last_pos + 2 + end + 2)
            } else if let Some(remaining) = remaining.strip_suffix('/') {
                (remaining, self.query.len())
            } else {
                (remaining, self.query.len())
            };
            self.last_pos = next_pos;
            Some(QueryToken::Regex(regex))
        } else {
            let (mut part, next_pos) = if let Some(sp) = remaining.find(' ') {
                (&remaining[..sp], self.last_pos + sp + 1)
            } else {
                (remaining, self.query.len())
            };
            self.last_pos = next_pos;

            if part == "|" {
                return Some(QueryToken::Or);
            }

            let is_inverse = if let Some(s) = part.strip_prefix('!') {
                part = s;
                true
            } else {
                false
            };
            let token = if let Some(s) = part.strip_prefix('^') {
                QueryToken::MatchStart(s, is_inverse)
            } else if let Some(s) = part.strip_suffix('$') {
                QueryToken::MatchEnd(s, is_inverse)
            } else if let Some(s) = part.strip_prefix('\'') {
                QueryToken::MatchFull(s, is_inverse)
            } else {
                QueryToken::Match(part, is_inverse)
            };
            Some(token)
        }
    }
}

#[cfg(test)]
mod test {
    use std::path::MAIN_SEPARATOR_STR;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use atuin_common::path::PathBufExt as _;
    use futures::TryStreamExt;
    use rstest::{fixture, rstest};

    use super::*;
    use crate::history::all_user_author_filter;
    use crate::settings::test_local_timeout;

    fn new_context() -> Context {
        Context {
            cmd_origin: "test:host".parse::<CmdOrigin>().unwrap(),
            session: "beepboopiamasession".to_string(),
            cwd: "/home/ellie".to_string(),
            host_id: "test-host".to_string(),
            vcs_root: None,
            workspace: None,
        }
    }

    #[fixture]
    async fn empty_db() -> Sqlite {
        Sqlite::in_memory(test_local_timeout()).await.unwrap()
    }

    /// A command is returned only if it has a counting run at or after `since`. It must also have a
    /// counting run before `before`. A single run between the two bounds counts for both. Runs by
    /// an agent, runs in another shell, and deleted runs don't count.
    #[rstest]
    #[case::same_bound(0, &["before_and_after"])]
    #[case::since_earlier(30, &["before_and_after", "between"])]
    #[tokio::test]
    async fn commands_run_since_and_before_needs_a_counting_run_on_each_side(
        #[case] since_secs_before: u64,
        #[case] expected: &[&str],
        #[future] empty_db: Sqlite,
    ) {
        let db = empty_db.await;
        let start = "2024-01-01T12:00:00Z".parse::<Timestamp>().unwrap();
        let since = start - Duration::from_secs(since_secs_before);
        let (before, between, after) =
            (start - Duration::from_secs(60), start - Duration::from_secs(10), start);
        for (command, timestamp, author_kind, shell, deleted) in [
            ("between", between, AuthorKind::User, "zsh", false),
            ("only_after", after, AuthorKind::User, "zsh", false),
            ("before_and_after", before, AuthorKind::User, "zsh", false),
            ("before_and_after", after, AuthorKind::User, "zsh", false),
            ("only_before", before, AuthorKind::User, "zsh", false),
            ("agent_before", before, AuthorKind::Agent, "zsh", false),
            ("agent_before", after, AuthorKind::User, "zsh", false),
            ("other_shell_before", before, AuthorKind::User, "bash", false),
            ("other_shell_before", after, AuthorKind::User, "zsh", false),
            ("deleted_before", before, AuthorKind::User, "zsh", true),
            ("deleted_before", after, AuthorKind::User, "zsh", false),
            ("agent_after", after, AuthorKind::Agent, "zsh", false),
        ] {
            let mut entry: History = History::import()
                .timestamp(timestamp)
                .command(command)
                .author_kind(Some(author_kind))
                .shell(shell)
                .build()
                .into();
            if deleted {
                entry.deleted_at = Some(timestamp);
            }
            db.save(&entry).await.unwrap();
        }

        let shells = OrFilter::from_list(vec!["zsh".to_string()]).unwrap();
        let mut commands =
            db.commands_run_since_and_before(since, start, shells.as_slice_filter()).await.unwrap();
        commands.sort_unstable();
        assert_eq!(commands, expected);
    }

    #[rstest]
    #[tokio::test]
    async fn inspector_history_preserves_occurrences_and_scope(#[future] empty_db: Sqlite) {
        let db = empty_db.await;
        let mut entries = Vec::new();
        for (command, session, deleted) in [
            ("echo 'λ'", "one", false),
            ("pwd", "one", false),
            ("echo 'λ'", "two", false),
            ("echo 'λ'", "one", true),
            ("echo 'λ' suffix", "two", false),
            ("imported", "", false),
            ("another import", "", false),
        ] {
            let mut entry: History = History::capture()
                .timestamp(Timestamp::UNIX_EPOCH)
                .command(command)
                .cwd("/tmp")
                .build()
                .into();
            entry.session = session.into();
            entry.cwd = format!("/tmp/{}", entries.len());
            if deleted {
                entry.deleted_at = Some(Timestamp::UNIX_EPOCH);
            }
            db.save(&entry).await.unwrap();
            entries.push(entry);
        }
        let runs = db.inspector_runs(&entries[0]).await.unwrap();
        assert_eq!(runs.len(), 2);
        assert!(runs.iter().all(|entry| entry.command == "echo 'λ'"));
        assert!(runs.iter().any(|entry| entry.id == entries[2].id));
        assert!(runs.windows(2).all(|pair| pair[0].id.to_string() < pair[1].id.to_string()));
        let session = db.inspector_session(&entries[0]).await.unwrap();
        assert_eq!(session.len(), 2);
        assert!(session.iter().all(|entry| entry.session == "one"));
        assert!(session.iter().any(|entry| entry.command == "pwd"));
        assert_eq!(db.inspector_session(&entries[5]).await.unwrap(), vec![entries[5].clone()]);
    }

    #[rstest]
    #[tokio::test]
    async fn inspector_stats_match_live_runs(#[future] empty_db: Sqlite) {
        let db = empty_db.await;
        let mut selected = None;
        for (i, (duration, exit, deleted)) in [
            (1_000_000_000, 0, false),
            (3_000_000_000, 1, false),
            (-1, -1, false),
            (90_000_000_000, 1, true),
        ]
        .into_iter()
        .enumerate()
        {
            let mut entry: History = History::capture()
                .timestamp(Timestamp::UNIX_EPOCH + jiff::SignedDuration::from_secs(i64::conv(i)))
                .command("echo stats")
                .cwd("/tmp")
                .build()
                .into();
            entry.duration = duration;
            entry.exit = exit;
            if deleted {
                entry.deleted_at = Some(Timestamp::UNIX_EPOCH);
            }
            db.save(&entry).await.unwrap();
            if selected.is_none() {
                selected = Some(entry);
            }
        }
        let stats = db.stats(&selected.unwrap()).await.unwrap();
        assert_eq!(stats.total, 3);
        assert_eq!(stats.average_duration, 2_000_000_000);
        assert_eq!(stats.exits.iter().map(|(_, count)| count).sum::<i64>(), 3);
        assert_eq!(stats.day_of_week.iter().map(|(_, count)| count).sum::<i64>(), 3);
        assert_eq!(stats.duration_over_time[0].1, 2_000_000_000);
    }

    #[rstest]
    #[tokio::test]
    async fn inspector_windows_are_bounded(#[future] empty_db: Sqlite) {
        let db = empty_db.await;
        let mut entries = Vec::new();
        for second in 0..250 {
            let mut entry: History = History::capture()
                .timestamp(Timestamp::UNIX_EPOCH + jiff::SignedDuration::from_secs(second))
                .command("ls")
                .cwd("/tmp")
                .build()
                .into();
            entry.session = "window".into();
            db.save(&entry).await.unwrap();
            entries.push(entry);
        }
        let middle = db.inspector_runs(&entries[125]).await.unwrap();
        assert_eq!(middle.len(), 201);
        assert_eq!(middle[100].id, entries[125].id);
        assert_eq!(db.inspector_session(&entries[125]).await.unwrap(), middle);
    }

    /// Runs of a few commands that are spread over several directories, sessions and hosts. Every
    /// third run starts a new second, so many runs share a timestamp.
    #[fixture]
    async fn repeated_runs() -> (Sqlite, Vec<History>, Context) {
        const SESSION_START_SECS: u64 = 20;
        let session = |secs| {
            let start = uuid::Timestamp::from_unix(uuid::NoContext, secs, 0);
            uuid::Uuid::new_v7(start).as_simple().to_string()
        };
        let sessions = [session(SESSION_START_SECS), session(0)];
        let src = Path::new("/repo").join("src").to_str().unwrap().to_owned();
        let cwds = ["/repo", &src, "/repo-two", "/"];
        let origins = ["here:me", "there:me"].map(|o| o.parse::<CmdOrigin>().unwrap());

        let runs: Vec<History> = (0..180_usize)
            .map(|i| {
                History::import()
                    .timestamp(Timestamp::from_second(i64::conv(i / 3)).unwrap())
                    .command(format!("command {}", i * 7 % 23 % 11))
                    .cwd(cwds[i * 5 % 7 % 4])
                    .session(sessions[usize::from(i % 5 < 3)].clone())
                    .cmd_origin(origins[usize::from(i % 7 < 4)].clone())
                    .build()
                    .into()
            })
            .collect();

        let db = empty_db().await;
        db.save_bulk(&runs).await.unwrap();
        let context = Context {
            session: sessions[0].clone(),
            cwd: "/repo".to_owned(),
            cmd_origin: origins[0].clone(),
            host_id: String::new(),
            vcs_root: Some(PathBuf::from("/repo")),
        };
        (db, runs, context)
    }

    /// A search shows the newest run of each command among the runs that pass the filter. Runs with
    /// the same timestamp are ordered as they were saved. The offset and the limit count the runs
    /// that are left.
    #[rstest]
    #[tokio::test]
    async fn search_shows_the_newest_filtered_run_of_each_command(
        #[future(awt)] repeated_runs: (Sqlite, Vec<History>, Context),
        #[values(
            FilterMode::Global,
            FilterMode::Host,
            FilterMode::Session,
            FilterMode::SessionPreload,
            FilterMode::Directory,
            FilterMode::Workspace
        )]
        filter: FilterMode,
        #[values("", "command 1")] query: &str,
        #[values(false, true)] reverse: bool,
        #[values(None, Some(-1), Some(0), Some(3))] limit: Option<i64>,
        #[values(None, Some(-1), Some(2), Some(50))] offset: Option<i64>,
    ) {
        let (db, runs, context) = repeated_runs;
        let session_start = ShellSession::parse(&context.session).unwrap().start_unix_nanos();
        let mut expected: Vec<&History> = runs
            .iter()
            // The last saved comes first, and a stable sort keeps it there.
            .rev()
            .filter(|run| match filter {
                FilterMode::Global => true,
                FilterMode::Host => run.cmd_origin == context.cmd_origin,
                FilterMode::Session => run.session == context.session,
                FilterMode::SessionPreload => {
                    run.session == context.session
                        || i64::conv(run.timestamp.as_nanosecond()) < session_start
                }
                FilterMode::Directory => run.cwd == context.cwd,
                FilterMode::Workspace => Path::new(&run.cwd).starts_with(&context.cwd),
            })
            .filter(|run| run.command.contains(query))
            .sorted_by_key(|run| std::cmp::Reverse(run.timestamp))
            .unique_by(|run| &run.command)
            .collect();
        assert!(expected.len() > 1, "the filter must leave something to deduplicate");
        if reverse {
            expected.reverse();
        }
        let expected: Vec<HistoryId> = expected
            .into_iter()
            .skip(offset.and_then(|n| usize::try_from(n).ok()).unwrap_or(0))
            .take(limit.and_then(|n| usize::try_from(n).ok()).unwrap_or(usize::MAX))
            .map(|run| run.id)
            .collect();

        let found = db
            .search(DbSearchMode::FullText, filter, &context, query, OptFilters {
                limit,
                offset,
                reverse,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(found.iter().map(|run| run.id).collect::<Vec<_>>(), expected);
    }

    /// The work of a search must grow with the number of runs, and not with its square. A new
    /// database has no planner statistics, so SQLite can pick an index that makes the search read
    /// the whole directory or session again for each run.
    #[rstest]
    #[tokio::test]
    async fn search_reads_each_run_a_bounded_number_of_times(
        #[future(awt)] empty_db: Sqlite,
        #[values(FilterMode::Directory, FilterMode::Session)] filter: FilterMode,
        #[values(false, true)] reverse: bool,
    ) {
        const RUNS: usize = 2_000;
        const COMMANDS: usize = 100;
        const OPS_PER_CALLBACK: i32 = 100;
        // A search takes about 50 SQLite instructions per run if it reads each run once.
        const MAX_OPS_PER_RUN: usize = 200;

        let context = new_context();
        let runs: Vec<History> = (0..RUNS)
            .map(|i| {
                History::import()
                    .timestamp(Timestamp::from_second(i64::conv(i)).unwrap())
                    .command(format!("command {}", i % COMMANDS))
                    .cwd(context.cwd.clone())
                    .session(context.session.clone())
                    .build()
                    .into()
            })
            .collect();
        empty_db.save_bulk(&runs).await.unwrap();

        // A dropped connection returns to the pool in the background. If the search ran before
        // that, the pool would open a new connection that doesn't count.
        let pool = empty_db.sqlite.pool();
        let all_idle = async || {
            while pool.num_idle() < usize::conv(pool.size()) {
                tokio::task::yield_now().await;
            }
        };
        let callbacks = Arc::new(AtomicUsize::new(0));
        all_idle().await;
        let mut conns = Vec::new();
        while let Some(mut conn) = pool.try_acquire() {
            let callbacks = Arc::clone(&callbacks);
            conn.lock_handle().await.unwrap().set_progress_handler(OPS_PER_CALLBACK, move || {
                callbacks.fetch_add(1, Ordering::Relaxed);
                true
            });
            conns.push(conn);
        }
        drop(conns);
        all_idle().await;

        let found = empty_db
            .search(DbSearchMode::FullText, filter, &context, "", OptFilters {
                reverse,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(found.len(), COMMANDS);

        let ops = callbacks.load(Ordering::Relaxed) * usize::conv(OPS_PER_CALLBACK);
        assert!(ops > 0, "the progress handler must count the search");
        let ops_per_run = ops / RUNS;
        assert!(
            ops_per_run <= MAX_OPS_PER_RUN,
            "the search took {ops_per_run} SQLite instructions per run"
        );
    }

    async fn assert_search_eq(
        db: &Sqlite,
        mode: DbSearchMode,
        filter_mode: FilterMode,
        query: &str,
        expected: usize,
    ) -> Result<Vec<History>> {
        let context = new_context();

        let results = db.search(mode, filter_mode, &context, query, Default::default()).await?;

        assert_eq!(
            results.len(),
            expected,
            "query \"{}\", commands: {:?}",
            query,
            results.iter().map(|a| &a.command).collect::<Vec<&String>>()
        );
        Ok(results)
    }

    async fn assert_search_commands(
        db: &Sqlite,
        mode: DbSearchMode,
        filter_mode: FilterMode,
        query: &str,
        expected_commands: Vec<&str>,
    ) {
        let results =
            assert_search_eq(db, mode, filter_mode, query, expected_commands.len()).await.unwrap();
        let commands: Vec<&str> = results.iter().map(|a| a.command.as_str()).collect();
        assert_eq!(commands, expected_commands);
    }

    async fn new_history_item(db: &Sqlite, cmd: &str) -> Result<()> {
        new_history_item_at(db, cmd, None).await
    }

    async fn new_history_item_at(
        db: &Sqlite,
        cmd: &str,
        timestamp: Option<Timestamp>,
    ) -> Result<()> {
        let mut captured: History = History::import()
            .timestamp(timestamp.unwrap_or_else(Timestamp::now))
            .command(cmd)
            .cwd("/home/ellie")
            .build()
            .into();

        captured.exit = 0;
        captured.duration = 1;
        captured.session = "beep boop".to_string();
        #[allow(deprecated)]
        {
            captured.cmd_origin = CmdOrigin::parse_lenient("booop");
        }

        db.save(&captured).await
    }

    async fn save_history_item(db: &Sqlite, cmd: &str) -> History {
        let mut captured: History = History::import()
            .timestamp(Timestamp::now())
            .command(cmd)
            .cwd("/home/ellie")
            .build()
            .into();

        captured.exit = 0;
        captured.duration = 1;
        captured.session = "beep boop".to_string();
        #[allow(deprecated)]
        {
            captured.cmd_origin = CmdOrigin::parse_lenient("booop");
        }

        db.save(&captured).await.unwrap();
        captured
    }

    // `stats --filter-mode` scopes over a period by handing `list` an inclusive
    // `(from, to)` range. The bounds must be inclusive on both ends so a command
    // recorded exactly on a period boundary (e.g. at midnight) is still counted.
    #[rstest]
    #[tokio::test(flavor = "multi_thread")]
    async fn test_list_range_is_inclusive(
        #[future(awt)]
        #[from(empty_db)]
        db: Sqlite,
    ) {
        let context = Context {
            #[allow(deprecated)]
            cmd_origin: CmdOrigin::parse_lenient("booop"),
            session: "beep boop".to_string(),
            cwd: "/home/ellie".to_string(),
            host_id: "test-host".to_string(),
            vcs_root: None,
            workspace: None,
        };

        // One item at a fixed instant, one at `now` (far outside the window below).
        let at = Timestamp::from_second(1_708_330_400).unwrap();
        let mut past: History = History::import()
            .timestamp(at)
            .command("ls /home/ellie")
            .cwd("/home/ellie")
            .build()
            .into();
        past.session = "beep boop".to_string();
        #[allow(deprecated)]
        {
            past.cmd_origin = CmdOrigin::parse_lenient("booop");
        }
        db.save(&past).await.unwrap();
        save_history_item(&db, "ls /home/frank").await;

        // No range -> everything.
        let all = db.list([], &context, None, false, false, None).await.unwrap();
        assert_eq!(all.len(), 2);

        // A zero-width window on the item's exact timestamp matches it, because the
        // bounds are inclusive (`timestamp >= from AND timestamp <= to`).
        let hits = db.list([], &context, None, false, false, Some((at, at))).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].command, "ls /home/ellie");
    }

    #[rstest]
    #[tokio::test(flavor = "multi_thread")]
    async fn command_runs_aggregate_live_rows_per_command_by_author(
        #[future(awt)]
        #[from(empty_db)]
        db: Sqlite,
    ) {
        let run = |command: &str, timestamp: Timestamp, exit: i64| -> History {
            let mut history: History =
                History::capture().timestamp(timestamp).command(command).cwd("/srv").build().into();
            history.exit = exit;
            history
        };
        let mut deleted = run("svn up", "2019-01-01T00:00:00Z".parse::<Timestamp>().unwrap(), 0);
        deleted.deleted_at = Some("2019-01-02T00:00:00Z".parse::<Timestamp>().unwrap());
        let mut by_agent = run("svn up", "2025-01-01T00:00:00Z".parse::<Timestamp>().unwrap(), 0);
        by_agent.author_kind = Some(AuthorKind::Agent);
        db.save_bulk([
            &deleted,
            &by_agent,
            &run("svn up", "2020-03-01T00:00:00Z".parse::<Timestamp>().unwrap(), 0),
            &run("svn up", "2023-06-01T00:00:00Z".parse::<Timestamp>().unwrap(), 1),
            &run("ls", "2026-10-29T00:00:00Z".parse::<Timestamp>().unwrap(), -1),
        ])
        .await
        .unwrap();

        let mut runs = db.command_runs(all_user_author_filter()).await.unwrap();
        runs.sort_by(|a, b| a.command.cmp(&b.command));

        assert_eq!(runs, [
            CommandRuns {
                command: "ls".to_owned(),
                runs: 1,
                failures: 0,
                first: "2026-10-29T00:00:00Z".parse::<Timestamp>().unwrap(),
                last: "2026-10-29T00:00:00Z".parse::<Timestamp>().unwrap(),
                cwd: "/srv".to_owned(),
            },
            CommandRuns {
                command: "svn up".to_owned(),
                runs: 2,
                failures: 1,
                first: "2020-03-01T00:00:00Z".parse::<Timestamp>().unwrap(),
                last: "2023-06-01T00:00:00Z".parse::<Timestamp>().unwrap(),
                cwd: "/srv".to_owned(),
            },
        ]);
    }

    /// `delete_rows` removes both live rows and tombstones from older versions. It reports only the
    /// live rows that it removed, and their commands. It ignores ids that have no row.
    #[rstest]
    #[tokio::test(flavor = "multi_thread")]
    async fn delete_rows_counts_only_live_rows(
        #[future(awt)]
        #[from(empty_db)]
        db: Sqlite,
    ) {
        let live = save_history_item(&db, "echo live").await;
        let mut tombstone = save_history_item(&db, "echo tombstone").await;
        tombstone.deleted_at = Some(Timestamp::now());
        db.update(&tombstone).await.unwrap();
        let missing = HistoryId::new("018f011c-9a0a-7000-8000-0000000000ff".parse().unwrap());

        assert!(db.delete_rows([tombstone.id, missing]).await.unwrap().is_empty());
        let deleted = db.delete_rows([live.id, missing]).await.unwrap();
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted.commands(), &HashSet::from(["echo live".to_owned()]));
        assert!(db.all_paged(10, true).next().await.unwrap().is_none());
        assert!(db.delete_rows([live.id]).await.unwrap().is_empty(), "already deleted");
    }

    // Inserts oldest-first with well-separated timestamps, so recency order is the reverse of the
    // argument order rather than a product of clock resolution.
    async fn db_with_ages(commands: &[&str]) -> Sqlite {
        let db = Sqlite::in_memory(test_local_timeout()).await.unwrap();

        let now = Timestamp::now();
        for (i, command) in commands.iter().enumerate() {
            let age = jiff::SignedDuration::from_hours(i64::conv(commands.len() - i));
            new_history_item_at(&db, command, Some(now - age)).await.unwrap();
        }

        db
    }

    async fn db_with(commands: &[&str]) -> Sqlite {
        let db = Sqlite::in_memory(test_local_timeout()).await.unwrap();

        for command in commands {
            new_history_item(&db, command).await.unwrap();
        }

        db
    }

    #[fixture]
    async fn exit_db() -> Sqlite {
        let db = empty_db().await;
        for exit in [-1, 0, 1, 2, 130] {
            let mut entry = save_history_item(&db, &format!("cargo exit {exit}")).await;
            entry.exit = exit;
            db.update(&entry).await.unwrap();
        }
        db
    }

    #[rstest]
    #[case::default(&[], &[], false, &[-1, 0, 1, 2, 130])]
    #[case::single(&[1], &[], false, &[1])]
    #[case::single_exclusion(&[], &[0], false, &[1, 2, 130])]
    #[case::exclude_nonzero(&[], &[130], false, &[-1, 0, 1, 2])]
    #[case::include_union(&[1, 2], &[], false, &[1, 2])]
    #[case::exclude_multiple(&[], &[0, 130], false, &[1, 2])]
    #[case::overlap(&[0, 1, 2], &[0, 2], false, &[1])]
    #[case::all_excluded(&[1, 2], &[1, 2], false, &[])]
    #[case::duplicates(&[1, 1, 2], &[2, 2], false, &[1])]
    #[case::sentinel(&[-1, 0], &[], false, &[-1, 0])]
    #[case::only_failed(&[-1, 0, 1, 2], &[2], true, &[1])]
    #[case::unknown(&[999], &[], false, &[])]
    #[tokio::test]
    async fn test_search_exit_filters(
        #[future(awt)] exit_db: Sqlite,
        #[case] exit: &[i64],
        #[case] exclude_exit: &[i64],
        #[case] only_failed: bool,
        #[case] expected: &[i64],
    ) {
        let filters = OptFilters {
            exit,
            exclude_exit,
            only_failed,
            ..Default::default()
        };
        let results = exit_db
            .search(
                DbSearchMode::FullText,
                FilterMode::Global,
                &new_context(),
                "cargo",
                filters.clone(),
            )
            .await
            .unwrap();
        let mut actual: Vec<_> = results.iter().map(|h| h.exit).collect();
        actual.sort_unstable();
        assert_eq!(actual, expected);

        let results = exit_db
            .search(
                DbSearchMode::FullText,
                FilterMode::Global,
                &new_context(),
                "unmatched",
                filters.clone(),
            )
            .await
            .unwrap();
        assert!(results.is_empty());
        let results = exit_db
            .search(DbSearchMode::FullText, FilterMode::Global, &new_context(), "", OptFilters {
                cwd: Some("/other"),
                ..filters
            })
            .await
            .unwrap();
        assert!(results.is_empty());
    }

    #[rstest]
    #[tokio::test]
    async fn test_search_exit_filters_before_deduplication(
        #[future(awt)] empty_db: Sqlite,
        #[values(false, true)] include_duplicates: bool,
    ) {
        let mut matching_ids = Vec::new();
        for (timestamp, exit) in [(1, 1), (2, 2), (3, 0)] {
            let mut entry = save_history_item(&empty_db, "cargo test").await;
            entry.timestamp = Timestamp::from_second(timestamp).unwrap();
            entry.exit = exit;
            empty_db.update(&entry).await.unwrap();
            if exit != 0 {
                matching_ids.push(entry.id);
            }
        }
        matching_ids.reverse();
        if !include_duplicates {
            matching_ids.truncate(1);
        }
        let results = empty_db
            .search(DbSearchMode::FullText, FilterMode::Global, &new_context(), "", OptFilters {
                exit: &[0, 1, 2],
                exclude_exit: &[0, 130],
                include_duplicates,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(results.iter().map(|h| h.id).collect::<Vec<_>>(), matching_ids);
    }

    /// `limit` and `offset` count only the entries that `exclude_id` leaves. History holds `cargo`
    /// three times, and entry 2 is the newest. For example, leaving out entry 2 with a limit of 1
    /// gives entry 1 and not an empty window.
    #[rstest]
    #[case::newest_with_limit(2, Some(1), None, &[1])]
    #[case::newest_with_offset(2, None, Some(1), &[0])]
    #[case::middle_with_limit(1, Some(2), None, &[2, 0])]
    #[case::oldest_without_window(0, None, None, &[2, 1])]
    #[tokio::test]
    async fn search_exclude_id_is_left_out_before_the_window(
        #[future(awt)] empty_db: Sqlite,
        #[case] excluded: usize,
        #[case] limit: Option<i64>,
        #[case] offset: Option<i64>,
        #[case] expected: &[usize],
    ) {
        let mut ids = Vec::new();
        for timestamp in 1..=3 {
            let mut entry = save_history_item(&empty_db, "cargo").await;
            entry.timestamp = Timestamp::from_second(timestamp).unwrap();
            empty_db.update(&entry).await.unwrap();
            ids.push(entry.id);
        }
        let results = empty_db
            .search(DbSearchMode::FullText, FilterMode::Global, &new_context(), "", OptFilters {
                limit,
                offset,
                include_duplicates: true,
                exclude_id: Some(ids[excluded]),
                ..Default::default()
            })
            .await
            .unwrap();
        let expected: Vec<_> = expected.iter().map(|&i| ids[i]).collect();
        assert_eq!(results.iter().map(|h| h.id).collect::<Vec<_>>(), expected);
    }

    #[rstest]
    #[tokio::test]
    async fn test_search_exit_filters_deletion_selection(#[future(awt)] exit_db: Sqlite) {
        let filters = OptFilters {
            exit: &[0, 1, 2],
            exclude_exit: &[0, 130],
            limit: Some(1),
            ..Default::default()
        };
        let mut deleted = Vec::new();
        for _ in 0..3 {
            let results = exit_db
                .search(
                    DbSearchMode::FullText,
                    FilterMode::Global,
                    &new_context(),
                    "",
                    filters.clone(),
                )
                .await
                .unwrap();
            if results.is_empty() {
                break;
            }
            for entry in results {
                deleted.push(entry.exit);
                exit_db.delete(entry).await.unwrap();
            }
        }
        deleted.sort_unstable();
        assert_eq!(deleted, [1, 2]);
        let remaining = exit_db
            .search(
                DbSearchMode::FullText,
                FilterMode::Global,
                &new_context(),
                "",
                OptFilters::default(),
            )
            .await
            .unwrap();
        let mut exits: Vec<_> = remaining.iter().map(|h| h.exit).collect();
        exits.sort_unstable();
        assert_eq!(exits, [-1, 0, 130]);
    }

    #[rstest]
    #[case::window_spans_the_item(Some((-1, 1)), 1, true)]
    #[case::after_bound_is_exclusive(Some((0, 1)), 0, false)]
    #[case::before_bound_is_exclusive(Some((-1, 0)), 0, false)]
    #[case::no_date_filter(None, 2, false)]
    #[tokio::test(flavor = "multi_thread")]
    async fn test_search_before_after(
        #[case] offsets: Option<(i64, i64)>,
        #[case] expected: usize,
        #[case] expect_ellie_match: bool,
    ) {
        let t = Timestamp::from_second(1_708_330_400).unwrap();

        let db = Sqlite::in_memory(test_local_timeout()).await.unwrap();
        new_history_item_at(&db, "ls /home/ellie", Some(t)).await.unwrap();
        new_history_item_at(&db, "ls /home/frank", None).await.unwrap();

        let context = new_context();

        let stamp = |seconds: i64| (t + jiff::SignedDuration::from_secs(seconds)).to_string();
        let (after, before) = match offsets {
            Some((after, before)) => (Some(stamp(after)), Some(stamp(before))),
            None => (None, None),
        };

        let results = db
            .search(DbSearchMode::FullText, FilterMode::Global, &context, "", OptFilters {
                after: after.as_deref(),
                before: before.as_deref(),
                include_duplicates: true,
                ..Default::default()
            })
            .await
            .unwrap();

        assert_eq!(results.len(), expected);
        if expect_ellie_match {
            assert_eq!(results[0].command, "ls /home/ellie");
        }
    }
    // The item sits at 15:30:05Z. An explicit offset in the filter must win over the configured
    // one (+01:00 window = 15:00-16:00Z; misapplying -04:00 would give 20:00-21:00Z), and a bare
    // string must adopt the configured -04:00 (11:00-12:00 -04:00 = 15:00-16:00Z; UTC would miss).
    #[rstest]
    #[case::explicit_offset_wins("2026-01-12T16:00:00+01:00", "2026-01-12T17:00:00+01:00")]
    #[case::bare_string_uses_configured_offset("2026-01-12T11:00:00", "2026-01-12T12:00:00")]
    #[tokio::test(flavor = "multi_thread")]
    async fn test_search_timezone_before_after(#[case] after: &str, #[case] before: &str) {
        let item_time = "2026-01-12T11:30:05-04:00".parse::<Timestamp>().unwrap();

        let db = Sqlite::in_memory(test_local_timeout()).await.unwrap();
        new_history_item_at(&db, "ls /home/ellie", Some(item_time)).await.unwrap();

        let context = new_context();

        let results = db
            .search(DbSearchMode::FullText, FilterMode::Global, &context, "", OptFilters {
                after: Some(after),
                before: Some(before),
                timezone: "-04:00".parse().unwrap(),
                include_duplicates: true,
                ..Default::default()
            })
            .await
            .unwrap();

        assert_eq!(results.len(), 1);
    }

    #[rstest]
    #[case::before("before")]
    #[case::after("after")]
    #[tokio::test(flavor = "multi_thread")]
    async fn test_search_rejects_unparsable_date_filter(#[case] which: &str) {
        let db = db_with(&["ls"]).await;
        let context = new_context();

        let mut filters = OptFilters::default();
        match which {
            "before" => filters.before = Some("not a date"),
            "after" => filters.after = Some("not a date"),
            _ => unreachable!(),
        }

        let result =
            db.search(DbSearchMode::FullText, FilterMode::Global, &context, "", filters).await;

        assert!(result.is_err(), "unparsable `{which}` filter must error");
    }

    #[rstest]
    #[case::matches_prefix("ls", 1)]
    #[case::not_a_prefix("/home", 0)]
    #[case::trailing_whitespace("ls  ", 0)]
    #[tokio::test(flavor = "multi_thread")]
    async fn test_search_prefix(#[case] query: &str, #[case] expected: usize) {
        let db = db_with(&["ls /home/ellie"]).await;

        assert_search_eq(&db, DbSearchMode::Prefix, FilterMode::Global, query, expected)
            .await
            .unwrap();
    }

    #[rstest]
    #[case::matches_arg("/home", 1)]
    #[case::matches_multiple_words("ls ho", 1)]
    #[case::no_match("hm", 0)]
    // regex
    #[case::regex_anchored_start("r/^ls ", 1)]
    #[case::regex_anchored_end("r/ls / ie$", 1)]
    #[case::regex_negated_no_match("r/ls / !ie", 0)]
    #[case::regex_mixed_with_plain_term("meow r/ls/", 0)]
    #[case::regex_single_slash("r//hom/", 1)]
    #[case::regex_double_slash("r//home//", 1)]
    #[case::regex_triple_slash("r//home///", 0)]
    #[case::plain_query_looks_like_regex("/home.*e", 0)]
    #[case::regex_wildcard("r/home.*e", 1)]
    #[tokio::test(flavor = "multi_thread")]
    async fn test_search_fulltext(#[case] query: &str, #[case] expected: usize) {
        let db = db_with(&["ls /home/ellie"]).await;

        assert_search_eq(&db, DbSearchMode::FullText, FilterMode::Global, query, expected)
            .await
            .unwrap();
    }

    #[rstest]
    #[case::term_with_trailing_slash("ls /", 3)]
    #[case::adjacent_terms_no_space("ls/", 2)]
    #[case::partial_match("/h/e", 3)]
    #[case::wrong_order_no_match("ellie/home", 0)]
    #[case::bare_space_matches_all(" ", 4)]
    #[case::starts_with("^ls", 2)]
    #[case::exact_word("'ls", 2)]
    #[case::ends_with("ellie$", 2)]
    #[case::negated_starts_with("!^ls", 2)]
    #[case::negated_term("!ellie", 1)]
    #[case::negated_ends_with("!ellie$", 2)]
    #[case::term_and_negated_term("ls !ellie", 1)]
    #[case::or_exact_terms("'frank | 'rustup", 2)]
    #[case::or_with_and_term("'frank | 'rustup 'ls", 1)]
    #[case::case_insensitive_match("Ellie", 1)]
    #[case::regex_anchored_start("r/^ls ", 2)]
    #[case::regex_character_class("r/[Ee]llie", 3)]
    #[case::regex_combined_with_fuzzy_term("/h/e r/^ls ", 1)]
    #[tokio::test(flavor = "multi_thread")]
    async fn test_search_fuzzy(#[case] query: &str, #[case] expected: usize) {
        let db = db_with(&[
            "ls /home/ellie",
            "ls /home/frank",
            "cd /home/Ellie",
            "/home/ellie/.bin/rustup",
        ])
        .await;

        assert_search_eq(&db, DbSearchMode::Fuzzy, FilterMode::Global, query, expected)
            .await
            .unwrap();
    }

    // A term with an uppercase letter is matched with `GLOB`, where `[`, `*` and `?` are special.
    // Other terms are matched with `LIKE`, where `%` and `_` are special. All of these characters
    // must match literally in both kinds of term.
    #[rstest]
    #[case::fulltext_brackets(DbSearchMode::FullText, "ARR[0]", vec!["echo ${ARR[0]}"])]
    #[case::fulltext_brackets_lowercase(DbSearchMode::FullText, "arr[0]", vec!["echo ${ARR[0]}"])]
    #[case::fulltext_star(DbSearchMode::FullText, "*.TXT", vec!["ls *.TXT"])]
    #[case::fulltext_star_lowercase(DbSearchMode::FullText, "*.txt", vec!["ls *.TXT"])]
    #[case::fulltext_question_mark(DbSearchMode::FullText, "WHY?", vec!["echo WHY?"])]
    #[case::fulltext_exact_brackets(DbSearchMode::FullText, "'ARR[0]", vec!["echo ${ARR[0]}"])]
    #[case::fuzzy_brackets(DbSearchMode::Fuzzy, "ARR[0]", vec!["echo ${ARR[0]}"])]
    #[case::fuzzy_brackets_lowercase(DbSearchMode::Fuzzy, "arr[0]", vec!["echo ${ARR[0]}"])]
    #[case::fulltext_negated_brackets(
        DbSearchMode::FullText,
        "echo !ARR[0]",
        vec!["echo WHYS", "echo WHY?", "echo ARR0"],
    )]
    #[case::fuzzy_negated_brackets(
        DbSearchMode::Fuzzy,
        "echo !ARR[0]",
        vec!["echo WHYS", "echo WHY?", "echo ARR0"],
    )]
    #[case::fulltext_underscore(DbSearchMode::FullText, "foo_bar", vec!["cat foo_bar"])]
    #[case::fulltext_negated_underscore(DbSearchMode::FullText, "cat !foo_bar", vec!["cat fooXbar"])]
    #[case::fulltext_suffix_underscore(DbSearchMode::FullText, "foo_bar$", vec!["cat foo_bar"])]
    #[case::fuzzy_underscore(DbSearchMode::Fuzzy, "foo_bar", vec!["cat foo_bar"])]
    #[case::fulltext_percent(DbSearchMode::FullText, "a%20b", vec!["curl a%20b"])]
    #[case::fuzzy_percent(DbSearchMode::Fuzzy, "a%20b", vec!["curl a%20b"])]
    #[case::fulltext_backslash(DbSearchMode::FullText, r"c\d", vec![r"dir c\d"])]
    #[case::fuzzy_backslash(DbSearchMode::Fuzzy, r"c\d", vec![r"dir c\d"])]
    #[tokio::test(flavor = "multi_thread")]
    async fn test_search_matches_wildcards_literally(
        #[case] mode: DbSearchMode,
        #[case] query: &str,
        #[case] expected: Vec<&str>,
    ) {
        let db = db_with(&[
            "echo ${ARR[0]}",
            "echo ARR0",
            "ls *.TXT",
            "ls a.TXT",
            "echo WHY?",
            "echo WHYS",
            "cat foo_bar",
            "cat fooXbar",
            "curl a%20b",
            "curl a1120b",
            r"dir c\d",
            "dir cd",
        ])
        .await;

        assert_search_commands(&db, mode, FilterMode::Global, query, expected).await;
    }

    #[rstest]
    #[case::prefix(DbSearchMode::Prefix)]
    #[case::full_text(DbSearchMode::FullText)]
    #[case::fuzzy(DbSearchMode::Fuzzy)]
    fn db_search_mode_round_trips_through_search_mode(#[case] mode: DbSearchMode) {
        assert_eq!(SearchMode::from(mode).closest_db_mode(), mode);
    }

    /// Issue #3670: `atuin search --search-mode daemon-fuzzy` reached the database as an
    /// unrecognised mode. It took the fuzzy SQL path but skipped the fuzzy relevance reordering, so
    /// results came back in raw timestamp order while plain `--search-mode fuzzy` ranked them by
    /// minimum matching span. `daemon-fuzzy` must behave exactly like `fuzzy` once it reaches the
    /// database.
    #[rstest]
    #[case::daemon_fuzzy(SearchMode::DaemonFuzzy)]
    #[tokio::test(flavor = "multi_thread")]
    async fn test_search_interactive_only_modes_rank_like_fuzzy(#[case] mode: SearchMode) {
        let db = Sqlite::in_memory(test_local_timeout()).await.unwrap();

        // "corburl" is strictly newer, so an unranked query would return it first and the assertion
        // below would fail.
        let now = Timestamp::now();
        new_history_item_at(&db, "curl", Some(now - jiff::SignedDuration::from_secs(10)))
            .await
            .unwrap();
        new_history_item_at(&db, "corburl", Some(now)).await.unwrap();

        assert_search_commands(&db, mode.closest_db_mode(), FilterMode::Global, "curl", vec![
            "curl", "corburl",
        ])
        .await;
    }

    // Reproduces the trailing-space ranking bug (atuinsh/atuin#3603): "screen" ranked the results
    // containing `screen` first, but "screen " prioritized an unrelated `ls` command.
    #[rstest]
    #[case::no_trailing_space("screen")]
    #[case::trailing_space("screen ")]
    #[tokio::test(flavor = "multi_thread")]
    async fn test_search_fuzzy_trailing_space(#[case] query: &str) {
        let db = Sqlite::in_memory(test_local_timeout()).await.unwrap();

        let now = Timestamp::now();
        let irssi = "screen irssi";
        let ls_l = "ls -l secrets/rendered";
        let ls_ld = "ls -ld secrets/rendered";
        let screen_r = "screen -r";

        new_history_item_at(&db, irssi, Some(now - jiff::SignedDuration::from_hours(24 * 5)))
            .await
            .unwrap();
        new_history_item_at(&db, ls_l, Some(now - jiff::SignedDuration::from_hours(24 * 4)))
            .await
            .unwrap();
        new_history_item_at(
            &db,
            ls_ld,
            Some(
                now - jiff::SignedDuration::from_hours(24 * 4) + jiff::SignedDuration::from_secs(1),
            ),
        )
        .await
        .unwrap();
        new_history_item_at(&db, screen_r, Some(now - jiff::SignedDuration::from_hours(1)))
            .await
            .unwrap();

        let results =
            assert_search_eq(&db, DbSearchMode::Fuzzy, FilterMode::Global, query, 4).await.unwrap();
        assert_eq!(
            results[0].command,
            screen_r,
            "\"{query}\" should rank the screen command first, got: {:?}",
            results.iter().map(|h| &h.command).collect::<Vec<_>>()
        );
    }

    // Which signal decides the order of two matched rows, given the tighter match is always the
    // older of the two.
    #[derive(Debug, Clone, Copy)]
    enum RankedBy {
        // The tighter match wins despite being older.
        Span,
        // Both rows score alike, so recency correctly breaks the tie.
        TiedSpan,
    }

    // Every query shape the tokenizer can produce, and how it ranks. Each term is scored on its own
    // against the command, mirroring the one condition per term SQL emits, so a shape ranks
    // whenever any term discriminates between the rows and ties only when none does.
    #[rstest]
    // A lone term, and terms in the order they appear in the command, rank correctly.
    #[case::plain_term("screen", &["screen"], ("screen", "search green"), RankedBy::Span)]
    #[case::terms_in_command_order("foo bar", &["foo", "bar"], ("foo bar", "foo qux bar"), RankedBy::Span)]
    #[case::exact_word_terms("'foo 'bar", &["foo", "bar"], ("foo bar", "foo qux bar"), RankedBy::Span)]
    // Extra whitespace around or between terms doesn't stop the terms from ranking.
    #[case::trailing_space("screen ", &["screen"], ("screen", "search green"), RankedBy::Span)]
    #[case::extra_middle_space("foo   bar", &["foo", "", "", "bar"], ("foo bar", "foo qux bar"), RankedBy::Span)]
    // Terms SQL matches independently rank independently, in whichever order the command has them.
    #[case::terms_out_of_command_order("bar foo", &["bar", "foo"], ("foo bar", "foo qux bar"), RankedBy::Span)]
    // Anchors rank from either side: a term is no longer required to follow the anchored one.
    #[case::start_anchor_then_term("^foo bar", &["foo", "bar"], ("foo bar", "foo qux bar"), RankedBy::Span)]
    #[case::term_before_start_anchor("bar ^foo", &["bar", "foo"], ("foo bar", "foo qux bar"), RankedBy::Span)]
    #[case::term_then_end_anchor("foo screen$", &["foo", "screen"], ("foo screen", "foo x screen"), RankedBy::Span)]
    #[case::term_after_end_anchor("screen$ foo", &["screen", "foo"], ("foo screen", "foo x screen"), RankedBy::Span)]
    // A negated term is a filter, not a ranking signal, so it drops out and the rest still ranks.
    #[case::negated_term("foo screen !zzz", &["foo", "screen"], ("foo screen", "foo x screen"), RankedBy::Span)]
    #[case::negated_start_anchor("bar !^foo", &["bar"], ("bar", "b a r"), RankedBy::Span)]
    // An uppercase term switches SQL to case-sensitive GLOB, which agrees with the span scorer.
    #[case::uppercase_term("LS", &["LS"], ("LS", "L x S"), RankedBy::Span)]
    #[case::mixed_case_uppercase_term("LS foo", &["LS", "foo"], ("LS foo", "LS x foo"), RankedBy::Span)]
    // A regex is a filter too; the plain term alongside it still ranks.
    #[case::regex_with_term("r/screen/ foo", &["foo"], ("foo screen", "f o o screen"), RankedBy::Span)]
    // Only one alternation branch is present per row, so ranking runs on the branch that matched.
    #[case::alternation_ranks_matched_branch("foo | bar", &["foo", "bar"], ("foo", "f o o"), RankedBy::Span)]
    // Matching more of the query outranks matching less of it, however tight the lesser match is.
    #[case::alternation_prefers_matching_both("foo | bar", &["foo", "bar"], ("foo bar", "foo"), RankedBy::Span)]
    // Nothing left to rank on, or nothing to tell the rows apart. Recency is the right answer.
    #[case::regex_only("r/screen/", &[], ("foo screen", "foo x screen"), RankedBy::TiedSpan)]
    #[case::negated_term_only("!zzz", &[], ("foo screen", "foo x screen"), RankedBy::TiedSpan)]
    #[case::start_anchor_only("^foo", &["foo"], ("foo bar", "foo qux bar"), RankedBy::TiedSpan)]
    #[case::end_anchor_only("screen$", &["screen"], ("foo screen", "foo x screen"), RankedBy::TiedSpan)]
    // Each row matches one branch equally tightly, so there is nothing to choose between them.
    #[case::alternation("foo | bar", &["foo", "bar"], ("foo", "bar"), RankedBy::TiedSpan)]
    #[case::alternation_three_way("foo | bar | qux", &["foo", "bar", "qux"], ("foo", "bar"), RankedBy::TiedSpan)]
    // A lowercase term folds case for ranking exactly as LIKE did for matching. Each term decides
    // that on its own, so an uppercase term elsewhere in the query does not disturb it.
    #[case::lowercase_term_matching_uppercase("ls", &["ls"], ("LS", "L x S"), RankedBy::Span)]
    #[case::mixed_case_lowercase_term("ls FOO", &["ls", "FOO"], ("LS FOO", "LS x FOO"), RankedBy::Span)]
    #[tokio::test(flavor = "multi_thread")]
    async fn test_search_fuzzy_operator_ranking(
        #[case] query: &str,
        #[case] expected_terms: &[&str],
        #[case] rows: (&str, &str),
        #[case] ranked_by: RankedBy,
    ) {
        let (tighter, looser) = rows;
        let db = db_with_ages(&[tighter, looser]).await;

        assert_eq!(ranking_terms(query), expected_terms, "ranking terms for {query:?}");

        let results =
            assert_search_eq(&db, DbSearchMode::Fuzzy, FilterMode::Global, query, 2).await.unwrap();

        // Recency puts `looser` first, so only span scoring can surface `tighter`.
        let expected_first = match ranked_by {
            RankedBy::Span => tighter,
            RankedBy::TiedSpan => looser,
        };
        assert_eq!(
            results[0].command,
            expected_first,
            "{query:?} should rank by {ranked_by:?}, got: {:?}",
            results.iter().map(|h| &h.command).collect::<Vec<_>>()
        );
    }

    #[rstest]
    #[tokio::test(flavor = "multi_thread")]
    async fn test_paged_basic(
        #[future(awt)]
        #[from(empty_db)]
        db: Sqlite,
    ) {
        // Add 5 history items
        for i in 0..5 {
            new_history_item(&db, &format!("command{i}")).await.unwrap();
        }

        // Create a paged iterator with page_size of 2
        let mut paged = db.all_paged(2, false);

        // First page should have 2 items
        let page1 = paged.next().await.unwrap();
        assert!(page1.is_some());
        assert_eq!(page1.unwrap().len(), 2);

        // Second page should have 2 items
        let page2 = paged.next().await.unwrap();
        assert!(page2.is_some());
        assert_eq!(page2.unwrap().len(), 2);

        // Third page should have 1 item
        let page3 = paged.next().await.unwrap();
        assert!(page3.is_some());
        assert_eq!(page3.unwrap().len(), 1);

        // Fourth page should be None (exhausted)
        let page4 = paged.next().await.unwrap();
        assert!(page4.is_none());
    }

    #[rstest]
    #[tokio::test(flavor = "multi_thread")]
    async fn test_history_of_command(
        #[future(awt)]
        #[from(empty_db)]
        db: Sqlite,
    ) {
        for cmd in ["cargo build", "cargo test", "cargo build", "cargo build"] {
            new_history_item(&db, cmd).await.unwrap();
        }

        let runs: Vec<_> = db.history_of_command("cargo build").try_collect().await.unwrap();
        assert_eq!(runs.len(), 3);
        assert!(runs.iter().all(|h| h.command == "cargo build"));

        let prefix: Vec<_> = db.history_of_command("cargo").try_collect().await.unwrap();
        assert!(prefix.is_empty(), "exact match only");

        // Tombstones that older versions wrote aren't runs.
        let mut legacy = runs[0].clone();
        legacy.deleted_at = Some(Timestamp::now());
        db.update(&legacy).await.unwrap();
        let runs: Vec<_> = db.history_of_command("cargo build").try_collect().await.unwrap();
        assert_eq!(runs.len(), 2);
    }

    #[rstest]
    #[tokio::test(flavor = "multi_thread")]
    async fn test_paged_include_deleted(
        #[future(awt)]
        #[from(empty_db)]
        db: Sqlite,
    ) {
        // Add items
        new_history_item(&db, "keep1").await.unwrap();
        new_history_item(&db, "keep2").await.unwrap();
        new_history_item(&db, "delete_me").await.unwrap();

        // Delete one item
        let all = db
            .list(
                [],
                &Context {
                    #[allow(deprecated)]
                    cmd_origin: CmdOrigin::parse_lenient(""),
                    session: "".to_string(),
                    cwd: "".to_string(),
                    host_id: "".to_string(),
                    vcs_root: None,
                    workspace: None,
                },
                None,
                false,
                false,
                None,
            )
            .await
            .unwrap();

        let to_delete = all.iter().find(|h| h.command == "delete_me").unwrap().clone();
        db.delete(to_delete).await.unwrap();

        // Deletes remove the row outright, so both views should get 2
        let mut paged = db.all_paged(10, false);
        let page = paged.next().await.unwrap().unwrap();
        assert_eq!(page.len(), 2);

        let mut paged_deleted = db.all_paged(10, true);
        let page_deleted = paged_deleted.next().await.unwrap().unwrap();
        assert_eq!(page_deleted.len(), 2);

        // Tombstones written by older versions are still filtered by include_deleted
        let mut legacy = all.iter().find(|h| h.command == "keep1").unwrap().clone();
        legacy.deleted_at = Some(Timestamp::now());
        db.update(&legacy).await.unwrap();

        let mut paged = db.all_paged(10, false);
        let page = paged.next().await.unwrap().unwrap();
        assert_eq!(page.len(), 1);

        let mut paged_deleted = db.all_paged(10, true);
        let page_deleted = paged_deleted.next().await.unwrap().unwrap();
        assert_eq!(page_deleted.len(), 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[rstest]
    #[case::all([], 7)]
    #[case::bash(["bash"], 1)]
    #[case::bash_unknown(["bash", ""], 5)]
    #[case::bash_zsh(["bash", "zsh"], 3)]
    #[case::unknown([""], 4)]
    #[case::fish(["fish"], 0)]
    #[case::fish_unknown(["fish", ""], 4)]
    async fn test_search_shells<const N: usize>(
        #[case] shells: [&str; N],
        #[case] expected_count: usize,
    ) {
        let db = Sqlite::in_memory(test_local_timeout()).await.unwrap();

        for (command, shell) in [
            ("echo unknown1", None),
            ("echo zsh1", Some("zsh")),
            ("echo unknown2", None),
            ("echo bash", Some("bash")),
            ("echo unknown3", None),
            ("echo unknown4", None),
            ("echo zsh2", Some("zsh")),
        ] {
            let history = History::capture()
                .timestamp(Timestamp::now())
                .command(command)
                .cwd("/tmp")
                .shell_opt(shell.map(str::to_owned))
                .build()
                .into();
            db.save(&history).await.unwrap();
        }

        let context = Context {
            #[allow(deprecated)]
            cmd_origin: CmdOrigin::parse_lenient("hostname"),
            session: "session".into(),
            cwd: "/tmp".into(),
            host_id: "host".into(),
            vcs_root: None,
            workspace: None,
        };

        let shells = OrFilter::from_list(shells.map(str::to_owned).to_vec()).unwrap_or_default();
        let filters = OptFilters {
            shells: shells.as_slice_filter(),
            ..Default::default()
        };

        let results = db
            .search(DbSearchMode::FullText, FilterMode::Global, &context, "echo", filters)
            .await
            .unwrap();

        assert_eq!(results.len(), expected_count, "{results:?}");
    }

    #[cfg(windows)]
    const DRIVE: &str = "C:";
    #[cfg(not(windows))]
    const DRIVE: &str = "";

    /// An absolute path, matching the `cwd` as recorded by the shell hooks.
    fn abs(parts: &[&str]) -> String {
        let mut out = String::from(DRIVE);

        for part in parts {
            out.push(MAIN_SEPARATOR);
            out.push_str(part);
        }

        out
    }

    /// Filesystem roots must retain their separator in the exact match.
    #[rstest]
    #[case::separator(MAIN_SEPARATOR_STR.to_owned())]
    #[case::absolute(abs(&[""]))]
    #[tokio::test]
    async fn workspace_filter_keeps_a_filesystem_root(#[case] root: String) {
        let db = Sqlite::new("sqlite::memory:", test_local_timeout()).await.unwrap();
        let (filter, [exact, prefix]) = workspace_sql_filter(&root);
        let sql = format!("SELECT {filter} FROM (SELECT ?3 AS cwd)");
        let found: bool = db::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(exact)
            .bind(prefix)
            .bind(&root)
            .fetch_one(db.sqlite.pool())
            .await
            .unwrap();
        assert!(found, "root: {root:?}");
    }

    /// A name prefix or an unescaped `LIKE` wildcard can leak a sibling into the filter.
    #[rstest]
    #[case::name_prefix(&["src", "atuin"], &["src", "atuin-server"], false, false)]
    #[case::underscore_wildcard(&["src", "my_project"], &["src", "myXproject", "sub"], true, true)]
    #[case::percent_wildcard(&["src", "100%"], &["src", "100pct", "sub"], false, true)]
    #[case::apostrophe(&["src", "O'Brien"], &["src", "OBrien"], true, false)]
    #[case::star_token(&["src", "\t*\t"], &["src", "outside"], false, false)]
    #[case::alter_token(&["src", " ALTER "], &["src", "outside"], true, true)]
    #[case::predicate_injection(&["src", "x') OR 1=1 --"], &["src", "outside"], false, true)]
    #[case::statement_injection(&["src", "x'); DROP TABLE history; --"], &["src", "outside"], true, false)]
    #[case::backslash(&["src", r"back\slash%_"], &["src", "backslashXY"], false, false)]
    #[case::unicode(&["src", "café 日本語"], &["src", "cafe\u{301} 日本語"], true, true)]
    #[case::whitespace(&["src", "line\n tab\t trailing "], &["src", "line tab trailing"], false, true)]
    #[tokio::test(flavor = "multi_thread")]
    async fn workspace_filter_excludes_sibling_directories(
        #[case] root_parts: &[&str],
        #[case] sibling_parts: &[&str],
        #[case] has_vcs_root: bool,
        #[case] include_duplicates: bool,
    ) {
        let db = Sqlite::new("sqlite::memory:", test_local_timeout()).await.unwrap();

        let root = abs(root_parts);
        let nested = format!("{root}{MAIN_SEPARATOR}crates");
        let sibling = abs(sibling_parts);

        for cwd in [&root, &nested, &sibling] {
            let history: History = History::import()
                .timestamp(Timestamp::now())
                .command(format!("echo {cwd}"))
                .cwd(cwd)
                .cmd_origin(CmdOrigin::try_from("mac:ellie".to_owned()).unwrap())
                .build()
                .into();
            db.save(&history).await.unwrap();
        }

        let context = Context {
            cmd_origin: CmdOrigin::try_from("mac:ellie".to_owned()).unwrap(),
            session: "session".to_string(),
            cwd: root.clone(),
            host_id: "test-host".to_string(),
            vcs_root: has_vcs_root.then(|| PathBuf::from(&root)),
            workspace: None,
        };

        let sorted_cwds = |found: Vec<History>| {
            let mut cwds: Vec<String> = found.into_iter().map(|h| h.cwd).collect();
            cwds.sort();
            cwds
        };

        let expected = [root.clone(), nested.clone()];

        let searched = db
            .search(DbSearchMode::FullText, FilterMode::Workspace, &context, "echo", OptFilters {
                include_duplicates,
                ..OptFilters::default()
            })
            .await
            .unwrap();
        assert_eq!(sorted_cwds(searched), expected);

        let listed =
            db.list([FilterMode::Workspace; 2], &context, None, false, false, None).await.unwrap();
        assert_eq!(sorted_cwds(listed), expected);

        let all = db.list([FilterMode::Global], &context, None, false, false, None).await.unwrap();
        let mut original = vec![root, nested, sibling];
        original.sort();
        assert_eq!(sorted_cwds(all), original);
    }

    #[rstest]
    fn workspace_filter_treats_generated_paths_as_data() {
        use proptest::prelude::*;

        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let db = runtime.block_on(Sqlite::new("sqlite::memory:", test_local_timeout())).unwrap();
        let component = prop::collection::vec(
            any::<char>().prop_filter("exclude NUL and separators", |c| {
                *c != '\0' && *c != '/' && *c != '\\'
            }),
            1..40,
        );

        proptest!(|(chars in component)| {
            let name: String = chars.into_iter().collect();
            let root = abs(&["src", &name]);
            let (filter, [exact, prefix]) = workspace_sql_filter(&root);
            let sql = format!("SELECT {filter} FROM (SELECT ?3 AS cwd)");
            for (cwd, expected) in [
                (root.clone(), true),
                (format!("{root}{MAIN_SEPARATOR}child"), true),
                (format!("{root}-sibling{MAIN_SEPARATOR}child"), false),
                (abs(&["outside"]), false),
            ] {
                let found: bool = runtime.block_on(
                    db::query_scalar(sqlx::AssertSqlSafe(sql.as_str()))
                        .bind(&exact)
                        .bind(&prefix)
                        .bind(&cwd)
                        .fetch_one(db.sqlite.pool()),
                ).unwrap();
                prop_assert_eq!(found, expected, "root: {:?}, cwd: {:?}", root, cwd);
            }
        });
    }

    /// A secondary jj workspace searches its own tree for the commands that were recorded without
    /// a workspace, so the main workspace's commands stay out. A git worktree still shares the
    /// main repo's scope, see `atuin_common::utils::in_vcs_repo`.
    #[cfg(not(windows))]
    #[rstest]
    #[tokio::test(flavor = "multi_thread")]
    async fn workspace_filter_uses_the_active_jj_workspace(#[values(false, true)] colocated: bool) {
        let tmp = tempfile::tempdir().unwrap();
        let main = tmp.path().join("main");
        std::fs::create_dir_all(main.join(".jj").joined("repo")).unwrap();

        let workspace = tmp.path().join("workspace");
        let workspace_cwd = workspace.join("src");
        std::fs::create_dir_all(&workspace_cwd).unwrap();
        std::fs::create_dir_all(workspace.join(".jj")).unwrap();
        std::fs::write(workspace.join(".jj").joined("repo"), "../../main/.jj/repo").unwrap();
        if colocated {
            let git_dir = main.join(".git").joined("worktrees").joined("workspace");
            std::fs::create_dir_all(&git_dir).unwrap();
            std::fs::write(workspace.join(".git"), format!("gitdir: {}", git_dir.display()))
                .unwrap();
        }

        let main_cwd = main.join("src");
        std::fs::create_dir_all(&main_cwd).unwrap();

        let db = Sqlite::new("sqlite::memory:", test_local_timeout()).await.unwrap();
        let history = |cwd: &Path| -> History {
            History::import()
                .timestamp(Timestamp::now())
                .command(format!("echo {}", cwd.display()))
                .cwd(cwd.to_string_lossy().into_owned())
                .cmd_origin(CmdOrigin::try_from("mac:ellie".to_owned()).unwrap())
                .build()
                .into()
        };
        let workspace_history = history(&workspace_cwd);
        db.save(&workspace_history).await.unwrap();
        db.save(&history(&main_cwd)).await.unwrap();

        let context = Context::from_history(&workspace_history);
        assert_eq!(context.vcs_root, Some(workspace));

        let found =
            db.list([FilterMode::Workspace], &context, None, false, false, None).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].cwd, workspace_cwd.to_string_lossy().into_owned());

        let found = db
            .search(
                DbSearchMode::FullText,
                FilterMode::Workspace,
                &context,
                "echo",
                OptFilters::default(),
            )
            .await
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].cwd, workspace_cwd.to_string_lossy().into_owned());
    }

    /// The workspace filter finds the commands that were recorded in the same repository from any
    /// of its checkouts, including a worktree that has since been deleted. Commands recorded
    /// without a workspace match when they ran under the repository root. A command that recorded
    /// another workspace stays out, even when it ran under the root. For example, a submodule is a
    /// repository of its own. A repository that is colocated with jj shares one workspace between
    /// its jj checkout and its git worktrees.
    #[cfg(not(windows))]
    #[rstest]
    #[tokio::test(flavor = "multi_thread")]
    async fn workspace_filter_matches_the_recorded_workspace(
        #[values("main", "feat", "gone")] searched_from: &str,
        #[values(false, true)] colocated_jj: bool,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let root =
            atuin_common::path::AbsPathBuf::canonicalize(tmp.path()).unwrap().into_path_buf();
        let main = root.join("main");
        let git_dir = main.join(".git");
        for worktree in ["feat", "other", "gone"] {
            let worktree_git_dir = git_dir.join("worktrees").joined(worktree);
            std::fs::create_dir_all(&worktree_git_dir).unwrap();
            std::fs::write(worktree_git_dir.join("commondir"), "../..").unwrap();
            std::fs::create_dir_all(root.join(worktree).joined("src")).unwrap();
            std::fs::write(
                root.join(worktree).joined(".git"),
                format!("gitdir: {}", worktree_git_dir.display()),
            )
            .unwrap();
        }
        if colocated_jj {
            let store = main.join(".jj").joined("repo").joined("store");
            std::fs::create_dir_all(&store).unwrap();
            std::fs::write(store.join("git_target"), "../../../.git").unwrap();
        }
        std::fs::create_dir_all(git_dir.join("modules").joined("sub")).unwrap();
        std::fs::create_dir_all(main.join("sub").joined("src")).unwrap();
        std::fs::write(main.join("sub").joined(".git"), "gitdir: ../.git/modules/sub").unwrap();
        std::fs::create_dir_all(main.join("src")).unwrap();
        std::fs::create_dir_all(root.join("elsewhere").joined("src")).unwrap();

        let cwd = |dir: &str| root.join(dir).joined("src").to_string_lossy().into_owned();
        let captured = |name: &str, cwd: String| -> History {
            History::capture()
                .timestamp(Timestamp::now())
                .command(format!("echo {name}"))
                .cwd(cwd)
                .build()
                .into()
        };
        let imported = |name: &str, cwd: String| -> History {
            History::import()
                .timestamp(Timestamp::now())
                .command(format!("echo {name}"))
                .cwd(cwd)
                .cmd_origin(CmdOrigin::try_from("mac:ellie".to_owned()).unwrap())
                .build()
                .into()
        };
        let main_history = captured("main", cwd("main"));
        let feat_history = captured("feat", cwd("feat"));
        let gone_history = captured("gone", cwd("gone"));
        let submodule_history = captured("submodule", cwd("main/sub"));
        let elsewhere_history = captured("elsewhere", cwd("elsewhere"));
        let legacy_main_history = imported("legacy-main", cwd("main"));
        std::fs::remove_dir_all(root.join("gone")).unwrap();

        let main_workspace = Some(git_dir.to_string_lossy().into_owned());
        assert_eq!(main_history.workspace, main_workspace);
        assert_eq!(feat_history.workspace, main_workspace);
        assert_eq!(gone_history.workspace, main_workspace);
        assert_eq!(
            submodule_history.workspace,
            Some(git_dir.join("modules").joined("sub").to_string_lossy().into_owned())
        );
        assert_eq!(elsewhere_history.workspace, None);
        assert_eq!(legacy_main_history.workspace, None);

        let rows = [
            main_history.clone(),
            feat_history.clone(),
            captured("other", cwd("other")),
            gone_history.clone(),
            submodule_history,
            elsewhere_history.clone(),
            legacy_main_history,
            imported("legacy-feat", cwd("feat")),
        ];
        let db = Sqlite::new("sqlite::memory:", test_local_timeout()).await.unwrap();
        for row in &rows {
            db.save(row).await.unwrap();
        }

        let found_by = async |context: &Context| -> [Vec<String>; 2] {
            let names = |found: Vec<History>| -> Vec<String> {
                let mut names: Vec<String> = found
                    .into_iter()
                    .map(|h| h.command.trim_start_matches("echo ").to_owned())
                    .collect();
                names.sort();
                names
            };
            let listed =
                db.list([FilterMode::Workspace], context, None, false, false, None).await.unwrap();
            let searched = db
                .search(
                    DbSearchMode::FullText,
                    FilterMode::Workspace,
                    context,
                    "echo",
                    OptFilters::default(),
                )
                .await
                .unwrap();
            [names(listed), names(searched)]
        };

        let mut expected =
            ["feat", "gone", "legacy-main", "main", "other"].map(str::to_owned).to_vec();
        let searched_from = match searched_from {
            "main" => &main_history,
            "feat" => &feat_history,
            _ => {
                // The removed worktree has no repository root any more, so the commands that were
                // recorded without a workspace only match under its own cwd.
                expected.retain(|name| name != "legacy-main");
                &gone_history
            }
        };
        let context = Context::from_history(searched_from);
        assert_eq!(context.workspace, main_workspace);
        assert!(context.has_workspace());
        assert_eq!(found_by(&context).await, [expected.clone(), expected]);

        let context = Context::from_history(&elsewhere_history);
        assert_eq!(context.workspace, None);
        let expected = vec!["elsewhere".to_owned()];
        assert_eq!(found_by(&context).await, [expected.clone(), expected]);
    }

    /// A context from a command takes the workspace that the command recorded, and only resolves
    /// the workspace of the command's `cwd` when the command recorded none.
    #[rstest]
    #[case::recorded(Some("/elsewhere/.git"))]
    #[case::not_recorded(None)]
    fn a_context_from_history_prefers_the_recorded_workspace(#[case] recorded: Option<&str>) {
        let tmp = tempfile::tempdir().unwrap();
        let root =
            atuin_common::path::AbsPathBuf::canonicalize(tmp.path()).unwrap().into_path_buf();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let mut history: History = History::import()
            .timestamp(Timestamp::now())
            .command("echo")
            .cwd(root.join("src").to_string_lossy().into_owned())
            .cmd_origin(CmdOrigin::try_from("mac:ellie".to_owned()).unwrap())
            .build()
            .into();
        history.workspace = recorded.map(str::to_owned);

        let context = Context::from_history(&history);

        let expected = recorded
            .map_or_else(|| root.join(".git").to_string_lossy().into_owned(), str::to_owned);
        assert_eq!(context.workspace, Some(expected));
        assert_eq!(context.vcs_root, Some(root));
    }

    /// A context has a workspace when it has a repository root or a recorded workspace.
    #[rstest]
    #[case::root_and_workspace(Some("/work/repo"), Some("/work/repo/.git"), true)]
    #[case::root_only(Some("/work/repo"), None, true)]
    #[case::workspace_only(None, Some("/work/repo/.git"), true)]
    #[case::neither(None, None, false)]
    fn a_context_has_a_workspace_with_a_root_or_a_workspace(
        #[case] vcs_root: Option<&str>,
        #[case] workspace: Option<&str>,
        #[case] expected: bool,
    ) {
        let context = Context {
            vcs_root: vcs_root.map(PathBuf::from),
            workspace: workspace.map(str::to_owned),
            ..new_context()
        };

        assert_eq!(context.has_workspace(), expected);
    }

    /// An author_kind value this version doesn't recognise (written by a newer one) must fall
    /// through to the name heuristic in SQL, exactly like [`AuthorKind::from_repr`] returning `None`
    /// does in [`History::is_agent`] — otherwise the two classifiers disagree on the same row.
    #[tokio::test(flavor = "multi_thread")]
    #[rstest]
    async fn author_filter_treats_an_unknown_kind_as_unstated() {
        let db = Sqlite::in_memory(test_local_timeout()).await.unwrap();

        let history: History = History::import()
            .timestamp(Timestamp::now())
            .command("echo hello")
            .cwd("/tmp")
            .cmd_origin(CmdOrigin::try_from("mac:ellie".to_owned()).unwrap())
            .author("claude-code")
            .build()
            .into();
        db.save(&history).await.unwrap();

        // A kind from the future: one past the largest value any AuthorKind variant maps to, so
        // it stays unknown even if more variants are added.
        let unknown = AuthorKind::VARIANTS.iter().map(|kind| kind.as_u8()).max().unwrap() + 1;
        db::query("update history set author_kind = ?1")
            .bind(i64::from(unknown))
            .execute(db.sqlite.pool())
            .await
            .unwrap();

        let context = Context {
            cmd_origin: CmdOrigin::try_from("mac:ellie".to_owned()).unwrap(),
            session: "session".into(),
            cwd: "/tmp".into(),
            host_id: "host".into(),
            vcs_root: None,
            workspace: None,
        };

        for (pattern, expected) in [(AuthorPattern::AllAgent, 1), (AuthorPattern::AllUser, 0)] {
            let authors = OrFilter::from_list(vec![pattern]).unwrap();
            let filters = OptFilters {
                authors: authors.as_slice_filter(),
                ..Default::default()
            };
            let results = db
                .search(DbSearchMode::FullText, FilterMode::Global, &context, "echo", filters)
                .await
                .unwrap();
            assert_eq!(results.len(), expected, "{authors:?}");
        }
    }

    /// A legacy row whose colonless hostname IS a known agent name (e.g. a machine hostnamed
    /// `pi`, imported before hostnames were `host:user`): the author defaulted to the whole
    /// hostname, so it tells us nothing — human on both the SQL and [`History::is_agent`] sides.
    #[tokio::test(flavor = "multi_thread")]
    #[rstest]
    async fn author_filter_treats_a_colonless_agent_hostname_as_human() {
        let db = Sqlite::in_memory(test_local_timeout()).await.unwrap();

        let history: History = History::import()
            .timestamp(Timestamp::now())
            .command("echo hello")
            .cwd("/tmp")
            .author("pi")
            .build()
            .into();
        db.save(&history).await.unwrap();
        // `CmdOrigin` cannot represent a colonless hostname (parse_lenient rewrites it), so plant
        // the legacy shape directly.
        db::query("update history set hostname = 'pi'").execute(db.sqlite.pool()).await.unwrap();

        let loaded = db.load(history.id).await.unwrap().unwrap();
        assert!(!loaded.is_agent());

        let context = Context {
            cmd_origin: CmdOrigin::try_from("pi:unknown-user".to_owned()).unwrap(),
            session: "session".into(),
            cwd: "/tmp".into(),
            host_id: "host".into(),
            vcs_root: None,
            workspace: None,
        };
        for (pattern, expected) in [(AuthorPattern::AllUser, 1), (AuthorPattern::AllAgent, 0)] {
            let authors = OrFilter::from_list(vec![pattern]).unwrap();
            let filters = OptFilters {
                authors: authors.as_slice_filter(),
                ..Default::default()
            };
            let results = db
                .search(DbSearchMode::FullText, FilterMode::Global, &context, "echo", filters)
                .await
                .unwrap();
            assert_eq!(results.len(), expected, "{authors:?}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[rstest]
    async fn author_filter_treats_a_placeholder_user_agent_hostname_as_human() {
        let db = Sqlite::in_memory(test_local_timeout()).await.unwrap();

        let history: History = History::import()
            .timestamp(Timestamp::now())
            .command("echo hello")
            .cwd("/tmp")
            .cmd_origin(CmdOrigin::try_from("pi:unknown-user".to_owned()).unwrap())
            .author("pi")
            .build()
            .into();
        db.save(&history).await.unwrap();

        let loaded = db.load(history.id).await.unwrap().unwrap();
        assert!(!loaded.is_agent());

        let context = Context {
            cmd_origin: CmdOrigin::try_from("pi:unknown-user".to_owned()).unwrap(),
            session: "session".into(),
            cwd: "/tmp".into(),
            host_id: "host".into(),
            vcs_root: None,
            workspace: None,
        };
        for (pattern, expected) in [(AuthorPattern::AllUser, 1), (AuthorPattern::AllAgent, 0)] {
            let authors = OrFilter::from_list(vec![pattern]).unwrap();
            let filters = OptFilters {
                authors: authors.as_slice_filter(),
                ..Default::default()
            };
            let results = db
                .search(DbSearchMode::FullText, FilterMode::Global, &context, "echo", filters)
                .await
                .unwrap();
            assert_eq!(results.len(), expected, "{authors:?}");
        }
    }

    /// A user called `pi` shares a name with the `pi` agent, so on their machine the author name
    /// alone cannot say who ran a command: only an entry that states its kind is an agent's.
    #[tokio::test(flavor = "multi_thread")]
    #[rstest]
    #[case::all_user(["$all-user"], &["echo pi-human"])]
    #[case::all_agent(["$all-agent"], &["echo pi-agent", "echo claude"])]
    #[case::by_name(["pi"], &["echo pi-agent", "echo pi-human"])]
    async fn test_search_authors_when_the_user_is_named_after_an_agent<const N: usize>(
        #[case] authors: [&str; N],
        #[case] expected: &[&str],
    ) {
        let db = Sqlite::in_memory(test_local_timeout()).await.unwrap();

        for (command, author, author_kind) in [
            ("echo pi-agent", "pi", Some(AuthorKind::Agent)),
            ("echo pi-human", "pi", None),
            ("echo claude", "claude-code", None),
        ] {
            let history = History::import()
                .timestamp(Timestamp::now())
                .command(command)
                .cwd("/tmp")
                .cmd_origin(CmdOrigin::try_from("raspberry:pi".to_owned()).unwrap())
                .author(author)
                .author_kind(author_kind)
                .build()
                .into();
            db.save(&history).await.unwrap();
        }

        let context = Context {
            cmd_origin: CmdOrigin::try_from("raspberry:pi".to_owned()).unwrap(),
            session: "session".into(),
            cwd: "/tmp".into(),
            host_id: "host".into(),
            vcs_root: None,
            workspace: None,
        };

        let authors =
            OrFilter::from_list(authors.map(AuthorPattern::from).to_vec()).unwrap_or_default();
        let filters = OptFilters {
            authors: authors.as_slice_filter(),
            ..Default::default()
        };

        let results = db
            .search(DbSearchMode::FullText, FilterMode::Global, &context, "echo", filters)
            .await
            .unwrap();

        let mut commands: Vec<&str> = results.iter().map(|h| h.command.as_str()).collect();
        commands.sort_unstable();
        let mut expected = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(commands, expected);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[rstest]
    #[case::all([], 4)]
    #[case::all_user(["$all-user"], 2)]
    #[case::all_agent(["$all-agent"], 2)]
    #[case::claude_code(["claude-code"], 1)]
    #[case::claude_code_or_codex(["claude-code", "codex"], 2)]
    #[case::unknown_author(["nobody"], 0)]
    async fn test_search_authors<const N: usize>(
        #[case] authors: [&str; N],
        #[case] expected_count: usize,
    ) {
        let db = Sqlite::in_memory(test_local_timeout()).await.unwrap();

        for (command, author) in [
            ("echo alice1", "alice"),
            ("echo claude1", "claude-code"),
            ("echo codex1", "codex"),
            ("echo bob1", "bob"),
        ] {
            let history = History::capture()
                .timestamp(Timestamp::now())
                .command(command)
                .cwd("/tmp")
                .author(author)
                .build()
                .into();
            db.save(&history).await.unwrap();
        }

        let context = Context {
            #[allow(deprecated)]
            cmd_origin: CmdOrigin::parse_lenient("hostname"),
            session: "session".into(),
            cwd: "/tmp".into(),
            host_id: "host".into(),
            vcs_root: None,
            workspace: None,
        };

        let authors =
            OrFilter::from_list(authors.map(AuthorPattern::from).to_vec()).unwrap_or_default();
        let filters = OptFilters {
            authors: authors.as_slice_filter(),
            ..Default::default()
        };

        let results = db
            .search(DbSearchMode::FullText, FilterMode::Global, &context, "echo", filters)
            .await
            .unwrap();

        assert_eq!(results.len(), expected_count, "{results:?}");
    }

    #[rstest]
    fn missing_migration_becomes_incompatible_version_guidance() {
        use std::error::Error;

        let original = sqlx::migrate::MigrateError::VersionMissing(20_260_224_000_100);
        let raw = original.to_string();
        let error = DbSetupError::from(original);

        assert!(matches!(error, DbSetupError::IncompatibleVersion { .. }));
        // Users get recovery guidance, not sqlx's terse "migration not found",
        assert!(error.to_string().contains("multiple versions of Atuin"));
        // while the original error stays reachable as the source.
        assert_eq!(error.source().unwrap().to_string(), raw);
    }

    #[rstest]
    fn other_migration_errors_pass_through_unchanged() {
        let original = sqlx::migrate::MigrateError::VersionMismatch(123);
        let raw = original.to_string();
        let error = DbSetupError::from(original);

        assert!(matches!(error, DbSetupError::Migrate(_)));
        assert_eq!(error.to_string(), raw);
    }

    /// History on storage that refuses writes, as a read-only filesystem does, opens and lists.
    /// Only a write fails. Regression for #2999.
    #[cfg(unix)]
    #[rstest]
    #[tokio::test]
    async fn history_on_read_only_storage_opens_for_reading() {
        const SQLITE_READONLY: u32 = 8;

        let dir = tempfile::tempdir().unwrap();
        let written = dir.path().join("written.db");
        let data = dir.path().join("data");
        std::fs::create_dir(&data).unwrap();
        let path = data.join("history.db");

        let writer = Sqlite::new(&written, test_local_timeout()).await.unwrap();
        new_history_item(&writer, "ls").await.unwrap();
        // A clean shutdown leaves the main file alone, with no WAL beside it to read through.
        db::query("PRAGMA wal_checkpoint(TRUNCATE)").execute(writer.sqlite.pool()).await.unwrap();
        std::fs::copy(&written, &path).unwrap();

        let Some(_locked) = atuin_common::test_utils::ReadOnlyTree::lock(&data) else {
            return;
        };

        let db = Sqlite::new(&path, test_local_timeout()).await.unwrap();
        let listed =
            db.list([FilterMode::Global], &new_context(), None, false, false, None).await.unwrap();
        assert_eq!(listed.iter().map(|h| h.command.as_str()).collect::<Vec<_>>(), ["ls"]);

        let err = new_history_item(&db, "pwd").await.expect_err("read-only history took a write");
        let code = err.as_database_error().and_then(|e| e.code()).expect("a database error");
        assert_eq!(code.parse::<u32>().unwrap() & 0xff, SQLITE_READONLY, "{err}");
    }

    /// The start of the range in [`rows_without_import_defaults_count_in_the_range`], which ends
    /// 100 seconds later.
    fn range_start() -> Timestamp {
        "2026-01-01T00:00:00Z".parse().unwrap()
    }

    /// A row `secs` seconds after [`range_start`] with the given exit code, duration and directory.
    fn row_at(secs: i64, exit: i64, duration: i64, cwd: &str) -> History {
        History::import()
            .timestamp(range_start() + jiff::SignedDuration::from_secs(secs))
            .command("ls")
            .cwd(cwd)
            .exit(exit)
            .duration(duration)
            .build()
            .into()
    }

    fn imported_at(secs: i64) -> History {
        row_at(secs, -1, -1, "unknown")
    }

    fn captured_at(secs: i64) -> History {
        row_at(secs, 0, 1_000, "/home/ellie")
    }

    fn deleted(mut row: History) -> History {
        row.deleted_at = Some(range_start());
        row
    }

    /// Only a live row in the range, inclusive, that lacks an import default counts.
    #[rstest]
    #[case::no_rows(vec![], false)]
    #[case::imported_rows(vec![imported_at(10), imported_at(20)], false)]
    #[case::a_captured_row(vec![imported_at(10), captured_at(20)], true)]
    #[case::a_recorded_duration(vec![row_at(10, -1, 5_000_000_000, "unknown")], true)]
    #[case::a_deleted_row(vec![deleted(captured_at(10))], false)]
    #[case::at_the_start(vec![captured_at(0)], true)]
    #[case::at_the_end(vec![captured_at(100)], true)]
    #[case::before_the_range(vec![captured_at(-1)], false)]
    #[case::after_the_range(vec![captured_at(101)], false)]
    #[tokio::test]
    async fn rows_without_import_defaults_count_in_the_range(
        #[case] rows: Vec<History>,
        #[case] expected: bool,
        #[future(awt)]
        #[from(empty_db)]
        db: Sqlite,
    ) {
        db.save_bulk(&rows).await.unwrap();

        let end = range_start() + jiff::SignedDuration::from_secs(100);
        let found = db.has_row_without_import_defaults(range_start(), end).await.unwrap();
        assert_eq!(found, expected);
    }

    /// The first command of each agent is found over all of history, and the commands of the
    /// user and deleted rows are left out.
    #[rstest]
    #[tokio::test]
    async fn the_first_agent_commands_cover_all_history() {
        let db = Sqlite::in_memory(test_local_timeout()).await.unwrap();
        let at = |seconds: i64| Timestamp::from_second(1_700_000_000 + seconds).unwrap();
        let mut deleted: History = History::import()
            .timestamp(at(0))
            .command("deleted")
            .author("codex")
            .author_kind(Some(AuthorKind::Agent))
            .build()
            .into();
        deleted.deleted_at = Some(at(50));
        let rows = [
            ("a", "claude-code", Some(AuthorKind::Agent), 20),
            ("b", "claude-code", Some(AuthorKind::Agent), 10),
            ("c", "codex", Some(AuthorKind::Agent), 30),
            ("d", "ellie", Some(AuthorKind::User), 5),
        ]
        .map(|(command, author, kind, seconds)| {
            History::import()
                .timestamp(at(seconds))
                .command(command)
                .author(author)
                .author_kind(kind)
                .build()
                .into()
        });
        db.save_bulk(&rows).await.unwrap();
        db.save(&deleted).await.unwrap();

        let mut found = db.first_agent_commands().await.unwrap();
        found.sort_by(|a, b| a.author.cmp(&b.author));

        let first = |author: &str, seconds| FirstAgentCommand {
            author: author.to_owned(),
            at: at(seconds),
        };
        assert_eq!(found, [first("claude-code", 10), first("codex", 30)]);
    }

    async fn explain_query_plan(db: &Sqlite, sql: &str, binds: Option<Vec<String>>) -> Vec<String> {
        let explain = format!("EXPLAIN QUERY PLAN {sql}");
        let mut q = db::query_as::<_, (i64, i64, i64, String)>(sqlx::AssertSqlSafe(explain));
        for value in binds.into_iter().flatten() {
            q = q.bind(value);
        }
        q.fetch_all(db.sqlite.pool())
            .await
            .unwrap()
            .into_iter()
            .map(|(_, _, _, detail)| detail)
            .collect()
    }

    #[rstest]
    #[tokio::test]
    async fn history_count_uses_active_partial_index(
        #[future(awt)]
        #[from(empty_db)]
        db: Sqlite,
    ) {
        let at = |secs: i64| Timestamp::from_second(1_700_000_000 + secs).unwrap();
        let mut rows: Vec<History> = (0..100_i64)
            .map(|i| History::import().timestamp(at(i)).command(format!("echo {i}")).build().into())
            .collect();
        let mut deleted_row: History =
            History::import().timestamp(at(100)).command("echo deleted").build().into();
        deleted_row.deleted_at = Some(at(101));
        rows.push(deleted_row);
        db.save_bulk(&rows).await.unwrap();
        db.analyze_history().await;

        assert_eq!(db.history_count(false).await.unwrap(), 100);
        assert_eq!(db.history_count(true).await.unwrap(), 101);

        let plan = explain_query_plan(&db, Sqlite::history_count_sql(false), None).await;
        assert!(
            plan.iter().any(|step| step.contains("idx_history_active_timestamp")),
            "expected live count to scan idx_history_active_timestamp, got {plan:?}",
        );
    }

    #[rstest]
    #[case::global(FilterMode::Global, "idx_history_user_active_timestamp")]
    #[case::directory(FilterMode::Directory, "idx_history_cwd_timestamp")]
    #[case::session(FilterMode::Session, "idx_history_session_timestamp")]
    #[tokio::test]
    async fn empty_user_search_uses_expected_index(
        #[case] filter_mode: FilterMode,
        #[case] expected_index: &str,
        #[future(awt)]
        #[from(empty_db)]
        db: Sqlite,
    ) {
        let at = |secs: i64| Timestamp::from_second(1_700_000_000 + secs).unwrap();
        let mut rows = Vec::with_capacity(200);
        for i in 0..200_i64 {
            let is_agent = i % 10 != 0;
            let row: History = History::import()
                .timestamp(at(i))
                .command(format!("cmd-{i}"))
                .cwd(format!("/dir-{}", i % 20))
                .session(format!("sess-{}", i % 10))
                .author(if is_agent {
                    "claude-code"
                } else {
                    "alice"
                })
                .author_kind(if is_agent {
                    Some(AuthorKind::Agent)
                } else {
                    None
                })
                .build()
                .into();
            rows.push(row);
        }
        db.save_bulk(&rows).await.unwrap();
        db.analyze_history().await;

        let context = Context::from_history(&rows[0]);
        let opts = OptFilters {
            limit: Some(200),
            authors: all_user_author_filter(),
            ..Default::default()
        };
        let (sql, binds) =
            Sqlite::build_search_sql(DbSearchMode::FullText, filter_mode, &context, "", &opts)
                .unwrap();
        let plan = explain_query_plan(&db, &sql, binds).await;
        assert!(
            plan.first().is_some_and(|step| step.contains(expected_index)),
            "expected outer scan to use {expected_index}, got {plan:?}",
        );
    }

    #[rstest]
    #[tokio::test]
    async fn user_search_preserves_mixed_or_and_legacy_agent_semantics(
        #[future(awt)]
        #[from(empty_db)]
        db: Sqlite,
    ) {
        let at = |secs: i64| Timestamp::from_second(1_700_000_000 + secs).unwrap();
        let rows = [
            History::import()
                .timestamp(at(1))
                .command("user-null-kind")
                .author("alice")
                .author_kind(None)
                .build()
                .into(),
            History::import()
                .timestamp(at(2))
                .command("user-explicit-kind")
                .author("alice")
                .author_kind(Some(AuthorKind::User))
                .build()
                .into(),
            History::import()
                .timestamp(at(3))
                .command("agent-explicit-kind")
                .author("claude-code")
                .author_kind(Some(AuthorKind::Agent))
                .build()
                .into(),
            History::import()
                .timestamp(at(4))
                .command("agent-legacy-null-kind")
                .author("claude-code")
                .author_kind(None)
                .build()
                .into(),
        ];
        db.save_bulk(&rows).await.unwrap();

        let context = Context::from_history(&rows[0]);

        // Pure AllUser must include both human rows and exclude both explicit and legacy agent rows.
        let user_only = db
            .search(DbSearchMode::FullText, FilterMode::Global, &context, "", OptFilters {
                authors: all_user_author_filter(),
                ..Default::default()
            })
            .await
            .unwrap();
        let user_cmds: Vec<&str> = user_only.iter().map(|h| h.command.as_str()).collect();
        assert_eq!(user_cmds, ["user-explicit-kind", "user-null-kind"]);

        // A mixed OR filter must keep explicitly requested agents in the results.
        let mixed_patterns = OrFilter::from_list(vec![
            AuthorPattern::AllUser,
            AuthorPattern::Name("claude-code".to_owned()),
        ])
        .unwrap();
        let mixed = db
            .search(DbSearchMode::FullText, FilterMode::Global, &context, "", OptFilters {
                authors: mixed_patterns.as_slice_filter(),
                ..Default::default()
            })
            .await
            .unwrap();
        let mixed_cmds: Vec<&str> = mixed.iter().map(|h| h.command.as_str()).collect();
        assert_eq!(mixed_cmds, [
            "agent-legacy-null-kind",
            "agent-explicit-kind",
            "user-explicit-kind",
            "user-null-kind",
        ]);
    }
}
