use std::sync::Arc;

use atuin_client::database::{DbSearchMode, OptFilters, Sqlite};
use atuin_client::history::{History, HistoryId, all_user_author_filter};
use atuin_client::settings::Settings;
use atuin_common::string::StrExt as _;
use atuin_daemon::client::{FromSettingsError, SearchClient, SearchParams};
use atuin_daemon::search::{
    FrecencyMultipliers, IndexFilterMode, RESULTS_LIMIT, SearchIndex, SearchIndexSettings,
    truncate_query,
};
use easy_cast::Conv;
use eyre::Result;
use tracing::{Level, debug, instrument, span};

use super::{SearchEngine, SearchState};
use crate::command::client::daemon;

/// A lazily-initialized [`SearchClient`].
#[derive(Default)]
struct LazyClient(Option<SearchClient>);

impl LazyClient {
    /// Get the [`SearchClient`].
    #[instrument(skip_all, level = Level::TRACE, name = "get_daemon_client")]
    pub async fn get(&mut self, settings: &Settings) -> Result<&mut SearchClient> {
        // TODO: Ideally we would write this as follows, to avoid an `unwrap`:
        //
        //     Ok(match self.0.as_mut() {
        //         Some(client) => client,
        //         None => self.0.insert(self.connect(settings).await?),
        //     })
        //
        // However, Rust's borrow checker incorrectly rejects this code. This will be fixed by
        // Polonius; see https://rust-lang.github.io/rust-project-goals/2026/polonius.html.

        if self.0.is_none() {
            return Ok(self.0.insert(self.connect(settings).await?));
        }
        Ok(self.0.as_mut().unwrap())
    }

    async fn connect(&self, settings: &Settings) -> Result<SearchClient, FromSettingsError> {
        SearchClient::from_settings(settings).await
    }

    /// Call a method on [`SearchClient`], autostarting the daemon and retrying if necessary.
    ///
    /// `f` should call the appropriate method on the provided [`SearchClient`].
    async fn try_with_autostart<F, R>(&mut self, settings: &Settings, mut f: F) -> Result<R>
    where
        F: AsyncFnMut(&mut SearchClient) -> Result<R>,
    {
        let err = match self.get(settings).await {
            Ok(client) => match f(client).await {
                Ok(result) => return Ok(result),
                Err(err) => err,
            },
            Err(err) => err,
        };

        if !(settings.daemon.autostart && daemon::should_retry_after_error(&err)) {
            return Err(err);
        }

        debug!("daemon not available, attempting auto-start");
        self.0 = None;
        if let Err(start_error) = atuin_daemon::service::ActiveService::ready(settings).await {
            return Err(err.wrap_err(format!("failed to auto-start daemon: {start_error:#}")));
        }
        let client = self.get(settings).await?;
        f(client).await
    }
}

/// A search index in this process, loaded the first time that it is needed.
///
/// The daemon's index leaves out commands that agents ran. A search for other authors uses this one,
/// so that it matches and ranks the way the daemon does.
#[derive(Default)]
struct LocalIndex(Option<SearchIndex>);

impl LocalIndex {
    /// Get an index with `settings`, loading it from `db` unless the current one has them already.
    #[instrument(skip_all, level = Level::TRACE, name = "get_local_index", err)]
    async fn get(&mut self, settings: SearchIndexSettings, db: &Sqlite) -> Result<&SearchIndex> {
        let index = match self.0.take() {
            Some(index) if *index.settings() == settings => index,
            _ => SearchIndex::from_db(settings, db).await?,
        };
        Ok(self.0.insert(index))
    }

    /// Load the index again the next time that it is needed.
    fn invalidate(&mut self) {
        self.0 = None;
    }
}

pub struct Search {
    client: LazyClient,
    local_index: LocalIndex,
    settings: Arc<Settings>,
    query_id: u64,
}

impl Search {
    pub fn new(settings: Arc<Settings>) -> Self {
        Search {
            client: LazyClient::default(),
            local_index: LocalIndex::default(),
            settings,
            query_id: 0,
        }
    }

    #[must_use]
    fn next_query_id(&mut self) -> u64 {
        self.query_id += 1;
        self.query_id
    }

