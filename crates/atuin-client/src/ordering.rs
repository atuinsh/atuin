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
fn shortest_span<T: Copy + Eq + Into<u32>>(
    term: &[T],
    command: &[T],
    exact: bool,
    lowercase: impl Fn(&T) -> T,
    starts: &mut Vec<usize>,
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
    let mut previous_end = 0;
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

        let width = end - cursor;
        if width == term.len() {
            return Some(cursor..end);
        }
        let shortest = best.get_or_insert(cursor..end);
        if width < shortest.len() {
            *shortest = cursor..end;
        }

        // The backward scan found the latest start for this end.
        // A tighter window must end later.
        if end == command.len() {
            break;
        }

        // Once windows overlap, the scans can keep revisiting the same
        // characters. Check all remaining starts in one forward pass.
        if cursor < previous_end {
            finish_overlaps(term, cursor + 1..command.len(), at, starts, shortest);
            break;
        }
        previous_end = end;
        cursor += 1;
    }
    best
}

/// Update the best match if a shorter window starts in the remaining suffix.
fn finish_overlaps<T: Copy + Eq + Into<u32>>(
    term: &[T],
    rest: Range<usize>,
    at: impl Fn(usize) -> T,
    starts: &mut Vec<usize>,
    best: &mut Range<usize>,
) {
    // Skip characters absent from the term. Characters sharing a bit are
    // distinguished by the exact comparisons below.
    let bit = |c: T| 1_u64.wrapping_shl(c.into());
    let mask = term.iter().fold(0, |bits, &c| bits | bit(c));

    // Each slot holds the latest start of a match for that prefix of the
    // term. A prefix that has yet to match keeps the sentinel usize::MAX.
    starts.clear();
    starts.resize(term.len(), usize::MAX);
    for i in rest {
        let c = at(i);
        if mask & bit(c) == 0 {
            continue;
        }

        // Keep the previous start so one character cannot match twice.
        let mut previous = i;
        for (start, &needle) in starts.iter_mut().zip(term) {
            let old = *start;
            *start = if c == needle {
                previous
            } else {
                old
            };
            previous = old;
        }

        let start = starts[term.len() - 1];
        if start != usize::MAX && i + 1 - start < best.len() {
            *best = start..i + 1;
            if best.len() == term.len() {
                break;
            }
        }
    }
}

