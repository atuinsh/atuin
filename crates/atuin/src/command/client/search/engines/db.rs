use std::ops::Range;

use atuin_client::database::{DbSearchMode, OptFilters, QueryToken, QueryTokenizer, Sqlite};
use atuin_client::history::{History, all_user_author_filter};
use eyre::Result;
use norm::Metric;
use norm::fzf::{FzfParser, FzfV2};
use tracing::{Level, instrument};

use super::{SearchEngine, SearchState};

pub struct Search(pub DbSearchMode);

impl SearchEngine for Search {
    #[instrument(skip_all, level = Level::TRACE, name = "db_search", fields(mode = ?self.0, query = %state.input.as_str()))]
    async fn full_query(&mut self, state: &SearchState, db: &mut Sqlite) -> Result<Vec<History>> {
        let shells = state.shells.to_filter();
        let results = db
            .search(self.0, state.filter_mode, &state.context, state.input.as_str(), OptFilters {
                limit: Some(200),
                authors: all_user_author_filter(),
                shells: shells.as_filter(),
                ..Default::default()
            })
            .await
            // ignore errors as it may be caused by incomplete regex
            .map_or(Vec::new(), |r| r.into_iter().collect());
        Ok(results)
    }

    #[instrument(skip_all, level = Level::TRACE, name = "db_highlight")]
    fn get_highlight_indices(&self, command: &str, search_input: &str) -> Vec<usize> {
        if self.0 == DbSearchMode::Prefix {
            return vec![];
        } else if self.0 == DbSearchMode::FullText {
            return get_highlight_indices_fulltext(command, search_input);
        }
        let mut fzf = FzfV2::new();
        let mut parser = FzfParser::new();
        let query = parser.parse(search_input);
        let mut ranges: Vec<Range<usize>> = Vec::new();
        let _ = fzf.distance_and_ranges(query, command, &mut ranges);

        // convert ranges to all indices
        ranges.into_iter().flatten().collect()
    }
}

#[instrument(skip_all, level = Level::TRACE, name = "db_highlight_fulltext")]
pub fn get_highlight_indices_fulltext(command: &str, search_input: &str) -> Vec<usize> {
    let mut ranges = vec![];
    let lower_command = command.to_ascii_lowercase();

    for token in QueryTokenizer::new(search_input) {
        if token.is_inverse() {
            continue;
        }

        let unicode_fold = !token.has_uppercase() && token.has_non_ascii_cased();
        let matchee = if token.has_uppercase() {
            command
        } else {
            &lower_command
        };

        match token {
            QueryToken::Or => {}
            QueryToken::Regex(r) => {
                if let Ok(re) = regex::Regex::new(r) {
                    for m in re.find_iter(command) {
                        ranges.push(m.range());
                    }
                }
            }
            QueryToken::MatchStart(term, _) => {
                if unicode_fold {
                    if let Ok(re) = regex::Regex::new(&format!(r"(?is)\A{}", regex::escape(term)))
                        && let Some(m) = re.find(command)
                    {
                        ranges.push(m.range());
                    }
                } else if matchee.starts_with(term) {
                    ranges.push(0..term.len());
                }
            }
            QueryToken::MatchEnd(term, _) => {
                if unicode_fold {
                    if let Ok(re) = regex::Regex::new(&format!(r"(?is){}\z", regex::escape(term)))
                        && let Some(m) = re.find(command)
                    {
                        ranges.push(m.range());
                    }
                } else if matchee.ends_with(term) {
                    let l = matchee.len();
                    ranges.push((l - term.len())..l);
                }
            }
            QueryToken::Match(term, _) | QueryToken::MatchFull(term, _) => {
                if unicode_fold {
                    if let Ok(re) = regex::Regex::new(&format!("(?is){}", regex::escape(term))) {
                        for m in re.find_iter(command) {
                            ranges.push(m.range());
                        }
                    }
                } else {
                    for (idx, m) in matchee.match_indices(term) {
                        ranges.push(idx..(idx + m.len()));
                    }
                }
            }
        }
    }

    let mut ret: Vec<_> = ranges.into_iter().flatten().collect();
    ret.sort_unstable();
    ret.dedup();
    ret
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn highlighted(command: &str, query: &str) -> String {
        let indices = get_highlight_indices_fulltext(command, query);
        command.char_indices().filter_map(|(i, c)| indices.contains(&i).then_some(c)).collect()
    }

    #[rstest]
    #[case::unicode_lower("echo Änderung gespeichert", "änderung", "Änderung")]
    #[case::unicode_upper_smart_case_miss("echo änderung", "Änderung", "")]
    #[case::unicode_start_anchor("Änderung start", "^änderung", "Änderung")]
    #[case::unicode_start_anchor_miss("echo Änderung", "^änderung", "")]
    #[case::unicode_end_anchor("cat ÜBERSICHT.md", "übersicht.md$", "ÜBERSICHT.md")]
    #[case::unicode_end_anchor_miss("cat ÜBERSICHT.md\n", "übersicht.md$", "")]
    #[case::unicode_prefix_byte_len_change("İ echo Änderung", "änderung", "Änderung")]
    #[case::unicode_micro_sign("echo µs", "μs", "µs")]
    #[case::unicode_long_s("echo sh", "ſh", "sh")]
    fn fulltext_highlight_unicode_case_folding(
        #[case] command: &str,
        #[case] query: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(highlighted(command, query), expected);
    }
}
