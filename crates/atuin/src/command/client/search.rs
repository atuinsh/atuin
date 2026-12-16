use std::fs::File;
use std::io::{IsTerminal as _, Write, stderr, stdout};
use std::num::NonZeroU32;
use std::sync::Arc;

use atuin_client::database::{OptFilters, Sqlite, current_context};
use atuin_client::history::store::HistoryStore;
use atuin_client::history::{AuthorPattern, History, HistoryId};
use atuin_client::record::sqlite_store::SqliteStore;
use atuin_client::settings::{FilterMode, KeymapMode, RequestedSearchMode, Settings};
use atuin_client::theme::Theme;
use atuin_client::tui::cursor;
use atuin_common::encryption::paseto_v4;
use atuin_common::filter::OrFilter;
use atuin_common::string::EscapeNonPrintablePosixExt as _;
use atuin_common::userio::log::Held;
use atuin_common::{userio, utils};
use clap::Parser;
use eyre::{Context as _, Result};
use tracing::instrument;

use super::history::{JsonStyle, ListMode};

mod engines;
mod history_list;
mod inspector;
mod interactive;
pub mod keybindings;
mod syntax;
mod whats_new;

use atuin_common::time::TimeZoneSpec;

use crate::i18n::fl;

#[allow(clippy::struct_excessive_bools, clippy::struct_field_names)]
#[derive(Parser, Debug)]
pub struct Cmd {
    #[arg(long, short, help = fl!("arg-search-cwd"))]
    cwd: Option<String>,

    #[arg(long, help = fl!("arg-search-exclude-cwd"))]
    exclude_cwd: Option<String>,

    #[arg(long, short, help = fl!("arg-search-exit"))]
    exit: Vec<i64>,

    #[arg(long, help = fl!("arg-search-exclude-exit"))]
    exclude_exit: Vec<i64>,

    #[arg(
        long,
        short,
        help = fl!("arg-search-before"),
        long_help = fl!("arg-search-before", "long")
    )]
    before: Option<String>,

    #[arg(long, help = fl!("arg-search-after"))]
    after: Option<String>,

    #[arg(long, help = fl!("arg-search-limit"))]
    limit: Option<NonZeroU32>,

    #[arg(long, help = fl!("arg-search-offset"))]
    offset: Option<u32>,

    #[arg(long, short, help = fl!("arg-search-interactive"))]
    interactive: bool,

    #[arg(long, help = fl!("arg-search-filter-mode"))]
    filter_mode: Option<FilterMode>,

    #[arg(
        long,
        help = fl!("arg-search-search-mode"),
        long_help = fl!("arg-search-search-mode", "long")
    )]
    search_mode: Option<RequestedSearchMode>,

    #[arg(long, hide = true, help = fl!("arg-search-shell-up-key-binding"))]
    shell_up_key_binding: bool,

    #[arg(long, default_value = "auto", help = fl!("arg-search-keymap-mode"))]
    keymap_mode: KeymapMode,

    #[arg(long, help = fl!("arg-search-human"))]
    human: bool,

    #[arg(allow_hyphen_values = true)]
    query: Vec<String>,

    #[arg(long, help = fl!("arg-cmd-only"))]
    cmd_only: bool,

    #[arg(long, help = fl!("arg-print0"))]
    print0: bool,

    #[arg(long, help = fl!("arg-search-delete"))]
    delete: bool,

    #[arg(
        long,
        conflicts_with_all = ["limit", "offset"],
        help = fl!("arg-search-delete-it-all")
    )]
    delete_it_all: bool,

    #[arg(long, short, help = fl!("arg-search-reverse"))]
    reverse: bool,

    #[arg(
        long,
        visible_alias = "tz",
        help = fl!("arg-search-timezone"),
        long_help = fl!("arg-search-timezone", "long")
    )]
    // `num_args = 0..=1` allows a user to run `atuin search --tz` with no argument to `--tz`. This
    // does the same thing as not providing the flag, but we previously allowed it (via an
    // `Option<Option<T>>` field type), so let's keep supporting it to avoid breaking existing
    // scripts.
    #[arg(allow_hyphen_values = true, num_args = 0..=1)]
    timezone: Option<TimeZoneSpec>,

    #[arg(
        long,
        short,
        help = fl!("arg-search-format"),
        long_help = fl!("arg-search-format", "long")
    )]
    format: Option<String>,

    #[arg(
        long,
        value_enum,
        conflicts_with_all = [
            "interactive", "human", "cmd_only", "format", "print0", "delete", "delete_it_all"
        ],
        help = fl!("arg-history-style"),
        long_help = fl!("arg-history-style", "long")
    )]
    style: Option<JsonStyle>,

    #[arg(long, help = fl!("arg-search-inline-height"))]
    inline_height: Option<u16>,

    #[arg(long, help = fl!("arg-search-author"), long_help = fl!("arg-search-author", "long"))]
    author: Vec<AuthorPattern>,

    #[arg(long, help = fl!("arg-search-include-duplicates"))]
    include_duplicates: bool,

    #[arg(long, hide = true, help = fl!("arg-search-result-file"))]
    result_file: Option<String>,

    #[arg(long, help = fl!("arg-search-shell"), long_help = fl!("arg-search-shell", "long"))]
    shell: Vec<String>,
}

