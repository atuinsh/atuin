//! Text as glyphs that know their width, role and timing, and the lines that the text wraps into.

use std::mem;
use std::time::Duration;

use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use super::composition::Appearance;
use super::wrap_cursor::WrapCursor;
use crate::command::client::wrapped::player::prose::{Beat, Piece, Prose, Role};
use crate::command::client::wrapped::player::script::Wrap;
use crate::command::client::wrapped::player::timing;

/// The glyph that ends text that [`Text::fit_on_one_line`] cuts.
const ELLIPSIS: &str = "…";

/// What a glyph is to line breaking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlyphKind {
    /// Part of a word.
    Word,
    /// A space, where a line can break.
    Space,
    /// A forced line break, which takes up no columns.
    Newline,
}

/// A grapheme with its layout and timing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Glyph<'a> {
    pub symbol: &'a str,
    pub width: u16,
    pub kind: GlyphKind,
    pub role: Role,
    /// The pause that beats add right before the glyph.
    pub beat: Duration,
    /// When the glyph appears, relative to the start of its segment.
    pub at: Duration,
    /// How the glyph appears, which the clock decides as it times the glyph.
    pub appearance: Appearance,
}

/// Text as glyphs, ready to be timed and laid out.
///
/// The text leaves out graphemes that a terminal cell can't show. For example, it leaves out
/// control characters other than tabs and line breaks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Text<'a> {
    pub glyphs: Vec<Glyph<'a>>,
    /// The pause that beats add after the last glyph.
    pub trailing_beat: Duration,
}

/// One line of wrapped text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line<'t> {
    pub glyphs: &'t [Glyph<'t>],
    pub width: u16,
}

/// The iterator that [`Text::lines`] and [`Text::wrapped_lines`] return.
#[derive(Debug, Clone)]
pub enum Lines<'t> {
    Words(WordLines<'t>),
    Graphemes(GraphemeLines<'t>),
}

/// The lines that break between words.
#[derive(Debug, Clone)]
pub struct WordLines<'t> {
    rest: &'t [Glyph<'t>],
    /// The columns that a line can take up, plus `spacing`, because the last glyph of a line
    /// doesn't take its spacing.
    room: u16,
    spacing: u16,
    /// Whether the next line leaves out its leading spaces, because the line before it broke
    /// without a newline.
    skip_spaces: bool,
}

/// The lines that break between graphemes.
#[derive(Debug, Clone)]
pub struct GraphemeLines<'t> {
    rest: &'t [Glyph<'t>],
    cursor: WrapCursor,
    spacing: u16,
    /// Whether a line has been returned, so that the cursor moves to the row after it.
    started: bool,
}

impl<'a> Glyph<'a> {
    /// Makes a glyph from a grapheme, or returns `None` for a grapheme that a terminal cell can't
    /// show.
    fn new(grapheme: &'a str, role: Role) -> Option<Self> {
        let glyph = |symbol, width, kind| Self {
            symbol,
            width,
            kind,
            role,
            beat: Duration::ZERO,
            at: Duration::ZERO,
            appearance: Appearance::Shown,
        };
        match grapheme {
            "\n" | "\r\n" | "\r" => Some(glyph(grapheme, 0, GlyphKind::Newline)),
            " " | "\t" => Some(glyph(" ", 1, GlyphKind::Space)),
            _ if grapheme.contains(char::is_control) => None,
            _ => {
                let width = u16::try_from(grapheme.width()).unwrap_or(u16::MAX);
                (width > 0).then(|| glyph(grapheme, width, GlyphKind::Word))
            }
        }
    }

    /// The columns that the glyph takes up when the text is on one line.
    const fn one_line_width(self) -> u16 {
        match self.kind {
            GlyphKind::Newline => 1,
            GlyphKind::Word | GlyphKind::Space => self.width,
        }
    }

    /// The columns from the glyph's start to the start of the next glyph on its line.
    pub const fn advance(self, spacing: u16) -> u16 {
        self.width.saturating_add(spacing)
    }
}

