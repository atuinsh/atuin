use std::ops::Range;

use super::database::DbSearchMode;
use super::history::History;

#[must_use]
pub fn reorder_fuzzy(mode: DbSearchMode, terms: &[&str], res: Vec<History>) -> Vec<History> {
    match mode {
        DbSearchMode::Fuzzy => reorder(terms, |x| &x.command, res),
        DbSearchMode::Prefix | DbSearchMode::FullText => res,
    }
}

/// Find the shortest window that contains the term as a subsequence.
/// Keep the earliest window on ties because its position affects the score across terms.
fn shortest_span<T: Copy + Eq>(
    term: &[T],
    command: &[T],
    exact: bool,
    lowercase: impl Fn(&T) -> T,
) -> Option<Range<usize>> {
    if command.is_empty() || command.len() < term.len() {
        return None;
    }
    // minspan places an empty term on the first character of a nonempty command.
    if term.is_empty() {
        return Some(0..1);
    }

    let at = |i: usize| {
        if exact {
            command[i]
        } else {
            lowercase(&command[i])
        }
    };
    let mut best: Option<Range<usize>> = None;
    let mut cursor = 0;
    while cursor <= command.len() - term.len() {
        // Find the earliest possible end of a match.
        for &needle in term {
            while cursor < command.len() && at(cursor) != needle {
                cursor += 1;
            }
            if cursor == command.len() {
                return best;
            }
            cursor += 1;
        }

        // Walk back to the latest possible start for this end. The forward
        // pass guarantees that each character exists before the cursor.
        let end = cursor;
        for &needle in term.iter().rev() {
            cursor -= 1;
            while at(cursor) != needle {
                cursor -= 1;
            }
        }

        let span = cursor..end;
        if span.len() == term.len() {
            return Some(span);
        }
        if best.as_ref().is_none_or(|prev| span.len() < prev.len()) {
            best = Some(span);
        }

        // A tighter match must start later, but it can overlap this one.
        cursor += 1;
    }
    best
}

/// Ranks each term against the command on its own. SQL emits one independent condition per term
/// and imposes no order between them, so a single concatenated query cannot represent what it
/// matched: terms in the reverse order to the command, alternation branches, and terms on the far
/// side of a `^`/`$` anchor all fail the subsequence check even though SQL matched them.
///
/// Rows sort by how many terms went unfound, then by the sum of each found term's match width,
/// then by the width of the smallest window that covers every found term. A row matching more of
/// the query always outranks one matching less, and a row matching nothing at all sorts last.
///
/// The sum ranks a row that contains each term as a substring ahead of a row in which some term is
/// spread out. The window alone can rank the spread-out row first, because the matches of two
/// terms can overlap. For example, `run` borrows the `r` of `cargo` in `cargo uninstall`, which
/// makes the window of `cargo uninstall` narrower than the window of `cargo run`.
///
/// Each term folds case exactly where SQL did. Smart case sends an uppercase term to GLOB, which
/// is case-sensitive, and a lowercase one to LIKE, which folds ASCII case; ranking a lowercase
/// term without folding would score a row SQL matched only by folding as a non-match.
fn reorder<F, A>(terms: &[&str], f: F, res: Vec<A>) -> Vec<A>
where
    F: Fn(&A) -> &String,
{
    let mut r = res;

    // With nothing to rank on every key is equal, and the stable sort would return the input.
    if terms.is_empty() || r.len() < 2 {
        return r;
    }

    let terms: Vec<_> = terms
        .iter()
        .map(|term| {
            (term.as_bytes(), term.chars().collect::<Vec<_>>(), term.contains(char::is_uppercase))
        })
        .collect();

    let mut command_chars = Vec::new();
    r.sort_by_cached_key(|h| {
        // ASCII byte offsets are already character offsets. Decode other
        // commands once per row so all terms use the same unit of distance.
        let command = f(h);
        let ascii = command.is_ascii();
        if !ascii {
            command_chars.clear();
            command_chars.extend(command.chars());
        }

        let mut unfound = 0usize;
        let mut term_width = 0usize;
        let (mut lo, mut hi) = (usize::MAX, 0usize);
        for (bytes, chars, exact) in &terms {
            let found = if ascii {
                shortest_span(bytes, command.as_bytes(), *exact, u8::to_ascii_lowercase)
            } else {
                shortest_span(chars, &command_chars, *exact, char::to_ascii_lowercase)
            };
            match found {
                Some(span) => {
                    term_width += span.len();
                    lo = lo.min(span.start);
                    hi = hi.max(span.end);
                }
                None => unfound += 1,
            }
        }

        (unfound, term_width, hi.saturating_sub(lo))
    });
    r
}

#[cfg(test)]
mod tests {
    use itertools::Itertools as _;
    use jiff::Timestamp;
    use rstest::rstest;

    use super::*;
    use crate::history::History;

    fn hist(command: &str) -> History {
        History::capture().timestamp(Timestamp::now()).command(command).cwd("/").build().into()
    }

    fn commands(res: Vec<History>) -> Vec<String> {
        res.into_iter().map(|h| h.command).collect()
    }

