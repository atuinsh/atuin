//! Taylor's geometry in cells: the text column, bands, styles, art sizes, and text as glyphs
//! that wrap into lines (W/player/compose/layout.rs, text.rs, `wrap_cursor.rs`).
//!
//! Every width is a cell count from `unicode-width`, as hers, so a line breaks where hers breaks
//! on the same grid.

use std::mem;
use std::time::Duration;

use atuin_wrapped_film::wire::{Piece, Prose, Role, Timing, Wrap};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use super::clock::Pace;

/// The glyph that ends text that [`Text::fit_on_one_line`] cuts.
const ELLIPSIS: &str = "…";
/// What a tab, or a line break joined onto one line, shows as.
const SPACE: &str = " ";

/// Her block-letter `WRAPPED` (`W/content/heading_art.rs` `HEADING`): its cells, and its letters for
/// a screen too narrow for them.
pub(super) const HEADING_ART_COLS: u16 = 58;
pub(super) const HEADING_ART_ROWS: u16 = 6;
pub(super) const HEADING_ART_TEXT: &str = "WRAPPED";

/// The logo's image at 500 x 133 px, the aspect of `assets/logo/logo.svg`, in her tests' 10 x 20
/// px cells, which sizes its rect as her `LogoForm::Image` (W/player/script.rs:84-124).
const LOGO_PX: (u64, u64) = (500, 133);
const CELL_PX: (u64, u64) = (10, 20);

/// A horizontal stretch of the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Band {
    pub x: u16,
    pub width: u16,
}

/// Where a line sits in a band.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Align {
    Center,
    Start,
}

impl Band {
    /// The text column of a screen `cols` wide.
    pub(super) fn column(cols: u16, timing: &Timing) -> Self {
        let width = column_width(cols, timing);
        Self {
            x: cols.saturating_sub(width) / 2,
            width,
        }
    }

    /// Where something `width` columns wide starts in the band.
    pub(super) const fn align(self, width: u16, align: Align) -> u16 {
        match align {
            Align::Center => self.x.saturating_add(self.width.saturating_sub(width) / 2),
            Align::Start => self.x,
        }
    }

    /// The `index`-th of `count` equal bands side by side in this one, `gap` columns apart.
    pub(super) fn split(self, index: u16, count: u16, gap: u16) -> Self {
        let gaps = gap.saturating_mul(count.saturating_sub(1));
        let width = self.width.saturating_sub(gaps) / count.max(1);
        let total = width.saturating_mul(count).saturating_add(gaps);
        let offset = index.saturating_mul(width.saturating_add(gap));
        Self {
            x: self.align(total, Align::Center).saturating_add(offset),
            width,
        }
    }
}

/// How the lines of a text step look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TextStyle {
    Body,
    /// Uppercase, letter-spaced, plain as emphasis.
    Heading,
    /// Plain as muted.
    Subtitle,
    /// A quotation's words: plain as quoted.
    Quote,
}

impl TextStyle {
    /// The blank columns after each glyph.
    pub(super) const fn spacing(self, timing: &Timing) -> u16 {
        match self {
            Self::Heading => timing.heading_spacing,
            Self::Body | Self::Subtitle | Self::Quote => 0,
        }
    }

    pub(super) const fn role(self, role: Role) -> Role {
        match (self, role) {
            (Self::Heading, Role::Plain) => Role::Emphasis,
            (Self::Subtitle, Role::Plain) => Role::Muted,
            (Self::Quote, Role::Plain) => Role::Quoted,
            _ => role,
        }
    }
}

/// The width of the text column of a screen `cols` wide.
pub(super) fn column_width(cols: u16, timing: &Timing) -> u16 {
    cols.saturating_sub(timing.column_margin).min(timing.column_max_width)
}

/// The columns a box's border and padding take on each side.
pub(super) const fn box_border(timing: &Timing) -> u16 {
    timing.box_padding.saturating_add(1)
}

/// The columns a box's text can take in a column `width` wide.
pub(super) const fn box_inner(width: u16, timing: &Timing) -> u16 {
    width.saturating_sub(box_border(timing).saturating_mul(2))
}

/// The columns that the bar beside a quotation and the gap after it take.
pub(super) const QUOTE_INDENT: u16 = 2;

/// The columns a quotation's words can take in a column `width` wide: no wider than a box's text
/// with the bar beside them.
pub(super) const fn quote_inner(width: u16, timing: &Timing) -> u16 {
    box_inner(width, timing).saturating_sub(QUOTE_INDENT)
}

/// Whether a screen `cols` wide shows art `width` wide in block letters, with room each side.
pub(super) const fn art_fits(width: u16, cols: u16, timing: &Timing) -> bool {
    cols >= width.saturating_add(timing.art_margin.saturating_mul(2))
}