    /// Check if query contains regex pattern (r/.../)
    /// Nucleo doesn't support regex, so we fall back to database search
    fn contains_regex_pattern(query: &str) -> bool {
        query.starts_with("r/") || query.contains(" r/")
    }

    #[instrument(skip_all, level = Level::TRACE, name = "daemon_db_fallback")]
    async fn fallback_to_db_search(
        &self,
        state: &SearchState,
        db: &Sqlite,
    ) -> Result<Vec<History>> {
        let shells = state.shells.to_filter();
        Ok(db
            .search(
                DbSearchMode::FullText,
                state.filter_mode,
                &state.context,
                state.input.as_str(),
                OptFilters {
                    limit: Some(200),
                    authors: state.authors.as_slice_filter(),
                    shells: shells.as_filter(),
                    ..Default::default()
                },
            )
            .await?
            .into_iter()
            .collect())
    }

    /// Search the [`LocalIndex`] for the commands that `state.authors` ran.
    async fn search_local_index(
        &mut self,
        state: &SearchState,
        db: &Sqlite,
    ) -> Result<Vec<History>> {
        let ids = self.local_ids(state, db).await?;
        let results = self.hydrate_from_db(db, &ids).await?;
        if results.len() == ids.len() {
            return Ok(results);
        }

        // The index holds only the latest run of each command. When that run is deleted, an older
        // one takes its place, and only a new load can find it.
        debug!("[local-index] a result was deleted, loading the index again");
        self.local_index.invalidate();
        let ids = self.local_ids(state, db).await?;
        self.hydrate_from_db(db, &ids).await
    }

    /// The ids of the runs in the [`LocalIndex`] that match `state`, best match first.
    async fn local_ids(&mut self, state: &SearchState, db: &Sqlite) -> Result<Vec<HistoryId>> {
        let settings = SearchIndexSettings {
            frecency_multipliers: FrecencyMultipliers::from(&self.settings.search),
            authors: state.authors.clone(),
            shells: state.shells.to_filter().to_vec_filter(),
        };
        let filter =
            IndexFilterMode::new(state.filter_mode.into(), Some(&state.context.clone().into()));

        let index = self.local_index.get(settings, db).await?;
        let pending = match index.search(state.input.as_str(), &filter, RESULTS_LIMIT) {
            Ok(ids) => return Ok(ids.collect()),
            Err(pending) => pending,
        };
        let loaded = pending.load(db).await;
        Ok(index.finish_search(loaded).collect())
    }

    #[instrument(skip_all, level = Level::TRACE, name = "hydrate_from_db", fields(count = ids.len()))]
    async fn hydrate_from_db(&self, db: &Sqlite, ids: &[HistoryId]) -> Result<Vec<History>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }

        let placeholders: Vec<String> = ids.iter().map(|id| format!("'{id}'")).collect();
        let sql_query = format!(
            "SELECT {} FROM history WHERE id IN ({})",
            atuin_client::database::HISTORY_COLUMNS,
            placeholders.join(",")
        );
        let mut results = db.query_history(&sql_query).await?;

        // Reorder to match the index's relevance ranking. `swap_remove` moves each hit out rather
        // than cloning it; the scan stays O(n^2) but `ids` is capped at 200, where that beats a map.
        Ok(span!(Level::TRACE, "reorder_results").in_scope(|| {
            ids.iter()
                .filter_map(|id| {
                    let pos = results.iter().position(|h| h.id == *id)?;
                    Some(results.swap_remove(pos))
                })
                .collect()
        }))
    }

    /// Tell the daemon to build the search index.
    pub async fn prepare_index(&mut self) -> Result<()> {
        self.client
            .try_with_autostart(&self.settings, async |client| {
                let shells = self.settings.search.shells.to_filter().to_vec_filter();
                client.prepare_index(shells).await
            })
            .await
    }
}

