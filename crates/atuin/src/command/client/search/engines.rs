use std::sync::Arc;

use atuin_client::database::{Context, DbSearchMode, OptFilters, Sqlite};
use atuin_client::history::{History, HistoryId, all_user_author_filter};
use atuin_client::settings::{FilterMode, SearchMode, Settings, Shells};
use enum_dispatch::enum_dispatch;
use eyre::Result;
use futures_util::{Stream, TryStreamExt as _};

use super::cursor::Cursor;

#[cfg(feature = "daemon")]
pub mod daemon;
pub mod db;

#[allow(unused)] // settings is only used if daemon feature is enabled
pub fn engine(search_mode: SearchMode, settings: &Arc<Settings>) -> AnySearchEngine {
    match search_mode {
        #[cfg(feature = "daemon")]
        SearchMode::DaemonFuzzy => Box::new(daemon::Search::new(Arc::clone(settings))).into(),
        #[cfg(not(feature = "daemon"))]
        SearchMode::DaemonFuzzy => {
            // Fall back to fuzzy mode if daemon feature is not enabled
            db::Search(DbSearchMode::Fuzzy).into()
        }
        SearchMode::Prefix => db::Search(DbSearchMode::Prefix).into(),
        SearchMode::FullText => db::Search(DbSearchMode::FullText).into(),
        SearchMode::Fuzzy => db::Search(DbSearchMode::Fuzzy).into(),
    }
}

pub(super) const RECENT_LIMIT: u16 = 200;

pub struct SearchState {
    pub input: Cursor,
    pub filter_mode: FilterMode,
    pub context: Context,
    pub custom_context: Option<HistoryId>,
    pub shells: Shells,
}

impl SearchState {
    /// An empty query shows recent commands in the order SQLite returns them.
    pub(super) fn recent<'db>(
        &self,
        db: &'db Sqlite,
    ) -> Result<impl Stream<Item = Result<History>> + use<'db>> {
        let shells = self.shells.to_filter();
        let rows = db.search_rows(
            DbSearchMode::FullText,
            self.filter_mode,
            &self.context,
            "",
            &OptFilters {
                limit: Some(i64::from(RECENT_LIMIT)),
                authors: all_user_author_filter(),
                shells: shells.as_filter(),
                ..Default::default()
            },
        )?;
        Ok(rows.map_err(Into::into))
    }

    pub(crate) fn rotate_filter_mode(&mut self, settings: &Settings, offset: isize) {
        let mut i =
            settings.search.filters.iter().position(|&m| m == self.filter_mode).unwrap_or_default();
        for _ in 0..settings.search.filters.len() {
            i = (i.wrapping_add_signed(offset)) % settings.search.filters.len();
            let mode = settings.search.filters[i];
            if self.filter_mode_available(mode, settings) {
                self.filter_mode = mode;
                break;
            }
        }
    }

    fn filter_mode_available(&self, mode: FilterMode, settings: &Settings) -> bool {
        match mode {
            FilterMode::Global | FilterMode::SessionPreload => self.custom_context.is_none(),
            FilterMode::Workspace => settings.workspaces && self.context.vcs_root.is_some(),
            _ => true,
        }
    }
}

/// Returns the byte offsets in a command that a query matches.
///
/// It reuses one matcher for every command, so create it once for all the commands of a frame.
pub type Highlighter<'q> = Box<dyn FnMut(&str) -> Vec<usize> + 'q>;

#[enum_dispatch]
pub trait SearchEngine: Send + Sync + 'static {
    async fn full_query(&mut self, state: &SearchState, db: &mut Sqlite) -> Result<Vec<History>>;

    async fn query(&mut self, state: &SearchState, db: &mut Sqlite) -> Result<Vec<History>> {
        if state.input.as_str().is_empty() {
            state.recent(db)?.try_collect().await
        } else {
            self.full_query(state, db).await
        }
    }

    fn highlighter<'q>(&self, search_input: &'q str) -> Highlighter<'q>;
}

impl<T: SearchEngine> SearchEngine for Box<T> {
    async fn full_query(&mut self, state: &SearchState, db: &mut Sqlite) -> Result<Vec<History>> {
        T::full_query(self, state, db).await
    }

    async fn query(&mut self, state: &SearchState, db: &mut Sqlite) -> Result<Vec<History>> {
        T::query(self, state, db).await
    }

    fn highlighter<'q>(&self, search_input: &'q str) -> Highlighter<'q> {
        T::highlighter(self, search_input)
    }
}

/// Static-dispatch enum over the search-engine backends.
#[enum_dispatch(SearchEngine)]
pub enum AnySearchEngine {
    Db(db::Search),
    #[cfg(feature = "daemon")]
    Daemon(Box<daemon::Search>),
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use proptest::{collection, sample};
    use rstest::rstest;

    use super::*;

    proptest! {
        /// The matcher keeps its buffers between commands, and what an earlier command left in
        /// them must not change the result of the next one.
        #[rstest]
        fn highlights_do_not_depend_on_the_commands_before(
            mode in sample::select(vec![SearchMode::Fuzzy, SearchMode::DaemonFuzzy]),
            query in "[abé日]{1,3}( [ab]{1,2})?",
            commands in collection::vec("[abcAé日 /-]{0,80}", 2..8),
        ) {
            let engine = engine(mode, &Arc::new(Settings::utc()));
            let mut highlighter = engine.highlighter(&query);
            for command in &commands {
                prop_assert_eq!(highlighter(command), engine.highlighter(&query)(command));
            }
        }
    }
}