impl Cmd {
    /// Returns true if this search command will run in interactive (TUI) mode
    pub fn is_interactive(&self) -> bool {
        self.interactive
    }

    // clippy: please write this instead
    // clippy: now it has too many lines
    // me: I'll do it later OKAY
    #[allow(clippy::too_many_lines)]
    #[instrument(level = "trace", skip_all, err(level = "debug"))]
    pub async fn run(
        mut self,
        db: Sqlite,
        mut settings: Settings,
        store: SqliteStore,
        theme: &Theme,
        held: &Held,
    ) -> Result<()> {
        let query = if self.query.is_empty() {
            atuin_common::env::var("ATUIN_QUERY").map_or_else(
                |_| vec![],
                |query| query.split(' ').map(std::string::ToString::to_string).collect(),
            )
        } else {
            std::mem::take(&mut self.query)
        };
        let action = Action::from_args(&self, &query)?;

        if let Some(search_mode) = self.search_mode {
            settings.requested_search_mode = search_mode;
        }
        if let Some(filter_mode) = self.filter_mode {
            settings.filter_mode = Some(filter_mode);
        }
        if let Some(inline_height) = self.inline_height {
            settings.inline_height = inline_height;
        }

        settings.shell_up_key_binding = self.shell_up_key_binding;

        // `keymap_mode` specified in config.toml overrides the `--keymap-mode`
        // option specified in the keybindings.
        settings.keymap_mode = match settings.keymap_mode {
            KeymapMode::Auto => self.keymap_mode,
            value => value,
        };
        settings.keymap_mode_shell = self.keymap_mode;
        let settings = Arc::new(settings);

        let encryption_key = paseto_v4::Key::try_load_or_generate(&settings.key_path)
            .context("could not load or generate encryption key")?;

        let host_id = settings.host_id().await?;
        let history_store = HistoryStore::new(store.clone(), host_id, encryption_key);

        if self.interactive {
            let item =
                interactive::history(&query, &settings, db, &history_store, theme, held).await?;

            if let Some(result_file) = self.result_file {
                let mut file = File::create(result_file)?;
                write!(file, "{item}")?;
            } else if !stdout().is_terminal() {
                // stdout is not a terminal - likely command substitution like VAR=$(atuin search -i)
                // Write to stdout so it gets captured. This requires some care on Windows, as the current
                // console code page or `[Console]::OutputEncoding` on PowerShell may be different from UTF-8.
                println!("{item}");
            } else if stderr().is_terminal() {
                eprintln!("{}", item.escape_non_printable());
            } else {
                eprintln!("{item}");
            }
        } else {
            // An empty `--author` / `--shell` list means no filtering on that field.
            let authors = OrFilter::from_list(self.author).unwrap_or_default();
            let shells = OrFilter::from_list(self.shell).unwrap_or_default();
            let tz = self.timezone.unwrap_or_else(|| settings.timezone.clone());

            let opt_filter = OptFilters {
                exit: &self.exit,
                exclude_exit: &self.exclude_exit,
                only_failed: false,
                cwd: self.cwd.as_deref(),
                exclude_cwd: self.exclude_cwd.as_deref(),
                before: self.before.as_deref(),
                after: self.after.as_deref(),
                limit: self.limit.map(|limit| i64::from(limit.get())),
                offset: self.offset.map(i64::from),
                reverse: self.reverse,
                include_duplicates: self.include_duplicates || action.deletes(),
                authors: authors.as_slice_filter(),
                shells: shells.as_slice_filter(),
                timezone: tz.clone(),
                dialect: settings.dialect,
                exclude_id: action.excluded_id(),
            };

            let entries = run_non_interactive(&settings, opt_filter, &query, &db).await?;
            let matched = !entries.is_empty();

            if action.deletes() {
                for entry in &entries {
                    userio::log::info!("history-deleting", id = entry.id.to_string());
                }

                super::history::delete_history_entries(&settings, &history_store, &db, entries)
                    .await?;
            } else {
                let format = self.format.as_deref().unwrap_or(settings.history_format.as_str());

                super::history::print_list(
                    &entries,
                    ListMode::from_flags(self.human, self.cmd_only, self.style),
                    Some(format),
                    self.print0,
                    true,
                    &tz,
                );
            }

            // Print before exiting so that `--style json` still writes `[]` when nothing matches.
            if !matched {
                std::process::exit(1)
            }
        }
        Ok(())
    }
}

