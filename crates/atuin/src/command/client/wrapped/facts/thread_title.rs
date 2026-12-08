//! Choosing a thread's title from the prompts that the user wrote in it.

use super::prompt_text::conversational_text;

/// The most lines that a prompt can have and still be a title.
const TITLE_MAX_LINES: usize = 3;

/// The most characters that a prompt can have and still be a title.
const TITLE_MAX_CHARS: usize = 300;

/// The starts of lines that compilers, interpreters and loggers print. Rust's panic messages
/// start with `thread '`.
const OUTPUT_PREFIXES: [&str; 6] =
    ["error[", "error:", "warning:", "Traceback", "panicked at", "thread '"];

/// The share of letters, in percent, below which a line looks like pasted output. The share counts
/// the line's characters other than whitespace.
const MIN_LETTER_PERCENT: usize = 50;

/// The title that a thread takes from `prompt`, or `None` if the prompt can't be a title.
///
/// A title is the conversational text of a short prompt: at most [`TITLE_MAX_LINES`] lines and
/// [`TITLE_MAX_CHARS`] characters, with a first line that doesn't look like pasted output. A short
/// paste that reads like prose still becomes a title, because no rule can tell it apart from text
/// that the user typed.
pub fn from_prompt(prompt: &str) -> Option<String> {
    let text = conversational_text(prompt)?;
    let short =
        text.lines().nth(TITLE_MAX_LINES).is_none() && text.chars().nth(TITLE_MAX_CHARS).is_none();
    let typed = short && !looks_pasted(text.lines().next()?);
    typed.then_some(text)
}

/// Whether `line` starts like the output of a compiler, an interpreter or a logger, or consists
/// mostly of characters other than letters.
fn looks_pasted(line: &str) -> bool {
    OUTPUT_PREFIXES.iter().any(|prefix| line.starts_with(prefix))
        || starts_with_location(line)
        || mostly_non_letters(line)
}

/// Whether `line` starts with a file's path and a line number, such as `src/main.rs:42`.
fn starts_with_location(line: &str) -> bool {
    let first_word = line.split_whitespace().next().unwrap_or_default();
    first_word.split_once(':').is_some_and(|(path, after)| {
        path.contains(['/', '.'])
            && path.contains(char::is_alphabetic)
            && after.starts_with(|c: char| c.is_ascii_digit())
    })
}

/// Whether letters make up less than [`MIN_LETTER_PERCENT`] of the characters of `line` other
/// than whitespace.
fn mostly_non_letters(line: &str) -> bool {
    let mut letters = 0;
    let mut visible = 0;
    for c in line.chars().filter(|c| !c.is_whitespace()) {
        visible += 1;
        if c.is_alphabetic() {
            letters += 1;
        }
    }
    letters * 100 < visible * MIN_LETTER_PERCENT
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use rstest::rstest;

    use super::*;

    /// A stack trace of 30 lines and about 1,500 characters, which is far below a paste's length.
    fn trace() -> String {
        let mut trace = "thread 'main' panicked at src/sync/engine.rs:212:14:\n".to_owned();
        for frame in 0..29 {
            let _ = writeln!(
                trace,
                "  {frame:>2}: atuin_client::sync::engine::Engine::push_records::{{closure}}"
            );
        }
        trace
    }

    #[rstest]
    fn a_trace_is_long_for_a_title_and_short_for_a_paste() {
        let trace = trace();
        assert_eq!(trace.lines().count(), 30);
        assert!((1_400..2_000).contains(&trace.chars().count()), "{}", trace.len());
    }

    /// A short prompt that the user typed is a title.
    #[rstest]
    #[case::typed("Refactor the sync engine into smaller crates")]
    #[case::three_lines("Refactor the sync engine.\nKeep the API.\nAdd tests.")]
    #[case::three_hundred_characters(&"a".repeat(300))]
    #[case::error_later_in_the_line("Why does cargo say error: linker not found?")]
    #[case::a_version("bump to 1.2.3")]
    #[case::a_path_without_a_line("look at src/main.rs please")]
    #[case::an_address_and_a_port("127.0.0.1:8080 refuses connections")]
    fn typed_prompts_are_titles(#[case] prompt: &str) {
        assert_eq!(from_prompt(prompt).as_deref(), Some(prompt));
    }

    /// A prompt that is long or that starts like pasted output isn't a title.
    #[rstest]
    #[case::a_trace(&trace())]
    #[case::a_paste_and_a_question(&format!("{}\nwhy does this fail?", trace()))]
    #[case::a_short_paste_and_a_question(
        "error: linker `cc` not found\n  = note: No such file\nwhy does this fail?"
    )]
    #[case::four_lines("Refactor the sync engine.\nKeep the API.\nAdd tests.\nThanks.")]
    #[case::three_hundred_and_one_characters(&"a".repeat(301))]
    #[case::a_rust_error("error[E0308]: mismatched types")]
    #[case::a_warning("warning: unused variable: `x`")]
    #[case::a_python_trace("Traceback (most recent call last):")]
    #[case::a_panic("panicked at 'index out of bounds', src/main.rs:4:5")]
    #[case::a_rust_panic("thread 'main' panicked at src/main.rs:4:5:\nwhy?")]
    #[case::a_location("src/sync/engine.rs:212:14: expected `u64`, found `i64`")]
    #[case::a_relative_location("./build.py:42: SyntaxError")]
    #[case::mostly_symbols(r#"{"id": 42, "ok": true}"#)]
    #[case::addresses("0x7fff5fbff8a8 0x00000001")]
    #[case::empty("")]
    #[case::only_a_code_block("```\nfn main() {}\n```")]
    fn pasted_or_long_prompts_are_not_titles(#[case] prompt: &str) {
        assert_eq!(from_prompt(prompt), None);
    }
}