    #[rstest]
    #[case::empty_command("", "", None)]
    #[case::empty_term("", "a", Some(0..1))]
    #[case::longer_than_command("abc", "ab", None)]
    #[case::repeated_letter("aa", "ba", None)]
    #[case::tighten_start("ab", "a--a-b", Some(3..6))]
    #[case::overlapping_matches("aba", "a---baba", Some(5..8))]
    #[case::earliest_tie("ab", "a-b a-b", Some(0..3))]
    #[case::fold_ascii("git", "GIT", Some(0..3))]
    #[case::smart_case("Git", "git", None)]
    #[case::character_offsets("aé", "🚀a🙂é", Some(1..4))]
    #[case::ascii_only_folding("é", "É", None)]
    fn match_window(
        #[case] term: &str,
        #[case] command: &str,
        #[case] expected: Option<Range<usize>>,
    ) {
        let exact = term.contains(char::is_uppercase);
        if command.is_ascii() {
            assert_eq!(
                shortest_span(term.as_bytes(), command.as_bytes(), exact, u8::to_ascii_lowercase),
                expected
            );
        }
        assert_eq!(
            shortest_span(
                &term.chars().collect::<Vec<_>>(),
                &command.chars().collect::<Vec<_>>(),
                exact,
                char::to_ascii_lowercase
            ),
            expected
        );
    }

    #[rstest]
    fn shortest_span_matches_minspan() {
        use proptest::prelude::*;

        let commands = prop_oneof!["[abAB ]{0,80}", "[abABéÉ🚀 ]{0,80}"];
        proptest!(|(term in "[abAéÉ🚀]{0,8}", command in commands)| {
            let exact = term.contains(char::is_uppercase);
            let term_chars = term.chars().collect::<Vec<_>>();
            let chars = command.chars().collect::<Vec<_>>();
            let folded = command.to_ascii_lowercase().chars().collect::<Vec<_>>();
            let haystack = if exact { &chars } else { &folded };
            let expected = minspan::minspan::span(&term_chars, haystack)
                .map(|(start, end)| start..end + 1);
            if command.is_ascii() {
                let found = shortest_span(term.as_bytes(), command.as_bytes(), exact, u8::to_ascii_lowercase);
                prop_assert_eq!(&found, &expected);
            }
            let found = shortest_span(&term_chars, &chars, exact, char::to_ascii_lowercase);
            prop_assert_eq!(&found, &expected);
        });
    }

    #[rstest]
    // A non-matching row must sort last, not ahead of a genuine match.
    #[case::nonmatch_sorts_last(vec!["screen"], vec!["screen", "hello"], vec!["screen", "hello"])]
    // A tight match outranks a loose one.
    #[case::matches_by_span(vec!["curl"], vec!["central urllib", "curl"], vec!["curl", "central urllib"])]
    // Several terms score by the window covering them all, so the tightly clustered row wins.
    #[case::clustered_terms_win(vec!["foo", "bar"], vec!["foo qux bar", "foo bar"], vec!["foo bar", "foo qux bar"])]
    // That window does not depend on the order the terms were given in.
    #[case::term_order_is_irrelevant(vec!["bar", "foo"], vec!["foo qux bar", "foo bar"], vec!["foo bar", "foo qux bar"])]
    // A row matching both terms beats a tighter row matching only one.
    #[case::more_terms_beats_tighter(vec!["foo", "bar"], vec!["foo", "foo bar"], vec!["foo bar", "foo"])]
    // A row containing each term as a substring beats a row that spreads a term out, even if the
    // spread term borrows a letter from another term to narrow the window. See atuinsh/atuin#5018.
    #[case::spread_term_loses_to_substring(vec!["cargo", "run"], vec!["cargo uninstall foo", "cargo run --release"], vec!["cargo run --release", "cargo uninstall foo"])]
    // The first equally tight match sets the window across all terms.
    #[case::earliest_tie_sets_window(vec!["ab", "z"], vec!["a-b   a-bz", "a-b z"], vec!["a-b z", "a-b   a-bz"])]
    // An emoji between the letters adds one to the width.
    #[case::unicode_width(vec!["ab"], vec!["a--b", "a🚀b"], vec!["a🚀b", "a--b"])]
    fn reorder_ranks(
        #[case] terms: Vec<&str>,
        #[case] input: Vec<&str>,
        #[case] expected: Vec<&str>,
    ) {
        let res = input.into_iter().map(hist).collect();
        let out = reorder_fuzzy(DbSearchMode::Fuzzy, &terms, res);
        assert_eq!(commands(out), expected);
    }

    /// A row that contains every term as a substring outranks any row that SQL matched but that
    /// spreads at least one term out, regardless of how the matches of different terms overlap.
    #[rstest]
    fn substring_match_outranks_spread_match() {
        use proptest::prelude::*;

        // A term is a letter followed by gap and letter pairs. The spread row puts each gap inside
        // its term, and the gaps use the same letters, so one term can borrow from another.
        let term = ("[abc]", prop::collection::vec(("[abc ]{0,2}", "[abc]"), 0..=2));

        proptest!(|(parts in prop::collection::vec(term, 1..=2))| {
            let terms: Vec<String> = parts
                .iter()
                .map(|(first, rest)| rest.iter().fold(first.clone(), |term, (_, c)| term + c))
                .collect();
            let spread = parts
                .iter()
                .map(|(first, rest)| {
                    rest.iter().fold(first.clone(), |term, (gap, c)| term + gap + c)
                })
                .join(" ");
            prop_assume!(terms.iter().any(|term| !spread.contains(term.as_str())));

            let terms: Vec<&str> = terms.iter().map(String::as_str).collect();
            let substring = terms.join(" ");
            let res = vec![hist(&spread), hist(&substring)];
            let out = reorder_fuzzy(DbSearchMode::Fuzzy, &terms, res);
            prop_assert_eq!(commands(out), vec![substring, spread]);
        });
    }
}
