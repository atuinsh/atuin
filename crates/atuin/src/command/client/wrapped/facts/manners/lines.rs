//! The lines of a prompt, as the strict rules judge them.

use std::borrow::Cow;

use atuin_common::secrets::{Redactor, contains_secret};
use unicode_segmentation::UnicodeSegmentation as _;

use super::strict::LineWords;
use super::wording::normalize_into;

/// A line of a prompt.
pub struct Line<'a> {
    /// The line, with secrets redacted. A line that holds a secret keeps its text, so that the
    /// strict rules can read the line, but the film never shows the line.
    pub text: Cow<'a, str>,
    pub graphemes: usize,
    /// Whether the film can quote the line, or an excerpt of it.
    pub quotable: bool,
}

impl<'a> Line<'a> {
    /// The line `trimmed`, which has no surrounding whitespace.
    pub fn of(redactor: &Redactor, trimmed: &'a str) -> Self {
        let (text, secret) = if contains_secret(trimmed) {
            (Cow::Borrowed(trimmed), true)
        } else {
            (redactor.redact(trimmed), false)
        };
        let graphemes = text.graphemes(true).count();
        Self {
            text,
            graphemes,
            quotable: !secret,
        }
    }
}

/// The lines of `text` that have content, without surrounding whitespace.
pub fn content_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(str::trim).filter(|line| !line.is_empty())
}

/// Where a prompt stands in its thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// No assistant message comes before the prompt, so the prompt can't react to the agent.
    Initial,
    /// The agent has already taken a turn.
    Later,
}

/// Which totals a prompt counts toward.
#[derive(Debug, Default, Clone, Copy)]
pub struct Qualified {
    pub berated: bool,
    pub kind: bool,
}

/// Which totals count the prompt `text`, because one of its lines qualifies by the strict rules,
/// whether or not the film can quote the line.
///
/// `buf` holds scratch space for the normalized text of a line.
pub fn qualified(redactor: &Redactor, text: &str, buf: &mut String, turn: Turn) -> Qualified {
    let mut found = Qualified::default();
    for trimmed in content_lines(text) {
        // Checking the original text first skips the redaction of lines that can't qualify,
        // because redaction can only remove phrases.
        normalize_into(buf, trimmed);
        let words = LineWords::find(trimmed, buf);
        let berated = !found.berated && words.berated(trimmed, 0, turn).is_ok();
        let kind = !found.kind && words.kind(trimmed, 0).is_ok();
        if !berated && !kind {
            continue;
        }
        let line = Line::of(redactor, trimmed);
        normalize_into(buf, &line.text);
        let words = LineWords::find(&line.text, buf);
        found.berated |= berated && words.berated(&line.text, line.graphemes, turn).is_ok();
        found.kind |= kind && words.kind(&line.text, line.graphemes).is_ok();
        if found.berated && found.kind {
            break;
        }
    }
    found
}