impl<'a> Text<'a> {
    pub fn from_prose(prose: &'a Prose) -> Self {
        let mut text = Self::default();
        for piece in prose.pieces() {
            match piece {
                Piece::Text { text: run, role } => text.extend(run, *role),
                Piece::Beat(beat) => text.trailing_beat += beat_pause(*beat),
            }
        }
        text
    }

    pub fn plain(run: &'a str, role: Role) -> Self {
        let mut text = Self::default();
        text.extend(run, role);
        text
    }

    /// Puts `rest` after the text, so that the two read as one text.
    pub fn append(&mut self, mut rest: Self) {
        let beat = mem::take(&mut self.trailing_beat);
        match rest.glyphs.first_mut() {
            Some(first) => first.beat += beat,
            None => rest.trailing_beat += beat,
        }
        self.glyphs.append(&mut rest.glyphs);
        self.trailing_beat = rest.trailing_beat;
    }

    fn extend(&mut self, run: &'a str, role: Role) {
        for mut glyph in run.graphemes(true).filter_map(|g| Glyph::new(g, role)) {
            glyph.beat = mem::take(&mut self.trailing_beat);
            self.glyphs.push(glyph);
        }
    }

    /// The columns that the text takes up on one line.
    pub fn width(&self) -> u16 {
        self.glyphs.iter().map(|glyph| glyph.one_line_width()).fold(0, u16::saturating_add)
    }

    /// Joins the text's lines into one, and cuts it to at most `limit` columns with an ellipsis.
    pub fn fit_on_one_line(&mut self, limit: u16) {
        for glyph in &mut self.glyphs {
            if glyph.kind == GlyphKind::Newline {
                *glyph = Glyph {
                    symbol: " ",
                    width: 1,
                    kind: GlyphKind::Space,
                    ..*glyph
                };
            }
        }
        if self.width() <= limit {
            return;
        }

        let budget = limit.saturating_sub(1);
        let mut used: u16 = 0;
        let Some(first_cut) = self.glyphs.iter().position(|glyph| {
            used = used.saturating_add(glyph.width);
            used > budget
        }) else {
            return;
        };
        let role = self.glyphs[first_cut].role;
        self.glyphs.truncate(first_cut);
        while self.glyphs.pop_if(|glyph| glyph.kind == GlyphKind::Space).is_some() {}
        if limit > 0 {
            self.glyphs.push(Glyph {
                symbol: ELLIPSIS,
                width: 1,
                kind: GlyphKind::Word,
                role,
                beat: Duration::ZERO,
                at: Duration::ZERO,
                appearance: Appearance::Shown,
            });
        }
    }

    /// Breaks the text into lines at most `limit` columns wide, with `spacing` blank columns
    /// after each glyph but the last of a line.
    ///
    /// Lines break between words, and a word that is too wide for a line of its own breaks
    /// between graphemes. Spaces where a line breaks are left out.
    pub fn lines(&self, limit: u16, spacing: u16) -> Lines<'_> {
        self.wrapped_lines(Wrap::Words, limit, spacing)
    }

    /// Breaks the text into lines at most `limit` columns wide, as [`Text::lines`] does for
    /// [`Wrap::Words`].
    ///
    /// With [`Wrap::Graphemes`], every line but the last fills the limit, and spaces and line
    /// breaks take up no more than their own columns.
    pub fn wrapped_lines(&self, wrap: Wrap, limit: u16, spacing: u16) -> Lines<'_> {
        match wrap {
            Wrap::Words => Lines::Words(WordLines {
                rest: &self.glyphs,
                room: limit.saturating_add(spacing),
                spacing,
                skip_spaces: false,
            }),
            Wrap::Graphemes => Lines::Graphemes(GraphemeLines {
                rest: &self.glyphs,
                cursor: WrapCursor::new(limit.saturating_add(spacing)),
                spacing,
                started: false,
            }),
        }
    }

    /// The rows that the text takes up when it wraps, which is at least one.
    pub fn rows(&self, limit: u16, spacing: u16) -> u16 {
        self.wrapped_rows(Wrap::Words, limit, spacing)
    }

    /// The rows that the text takes up when it wraps as `wrap` says, which is at least one.
    pub fn wrapped_rows(&self, wrap: Wrap, limit: u16, spacing: u16) -> u16 {
        let lines = self.wrapped_lines(wrap, limit, spacing).count().max(1);
        u16::try_from(lines).unwrap_or(u16::MAX)
    }
}

