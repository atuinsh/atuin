//! A short part of a text around the words that a reader looks for.

/// About `chars` characters of `text`, centered on the earliest occurrence of any of `words`,
/// ignoring case. Without an occurrence, the start of `text`.
///
/// The excerpt keeps whole characters, and leaves out the whitespace at its ends.
pub fn excerpt_around<'a, 'w>(
    text: &'a str,
    words: impl IntoIterator<Item = &'w str>,
    chars: usize,
) -> &'a str {
    let mut best: Option<usize> = None;
    for word in words {
        let limit = best.unwrap_or(text.len());
        if let Some(range) = super::find_range_ignoring_case_before(text, word, limit) {
            best = Some(range.start);
            if range.start == 0 {
                break;
            }
        }
    }
    let found = best.unwrap_or(0);
    let start = text[..found].char_indices().rev().take(chars / 2).last().map_or(found, |(i, _)| i);
    let end = text[start..].char_indices().nth(chars).map_or(text.len(), |(i, _)| start + i);
    text[start..end].trim()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;
    use crate::string::StrExt as _;

    #[rstest]
    #[case::around_the_word("one two three four five", "FOUR", 8, "ree four")]
    #[case::the_earliest_word("one two three", "three two", 4, "e tw")]
    #[case::match_extending_past_earlier_best("abcdef", "ef def", 4, "bcde")]
    #[case::match_at_zero_stops_early("one two three", "one two", 5, "one t")]
    #[case::the_start_without_a_match("abcdef", "zzz", 3, "abc")]
    #[case::whole_characters("ééé needle", "needle", 4, "é ne")]
    #[case::non_ascii_case("Ça va: ÉCOLE ouverte", "école", 6, "a: ÉCO")]
    #[case::no_words("abcdef", "", 3, "abc")]
    fn excerpts(
        #[case] text: &str,
        #[case] words: &str,
        #[case] chars: usize,
        #[case] expected: &str,
    ) {
        assert_eq!(excerpt_around(text, words.split_whitespace(), chars), expected);
    }

    proptest! {
        #[rstest]
        fn excerpt_around_is_bounded_trimmed_and_matches_full_scan(
            text in "[a-zA-ZéÉİ日 \t\n]{0,60}",
            words in prop::collection::vec("[a-zA-ZéÉİ日]{0,8}", 0..5),
            chars in 0usize..32,
        ) {
            let excerpt = excerpt_around(&text, words.iter().map(String::as_str), chars);
            prop_assert!(excerpt.chars().count() <= chars);
            prop_assert_eq!(excerpt, excerpt.trim());
            prop_assert!(text.contains(excerpt));

            let expected_found = words
                .iter()
                .filter_map(|word| text.find_ignoring_case(word))
                .min()
                .unwrap_or(0);
            let start = text[..expected_found]
                .char_indices()
                .rev()
                .take(chars / 2)
                .last()
                .map_or(expected_found, |(i, _)| i);
            let end =
                text[start..].char_indices().nth(chars).map_or(text.len(), |(i, _)| start + i);
            prop_assert_eq!(excerpt, text[start..end].trim());
        }
    }
}