/// What `atuin search` does with the entries that it finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    /// Print the entries.
    List,
    /// Delete every entry that matches, including older runs of each command.
    DeleteMatches,
    /// Delete the entries in a `--limit`/`--offset` window, counted one history entry at a time.
    ///
    /// The window was asked for with `--include-duplicates`, so the search without `--delete`
    /// lists the same entries.
    DeleteWindow,
}

/// Errors returned by [`Action::from_args`].
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
enum DeleteArgsError {
    #[error("{}", fl!("search-delete-needs-query"))]
    NoQuery,
    #[error("{}", fl!("search-delete-it-all-with-query"))]
    DeleteItAllWithQuery,
    #[error("{}", fl!("search-delete-window-needs-duplicates"))]
    WindowWithoutDuplicates,
}

impl Action {
    /// Read the action from the flags of `cmd`.
    ///
    /// `query` is the query from the arguments, or from `ATUIN_QUERY` when they hold none.
    fn from_args(cmd: &Cmd, query: &[String]) -> Result<Self, DeleteArgsError> {
        if !(cmd.delete || cmd.delete_it_all) {
            return Ok(Self::List);
        }
        // A `--limit` window bounds what `--delete` removes, so it may stand in for a query.
        if cmd.delete && query.is_empty() && cmd.limit.is_none() {
            return Err(DeleteArgsError::NoQuery);
        }
        if cmd.delete_it_all && !query.is_empty() {
            return Err(DeleteArgsError::DeleteItAllWithQuery);
        }
        if cmd.limit.is_none() && cmd.offset.is_none() {
            return Ok(Self::DeleteMatches);
        }
        if !cmd.include_duplicates {
            return Err(DeleteArgsError::WindowWithoutDuplicates);
        }
        Ok(Self::DeleteWindow)
    }

    const fn deletes(self) -> bool {
        match self {
            Self::List => false,
            Self::DeleteMatches | Self::DeleteWindow => true,
        }
    }

    /// The entry that the search leaves out, if any.
    ///
    /// The shell hook saves the running command before the search starts, and that entry would
    /// take a place in a deletion window. `ATUIN_HISTORY_ID` holds its id. Without a window,
    /// deletion removes the running command if it matches, so that a query that holds a secret
    /// leaves no trace in history.
    fn excluded_id(self) -> Option<HistoryId> {
        match self {
            Self::DeleteWindow => atuin_common::env::var("ATUIN_HISTORY_ID").ok()?.parse().ok(),
            Self::List | Self::DeleteMatches => None,
        }
    }
}

// This is supposed to more-or-less mirror the command line version, so ofc
// it is going to have a lot of args
async fn run_non_interactive(
    settings: &Settings,
    filter_options: OptFilters<'_>,
    query: &[String],
    db: &Sqlite,
) -> Result<Vec<History>> {
    let current_dir;
    let current_dir_str;

    let dir = if filter_options.cwd == Some(".") {
        current_dir = utils::get_current_dir();
        current_dir_str = current_dir.to_string_lossy();
        Some(&*current_dir_str)
    } else {
        filter_options.cwd
    };

    let context = current_context(settings).await?;

    let opt_filter = OptFilters {
        cwd: dir,
        ..filter_options
    };

    let filter_mode = settings.default_filter_mode(context.vcs_root.is_some());

    let results = db
        .search(
            settings.search_mode().closest_db_mode(),
            filter_mode,
            &context,
            query.join(" ").as_str(),
            opt_filter,
        )
        .await?;

    Ok(results)
}

