//! Quoting of words for the languages that Atuin writes commands in.

use std::borrow::Cow;
use std::fmt::{self, Display, Write as _};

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

/// Pushes `value` to `out` as a raw string of Nushell, which takes every character as it is.
///
/// A raw string ends at `'` followed by as many `#` as it starts with, so the string uses one `#`
/// more than the longest such run in `value`.
pub fn push_nu_raw(out: &mut String, value: &str) {
    let longest = value
        .split('\'')
        .skip(1)
        .map(|after| after.len() - after.trim_start_matches('#').len())
        .max()
        .unwrap_or(0);
    let hashes = longest + 1;
    out.push('r');
    out.extend(std::iter::repeat_n('#', hashes));
    out.push('\'');
    out.push_str(value);
    out.push('\'');
    out.extend(std::iter::repeat_n('#', hashes));
}

/// The characters that make an argument of a desktop entry's `Exec` need quotes, by the desktop
/// entry specification.
const DESKTOP_RESERVED: &[char] = &[
    ' ', '\t', '\n', '"', '\'', '\\', '>', '<', '~', '|', '&', ';', '$', '*', '?', '#', '(', ')',
    '`',
];

/// Pushes the concatenation of `parts` to `exec` as one argument of a desktop entry's `Exec`.
///
/// The argument still needs the escapes of the entry's string type, which
/// [`push_desktop_string`] adds.
pub fn push_desktop_exec_arg(exec: &mut String, parts: &[&str]) {
    let quoted = parts.iter().all(|part| part.is_empty())
        || parts.iter().any(|part| part.contains(DESKTOP_RESERVED));
    if quoted {
        exec.push('"');
    }
    for c in parts.iter().flat_map(|part| part.chars()) {
        match c {
            '"' | '`' | '$' | '\\' if quoted => {
                exec.push('\\');
                exec.push(c);
            }
            // A single `%` would start a field code.
            '%' => exec.push_str("%%"),
            _ => exec.push(c),
        }
    }
    if quoted {
        exec.push('"');
    }
}

/// Pushes `value` to `out` with the escapes of a desktop entry's string type.
pub fn push_desktop_string(out: &mut String, value: &str) {
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
}

/// Quote `text` as a single-quoted Python string literal.
///
/// Backslashes, single quotes and control characters are escaped. For example, `it's` is
/// `'it\'s'`.
#[must_use]
pub fn python(text: &str) -> impl Display {
    fmt::from_fn(move |f| {
        f.write_char('\'')?;
        for c in text.chars() {
            match c {
                '\\' | '\'' => write!(f, "\\{c}")?,
                // Every control character is below U+0100, which `\x` can spell.
                c if c.is_control() => write!(f, "\\x{:02x}", u32::from(c))?,
                c => f.write_char(c)?,
            }
        }
        f.write_char('\'')
    })
}

/// Quote `text` as a double-quoted Nushell string.
///
/// Backslashes, double quotes and control characters are escaped. For example, `a"b` is
/// `"a\"b"`.
#[must_use]
pub fn nu(text: &str) -> impl Display {
    fmt::from_fn(move |f| {
        f.write_char('"')?;
        for c in text.chars() {
            match c {
                '\\' | '"' => write!(f, "\\{c}")?,
                c if c.is_control() => write!(f, "\\u{{{:x}}}", u32::from(c))?,
                c => f.write_char(c)?,
            }
        }
        f.write_char('"')
    })
}