impl<'t> Iterator for Lines<'t> {
    type Item = Line<'t>;

    fn next(&mut self) -> Option<Line<'t>> {
        match self {
            Self::Words(lines) => lines.next(),
            Self::Graphemes(lines) => lines.next(),
        }
    }
}

impl<'t> Iterator for GraphemeLines<'t> {
    type Item = Line<'t>;

    fn next(&mut self) -> Option<Line<'t>> {
        if self.rest.is_empty() {
            return None;
        }
        if mem::replace(&mut self.started, true) {
            self.cursor.next_row();
        }
        let row = self.cursor.row();
        let mut taken = 0;
        for glyph in self.rest {
            let mut after = self.cursor;
            // A line break takes no columns, so it stays on the row that it ends.
            let advance = match glyph.kind {
                GlyphKind::Newline => 0,
                GlyphKind::Word | GlyphKind::Space => glyph.advance(self.spacing),
            };
            if after.place(advance).y != row {
                break;
            }
            self.cursor = after;
            taken += 1;
        }
        let (glyphs, rest) = self.rest.split_at(taken);
        self.rest = rest;
        let width = self.cursor.used().saturating_sub(self.spacing);
        Some(Line { glyphs, width })
    }
}

impl<'t> Iterator for WordLines<'t> {
    type Item = Line<'t>;

    fn next(&mut self) -> Option<Line<'t>> {
        if mem::take(&mut self.skip_spaces) {
            let spaces = self.rest.iter().take_while(|g| g.kind == GlyphKind::Space);
            self.rest = &self.rest[spaces.count()..];
        }
        if self.rest.is_empty() {
            return None;
        }

        // `taken` counts the glyphs that the line consumes. `shown` counts the glyphs that the
        // line shows, which leaves out trailing spaces. `next` is where the following line
        // starts.
        let mut taken = 0;
        let mut shown = 0;
        let mut advance: u16 = 0;
        let mut shown_advance: u16 = 0;
        let next = loop {
            let Some(glyph) = self.rest.get(taken) else {
                break taken;
            };
            match glyph.kind {
                GlyphKind::Newline => break taken + 1,
                GlyphKind::Space => {
                    advance = advance.saturating_add(glyph.advance(self.spacing));
                    taken += 1;
                }
                GlyphKind::Word => {
                    let word = word_at(&self.rest[taken..]);
                    let with_word = advance.saturating_add(advance_of(word, self.spacing));
                    if with_word <= self.room {
                        taken += word.len();
                        shown = taken;
                        advance = with_word;
                        shown_advance = with_word;
                        continue;
                    }
                    self.skip_spaces = true;
                    if shown > 0 {
                        break taken;
                    }
                    // The line's first word doesn't fit after the line's indentation, so the
                    // word breaks between graphemes. Indentation that leaves no room for even
                    // one grapheme gives way to the word, and a single grapheme that is too
                    // wide for any line takes a line anyway.
                    let fitting = fitting(word, advance, self.room, self.spacing);
                    if fitting == 0 && taken > 0 {
                        break taken;
                    }
                    let fitting = fitting.max(1);
                    taken += fitting;
                    shown = taken;
                    shown_advance =
                        advance.saturating_add(advance_of(&word[..fitting], self.spacing));
                    break taken;
                }
            }
        };

        let glyphs = &self.rest[..shown];
        self.rest = &self.rest[next..];
        let width = if shown > 0 {
            shown_advance.saturating_sub(self.spacing)
        } else {
            0
        };
        Some(Line { glyphs, width })
    }
}

/// The glyphs of the word that starts `glyphs`.
fn word_at<'g, 'a>(glyphs: &'g [Glyph<'a>]) -> &'g [Glyph<'a>] {
    let len = glyphs.iter().take_while(|glyph| glyph.kind == GlyphKind::Word).count();
    &glyphs[..len]
}