/// The cells of the logo on a screen `cols` x `rows`: it grows with the height and is never
/// wider than the heading.
pub(super) fn logo_size(cols: u16, rows: u16, timing: &Timing) -> (u16, u16) {
    fit_logo(heading_width(cols, timing), logo_rows(rows, timing))
}

fn heading_width(cols: u16, timing: &Timing) -> u16 {
    if art_fits(HEADING_ART_COLS, cols, timing) {
        return HEADING_ART_COLS;
    }
    let text = Text::plain(HEADING_ART_TEXT, Role::Plain);
    let spacing = TextStyle::Heading.spacing(timing);
    let lines = text.lines(Band::column(cols, timing).width, spacing);
    lines.map(|line| line.width).max().unwrap_or(0)
}

fn logo_rows(rows: u16, timing: &Timing) -> u16 {
    let scaled = u32::from(timing.logo_rows) * u32::from(rows) / u32::from(timing.min_rows.max(1));
    u16::try_from(scaled).unwrap_or(u16::MAX).max(timing.logo_rows)
}

/// The cells the logo takes at its largest within `cols` x `rows`, in its own proportions.
pub(super) fn fit_logo(cols: u16, rows: u16) -> (u16, u16) {
    let (image_w, image_h) = LOGO_PX;
    let (cell_w, cell_h) = CELL_PX;
    let room_w = u64::from(cols) * cell_w;
    let room_h = u64::from(rows) * cell_h;
    if room_w * image_h <= room_h * image_w {
        let fit = (image_h * room_w).div_ceil(image_w * cell_h);
        (cols, u16::try_from(fit).unwrap_or(rows))
    } else {
        let fit = (image_w * room_h).div_ceil(image_h * cell_w);
        (u16::try_from(fit).unwrap_or(cols), rows)
    }
}

/// What a glyph is to line breaking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GlyphKind {
    Word,
    /// A space, where a line can break.
    Space,
    /// A forced line break, which takes no columns.
    Newline,
}

/// How a glyph appears, which decides whether the typing cursor can stand beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Appearance {
    /// Typed one grapheme at a time.
    Typed,
    /// Typed one grapheme at a time beside other lines, each with a cursor of its own.
    Parallel,
    /// Shown whole, with the rest of its text or art.
    Shown,
}

/// Where a glyph's symbol sits in the film's text: its piece's text and its byte offset there,
/// so neighbours join into one run. `None` for a symbol the layout put in (a tab's space, an
/// ellipsis).
pub(super) type Source<'f> = Option<(&'f str, usize)>;

/// A grapheme with its layout and timing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Glyph<'f> {
    pub symbol: &'f str,
    pub source: Source<'f>,
    pub width: u16,
    pub kind: GlyphKind,
    pub role: Role,
    /// The prose piece it came from.
    pub piece: u16,
    /// The pause beats add right before it.
    pub beat: Duration,
    /// When it appears, from the start of its segment.
    pub at: Duration,
    pub appearance: Appearance,
}

impl<'f> Glyph<'f> {
    /// The glyph of `grapheme` at byte `offset` of `text`, or `None` for one a cell can't show.
    fn new(
        text: &'f str,
        offset: usize,
        grapheme: &'f str,
        role: Role,
        piece: u16,
    ) -> Option<Self> {
        let glyph = |symbol, source, width, kind| Self {
            symbol,
            source,
            width,
            kind,
            role,
            piece,
            beat: Duration::ZERO,
            at: Duration::ZERO,
            appearance: Appearance::Shown,
        };
        match grapheme {
            "\n" | "\r\n" | "\r" => Some(glyph(grapheme, None, 0, GlyphKind::Newline)),
            " " => Some(glyph(grapheme, Some((text, offset)), 1, GlyphKind::Space)),
            "\t" => Some(glyph(SPACE, None, 1, GlyphKind::Space)),
            _ if grapheme.contains(char::is_control) => None,
            _ => {
                let width = u16::try_from(grapheme.width()).unwrap_or(u16::MAX);
                (width > 0).then(|| glyph(grapheme, Some((text, offset)), width, GlyphKind::Word))
            }
        }
    }

    /// The columns it takes when the text is on one line.
    const fn one_line_width(self) -> u16 {
        match self.kind {
            GlyphKind::Newline => 1,
            GlyphKind::Word | GlyphKind::Space => self.width,
        }
    }

    /// The columns from its start to the start of the next glyph on its line.
    pub(super) const fn advance(self, spacing: u16) -> u16 {
        self.width.saturating_add(spacing)
    }
}

/// Text as glyphs, ready to be timed and laid out. Graphemes a cell can't show are left out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Text<'f> {
    pub glyphs: Vec<Glyph<'f>>,
    /// The pause beats add after the last glyph.
    pub trailing_beat: Duration,
}