/// Quote `word` so that PowerShell reads it as that one word in the place of an argument.
///
/// A word of ASCII letters, digits, `_`, `-` and `.` that starts with a letter or `_` is left
/// bare. Anything else goes in single quotes, inside which PowerShell expands nothing. Each quote
/// character in the word is doubled, including the curly quotes that PowerShell also reads as
/// single quotes. For example, `it's` is `'it''s'`.
#[must_use]
pub fn powershell(word: &str) -> impl Display {
    let mut chars = word.chars();
    let bare = chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c));
    fmt::from_fn(move |f| {
        if bare {
            return f.write_str(word);
        }
        f.write_char('\'')?;
        for c in word.chars() {
            if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}') {
                f.write_char(c)?;
            }
            f.write_char(c)?;
        }
        f.write_char('\'')
    })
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

    #[rstest]
    #[case::plain("/usr/bin/atuin", "r#'/usr/bin/atuin'#")]
    #[case::a_quote("/home/o'neil", "r#'/home/o'neil'#")]
    #[case::a_quote_and_hash("/x'#y", "r##'/x'#y'##")]
    #[case::two_runs("'##a'#", "r###''##a'#'###")]
    fn nu_raw_strings(#[case] value: &str, #[case] raw: &str) {
        let mut out = String::new();
        push_nu_raw(&mut out, value);
        assert_eq!(out, raw);
    }

    #[rstest]
    #[case::plain(&["/usr/bin/atuin"], "/usr/bin/atuin")]
    #[case::space(&["/a b/atuin"], "\"/a b/atuin\"")]
    #[case::specials(&["/a $b`c\"d\\e"], "\"/a \\$b\\`c\\\"d\\\\e\"")]
    #[case::percent(&["/100%/atuin"], "/100%%/atuin")]
    #[case::parts(&["A", "=", "/x y"], "\"A=/x y\"")]
    #[case::empty(&[""], "\"\"")]
    fn desktop_exec_args(#[case] parts: &[&str], #[case] quoted: &str) {
        let mut exec = String::new();
        push_desktop_exec_arg(&mut exec, parts);
        assert_eq!(exec, quoted);
    }

    #[rstest]
    fn desktop_strings_escape_backslashes_and_controls() {
        let mut out = String::new();
        push_desktop_string(&mut out, "a\\b\nc");
        assert_eq!(out, "a\\\\b\\nc");
    }

    /// Unescapes a single desktop entry `Exec` argument encoded by [`push_desktop_exec_arg`].
    fn unescape_desktop_exec_arg(encoded: &str) -> String {
        let quoted = encoded.starts_with('"') && encoded.ends_with('"') && encoded.len() >= 2;
        let inner = if quoted {
            &encoded[1..encoded.len() - 1]
        } else {
            encoded
        };
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if quoted && c == '\\' {
                out.push(chars.next().expect("dangling escape"));
            } else if c == '%' {
                assert_eq!(chars.next(), Some('%'), "unescaped `%` in {encoded:?}");
                out.push('%');
            } else {
                out.push(c);
            }
        }
        out
    }

    /// Unescapes a desktop entry string encoded by [`push_desktop_string`].
    fn unescape_desktop_string(encoded: &str) -> String {
        let mut out = String::with_capacity(encoded.len());
        let mut chars = encoded.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next().expect("dangling escape") {
                    '\\' => out.push('\\'),
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    other => panic!("unexpected escape \\{other}"),
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[rstest]
    #[case::plain("git", "'git'")]
    #[case::empty("", "''")]
    #[case::single_quote("it's", r"'it\'s'")]
    #[case::backslash(r"a\b", r"'a\\b'")]
    #[case::double_quote(r#"a"b"#, r#"'a"b'"#)]
    #[case::dollar("$HOME", "'$HOME'")]
    #[case::newline("a\nb", r"'a\x0ab'")]
    #[case::c1_control("a\u{85}b", r"'a\x85b'")]
    #[case::unicode("gît ü", "'gît ü'")]
    fn python_strings(#[case] text: &str, #[case] expected: &str) {
        assert_eq!(python(text).to_string(), expected);
    }

    #[rstest]
    #[case::plain("git", r#""git""#)]
    #[case::empty("", r#""""#)]
    #[case::double_quote(r#"a"b"#, r#""a\"b""#)]
    #[case::backslash(r"a\b", r#""a\\b""#)]
    #[case::single_quote("it's", r#""it's""#)]
    #[case::dollar("$HOME", r#""$HOME""#)]
    #[case::parentheses("(x)", r#""(x)""#)]
    #[case::newline("a\nb", r#""a\u{a}b""#)]
    #[case::delete("a\u{7f}b", r#""a\u{7f}b""#)]
    #[case::unicode("gît ü", r#""gît ü""#)]
    fn nu_strings(#[case] text: &str, #[case] expected: &str) {
        assert_eq!(nu(text).to_string(), expected);
    }

    #[rstest]
    #[case::bare("git", "git")]
    #[case::bare_dash_dot("git-lfs.exe", "git-lfs.exe")]
    #[case::bare_underscore("_x1", "_x1")]
    #[case::empty("", "''")]
    #[case::single_quote("it's", "'it''s'")]
    #[case::curly_quotes("‘it’s‚‛", "'‘‘it’’s‚‚‛‛'")]
    #[case::double_quote(r#"a"b"#, r#"'a"b'"#)]
    #[case::dollar("$HOME", "'$HOME'")]
    #[case::leading_digit("1kb", "'1kb'")]
    #[case::leading_dash("-x", "'-x'")]
    #[case::leading_dot("./x", "'./x'")]
    #[case::space("a b", "'a b'")]
    #[case::semicolon("a;b", "'a;b'")]
    #[case::backtick("a`b", "'a`b'")]
    #[case::unicode("gît", "'gît'")]
    fn powershell_words(#[case] word: &str, #[case] expected: &str) {
        assert_eq!(powershell(word).to_string(), expected);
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

        #[rstest]
        fn nu_raw_string_never_closes_early(value in "[a-z#' \n\té]{0,40}") {
            let mut out = String::new();
            push_nu_raw(&mut out, &value);
            let after_r = out.strip_prefix('r').expect("starts with r");
            let hashes = after_r.len() - after_r.trim_start_matches('#').len();
            prop_assert!(hashes >= 1);
            let close = format!("'{}", "#".repeat(hashes));
            let open = format!("r{}'", "#".repeat(hashes));
            let inner = out
                .strip_prefix(&open)
                .and_then(|rest| rest.strip_suffix(&close))
                .expect("wrapped in matching raw-string delimiters");
            prop_assert_eq!(inner, value.as_str());
            prop_assert!(!value.contains(&close));
        }

        #[rstest]
        fn desktop_exec_arg_round_trips(
            parts in prop::collection::vec("[a-zA-Z0-9 %\"`$\\\\ \t\n'=&;()]{0,12}", 1..4),
        ) {
            let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
            let mut out = String::new();
            push_desktop_exec_arg(&mut out, &refs);
            prop_assert_eq!(unescape_desktop_exec_arg(&out), parts.concat());
        }

        #[rstest]
        fn desktop_string_round_trips(value in "[a-zA-Z0-9 \\\\\n\t\ré]{0,40}") {
            let mut out = String::new();
            push_desktop_string(&mut out, &value);
            prop_assert!(!out.contains(['\n', '\t', '\r']));
            prop_assert_eq!(unescape_desktop_string(&out), value);
        }
    }
}
