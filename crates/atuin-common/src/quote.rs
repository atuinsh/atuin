//! Quoting of words for the languages that Atuin writes commands in.

use std::borrow::Cow;

/// Quote `word` so that Zsh, Bash, and fish all read it as that one word.
///
/// A word of only unremarkable characters is left bare. Anything else goes in single quotes,
/// inside which none of the three shells expands anything. The two characters that fish still
/// treats specially there, `'` and `\`, are left outside the quotes and backslash-escaped, which
/// reads the same in all three shells. For example, `it's` is `'it'\''s'`.
#[must_use]
pub fn sh(word: &str) -> Cow<'_, str> {
    let bare = |c: char| c.is_ascii_alphanumeric() || "_-./:@,+".contains(c);
    // `=` too, but not first: Zsh expands a leading `=cmd` to the command's path.
    if !word.is_empty() && word.chars().all(|c| bare(c) || c == '=') && !word.starts_with('=') {
        return Cow::Borrowed(word);
    }
    let mut out = String::with_capacity(word.len() + 2);
    let mut open = false;
    for c in word.chars() {
        let special = c == '\'' || c == '\\';
        if open == special {
            // Close the quotes before a special character, reopen them after it.
            out.push('\'');
            open = !open;
        }
        if special {
            out.push('\\');
        }
        out.push(c);
    }
    if open {
        out.push('\'');
    }
    if out.is_empty() {
        out.push_str("''");
    }
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::bare("abc-123_x.y/z", "abc-123_x.y/z")]
    #[case::uuid("0199aaaa-bbbb-4ccc-8ddd-eeeeffff0000", "0199aaaa-bbbb-4ccc-8ddd-eeeeffff0000")]
    #[case::empty("", "''")]
    #[case::space("/home/u/my project", "'/home/u/my project'")]
    #[case::single_quote("it's", r"'it'\''s'")]
    #[case::only_quote("'", r"\'")]
    #[case::backslash(r"a\b", r"'a'\\'b'")]
    #[case::double_backslash_quote(r"a\\'", r"'a'\\\\\'")]
    #[case::leading_equals("=ls", "'=ls'")]
    #[case::inner_equals("a=b", "a=b")]
    #[case::dollar("$HOME", "'$HOME'")]
    #[case::glob("*?[x]", "'*?[x]'")]
    #[case::tilde("~/x", "'~/x'")]
    #[case::unicode("/tmp/プロジェクト ü", "'/tmp/プロジェクト ü'")]
    #[case::newline("a\nb", "'a\nb'")]
    #[case::bang("hi!", "'hi!'")]
    fn sh_words(#[case] word: &str, #[case] expected: &str) {
        assert_eq!(sh(word), expected);
    }

    proptest! {
        #[rstest]
        fn sh_round_trips_through_posix_splitting_and_escapes_fish_specials(
            word in "[a-zA-Z0-9 _\\-./:@,+=\\\\'\"$*?~!\n\té日]{0,40}",
        ) {
            let quoted = sh(&word);
            prop_assert_eq!(shlex::split(&quoted), Some(vec![word.clone()]));

            // Inside single quotes, neither `'` nor `\` may appear because fish treats both as
            // special inside single quotes.
            let mut in_single = false;
            let mut chars = quoted.chars();
            while let Some(c) = chars.next() {
                if in_single {
                    prop_assert_ne!(c, '\\');
                    if c == '\'' {
                        in_single = false;
                    }
                } else if c == '\'' {
                    in_single = true;
                } else if c == '\\' {
                    prop_assert!(matches!(chars.next(), Some('\'' | '\\')));
                }
            }
            prop_assert!(!in_single);
        }
    }
}