#[instrument(level = "trace", skip_all, err)]
pub async fn prepare_index(settings: &Arc<Settings>) -> Result<()> {
    use engines::AnySearchEngine;
    #[cfg(feature = "daemon")]
    if let AnySearchEngine::Daemon(mut search) = engines::engine(settings.search_mode(), settings) {
        search.prepare_index().await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use rstest::rstest;

    use super::{Action, AuthorPattern, Cmd, DeleteArgsError};

    #[rstest]
    #[case::default(vec![], vec![], vec![])]
    #[case::single(vec!["--exit", "0"], vec![0], vec![])]
    #[case::single_exclusion(vec!["--exclude-exit", "0"], vec![], vec![0])]
    #[case::repeated(vec!["--exit", "1", "--exit", "2"], vec![1, 2], vec![])]
    #[case::short(vec!["-e", "1", "-e", "2"], vec![1, 2], vec![])]
    #[case::excluded(vec!["--exclude-exit", "0", "--exclude-exit", "130"], vec![], vec![0, 130])]
    #[case::combined(vec!["--exit", "1", "--exit", "2", "--exclude-exit", "2"], vec![1, 2], vec![2])]
    #[case::duplicates(vec!["--exit", "1", "--exit", "1"], vec![1, 1], vec![])]
    #[case::signed(vec!["--exit=-1", "--exclude-exit=-2"], vec![-1], vec![-2])]
    fn parses_exit_filters(
        #[case] args: Vec<&str>,
        #[case] exit: Vec<i64>,
        #[case] exclude_exit: Vec<i64>,
        #[values(None, Some("--delete"), Some("--delete-it-all"))] delete: Option<&str>,
    ) {
        let cmd = Cmd::try_parse_from(
            std::iter::once("search").chain(args).chain(delete).chain(["cargo"]),
        )
        .unwrap();
        assert_eq!(cmd.exit, exit);
        assert_eq!(cmd.exclude_exit, exclude_exit);
        assert_eq!(cmd.query, ["cargo"]);
        assert_eq!(cmd.delete, delete == Some("--delete"));
        assert_eq!(cmd.delete_it_all, delete == Some("--delete-it-all"));
    }

    #[rstest]
    fn rejects_invalid_exit_filters(
        #[values("--exit", "--exclude-exit")] flag: &str,
        #[values("invalid", "9223372036854775808")] value: &str,
    ) {
        assert!(Cmd::try_parse_from(["search", flag, value]).is_err());
    }

    /// `--delete` needs a query, or a `--limit` window, and `--delete-it-all` takes no query.
    /// `--delete` counts a window in history entries, so the window needs
    /// `--include-duplicates`. A search that only lists entries takes a window without it.
    #[rstest]
    #[case::list(&[], Ok(Action::List))]
    #[case::list_window(&["--limit", "1"], Ok(Action::List))]
    #[case::delete(&["--delete", "foo"], Ok(Action::DeleteMatches))]
    #[case::delete_it_all(&["--delete-it-all"], Ok(Action::DeleteMatches))]
    #[case::limit(&["--delete", "--limit", "1", "--include-duplicates"], Ok(Action::DeleteWindow))]
    #[case::offset(&["--delete", "--offset", "1", "--include-duplicates", "foo"], Ok(Action::DeleteWindow))]
    #[case::no_query(&["--delete"], Err(DeleteArgsError::NoQuery))]
    #[case::offset_without_a_query(&["--delete", "--offset", "1", "--include-duplicates"], Err(DeleteArgsError::NoQuery))]
    #[case::delete_it_all_with_a_query(&["--delete-it-all", "foo"], Err(DeleteArgsError::DeleteItAllWithQuery))]
    #[case::limit_alone(&["--delete", "--limit", "1"], Err(DeleteArgsError::WindowWithoutDuplicates))]
    #[case::offset_alone(&["--delete", "--offset", "1", "foo"], Err(DeleteArgsError::WindowWithoutDuplicates))]
    fn delete_flags_parse_into_an_action(
        #[case] args: &[&str],
        #[case] expected: Result<Action, DeleteArgsError>,
    ) {
        let cmd =
            Cmd::try_parse_from(std::iter::once("search").chain(args.iter().copied())).unwrap();
        assert_eq!(Action::from_args(&cmd, &cmd.query), expected);
    }

    #[rstest]
    // triple_dash: Issue #3028 - searching for `---` should not be treated as a CLI flag
    #[case::triple_dash(vec!["search", "---"], vec!["---"])]
    // double_dash_value: searching for strings starting with -- should also work
    #[case::double_dash_value(vec!["search", "--", "--foo"], vec!["--foo"])]
    fn parses_query_args(#[case] args: Vec<&str>, #[case] expected: Vec<&str>) {
        let cmd = Cmd::try_parse_from(args).expect("should parse as query");
        assert_eq!(cmd.query, expected);
    }

    #[rstest]
    fn search_author_cli_flag() {
        let cmd =
            Cmd::try_parse_from(["search", "--author", "codex", "--author", "ellie"]).unwrap();
        assert_eq!(cmd.author, vec![
            AuthorPattern::Name("codex".to_owned()),
            AuthorPattern::Name("ellie".to_owned()),
        ],);
    }

    #[rstest]
    fn search_author_cli_flag_parses_the_special_values() {
        let cmd = Cmd::try_parse_from([
            "search",
            "--author",
            "$all-user",
            "--author",
            "$all-agent",
            "--author",
            "$all-users",
        ])
        .unwrap();
        assert_eq!(cmd.author, vec![
            AuthorPattern::AllUser,
            AuthorPattern::AllAgent,
            // Not a special value; a typo'd one is an author name, as it was before.
            AuthorPattern::Name("$all-users".to_owned()),
        ],);
    }
}