impl SearchEngine for Search {
    #[instrument(skip_all, level = Level::TRACE, name = "daemon_search", fields(query = %state.input.as_str()))]
    async fn full_query(&mut self, state: &SearchState, db: &mut Sqlite) -> Result<Vec<History>> {
        let query = state.input.as_str().to_string();

        // Fall back to database for regex queries (Nucleo doesn't support regex)
        if Self::contains_regex_pattern(&query) {
            debug!(query = %query, "[daemon-client] regex detected, falling back to db");
            return self.fallback_to_db_search(state, db).await;
        }

        if state.authors != all_user_author_filter() {
            return self.search_local_index(state, db).await;
        }

        let query_id = self.next_query_id();

        let span =
            span!(Level::TRACE, "daemon_search.req_resp", query = %query, query_id = query_id);

        let mut stream = self
            .client
            .try_with_autostart(&self.settings, async |client| {
                let search_params = SearchParams {
                    query: query.clone(),
                    query_id,
                    filter_mode: state.filter_mode,
                    context: Some(state.context.clone()),
                    shells: state.shells.to_filter().to_vec_filter(),
                };
                client.search(search_params).await
            })
            .await?;

        let mut ids: Vec<HistoryId> = Vec::with_capacity(200);
        span!(Level::TRACE, "daemon_search.resp")
            .in_scope(async || -> Result<()> {
                while let Some(response) = stream.message().await? {
                    let span2 = span!(
                        Level::TRACE,
                        "daemon_search.resp.item",
                        query_id = response.query_id
                    );
                    let span2_guard = span2.enter();
                    // Only process if the query_id matches (prevents stale responses)
                    if response.query_id == query_id {
                        let uuids = response.ids.iter().map(|id| {
                            let bytes: [u8; 16] =
                                id.as_slice().try_into().expect("id should be 16 bytes");
                            HistoryId::from_bytes(bytes)
                        });
                        ids.extend(uuids);
                    }
                    drop(span2_guard);
                    drop(span2);
                }
                Ok(())
            })
            .await?;
        drop(span);

        let results = self.hydrate_from_db(db, &ids).await?;

        debug!(
            query = %query,
            results = results.len(),
            "[daemon-client]"
        );

        Ok(results)
    }

