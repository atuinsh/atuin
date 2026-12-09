//! Reducing a prompt to the text that the user wrote in conversation.

use std::borrow::Cow;
use std::collections::HashMap;

/// The longest conversational text, in characters, that still counts as the user talking.
const PASTE_MAX: usize = 2000;

/// The prompt with code fences, `<tag>…</tag>` blocks and `>` quote lines removed.
///
/// Returns `None` if more than 2000 characters of the prompt remain, because that is a paste.
pub fn conversational_text(text: &str) -> Option<String> {
    let without_tags = without_tag_blocks(text);
    let mut out = String::with_capacity(without_tags.len());
    let mut in_fence = false;

    for line in without_tags.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }

        let is_leading_blank = out.is_empty() && trimmed.is_empty();
        if in_fence || trimmed.starts_with('>') || is_leading_blank {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(trimmed.trim_end());
    }

    out.truncate(out.trim_end().len());
    (out.chars().nth(PASTE_MAX).is_none()).then_some(out)
}

/// Removes every `<tag>…</tag>` block. A `<` that doesn't open a closed block is removed alone.
fn without_tag_blocks(text: &str) -> Cow<'_, str> {
    if !text.contains('<') {
        return Cow::Borrowed(text);
    }

    let closings = ClosingTags::scan(text);
    let mut tag_ends = TagEnds::new(text);
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    while let Some(offset) = text[copied..].find('<') {
        let open = copied + offset;
        out.push_str(&text[copied..open]);
        copied = closings.block_end(text, open, &mut tag_ends).unwrap_or(open + 1);
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

/// The characters that a tag name can contain.
fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

/// The start of every `</name>` in a text, by name, in ascending order.
struct ClosingTags<'a> {
    starts: HashMap<&'a str, Vec<usize>>,
}

impl<'a> ClosingTags<'a> {
    fn scan(text: &'a str) -> Self {
        let mut starts: HashMap<&str, Vec<usize>> = HashMap::new();
        for (start, _) in text.match_indices("</") {
            let after = &text[start + 2..];
            let name_len = after.find(|c| !is_name_char(c)).unwrap_or(after.len());
            if after[name_len..].starts_with('>') && name_len > 0 {
                starts.entry(&after[..name_len]).or_default().push(start);
            }
        }
        Self { starts }
    }

    /// The offset just past the block that opens at `open`, which is the offset of a `<`.
    fn block_end(&self, text: &str, open: usize, tag_ends: &mut TagEnds) -> Option<usize> {
        let after = &text[open + 1..];
        let name_len = after.find(|c| !is_name_char(c)).unwrap_or(after.len());
        let name = &after[..name_len];
        if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
            return None;
        }

        let body_start = tag_ends.next_after(open + 1)? + 1;
        let starts = self.starts.get(name)?;
        let closing = starts[starts.partition_point(|&start| start < body_start)..].first()?;
        Some(closing + "</>".len() + name.len())
    }
}

/// Finds the `>` that ends a tag, scanning each part of the text at most once.
struct TagEnds<'a> {
    text: &'a str,
    /// The offset of the last `>` that was found, or `None` once the text has no more.
    found: Option<usize>,
    exhausted: bool,
}

impl<'a> TagEnds<'a> {
    const fn new(text: &'a str) -> Self {
        Self {
            text,
            found: None,
            exhausted: false,
        }
    }

    /// The offset of the first `>` at or after `from`. Callers pass ascending offsets.
    fn next_after(&mut self, from: usize) -> Option<usize> {
        if self.exhausted {
            return None;
        }
        if let Some(found) = self.found.filter(|&found| found >= from) {
            return Some(found);
        }
        self.found = self.text[from..].find('>').map(|offset| from + offset);
        self.exhausted = self.found.is_none();
        self.found
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use rstest::rstest;

    use super::{conversational_text, without_tag_blocks};

    #[rstest]
    #[case::fence("before\n```rust\nlet x = 1;\n```\nafter", Some("before\nafter"))]
    #[case::unclosed_fence("before\n```\nlet x = 1;", Some("before"))]
    #[case::tag_block("hi <system-reminder>\nbe nice\n</system-reminder>there", Some("hi there"))]
    #[case::quote_lines("> quoted\nmine\n  > indented quote", Some("mine"))]
    #[case::generics("a Vec<String> here", Some("a VecString> here"))]
    #[case::plain("  just text  ", Some("just text"))]
    fn conversational_text_cases(#[case] input: &str, #[case] expected: Option<&str>) {
        assert_eq!(conversational_text(input).as_deref(), expected);
    }

    #[rstest]
    #[case::at_limit(2000, true)]
    #[case::over_limit(2001, false)]
    fn paste_limit(#[case] chars: usize, #[case] kept: bool) {
        assert_eq!(conversational_text(&"a".repeat(chars)).is_some(), kept);
    }

    #[rstest]
    fn long_fenced_paste_leaves_the_conversation() {
        let input = format!("why?\n```\n{}\n```", "x".repeat(5000));
        assert_eq!(conversational_text(&input).as_deref(), Some("why?"));
    }

    #[rstest]
    #[case::nested_names("<a><b>x</b></a>y", "y")]
    #[case::closing_before_open("</a>x<a>y</a>z", "/a>xz")]
    #[case::other_name_closes("<a>x</b>", "a>x/b>")]
    #[case::second_block_after_unclosed("<p <a>x</a>", "p ")]
    fn tag_block_cases(#[case] input: &str, #[case] expected: &str) {
        assert_eq!(without_tag_blocks(input), expected);
    }

    fn distinct_stripped_tags() -> String {
        (0..20_000).fold(String::new(), |mut out, index| {
            let _ = write!(out, "t{index} ");
            out
        })
    }

    fn distinct_unclosed_tags() -> String {
        (0..20_000).fold(String::new(), |mut out, index| {
            let _ = write!(out, "<t{index} ");
            out
        })
    }

    #[rstest]
    #[case::unclosed_names("<a ".repeat(100_000), "a ".repeat(100_000))]
    #[case::distinct_names(distinct_unclosed_tags(), distinct_stripped_tags())]
    #[case::no_tag_end("<".repeat(200_000), String::new())]
    fn many_unclosed_tags_are_stripped_alone(#[case] input: String, #[case] expected: String) {
        assert_eq!(without_tag_blocks(&input), expected);
    }
}
