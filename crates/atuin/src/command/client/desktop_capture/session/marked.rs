//! The marked block that setup keeps in user-edited shell files, such as `~/.profile`: the
//! comment [`MARKER`] and one line that calls `atuin`.
//!
//! The functions work on bytes, because the user's file may be in any encoding. The markers and
//! the lines that setup matches are ASCII.

use std::iter::Peekable;
use std::ops::Range;
use std::slice::SplitInclusive;

use super::exec::{ExecPlacement, exec_without_grammar, statement_before_exec};
use super::syntax::{LOGIN_SUBCOMMAND, MARKER};

/// The syntax of a file that holds a block, which decides where the block goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Syntax {
    /// `sh` and the shells that read its syntax, such as Bash and Zsh.
    Sh,
    Nu,
}

impl Syntax {
    /// Where setup's block goes in `text`, a file of this syntax.
    fn exec_placement(self, text: &[u8]) -> ExecPlacement {
        match self {
            Self::Sh => statement_before_exec(text),
            Self::Nu => exec_without_grammar(text),
        }
    }
}

/// A file's content with setup's block, from [`with_line`].
pub struct Placed {
    pub text: Vec<u8>,
    pub placement: Placement,
}

/// Where [`with_line`] put the block, relative to an `exec` that replaces the shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// The block runs before the first `exec` of the file that replaces the shell, or the file
    /// doesn't replace the shell.
    BeforeAnyExec,
    /// The block comes after an `exec` that replaces the shell, because setup couldn't tell where
    /// the statement of the `exec` starts.
    ///
    /// The sessions that the `exec` starts don't run the block.
    AfterExec,
}

/// `existing` with one block that holds `line`, in place of setup's earlier blocks.
///
/// The block goes at the end, after a blank line, so that it runs with what the rest of the file
/// sets. In a file of `sh` whose statement replaces the shell with `exec`, such as the
/// `exec sway` of a console login, the block goes before that statement instead, followed by a
/// blank line.
///
/// When setup can't tell where that statement starts, the block goes at the end, and a block
/// that holds `line` stays where the file has it, because the user may have moved the block
/// above the `exec`. Setup can't tell that for any `exec` of a file of Nushell.
pub fn with_line(existing: &[u8], line: &str, syntax: Syntax) -> Placed {
    let mut updated = without_line(existing);
    let before_exec = syntax.exec_placement(&updated);
    let placement = match before_exec {
        ExecPlacement::Before(at) => {
            let mut text = Vec::with_capacity(updated.len() + MARKER.len() + line.len() + 3);
            text.extend_from_slice(&updated[..at]);
            push_block(&mut text, line);
            text.push(b'\n');
            text.extend_from_slice(&updated[at..]);
            return Placed {
                text,
                placement: Placement::BeforeAnyExec,
            };
        }
        ExecPlacement::Unknown { exec_line } => {
            if let Some(placement) = current_block_placement(existing, line, exec_line) {
                return Placed {
                    text: existing.to_vec(),
                    placement,
                };
            }
            Placement::AfterExec
        }
        ExecPlacement::NoExec => Placement::BeforeAnyExec,
    };
    updated.reserve(MARKER.len() + line.len() + 4);
    match updated.last() {
        None => {}
        Some(b'\n') => updated.push(b'\n'),
        Some(_) => updated.extend_from_slice(b"\n\n"),
    }
    push_block(&mut updated, line);
    Placed {
        text: updated,
        placement,
    }
}

