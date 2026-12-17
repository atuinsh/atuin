//! Line-by-line changelog across the snapshots of a segment, for `atuin_desktop_read` with
//! `snapshot: "changes"`.

use std::fmt::{self, Write as _};
use std::mem;
use std::num::NonZeroU64;

use atuin_common::time::UnixMillisDisplay;
use atuin_daemon::grpc::desktop_capture::pb::{self, Segment};
use atuin_daemon::{DesktopCaptureClient, SnapshotsBudget};
use imara_diff::{Algorithm, Diff, InternedInput, TokenSource};
use jiff::tz::TimeZone;
use uuid::Uuid;

use super::MAX_BYTES;
use crate::tools::desktop::{RpcError, SegmentLine};

/// The most changed lines that a read of changes shows for one snapshot.
const MAX_CHANGED_LINES: usize = 60;

/// The most characters of one changed line that a read of changes shows.
const MAX_LINE_CHARS: usize = 300;

/// The most snapshots that a read of changes reads.
const MAX_CHANGE_SNAPSHOTS: usize = 64;

/// The most bytes of snapshot text that a read of changes reads together. The log names the
/// snapshots past this budget as left out.
const MAX_CHANGE_TEXT_BYTES: NonZeroU64 = NonZeroU64::new(8 * MAX_BYTES.get()).unwrap();

/// The most snapshots that a cut read of changes names as left out.
const MAX_LEFT_OUT: usize = 100;

/// The most removed lines that one change shows.
///
/// A change that removes more lines only counts them, because the earlier snapshots show them. For
/// example, a switch to another page removes every line of the page before.
const MAX_REMOVED_LINES: usize = 8;

/// Initial output buffer capacity for a [`ChangeLog`].
const INITIAL_LOG_CAPACITY: usize = 4 * 1024;

/// Lists the snapshots of the segment that `id` names, each with the lines that changed since
/// the snapshot before it. `id` names the segment or one of its snapshots.
pub(super) async fn changes(
    mut client: DesktopCaptureClient,
    id: Uuid,
    tz: &TimeZone,
) -> Result<String, RpcError> {
    let listing = client.list_snapshots(id).await.map_err(|source| RpcError::Daemon {
        action: "Listing the snapshots",
        source,
    })?;
    let mut snapshots = listing.snapshots;
    snapshots.retain(|snapshot| !snapshot.same_as_previous);
    if snapshots.is_empty() {
        return Ok(empty_segment_log(listing.segment.as_ref(), tz));
    }
    let wanted = &snapshots[..snapshots.len().min(MAX_CHANGE_SNAPSHOTS)];
    let budget = SnapshotsBudget {
        per_text: Some(MAX_BYTES),
        total: MAX_CHANGE_TEXT_BYTES,
    };
    let read = client.read_listed_snapshots(id, wanted, budget).await.map_err(|source| {
        RpcError::Daemon {
            action: "Reading the snapshots",
            source,
        }
    })?;
    Ok(change_log(listing.segment.as_ref(), &snapshots, wanted.len(), &read, tz))
}

/// Builds the changelog of `snapshots` from `read`, the daemon's read of the first `requested`
/// of them.
///
/// The daemon returns texts in the order of `snapshots`. It skips damaged or missing records and
/// stops early when it reaches the total byte budget.
fn change_log(
    segment: Option<&Segment>,
    snapshots: &[pb::Snapshot],
    requested: usize,
    read: &pb::ReadSnapshotsReply,
    tz: &TimeZone,
) -> String {
    // Each text is matched to its snapshot by `record_id` with a forward cursor, so that every
    // text keeps the metadata of its own snapshot and `cut` names only later snapshots.
    let mut log = ChangeLog::new(segment, tz.clone());
    let mut next_index = 0;
    for text in &read.texts {
        if log.is_full() {
            break;
        }
        let Some(offset) = snapshots[next_index..]
            .iter()
            .position(|snapshot| snapshot.record_id == text.record_id)
        else {
            continue;
        };
        let index = next_index + offset;
        log.skip(offset);
        log.push(&snapshots[index], SnapshotBody {
            text: &text.text,
            truncated: text.truncated,
        });
        next_index = index + 1;
    }
    if !log.is_full() {
        // The daemon leaves out the last `left_out` snapshots of the request for its budget. The
        // requested snapshots between the last text and those don't have a text because they are
        // damaged.
        let left_out = usize::try_from(read.left_out).unwrap_or(usize::MAX);
        let unread = requested.saturating_sub(next_index).saturating_sub(left_out);
        log.skip_last(unread);
        next_index += unread;
    }
    log.cut(&snapshots[next_index..]);
    log.into_text()
}