/// Fold a Unicode character using Unicode simple case folding (`CaseFolding.txt` C+S) so span
/// ranking agrees with `regex::Regex` `(?i)` used by SQL `REGEXP`.
fn fold_char(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    match c {
        '\u{017F}' => return 's',              // ſ -> s
        '\u{00B5}' => return 'μ',              // µ -> μ
        '\u{0345}' | '\u{1FBE}' => return 'ι', // combining/prosgegrammeni iota -> ι
        '\u{1FD3}' => return 'ΐ',              // ΐ -> ΐ
        '\u{03D0}' => return 'β',              // ϐ -> β
        '\u{03F5}' => return 'ε',              // ϵ -> ε
        '\u{03D1}' => return 'θ',              // ϑ -> θ
        '\u{03F0}' => return 'κ',              // ϰ -> κ
        '\u{03D6}' => return 'π',              // ϖ -> π
        '\u{03F1}' => return 'ρ',              // ϱ -> ρ
        '\u{03C2}' => return 'σ',              // ς -> σ
        '\u{03D5}' => return 'φ',              // ϕ -> φ
        '\u{1FE3}' => return 'ΰ',              // ΰ -> ΰ
        '\u{1C80}' => return 'в',              // ᲀ -> в
        '\u{1C81}' => return 'д',              // ᲁ -> д
        '\u{1C82}' => return 'о',              // ᲂ -> о
        '\u{1C83}' => return 'с',              // ᲃ -> с
        '\u{1C84}' | '\u{1C85}' => return 'т', // ᲄ, ᲅ -> т
        '\u{1C86}' => return 'ъ',              // ᲆ -> ъ
        '\u{1C87}' => return 'ѣ',              // ᲇ -> ѣ
        '\u{1C88}' => return 'ꙋ',              // ᲈ -> ꙋ
        '\u{1E9B}' => return 'ṡ',              // ẛ -> ṡ
        '\u{FB05}' => return 'ﬆ',              // ﬅ -> ﬆ
        _ => {}
    }
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(folded), None) => folded,
        _ => c,
    }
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
/// Each term folds case where SQL does. Smart case sends an uppercase term to `GLOB`, which is
/// case-sensitive. A lowercase term uses case-insensitive matching. ASCII terms use `LIKE`, and
/// terms with non-ASCII cased letters use `REGEXP`. Ranking a lowercase term without folding
/// would score a row that SQL matched by folding as a non-match.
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
            let exact = term.contains(char::is_uppercase);
            let chars: Vec<_> = if exact {
                term.chars().collect()
            } else {
                term.chars().map(fold_char).collect()
            };
            (term.as_bytes(), chars, exact)
        })
        .collect();
    let any_non_ascii_term = terms.iter().any(|(bytes, _, _)| !bytes.is_ascii());

    let mut command_chars = Vec::new();
    // Only overlapping matches need storage. Reuse it across terms and commands.
    let mut starts = Vec::new();
    r.sort_by_cached_key(|h| {
        // ASCII byte offsets are already character offsets. Decode other commands once per row
        // (or when any term is non-ASCII) so all terms use the same unit of distance.
        let command = f(h);
        let ascii = command.is_ascii();
        if !ascii || any_non_ascii_term {
            command_chars.clear();
            command_chars.extend(command.chars());
        }

        let mut unfound = 0usize;
        let mut term_width = 0usize;
        let (mut lo, mut hi) = (usize::MAX, 0usize);
        for (bytes, chars, exact) in &terms {
            let found = if ascii && bytes.is_ascii() {
                shortest_span(
                    bytes,
                    command.as_bytes(),
                    *exact,
                    u8::to_ascii_lowercase,
                    &mut starts,
                )
            } else {
                shortest_span(chars, &command_chars, *exact, |&c| fold_char(c), &mut starts)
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
    #[case::fold_unicode("é", "É", Some(0..1))]
    #[case::smart_case_unicode("É", "é", None)]
    #[case::fold_greek_sigma("ς", "Σ", Some(0..1))]
    #[case::fold_sharp_s("ß", "ẞ", Some(0..1))]
    #[case::fold_micro_sign("μs", "echo µs", Some(5..7))]
    #[case::fold_long_s("ſh", "sh", Some(0..2))]
    fn match_window(
        #[case] term: &str,
        #[case] command: &str,
        #[case] expected: Option<Range<usize>>,
    ) {
        let exact = term.contains(char::is_uppercase);
        let term_chars: Vec<_> = if exact {
            term.chars().collect()
        } else {
            term.chars().map(fold_char).collect()
        };
        if command.is_ascii() && term.is_ascii() {
            assert_eq!(
                shortest_span(
                    term.as_bytes(),
                    command.as_bytes(),
                    exact,
                    u8::to_ascii_lowercase,
                    &mut Vec::new()
                ),
                expected
            );
        }
        assert_eq!(
            shortest_span(
                &term_chars,
                &command.chars().collect::<Vec<_>>(),
                exact,
                |&c| fold_char(c),
                &mut Vec::new(),
            ),
            expected
        );
    }

    #[rstest]
    #[case::earliest_tie("a-", "aaaaaaaaaaaaaaaa", "", 0..31)]
    #[case::shared_bit("a!", "aaaaaaaa", "", 0..15)]
    #[case::unicode("é-", "éééé", "éééé", 512..516)]
    #[case::tighter_suffix("ab-", "baaaaaaa", "b-aaaaaaa", 768..777)]
    #[case::contiguous_suffix("ab-", "baaaaaaa", "baaaaaaa", 768..776)]
    fn overlapping_windows_bound_rescans(
        #[case] block: &str,
        #[case] term: &str,
        #[case] suffix: &str,
        #[case] expected: Range<usize>,
    ) {
        let command: Vec<_> = (block.repeat(256) + suffix).chars().collect();
        let reads = std::cell::Cell::new(0);
        let span = shortest_span(
            &term.chars().collect::<Vec<_>>(),
            &command,
            false,
            |c| {
                reads.set(reads.get() + 1);
                c.to_ascii_lowercase()
            },
            &mut Vec::new(),
        );

        assert_eq!(span, Some(expected));
        // Before the first overlap the backward scans are disjoint. The
        // overlapping scan can add at most one more command-length rewind.
        // Each backward step adds one forward step to a single pass.
        assert!(reads.get() <= 5 * command.len(), "{} character reads", reads.get());
    }

    #[rstest]
    fn shortest_span_matches_minspan() {
        use proptest::prelude::*;

        let commands = prop_oneof!["[abAB ]{0,80}", "[abABéÉ🚀 ]{0,80}"];
        proptest!(|(term in "[abAéÉ🚀]{0,8}", command in commands)| {
            let exact = term.contains(char::is_uppercase);
            let term_chars: Vec<_> = if exact {
                term.chars().collect()
            } else {
                term.chars().map(fold_char).collect()
            };
            let chars = command.chars().collect::<Vec<_>>();
            let folded: Vec<_> = chars.iter().copied().map(fold_char).collect();
            let haystack = if exact { &chars } else { &folded };
            let expected = minspan::minspan::span(&term_chars, haystack)
                .map(|(start, end)| start..end + 1);
            if command.is_ascii() && term.is_ascii() {
                let found = shortest_span(term.as_bytes(), command.as_bytes(), exact, u8::to_ascii_lowercase, &mut Vec::new());
                prop_assert_eq!(&found, &expected);
            }
            let found = shortest_span(
                &term_chars,
                &chars,
                exact,
                |&c| fold_char(c),
                &mut Vec::new(),
            );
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
    // A lowercase non-ASCII term folds Unicode case to rank tighter matches first.
    #[case::unicode_case_folding(
        vec!["änderung"],
        vec!["echo Ä x n x d x e x r x u x n x g", "echo Änderung"],
        vec!["echo Änderung", "echo Ä x n x d x e x r x u x n x g"],
    )]
    // Unicode simple case folding matches micro sign and long s against their equivalents.
    #[case::unicode_micro_sign(
        vec!["μs"],
        vec!["echo μ--s", "echo µs"],
        vec!["echo µs", "echo μ--s"],
    )]
    #[case::unicode_long_s_ascii_command(vec!["ſh"], vec!["ſ--h", "sh"], vec!["sh", "ſ--h"])]
    fn reorder_ranks(
        #[case] terms: Vec<&str>,
        #[case] input: Vec<&str>,
        #[case] expected: Vec<&str>,
    ) {
        let res = input.into_iter().map(hist).collect();
        let out = reorder_fuzzy(DbSearchMode::Fuzzy, &terms, res);
        assert_eq!(commands(out), expected);
    }

    #[rstest]
    #[case::micro_sign(&['µ', 'μ', 'Μ'])]
    #[case::long_s(&['ſ', 's', 'S'])]
    #[case::greek_sigma(&['ς', 'σ', 'Σ'])]
    #[case::sharp_s(&['ß', 'ẞ'])]
    #[case::kelvin(&['K', 'k', 'K'])]
    #[case::theta(&['ϑ', 'θ', 'Θ', 'ϴ'])]
    #[case::phi(&['ϕ', 'φ', 'Φ'])]
    #[case::long_s_dot(&['ẛ', 'ṡ', 'Ṡ'])]
    #[case::st_ligature(&['ﬅ', 'ﬆ'])]
    #[case::cyrillic_ve(&['ᲀ', 'в', 'В'])]
    #[case::greek_iota(&['ι', 'ι', 'Ι', '\u{0345}'])]
    fn fold_char_matches_regex_simple_case_folding(#[case] group: &[char]) {
        let expected = fold_char(group[0]);
        for &a in group {
            assert_eq!(fold_char(a), expected, "folding mismatch for U+{:04X}", a as u32);
            let re =
                regex::Regex::new(&format!("(?i)^{}$", regex::escape(&a.to_string()))).unwrap();
            for &b in group {
                assert!(
                    re.is_match(&b.to_string()),
                    "regex (?i) U+{:04X} did not match U+{:04X}",
                    a as u32,
                    b as u32
                );
            }
        }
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