/// Appends `MARKER` and `line`, each terminated by a newline, to `out`.
fn push_block(out: &mut Vec<u8>, line: &str) {
    out.extend_from_slice(MARKER.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(line.as_bytes());
    out.push(b'\n');
}

/// Returns the placement of setup's block in `text` relative to `exec_line`.
///
/// Returns `None` unless `text` contains a single block from setup whose call matches `line`.
/// `exec_line` is the byte offset of the first `exec` line after setup's block is removed from
/// `text`.
fn current_block_placement(text: &[u8], line: &str, exec_line: usize) -> Option<Placement> {
    let mut found = spans(text);
    let span = found.next()?;
    if found.next().is_some() {
        return None;
    }
    let mut block = lines(&text[span.range.start..span.range.end]);
    let is_current =
        block.next().is_some_and(|marker| marker.trim_ascii_end() == MARKER.as_bytes())
            && block.next().is_some_and(|call| call.trim_ascii_end() == line.as_bytes());
    if !is_current {
        return None;
    }
    Some(if span.range.start <= exec_line {
        Placement::BeforeAnyExec
    } else {
        Placement::AfterExec
    })
}

/// `existing` without setup's blocks, as it was before setup added them.
///
/// The blank line that setup added next to a block goes with the block.
pub fn without_line(existing: &[u8]) -> Vec<u8> {
    let mut updated = Vec::with_capacity(existing.len());
    let mut kept_from = 0;
    for Span {
        range,
        added_blank_line,
    } in spans(existing)
    {
        updated.extend_from_slice(&existing[kept_from..range.start]);
        kept_from = range.end;
        if !added_blank_line {
            continue;
        }
        let after = &existing[range.end..];
        if after.starts_with(b"\n") || after.starts_with(b"\r\n") {
            // The blank line between a block before an `exec` and the statement.
            kept_from += if after[0] == b'\r' {
                2
            } else {
                1
            };
        } else if range.end == existing.len() {
            // The blank line before a block at the end.
            pop_trailing_blank_line(&mut updated);
        }
    }
    updated.extend_from_slice(&existing[kept_from..]);
    updated
}

/// Removes one trailing blank line that precedes a removed block at the end of the file, handling
/// both LF and CRLF endings.
fn pop_trailing_blank_line(updated: &mut Vec<u8>) {
    if updated.ends_with(b"\n\r\n") || updated == b"\r\n" {
        updated.truncate(updated.len() - 2);
    } else if updated.ends_with(b"\n\n") || updated.ends_with(b"\r\n\n") || updated == b"\n" {
        updated.pop();
    }
}

/// What setup wrote in a file, and that removal takes out.
pub(super) struct Span {
    range: Range<usize>,
    /// Whether setup added a blank line next to the span, which goes with the span.
    added_blank_line: bool,
}

type ByteLines<'a> = SplitInclusive<'a, u8, fn(&u8) -> bool>;

/// The lines of `text`, each with its newline.
fn lines(text: &[u8]) -> ByteLines<'_> {
    text.split_inclusive(|byte| *byte == b'\n')
}

/// Lazy iterator over setup's marked blocks in a file.
pub(super) struct Spans<'a> {
    lines: Peekable<ByteLines<'a>>,
    offset: usize,
}

impl Iterator for Spans<'_> {
    type Item = Span;

    fn next(&mut self) -> Option<Self::Item> {
        while let Some(line) = self.lines.next() {
            let start = self.offset;
            self.offset += line.len();
            if !is_marker(line) {
                continue;
            }
            let with_call = self.lines.peek().is_some_and(|next| is_setups_call_line(next));
            if with_call {
                self.offset += self.lines.next().map_or(0, <[u8]>::len);
            }
            return Some(Span {
                range: start..self.offset,
                added_blank_line: with_call,
            });
        }
        None
    }
}

/// Yields setup's marked blocks in `text`.
///
/// Each block holds a marker line and, when the following line is setup's call, that line as well.
/// A line of the user's after a marker stays outside the block, and so does any blank line next
/// to a marker without a call.
pub(super) fn spans(text: &[u8]) -> Spans<'_> {
    Spans {
        lines: lines(text).peekable(),
        offset: 0,
    }
}

fn is_marker(line: &[u8]) -> bool {
    line.trim_ascii_end() == MARKER.as_bytes()
}

/// Whether `line`, which follows a marker, is a call that setup wrote. A line that the user
/// commented out is the user's.
fn is_setups_call_line(line: &[u8]) -> bool {
    let line = line.trim_ascii();
    if line.starts_with(b"#") {
        return false;
    }
    let call = LOGIN_SUBCOMMAND.as_bytes();
    line.windows(call.len()).any(|window| window == call)
}

#[cfg(test)]
mod tests;