/// Formats the response for a segment that does not have any stored snapshots.
fn empty_segment_log(segment: Option<&Segment>, tz: &TimeZone) -> String {
    let mut text = String::with_capacity(256);
    if let Some(segment) = segment {
        let _ = writeln!(text, "{}", SegmentLine { segment, tz });
    }
    text.push_str("No snapshots in this segment.\n");
    text
}

/// A [`TokenSource`] over the lines of a string without trailing `'\n'`.
///
/// Using `split_terminator('\n')` yields zero tokens for an empty string and treats `"a\nb"` and
/// `"a\nb\n"` identically, so adding lines at the end never marks the previous last line as
/// changed.
#[derive(Clone, Copy)]
struct Lines<'a>(&'a str);

impl<'a> TokenSource for Lines<'a> {
    type Token = &'a str;
    type Tokenizer = std::str::SplitTerminator<'a, char>;

    fn tokenize(&self) -> Self::Tokenizer {
        self.0.split_terminator('\n')
    }

    fn estimate_tokens(&self) -> u32 {
        u32::try_from(self.0.len() / 40 + 1).unwrap_or(u32::MAX)
    }
}

/// The text and truncation flag of one snapshot processed by [`ChangeLog`].
#[derive(Clone, Copy)]
struct SnapshotBody<'a> {
    text: &'a str,
    truncated: bool,
}

/// The text of a read of changes: the segment's line, then each snapshot with the lines that it
/// changed, up to about [`MAX_BYTES`].
struct ChangeLog<'a> {
    text: String,
    tz: TimeZone,
    /// The previous snapshot that was pushed into the log.
    before: Option<SnapshotBody<'a>>,
    /// Reused across consecutive snapshots so each snapshot is tokenized and interned once.
    input: InternedInput<&'a str>,
    /// Reused across consecutive snapshots to avoid reallocating diff buffers.
    diff: Diff,
}

impl<'a> ChangeLog<'a> {
    fn new(segment: Option<&Segment>, tz: TimeZone) -> Self {
        let mut text = String::with_capacity(INITIAL_LOG_CAPACITY);
        if let Some(segment) = segment {
            let _ = writeln!(text, "{}", SegmentLine { segment, tz: &tz });
        }
        text.push_str(
            "Each snapshot lists the lines that it removed (-) and added (+) since the snapshot \
             before it.\n",
        );
        Self {
            text,
            tz,
            before: None,
            input: InternedInput::default(),
            diff: Diff::default(),
        }
    }

    /// Returns whether the log has reached its limit. A full log doesn't take more snapshots.
    fn is_full(&self) -> bool {
        self.text.len() >= usize::try_from(MAX_BYTES.get()).unwrap_or(usize::MAX)
    }

    /// Notes that `count` snapshots before the next one couldn't be read, when there are any.
    fn skip(&mut self, count: usize) {
        let unread = if count == 1 {
            "snapshot's"
        } else {
            "snapshots'"
        };
        self.note_unread(
            count,
            format_args!(" The changes of the next snapshot include the unread {unread} changes."),
        );
    }