/// The columns from the start of the first glyph to the start of whatever follows the last.
fn advance_of(glyphs: &[Glyph<'_>], spacing: u16) -> u16 {
    glyphs.iter().map(|glyph| glyph.advance(spacing)).fold(0, u16::saturating_add)
}

/// How many of the word's glyphs fit in `room` after `used` columns.
fn fitting(word: &[Glyph<'_>], used: u16, room: u16, spacing: u16) -> usize {
    let mut used = used;
    word.iter()
        .take_while(|glyph| {
            used = used.saturating_add(glyph.advance(spacing));
            used <= room
        })
        .count()
}

/// The time that a beat pauses for.
const fn beat_pause(beat: Beat) -> Duration {
    match beat {
        Beat::Short => timing::BEAT_SHORT,
        Beat::Long => timing::BEAT_LONG,
    }
}

/// The columns that the prose takes up on one line.
pub fn prose_width(prose: &Prose) -> u16 {
    prose
        .pieces()
        .iter()
        .map(|piece| match piece {
            Piece::Text { text, .. } => one_line_width(text),
            Piece::Beat(_) => 0,
        })
        .fold(0, u16::saturating_add)
}

/// The columns that a run of text takes up on one line.
pub fn one_line_width(run: &str) -> u16 {
    run.graphemes(true)
        .filter_map(|grapheme| Glyph::new(grapheme, Role::Plain))
        .map(Glyph::one_line_width)
        .fold(0, u16::saturating_add)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use proptest::prelude::*;
    use rstest::rstest;
    use unicode_width::UnicodeWidthStr as _;

    use super::{Text, one_line_width};
    use crate::command::client::wrapped::player::prose::{Prose, Role, prose};
    use crate::command::client::wrapped::player::timing::{BEAT_LONG, BEAT_SHORT};

    fn shown(text: &Text<'_>) -> String {
        text.glyphs.iter().map(|glyph| glyph.symbol).collect()
    }

    #[rstest]
    #[case::fits("a few words", 20, &["a few words"])]
    #[case::between_words("one two three", 7, &["one two", "three"])]
    #[case::a_long_word_breaks_between_graphemes(
        "a extraordinarily b",
        5,
        &["a", "extra", "ordin", "arily", "b"]
    )]
    #[case::nothing("", 5, &[])]
    #[case::a_newline_ends_a_line("a\nb c", 10, &["a", "b c"])]
    #[case::a_blank_line_stays("a\n\nb", 10, &["a", "", "b"])]
    #[case::a_final_newline_adds_nothing("a\n", 10, &["a"])]
    #[case::indentation_stays("  a\n  b", 10, &["  a", "  b"])]
    #[case::spaces_at_a_break_go("one   two", 4, &["one", "two"])]
    #[case::indentation_that_leaves_no_room_goes("    abc", 4, &["", "abc"])]
    #[case::wide_graphemes_stay_whole("世界世界", 5, &["世界", "世界"])]
    #[case::a_tab_is_a_space("a\tb", 10, &["a b"])]
    #[case::control_characters_go("a\u{1b}[0mb", 10, &["a[0mb"])]
    fn lines_break_between_words(
        #[case] text: &str,
        #[case] limit: u16,
        #[case] expected: &[&str],
    ) {
        let text = Text::plain(text, Role::Plain);
        // Bounded so that a non-terminating iterator fails rather than exhausting memory.
        let lines: Vec<String> = text
            .lines(limit, 0)
            .take(expected.len() + 1)
            .map(|line| {
                let shown: String = line.glyphs.iter().map(|glyph| glyph.symbol).collect();
                assert_eq!(usize::from(line.width), shown.width(), "{shown:?}");
                shown
            })
            .collect();
        assert_eq!(lines, expected);
    }

    #[rstest]
    #[case::fits("ab cd", 9, &["ab cd"], &[9])]
    #[case::breaks("ab cd", 5, &["ab", "cd"], &[3, 3])]
    fn spacing_follows_each_glyph(
        #[case] text: &str,
        #[case] limit: u16,
        #[case] expected: &[&str],
        #[case] widths: &[u16],
    ) {
        let text = Text::plain(text, Role::Plain);
        let lines: Vec<_> = text.lines(limit, 1).take(expected.len() + 1).collect();
        let shown: Vec<String> = lines
            .iter()
            .map(|line| line.glyphs.iter().map(|glyph| glyph.symbol).collect())
            .collect();
        assert_eq!(shown, expected);
        assert_eq!(lines.iter().map(|line| line.width).collect::<Vec<_>>(), widths);
    }

    #[rstest]
    #[case::fits("short", 10, "short")]
    #[case::cut("git status --short", 10, "git statu…")]
    #[case::cut_after_a_space("ab cd", 4, "ab…")]
    #[case::wide_graphemes_stay_whole("世界世界", 6, "世界…")]
    #[case::newlines_join("a\nb", 10, "a b")]
    #[case::no_room("abc", 0, "")]
    fn fit_on_one_line_cases(#[case] text: &str, #[case] limit: u16, #[case] expected: &str) {
        let mut text = Text::plain(text, Role::Code);
        text.fit_on_one_line(limit);
        assert_eq!(shown(&text), expected);
        assert_eq!(usize::from(text.width()), expected.width());
        assert!(text.glyphs.iter().all(|glyph| glyph.role == Role::Code));
    }

    #[rstest]
    #[case::plain("a b", 3)]
    #[case::wide("世 b", 4)]
    #[case::newline("a\nb", 3)]
    #[case::control("a\u{1b}b", 2)]
    fn one_line_width_cases(#[case] text: &str, #[case] width: u16) {
        assert_eq!(one_line_width(text), width);
    }

    /// Two texts that are appended read as the text of their proses joined.
    #[rstest]
    #[case::beat_before_the_rest("Your age is |", "**42**.", "Your age is |**42**.")]
    #[case::beats_on_both_sides("|a||", "|*b*|", "|a|||*b*|")]
    #[case::empty_rest("a||", "", "a||")]
    #[case::empty_rest_after_a_beat("||", "|", "|||")]
    #[case::empty_text("", "b|", "b|")]
    fn append_joins_texts(#[case] first: &str, #[case] rest: &str, #[case] joined: &str) {
        let first = Prose::parse(first, &[]);
        let rest = Prose::parse(rest, &[]);
        let joined = Prose::parse(joined, &[]);
        let mut text = Text::from_prose(&first);
        text.append(Text::from_prose(&rest));
        assert_eq!(text, Text::from_prose(&joined));
    }

    #[rstest]
    fn beats_wait_before_the_next_glyph() {
        let prose = prose!("*a*|b||");
        let text = Text::from_prose(&prose);
        assert_eq!(shown(&text), "ab");
        let beats: Vec<Duration> = text.glyphs.iter().map(|glyph| glyph.beat).collect();
        assert_eq!(beats, [Duration::ZERO, BEAT_SHORT]);
        assert_eq!(text.trailing_beat, BEAT_LONG);
        let roles: Vec<Role> = text.glyphs.iter().map(|glyph| glyph.role).collect();
        assert_eq!(roles, [Role::Emphasis, Role::Plain]);
    }

    proptest! {
        /// The lines hold every word's graphemes in order, and only a line of one grapheme is
        /// too wide.
        #[test]
        fn lines_keep_every_word_and_fit(
            text in "[a-z 世\n]{0,60}",
            limit in 1..12u16,
            spacing in 0..2u16,
        ) {
            let glyphs = Text::plain(&text, Role::Plain);
            // A text has at most one line per byte; the bound stops a non-terminating iterator.
            let lines: Vec<_> = glyphs.lines(limit, spacing).take(text.len() + 1).collect();
            let words: String = lines
                .iter()
                .flat_map(|line| line.glyphs.iter().map(|glyph| glyph.symbol))
                .filter(|symbol| *symbol != " ")
                .collect();
            prop_assert_eq!(words, text.replace([' ', '\n'], ""));
            for line in lines {
                prop_assert!(line.width <= limit || line.glyphs.len() == 1, "{line:?}");
            }
        }
    }
}