/// One line of wrapped text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Line<'t, 'f> {
    pub glyphs: &'t [Glyph<'f>],
    pub width: u16,
}

/// The iterator [`Text::lines`] and [`Text::wrapped_lines`] return.
#[derive(Debug, Clone)]
pub(super) enum Lines<'t, 'f> {
    Words(WordLines<'t, 'f>),
    Graphemes(GraphemeLines<'t, 'f>),
}

/// Lines that break between words.
#[derive(Debug, Clone)]
pub(super) struct WordLines<'t, 'f> {
    rest: &'t [Glyph<'f>],
    /// The columns a line can take, plus `spacing`: a line's last glyph takes no spacing.
    room: u16,
    spacing: u16,
    /// Whether the next line drops its leading spaces, after a break without a newline.
    skip_spaces: bool,
}

/// Lines that break between graphemes.
#[derive(Debug, Clone)]
pub(super) struct GraphemeLines<'t, 'f> {
    rest: &'t [Glyph<'f>],
    cursor: WrapCursor,
    spacing: u16,
    /// Whether a line has been returned, so the cursor moves to the row after it.
    started: bool,
}

/// Where the next grapheme goes when text wraps between graphemes onto rows `width` wide, as a
/// terminal wraps it: on the current row if it fits, else at the start of the next; one too wide
/// for any row takes a row of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WrapCursor {
    width: u16,
    col: u16,
    row: u16,
}

impl WrapCursor {
    pub(super) const fn new(width: u16) -> Self {
        Self {
            width,
            col: 0,
            row: 0,
        }
    }

    /// Places a grapheme `cols` wide; returns its first column and its row.
    pub(super) const fn place(&mut self, cols: u16) -> (u16, u16) {
        if self.col > 0 && self.col.saturating_add(cols) > self.width {
            self.next_row();
        }
        let placed = (self.col, self.row);
        self.col = self.col.saturating_add(cols);
        placed
    }

    pub(super) const fn next_row(&mut self) {
        self.col = 0;
        self.row = self.row.saturating_add(1);
    }
}

impl<'f> Text<'f> {
    pub(super) fn from_prose(prose: &'f Prose, pace: &Pace) -> Self {
        let mut text = Self::default();
        for (piece, part) in (0_u16..).zip(&prose.0) {
            match part {
                Piece::Text { text: run, role } => text.extend(run, *role, piece),
                Piece::Beat { beat } => {
                    text.trailing_beat = text.trailing_beat.saturating_add(pace.beat(*beat));
                }
            }
        }
        text
    }

    pub(super) fn plain(run: &'f str, role: Role) -> Self {
        let mut text = Self::default();
        text.extend(run, role, 0);
        text
    }

    fn extend(&mut self, run: &'f str, role: Role, piece: u16) {
        let glyphs = run.grapheme_indices(true);
        for mut glyph in glyphs.filter_map(|(at, g)| Glyph::new(run, at, g, role, piece)) {
            glyph.beat = mem::take(&mut self.trailing_beat);
            self.glyphs.push(glyph);
        }
    }

    /// The columns the text takes on one line.
    pub(super) fn width(&self) -> u16 {
        self.glyphs.iter().map(|glyph| glyph.one_line_width()).fold(0, u16::saturating_add)
    }