    /// Notes that `count` snapshots after the last one in the log couldn't be read, when there
    /// are any.
    fn skip_last(&mut self, count: usize) {
        self.note_unread(count, "");
    }

    /// Notes that `count` snapshots couldn't be read, followed by `consequence`, when there are
    /// any.
    fn note_unread(&mut self, count: usize, consequence: impl fmt::Display) {
        let snapshots = match count {
            0 => return,
            1 => "snapshot",
            _ => "snapshots",
        };
        let _ = writeln!(self.text, "\n{count} {snapshots} here couldn't be read.{consequence}");
    }

    /// Ends the log with the ids of `left_out`, the later snapshots that it leaves out, when
    /// there are any.
    fn cut(&mut self, left_out: &[pb::Snapshot]) {
        if left_out.is_empty() {
            return;
        }
        self.text.push_str(
            "\nThe list reached its limit and left out these later snapshots. Read one by passing \
             its id as snapshot:\n",
        );
        for snapshot in left_out.iter().take(MAX_LEFT_OUT) {
            let at = UnixMillisDisplay::clock_seconds(snapshot.at_ms, &self.tz);
            let _ = writeln!(self.text, "{} at {at}", snapshot.record_id);
        }
        if let Some(more) = left_out.len().checked_sub(MAX_LEFT_OUT).filter(|&more| more > 0) {
            let _ = writeln!(
                self.text,
                "… and {more} more. Snapshot \"latest\" reads the last of them."
            );
        }
    }

    /// Adds `snapshot`, whose content is `body`, with the lines that changed since the snapshot
    /// before it.
    ///
    /// A snapshot whose text matches the previous snapshot is skipped unless either snapshot was
    /// truncated, in which case the change may lie inside the elided middle.
    fn push(&mut self, snapshot: &pb::Snapshot, body: SnapshotBody<'a>) {
        let heading = SnapshotHeading {
            snapshot,
            tz: &self.tz,
            truncated: body.truncated,
        };
        let Some(prev) = self.before else {
            self.input.update_after(Lines(body.text).tokenize());
            let lines = self.input.after.len();
            let _ = writeln!(
                self.text,
                "{heading} the first, with {lines} lines. Read it with snapshot \"first\"."
            );
            self.before = Some(body);
            return;
        };

        let either_truncated = prev.truncated || body.truncated;
        if prev.text == body.text {
            if either_truncated {
                let _ = writeln!(
                    self.text,
                    "{heading}\n(changed inside the elided middle; read this snapshot directly)"
                );
                self.before = Some(body);
            }
            return;
        }

        // Move the previous snapshot's interned tokens into `before` and intern `body.text` once.
        mem::swap(&mut self.input.before, &mut self.input.after);
        self.input.update_after(Lines(body.text).tokenize());
        self.before = Some(body);

        let line_identical = self.input.before == self.input.after;
        if !line_identical {
            self.diff.compute_with(
                Algorithm::Histogram,
                &self.input.before,
                &self.input.after,
                self.input.interner.num_tokens(),
            );
            self.diff.postprocess_lines(&self.input);
        }

        let changes = Changes {
            input: &self.input,
            diff: &self.diff,
        };
        if line_identical || changes.is_empty() {
            if either_truncated {
                let _ = writeln!(
                    self.text,
                    "{heading}\n(changed inside the elided middle; read this snapshot directly)"
                );
            }
            return;
        }
        let _ = write!(self.text, "{heading}\n{changes}");
    }

    fn into_text(self) -> String {
        self.text
    }
}

/// The line that starts a snapshot of a [`ChangeLog`]: its id, its time, and what triggered it.
struct SnapshotHeading<'a> {
    snapshot: &'a pb::Snapshot,
    tz: &'a TimeZone,
    truncated: bool,
}