    #[instrument(skip_all, level = Level::TRACE, name = "daemon_highlight")]
    fn get_highlight_indices(&self, command: &str, search_input: &str) -> Vec<usize> {
        // Use fulltext highlighting for regex queries
        if Self::contains_regex_pattern(search_input) {
            return super::db::get_highlight_indices_fulltext(command, search_input);
        }

        // Mirror the daemon's query handling: truncate before frizbee sees
        // the query (a long enough atom panics Matcher::from_query) and
        // normalize diacritics so highlighting agrees with matching
        let search_input = truncate_query(search_input).normalize_diacritics();
        let matchable = command.normalize_diacritics();

        let config = frizbee::Config::default().casing(frizbee::CaseMatching::Smart);
        let mut matcher = frizbee::Matcher::from_query(&search_input, &config);
        let Some(result) = matcher.match_one_indices(&matchable, 0) else {
            return Vec::new();
        };

        // frizbee returns indices in reverse order, as byte offsets into
        // `matchable` (every byte of a matched multibyte char); the renderer
        // tests byte offsets into `command`, whose byte layout differs from
        // `matchable` wherever normalization shrank a char (é → e).
        // Normalization maps char to char, so hop matchable-byte → char
        // position → command-byte.
        let mut indices = result.indices;
        indices.sort_unstable();
        indices.dedup();
        if command.is_ascii() {
            indices.into_iter().map(usize::conv).collect()
        } else {
            let matchable_byte_to_char: std::collections::HashMap<usize, usize> = matchable
                .char_indices()
                .enumerate()
                .map(|(char_idx, (byte_idx, _))| (byte_idx, char_idx))
                .collect();
            let command_char_to_byte: Vec<usize> =
                command.char_indices().map(|(byte_idx, _)| byte_idx).collect();
            let mut bytes: Vec<usize> = indices
                .into_iter()
                .filter_map(|i| matchable_byte_to_char.get(&usize::conv(i)))
                .filter_map(|&char_idx| command_char_to_byte.get(char_idx).copied())
                .collect();
            bytes.dedup();
            bytes
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use atuin_client::database::Context;
    use atuin_client::history::AuthorPattern;
    use atuin_client::settings::{FilterMode, Shells};
    use atuin_common::filter::OrFilter;
    use atuin_domain::record::CmdOrigin;
    use jiff::Timestamp;
    use rstest::{fixture, rstest};

    use super::*;

    /// The session of [`codex_state`].
    const SESSION: &str = "0199b2f0aaaa7000800000000000000a";

    #[fixture]
    async fn db() -> Sqlite {
        Sqlite::in_memory(Duration::from_secs(2)).await.unwrap()
    }

    /// An engine that fails if it needs the daemon.
    #[fixture]
    fn engine() -> Search {
        let mut settings = Settings::utc();
        settings.daemon.autostart = false;
        Search::new(Arc::new(settings))
    }

    /// A search for the commands that Codex ran in Zsh.
    #[fixture]
    fn codex_state() -> SearchState {
        SearchState {
            input: String::new().into(),
            filter_mode: FilterMode::Global,
            context: Context {
                session: SESSION.into(),
                cwd: "/tmp".into(),
                cmd_origin: CmdOrigin::default(),
                host_id: "host".into(),
                vcs_root: None,
            },
            custom_context: None,
            authors: OrFilter::from_list(vec![AuthorPattern::from("codex")]).unwrap(),
            shells: Shells::Fixed(OrFilter::from_list(vec!["zsh".to_owned()]).unwrap()),
        }
    }

    /// A command that Codex ran in Zsh at `second`.
    fn codex_run(command: &str, second: i64) -> History {
        History::import()
            .timestamp(Timestamp::from_second(second).unwrap())
            .command(command)
            .cwd("/tmp")
            .author("codex")
            .shell("zsh")
            .build()
            .into()
    }

    #[rstest]
    #[case::fuzzy("gts", &["git status"])]
    #[case::regex("r/^git s/", &["git status"])]
    #[case::empty("", &["echo déjà", "echo noop", "git status"])]
    #[case::accented("deja", &["echo déjà"])]
    #[case::inverse_accented("!deja", &["echo noop", "git status"])]
    #[case::whitespace(" ", &["echo déjà", "echo noop", "git status"])]
    #[tokio::test]
    async fn author_filter_keeps_the_daemons_matching(
        #[case] query: &str,
        #[case] expected: &[&str],
        #[future(awt)] mut db: Sqlite,
        mut engine: Search,
        mut codex_state: SearchState,
    ) {
        for (command, author, shell) in [
            ("git status", "codex", "zsh"),
            ("git status bash", "codex", "bash"),
            ("git status user", "alice", "zsh"),
            ("git status claude", "claude", "zsh"),
            ("echo noop", "codex", "zsh"),
            ("echo déjà", "codex", "zsh"),
        ] {
            let mut history = codex_run(command, 0);
            history.author = author.to_owned();
            history.shell = Some(shell.to_owned());
            db.save(&history).await.unwrap();
        }

        codex_state.input = query.to_owned().into();
        let mut commands: Vec<_> = engine
            .query(&codex_state, &mut db)
            .await
            .unwrap()
            .into_iter()
            .map(|history| history.command)
            .collect();
        commands.sort();
        assert_eq!(commands, expected);
    }

    #[rstest]
    #[case::global(FilterMode::Global, &["git status here", "git status there"])]
    #[case::directory(FilterMode::Directory, &["git status here"])]
    #[case::session(FilterMode::Session, &["git status there"])]
    #[case::session_preload(FilterMode::SessionPreload, &["git status here", "git status there"])]
    #[tokio::test]
    async fn author_filter_combines_with_the_filter_mode(
        #[case] filter_mode: FilterMode,
        #[case] expected: &[&str],
        #[future(awt)] mut db: Sqlite,
        mut engine: Search,
        mut codex_state: SearchState,
    ) {
        db.save(&codex_run("git status here", 0)).await.unwrap();
        let mut there = codex_run("git status there", 0);
        there.cwd = "/there".to_owned();
        there.session = SESSION.to_owned();
        db.save(&there).await.unwrap();

        codex_state.input = "gts".to_owned().into();
        codex_state.filter_mode = filter_mode;
        let mut commands: Vec<_> = engine
            .query(&codex_state, &mut db)
            .await
            .unwrap()
            .into_iter()
            .map(|history| history.command)
            .collect();
        commands.sort();
        assert_eq!(commands, expected);
    }

    /// The limit applies after ranking. If the newest runs were taken first, `best` would be cut off:
    /// as many newer commands match the query. One case matches better than those commands, and the
    /// other was run more often.
    #[rstest]
    #[case::better_match("gts", 1)]
    #[case::frequent("git status 000", 5)]
    #[tokio::test]
    async fn author_filter_ranks_before_the_limit(
        #[case] best: &str,
        #[case] runs: usize,
        #[future(awt)] mut db: Sqlite,
        mut engine: Search,
        mut codex_state: SearchState,
    ) {
        // An older command comes first, so that the order of the rows can't put `best` on top.
        let commands = std::iter::once("git status old".to_owned())
            .chain(std::iter::repeat_n(best.to_owned(), runs))
            .chain((1..=RESULTS_LIMIT).map(|i| format!("git status {i:03}")));
        for (second, command) in (0..).zip(commands) {
            db.save(&codex_run(&command, second)).await.unwrap();
        }

        codex_state.input = "gts".to_owned().into();
        let results = engine.query(&codex_state, &mut db).await.unwrap();

        assert_eq!(results.len(), RESULTS_LIMIT);
        assert_eq!(results[0].command, best);
    }

    /// GUARD: the index is loaded once and holds only the latest run of each command. When the user
    /// deletes that run, the command must stay in the results with its older run.
    #[rstest]
    #[tokio::test]
    async fn author_filter_finds_the_older_run_of_a_deleted_command(
        #[future(awt)] mut db: Sqlite,
        mut engine: Search,
        mut codex_state: SearchState,
    ) {
        let (older, latest) = (codex_run("git status", 0), codex_run("git status", 1));
        db.save(&older).await.unwrap();
        db.save(&latest).await.unwrap();
        codex_state.input = "gts".to_owned().into();

        let before = engine.query(&codex_state, &mut db).await.unwrap();
        assert_eq!(before, std::slice::from_ref(&latest));

        db.delete(latest).await.unwrap();
        let after = engine.query(&codex_state, &mut db).await.unwrap();
        assert_eq!(after, [older]);
    }

    /// Regression test: the daemon truncates queries before frizbee sees
    /// them, but highlighting used the raw input — a pasted query with an
    /// atom past frizbee's needle limit panicked in `Matcher::from_query`.
    #[rstest]
    fn long_query_does_not_panic_highlighting() {
        let engine = Search::new(Arc::new(Settings::default()));
        let long_query = "a".repeat(5000);
        let indices = engine.get_highlight_indices("echo hello", &long_query);
        assert!(indices.is_empty());
    }

    /// Highlighting matches accent-insensitively, like the daemon's index,
    /// and returns byte offsets into the original command — the renderer
    /// tests each display char's source byte against these ("echo déjà" is
    /// e0 c1 h2 o3 ␣4 d5 é6 j8 à9; é and à are two bytes each).
    #[rstest]
    fn accented_command_highlights_unaccented_query() {
        let engine = Search::new(Arc::new(Settings::default()));
        let indices = engine.get_highlight_indices("echo déjà", "deja");
        assert_eq!(indices, vec![5, 6, 8, 9]);
    }

    /// A multibyte char before the match must not shift the highlight:
    /// frizbee's offsets are into the normalized text ("emacs test"), which
    /// is one byte shorter than the command wherever é shrank to e.
    #[rstest]
    fn multibyte_char_before_match_does_not_shift_highlight() {
        let engine = Search::new(Arc::new(Settings::default()));
        let indices = engine.get_highlight_indices("émacs test", "test");
        assert_eq!(indices, vec![7, 8, 9, 10]);
    }

    /// Non-Latin text doesn't normalize, so matchable and command share a
    /// byte layout; offsets still land on the match ("日本 git" is 日0 本3
    /// ␣6 g7 i8 t9).
    #[rstest]
    fn cjk_prefix_highlights_at_correct_bytes() {
        let engine = Search::new(Arc::new(Settings::default()));
        let indices = engine.get_highlight_indices("日本 git", "git");
        assert_eq!(indices, vec![7, 8, 9]);
    }
}