    /// Joins the lines into one and cuts it to at most `limit` columns with an ellipsis.
    pub(super) fn fit_on_one_line(&mut self, limit: u16) {
        for glyph in &mut self.glyphs {
            if glyph.kind == GlyphKind::Newline {
                *glyph = Glyph {
                    symbol: SPACE,
                    source: None,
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
        let cut = self.glyphs[first_cut];
        self.glyphs.truncate(first_cut);
        while self.glyphs.pop_if(|glyph| glyph.kind == GlyphKind::Space).is_some() {}
        if limit > 0 {
            self.glyphs.push(Glyph {
                symbol: ELLIPSIS,
                source: None,
                width: 1,
                kind: GlyphKind::Word,
                beat: Duration::ZERO,
                at: Duration::ZERO,
                ..cut
            });
        }
    }

    /// Breaks the text into lines at most `limit` columns wide, `spacing` blank columns after
    /// each glyph but a line's last: between words, inside a word too wide for a line.
    pub(super) fn lines(&self, limit: u16, spacing: u16) -> Lines<'_, 'f> {
        self.wrapped_lines(Wrap::Words, limit, spacing)
    }

    /// Breaks the text into lines as [`Self::lines`] does, or for [`Wrap::Graphemes`] between
    /// graphemes: every line but the last fills `limit`, and spaces and line breaks take no more
    /// than their own columns.
    pub(super) fn wrapped_lines(&self, wrap: Wrap, limit: u16, spacing: u16) -> Lines<'_, 'f> {
        match wrap {
            Wrap::Words | Wrap::Other => Lines::Words(WordLines {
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

    /// The rows the text takes when it wraps, at least one.
    pub(super) fn rows(&self, limit: u16, spacing: u16) -> u16 {
        self.wrapped_rows(Wrap::Words, limit, spacing)
    }

    /// The rows the text takes when it wraps as `wrap` says, at least one.
    pub(super) fn wrapped_rows(&self, wrap: Wrap, limit: u16, spacing: u16) -> u16 {
        let lines = self.wrapped_lines(wrap, limit, spacing).count().max(1);
        u16::try_from(lines).unwrap_or(u16::MAX)
    }
}

impl<'t, 'f> Iterator for Lines<'t, 'f> {
    type Item = Line<'t, 'f>;

    fn next(&mut self) -> Option<Line<'t, 'f>> {
        match self {
            Self::Words(lines) => lines.next(),
            Self::Graphemes(lines) => lines.next(),
        }
    }
}

impl<'t, 'f> Iterator for GraphemeLines<'t, 'f> {
    type Item = Line<'t, 'f>;

    fn next(&mut self) -> Option<Line<'t, 'f>> {
        if self.rest.is_empty() {
            return None;
        }
        if mem::replace(&mut self.started, true) {
            self.cursor.next_row();
        }
        let row = self.cursor.row;
        let mut taken = 0;
        for glyph in self.rest {
            let mut after = self.cursor;
            // A line break takes no columns, so it stays on the row it ends.
            let cols = match glyph.kind {
                GlyphKind::Newline => 0,
                GlyphKind::Word | GlyphKind::Space => glyph.advance(self.spacing),
            };
            if after.place(cols).1 != row {
                break;
            }
            self.cursor = after;
            taken += 1;
        }
        let (glyphs, rest) = self.rest.split_at(taken);
        self.rest = rest;
        let width = self.cursor.col.saturating_sub(self.spacing);
        Some(Line { glyphs, width })
    }
}

impl<'t, 'f> Iterator for WordLines<'t, 'f> {
    type Item = Line<'t, 'f>;

    fn next(&mut self) -> Option<Line<'t, 'f>> {
        if mem::take(&mut self.skip_spaces) {
            let spaces = self.rest.iter().take_while(|g| g.kind == GlyphKind::Space).count();
            self.rest = self.rest.get(spaces..).unwrap_or_default();
        }
        if self.rest.is_empty() {
            return None;
        }
        // `taken` counts the glyphs the line consumes, `shown` those it shows (no trailing
        // spaces); `next` is where the following line starts.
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
                    let word = word_at(self.rest.get(taken..).unwrap_or_default());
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
                    // The line's first word doesn't fit after its indentation, so it breaks
                    // between graphemes; indentation that leaves no room gives way, and one
                    // grapheme too wide for any line takes a line anyway.
                    let fitting = fitting(word, advance, self.room, self.spacing);
                    if fitting == 0 && taken > 0 {
                        break taken;
                    }
                    let fitting = fitting.max(1);
                    taken += fitting;
                    shown = taken;
                    let part = word.get(..fitting).unwrap_or(word);
                    shown_advance = advance.saturating_add(advance_of(part, self.spacing));
                    break taken;
                }
            }
        };
        let glyphs = self.rest.get(..shown).unwrap_or_default();
        self.rest = self.rest.get(next..).unwrap_or_default();
        let width = if shown > 0 {
            shown_advance.saturating_sub(self.spacing)
        } else {
            0
        };
        Some(Line { glyphs, width })
    }
}

fn word_at<'g, 'f>(glyphs: &'g [Glyph<'f>]) -> &'g [Glyph<'f>] {
    let len = glyphs.iter().take_while(|glyph| glyph.kind == GlyphKind::Word).count();
    glyphs.get(..len).unwrap_or_default()
}

/// The columns from the first glyph's start to the start of whatever follows the last.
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

/// The columns the prose takes on one line.
pub(super) fn prose_width(prose: &Prose) -> u16 {
    let widths = prose.0.iter().map(|piece| match piece {
        Piece::Text { text, .. } => one_line_width(text),
        Piece::Beat { .. } => 0,
    });
    widths.fold(0, u16::saturating_add)
}

/// The columns a run of text takes on one line.
pub(super) fn one_line_width(run: &str) -> u16 {
    Text::plain(run, Role::Plain).width()
}

/// The prose with its text in uppercase, as her headings show.
pub(super) fn uppercase(prose: &Prose) -> Prose {
    let pieces = prose.0.iter().map(|piece| match piece {
        Piece::Text { text, role } => Piece::Text {
            text: text.to_uppercase(),
            role: *role,
        },
        Piece::Beat { beat } => Piece::Beat { beat: *beat },
    });
    Prose(pieces.collect())
}