impl fmt::Display for SnapshotHeading<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pb::Snapshot {
            record_id,
            at_ms,
            trigger,
            ..
        } = self.snapshot;
        let at = UnixMillisDisplay::clock_seconds(*at_ms, self.tz);
        let trigger = if trigger.is_empty() {
            "appeared"
        } else {
            trigger
        };
        if self.truncated {
            write!(f, "\nSnapshot {record_id} at {at} ({trigger}, cut to 32 KiB):")
        } else {
            write!(f, "\nSnapshot {record_id} at {at} ({trigger}):")
        }
    }
}

/// The lines that one text removed from another and added to it, at most
/// [`MAX_CHANGED_LINES`] of them.
struct Changes<'a> {
    input: &'a InternedInput<&'a str>,
    diff: &'a Diff,
}

impl Changes<'_> {
    fn is_empty(&self) -> bool {
        self.diff.hunks().next().is_none()
    }
}

impl fmt::Display for Changes<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { input, diff } = *self;
        let mut shown_lines = 0;
        let mut omitted_lines = 0;
        for hunk in diff.hunks() {
            let removed = &input.before[hunk.before.start as usize..hunk.before.end as usize];
            let added = &input.after[hunk.after.start as usize..hunk.after.end as usize];
            if shown_lines >= MAX_CHANGED_LINES {
                omitted_lines += removed.len() + added.len();
                continue;
            }
            let shown_removed = if removed.len() > MAX_REMOVED_LINES {
                writeln!(f, "- ({} lines that the snapshots before show)", removed.len())?;
                shown_lines += 1;
                &[][..]
            } else {
                removed
            };
            let remaining = MAX_CHANGED_LINES - shown_lines;
            let total = shown_removed.len() + added.len();
            let lines = shown_removed
                .iter()
                .map(|&token| ('-', token))
                .chain(added.iter().map(|&token| ('+', token)));
            for (sign, token) in lines.take(remaining) {
                let line = input.interner[token];
                match line.char_indices().nth(MAX_LINE_CHARS) {
                    Some((cut, _)) => writeln!(f, "{sign} {}…", &line[..cut])?,
                    None => writeln!(f, "{sign} {line}")?,
                }
                shown_lines += 1;
            }
            omitted_lines += total.saturating_sub(remaining);
        }
        if omitted_lines > 0 {
            writeln!(f, "… and {omitted_lines} more changed lines")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    struct DiffResult {
        text: String,
        empty: bool,
    }

    fn diff_pair(before: &str, after: &str) -> DiffResult {
        let input = InternedInput::new(Lines(before), Lines(after));
        let mut diff = Diff::compute(Algorithm::Histogram, &input);
        diff.postprocess_lines(&input);
        let changes = Changes {
            input: &input,
            diff: &diff,
        };
        DiffResult {
            text: changes.to_string(),
            empty: changes.is_empty(),
        }
    }

    fn body(text: &str) -> SnapshotBody<'_> {
        SnapshotBody {
            text,
            truncated: false,
        }
    }

    fn truncated_body(text: &str) -> SnapshotBody<'_> {
        SnapshotBody {
            text,
            truncated: true,
        }
    }

    #[rstest]
    #[case::toggle(
        "Power\n[ ] Show Battery Percentage\nPerformance\n",
        "Power\n[x] Show Battery Percentage\nPerformance\n",
        "- [ ] Show Battery Percentage\n+ [x] Show Battery Percentage\n"
    )]
    #[case::no_newline_at_the_end("a\nb", "a\nc", "- b\n+ c\n")]
    #[case::appended("log1\nlog2", "log1\nlog2\nlog3", "+ log3\n")]
    #[case::same("a\nb", "a\nb", "")]
    #[case::trailing_newline_difference("a\nb", "a\nb\n", "")]
    #[case::from_empty("", "hello", "+ hello\n")]
    #[case::to_empty("hello", "", "- hello\n")]
    #[case::page_switch(
        "1\n2\n3\n4\n5\n6\n7\n8\n9\n",
        "other page\n",
        "- (9 lines that the snapshots before show)\n+ other page\n"
    )]
    fn changes_list_removed_and_added_lines(
        #[case] before: &str,
        #[case] after: &str,
        #[case] expected: &str,
    ) {
        let result = diff_pair(before, after);
        assert_eq!(result.text, expected);
        assert_eq!(result.empty, expected.is_empty());
    }

    #[rstest]
    fn changes_stop_at_the_limit() {
        let after: String = (0..MAX_CHANGED_LINES + 5).map(|i| format!("{i}\n")).collect();
        let result = diff_pair("", &after);
        assert_eq!(result.text.lines().count(), MAX_CHANGED_LINES + 1);
        assert!(result.text.ends_with("… and 5 more changed lines\n"));
    }

    /// A large removed block that arrives after the changed-line cap is counted by its full line
    /// count instead of as a single collapsed summary line.
    #[rstest]
    fn large_removed_block_past_the_limit_counts_every_removed_line() {
        let shared = "keep\n";
        let removed_block: String = (0..20).map(|i| format!("old {i}\n")).collect();
        let added_block: String = (0..MAX_CHANGED_LINES).map(|i| format!("new {i}\n")).collect();
        let before = format!("{shared}{removed_block}");
        let after = format!("{added_block}{shared}");

        let result = diff_pair(&before, &after);
        assert!(result.text.ends_with("… and 20 more changed lines\n"), "{}", result.text);
    }

    const START_MS: i64 = 1_700_000_000_000;

    fn snapshot(record: u8, trigger: &str) -> pb::Snapshot {
        pb::Snapshot {
            record_id: format!("018f0000-0000-7000-8000-00000000000{record}"),
            at_ms: START_MS + i64::from(record) * 1000,
            trigger: trigger.to_owned(),
            ..pb::Snapshot::default()
        }
    }

    #[rstest]
    fn a_change_log_counts_the_first_snapshot_and_leaves_out_unchanged_ones() {
        let mut log = ChangeLog::new(None, TimeZone::UTC);
        log.push(&snapshot(1, ""), body("a\nb"));
        log.push(&snapshot(2, "polled"), body("a\nb\n"));
        log.push(&snapshot(3, "focused"), body("a\nc"));

        assert!(!log.is_full());
        assert_eq!(
            log.into_text(),
            "Each snapshot lists the lines that it removed (-) and added (+) since the snapshot \
             before it.\n\nSnapshot 018f0000-0000-7000-8000-000000000001 at 22:13:21 (appeared): \
             the first, with 2 lines. Read it with snapshot \"first\".\n\nSnapshot \
             018f0000-0000-7000-8000-000000000003 at 22:13:23 (focused):\n- b\n+ c\n"
        );
    }

    #[rstest]
    fn empty_first_snapshot_has_zero_lines_and_no_phantom_removal() {
        let mut log = ChangeLog::new(None, TimeZone::UTC);
        log.push(&snapshot(1, ""), body(""));
        log.push(&snapshot(2, "edited"), body("hello"));

        let text = log.into_text();
        assert!(text.contains("the first, with 0 lines."), "{text}");
        assert!(text.ends_with("+ hello\n"), "{text}");
        assert!(!text.contains("\n- \n"), "{text}");
    }

    #[rstest]
    fn truncated_snapshots_with_identical_visible_ends_note_elided_change() {
        let mut log = ChangeLog::new(None, TimeZone::UTC);
        log.push(&snapshot(1, ""), truncated_body("head\n[…]\ntail"));
        log.push(&snapshot(2, "edited"), truncated_body("head\n[…]\ntail"));
        log.push(&snapshot(3, "edited"), truncated_body("head\n[…]\ntail2"));

        let text = log.into_text();
        assert!(text.contains("(appeared, cut to 32 KiB): the first, with 3 lines."), "{text}");
        assert!(
            text.contains(
                "Snapshot 018f0000-0000-7000-8000-000000000002 at 22:13:22 (edited, cut to 32 \
                 KiB):\n(changed inside the elided middle; read this snapshot directly)\n"
            ),
            "{text}"
        );
        assert!(text.ends_with("- tail\n+ tail2\n"), "{text}");
    }

    #[rstest]
    fn empty_segment_listing_says_there_are_no_snapshots() {
        assert_eq!(empty_segment_log(None, &TimeZone::UTC), "No snapshots in this segment.\n");
    }

    #[rstest]
    fn a_change_log_fills_up_and_says_where_it_was_cut() {
        let page = |name: &str| -> String {
            (0..MAX_CHANGED_LINES)
                .map(|line| format!("{name} {line} {}\n", "x".repeat(MAX_LINE_CHARS)))
                .collect()
        };
        let one = page("one");
        let two = page("two");
        let mut log = ChangeLog::new(None, TimeZone::UTC);
        log.push(&snapshot(1, ""), body(""));
        log.push(&snapshot(2, ""), body(&one));
        assert!(!log.is_full());
        log.push(&snapshot(3, ""), body(&two));
        assert!(log.is_full());

        log.cut(&[snapshot(4, ""), snapshot(5, "")]);

        let text = log.into_text();
        assert!(
            text.ends_with(
                "\nThe list reached its limit and left out these later snapshots. Read one by \
                 passing its id as snapshot:\n018f0000-0000-7000-8000-000000000004 at \
                 22:13:24\n018f0000-0000-7000-8000-000000000005 at 22:13:25\n"
            ),
            "{text}"
        );
    }

    /// A cut that leaves out more snapshots than it names counts the rest.
    #[rstest]
    fn a_cut_counts_the_snapshots_that_it_does_not_name() {
        let left_out: Vec<_> = (0..MAX_LEFT_OUT + 3).map(|_| snapshot(4, "")).collect();
        let mut log = ChangeLog::new(None, TimeZone::UTC);

        log.cut(&left_out);

        let text = log.into_text();
        assert_eq!(text.matches("018f0000-0000-7000-8000-000000000004").count(), MAX_LEFT_OUT);
        assert!(text.ends_with("… and 3 more. Snapshot \"latest\" reads the last of them.\n"));
    }

    /// A note of snapshots that couldn't be read agrees in number with its count.
    #[rstest]
    #[case::one(
        1,
        "1 snapshot here couldn't be read. The changes of the next snapshot include the unread \
         snapshot's changes."
    )]
    #[case::two(
        2,
        "2 snapshots here couldn't be read. The changes of the next snapshot include the unread \
         snapshots' changes."
    )]
    fn a_skip_note_agrees_with_its_count(#[case] count: usize, #[case] note: &str) {
        let mut log = ChangeLog::new(None, TimeZone::UTC);
        let before = log.text.len();

        log.skip(count);

        assert_eq!(log.text[before..], format!("\n{note}\n"));
    }

    /// A log that left nothing out says nothing about a cut.
    #[rstest]
    fn a_log_without_a_cut_says_nothing_about_one() {
        let mut log = ChangeLog::new(None, TimeZone::UTC);
        log.push(&snapshot(1, ""), body("a"));

        let before = log.text.clone();
        log.cut(&[]);

        assert_eq!(log.into_text(), before);
    }

    /// Reusing `InternedInput` across three or more distinct snapshots, including returning to a
    /// prior state and crossing a `line_identical` transition, preserves exact diffs.
    #[rstest]
    fn multi_round_interned_input_reuse_handles_reverts_and_line_identical_transitions() {
        let mut log = ChangeLog::new(None, TimeZone::UTC);
        log.push(&snapshot(1, ""), body("a\nb"));
        log.push(&snapshot(2, "edited"), body("a\nx\nb"));
        log.push(&snapshot(3, "reverted"), body("a\nb"));
        log.push(&snapshot(4, "edited"), body("a\nc"));
        // Differs in raw bytes (trailing newline) while having identical line tokens.
        log.push(&snapshot(5, "polled"), body("a\nc\n"));
        log.push(&snapshot(6, "edited"), body("a\nd"));

        assert_eq!(
            log.into_text(),
            "Each snapshot lists the lines that it removed (-) and added (+) since the snapshot \
             before it.\n\nSnapshot 018f0000-0000-7000-8000-000000000001 at 22:13:21 (appeared): \
             the first, with 2 lines. Read it with snapshot \"first\".\n\nSnapshot \
             018f0000-0000-7000-8000-000000000002 at 22:13:22 (edited):\n+ x\n\nSnapshot \
             018f0000-0000-7000-8000-000000000003 at 22:13:23 (reverted):\n- x\n\nSnapshot \
             018f0000-0000-7000-8000-000000000004 at 22:13:24 (edited):\n- b\n+ c\n\nSnapshot \
             018f0000-0000-7000-8000-000000000006 at 22:13:26 (edited):\n- c\n+ d\n"
        );
    }

    fn text(snapshot: &pb::Snapshot, text: &str) -> pb::SnapshotText {
        pb::SnapshotText {
            record_id: snapshot.record_id.clone(),
            text: text.to_owned(),
            truncated: false,
        }
    }

    /// Texts are matched to their snapshots by `record_id`. A snapshot that the daemon skipped
    /// as damaged is noted as unreadable, and `cut` names the snapshots that the daemon left out
    /// for its budget or that the read didn't request.
    #[rstest]
    #[case::damaged_before_the_budget_cut(
        5,
        1,
        "\n1 snapshot here couldn't be read.\n\nThe list reached its limit and left out these \
         later snapshots. Read one by passing its id as \
         snapshot:\n018f0000-0000-7000-8000-000000000005 at 22:13:25\n"
    )]
    #[case::damaged_at_the_end(5, 0, "\n2 snapshots here couldn't be read.\n")]
    #[case::cut_by_the_budget(
        5,
        2,
        "\nThe list reached its limit and left out these later snapshots. Read one by passing its \
         id as snapshot:\n018f0000-0000-7000-8000-000000000004 at \
         22:13:24\n018f0000-0000-7000-8000-000000000005 at 22:13:25\n"
    )]
    #[case::damaged_before_the_unrequested(
        4,
        0,
        "\n1 snapshot here couldn't be read.\n\nThe list reached its limit and left out these \
         later snapshots. Read one by passing its id as \
         snapshot:\n018f0000-0000-7000-8000-000000000005 at 22:13:25\n"
    )]
    fn a_change_log_notes_the_snapshots_without_a_text(
        #[case] requested: usize,
        #[case] left_out: u64,
        #[case] after_the_last_text: &str,
    ) {
        let snapshots = [
            snapshot(1, "opened"),
            snapshot(2, "edited"),
            snapshot(3, "focused"),
            snapshot(4, "typed"),
            snapshot(5, "typed"),
        ];
        let read = pb::ReadSnapshotsReply {
            texts: vec![text(&snapshots[0], "line 1"), text(&snapshots[2], "line 1\nline 2")],
            left_out,
        };

        let text = change_log(None, &snapshots, requested, &read, &TimeZone::UTC);

        assert_eq!(
            text,
            format!(
                "Each snapshot lists the lines that it removed (-) and added (+) since the \
                 snapshot before it.\n\nSnapshot 018f0000-0000-7000-8000-000000000001 at 22:13:21 \
                 (opened): the first, with 1 lines. Read it with snapshot \"first\".\n\n1 \
                 snapshot here couldn't be read. The changes of the next snapshot include the \
                 unread snapshot's changes.\n\nSnapshot 018f0000-0000-7000-8000-000000000003 at \
                 22:13:23 (focused):\n+ line 2\n{after_the_last_text}"
            )
        );
    }
}
