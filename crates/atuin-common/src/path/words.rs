use super::{ExpandError, ShellExpanded};

/// Errors returned by [`ShellExpanded::expand_words`].
#[derive(Debug, thiserror::Error)]
pub enum ExpandWordsError {
    #[error("unbalanced quotes")]
    UnbalancedQuotes,
    #[error(transparent)]
    Expansion(#[from] ExpandError),
}

impl ShellExpanded {
    /// Split a command into words and expand a leading unquoted `~` and environment variables.
    /// Single quotes and backslashes protect literal text. Double quotes allow variables.
    /// Each expansion stays in its word, even if it contains spaces or quotes.
    pub fn expand_words(line: &str) -> Result<Vec<String>, ExpandWordsError> {
        let mut words = Vec::new();
        let mut word = Word::default();
        let mut double_quoted = false;
        let mut chars = line.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '#' if word.is_empty() => {
                    chars.by_ref().find(|&c| c == '\n');
                }
                ' ' | '\t' | '\n' if !double_quoted && !word.in_default() => {
                    word.finish(&mut words)?;
                }
                '\'' if !double_quoted => {
                    let (literal, rest) = chars
                        .as_str()
                        .split_once('\'')
                        .ok_or(ExpandWordsError::UnbalancedQuotes)?;
                    word.boundary()?.push_str(literal);
                    chars = rest.chars();
                }
                '"' => {
                    word.boundary()?;
                    double_quoted = !double_quoted;
                }
                '\\' => {
                    let next = chars.next().ok_or(ExpandWordsError::UnbalancedQuotes)?;
                    if next == '\n' {
                        continue;
                    }
                    let value = word.boundary()?;
                    if double_quoted && !matches!(next, '$' | '`' | '"' | '\\') {
                        value.push('\\');
                    }
                    value.push(next);
                }
                _ => word.part.push(ch),
            }
        }
        if double_quoted {
            return Err(ExpandWordsError::UnbalancedQuotes);
        }
        word.finish(&mut words)?;
        Ok(words)
    }
}

/// Quotes and escapes end a variable name even when the word continues.
/// For example, `"$HOME"backup` reads `HOME`.
#[derive(Default)]
struct Word {
    /// An empty quoted string starts a word, so it differs from no word at all.
    value: Option<String>,
    part: String,
}

impl Word {
    fn is_empty(&self) -> bool {
        self.value.is_none() && self.part.is_empty()
    }

    fn boundary(&mut self) -> Result<&mut String, ExpandError> {
        // In `${VAR:-"my scripts"}` the quotes group the default. Keep the whole expression
        // together for shellexpand, which reads the default as literal text.
        if self.in_default() {
            return Ok(&mut self.part);
        }
        self.flush(false)?;
        Ok(self.value.get_or_insert_with(String::new))
    }

    fn in_default(&self) -> bool {
        let Some((prefix, variable)) = self.part.rsplit_once("${") else {
            return false;
        };
        // Each pair of dollar signs spells a literal dollar.
        let dollars = prefix.bytes().rev().take_while(|&b| b == b'$').count();
        dollars.is_multiple_of(2) && variable.contains(":-") && !variable.contains('}')
    }

    fn flush(&mut self, end_of_word: bool) -> Result<(), ExpandError> {
        if self.part.is_empty() {
            return Ok(());
        }
        let expand_home = self.value.is_none()
            && (self.part.starts_with("~/") || (end_of_word && self.part == "~"));
        let part = ShellExpanded::expand_part(&self.part, expand_home)?;
        if let Some(value) = &mut self.value {
            value.push_str(&part);
        } else {
            self.value = Some(part.into_owned());
        }
        self.part.clear();
        Ok(())
    }

    fn finish(&mut self, words: &mut Vec<String>) -> Result<(), ExpandError> {
        self.flush(true)?;
        words.extend(self.value.take());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;
    use crate::env::MockEnv;

    #[rstest]
    #[case::home("~ ~/bin ~user", &["/home/user", "/home/user/bin", "~user"])]
    #[case::quoted_home(r#""~/bin" '~/bin' \~/bin"#, &["~/bin"; 3])]
    #[case::mixed(r#""~$HOME" ~/"$NAME" ''~/bin"#, &["~/home/user", "/home/user/atuin", "~/bin"])]
    #[case::single_quotes(r#"'exec agent "$SESSION"'"#, &[r#"exec agent "$SESSION""#])]
    #[case::escaped(r#"\$NAME "\$NAME" "\~" $$NAME"#, &["$NAME", "$NAME", r"\~", "$NAME"])]
    #[case::boundaries(r#""$NAME"backup $NAME"backup" $NAME\backup"#, &["atuinbackup"; 3])]
    #[case::braces("${NAME}backup ${UNSET:-backup}", &["atuinbackup", "backup"])]
    #[case::quoted_default(r#"${SCRIPTS:-"/opt/bin"}/agent"#, &["/opt/bin/agent"])]
    #[case::quoted_word(r#""${SCRIPTS:-"/my scripts"}/agent""#, &["/my scripts/agent"])]
    #[case::single_quoted_default(r"${SCRIPTS:-'/my scripts'}/agent", &["/my scripts/agent"])]
    #[case::escaped_default(r"${SCRIPTS:-/my\ scripts}/agent", &["/my scripts/agent"])]
    #[case::unused_default(r#"${NAME:-"other name"}/bin"#, &["atuin/bin"])]
    #[case::escaped_braces(r"$${NAME:-'$HOME'}", &["${NAME:-$HOME}"])]
    #[case::continuations("$NA\\\nME \"$HO\\\nME/bin\"", &["atuin", "/home/user/bin"])]
    #[case::comment("# don't expand $UNSET\nagent '$HOME' # \"", &["agent", "$HOME"])]
    #[case::non_breaking_space("x\u{00a0}#'$HOME'", &["x\u{00a0}#$HOME"])]
    #[case::empty_words(r#"'' "" $EMPTY"#, &[""; 3])]
    #[case::variable_value(r#"$COMMAND "$COMMAND""#, &["echo '$HOME' ~/bin"; 2])]
    fn expands_words(#[case] line: &str, #[case] expected: &[&str]) {
        let env = MockEnv::install();
        env.set("HOME", "/home/user");
        env.set("NAME", "atuin");
        env.set("EMPTY", "");
        env.set("COMMAND", "echo '$HOME' ~/bin");
        assert_eq!(ShellExpanded::expand_words(line).unwrap(), expected);
    }

    #[rstest]
    #[case("agent '")]
    #[case("agent \"")]
    #[case("agent \\")]
    fn rejects_unfinished_words(#[case] line: &str) {
        assert!(matches!(
            ShellExpanded::expand_words(line),
            Err(ExpandWordsError::UnbalancedQuotes)
        ));
    }

    proptest! {
        #[rstest]
        fn plain_lines_split_like_shlex(line in r#"[a-z# '"\\\t日]{0,64}"#) {
            prop_assert_eq!(ShellExpanded::expand_words(&line).ok(), shlex::split(&line));
        }
    }
}
