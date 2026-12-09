//! The summary card that ends the film, and the card's text version.
//!
//! The card shows the year's highlights from the facts and the verdicts, and leaves out every
//! highlight whose facts are missing. It never shows quotes, thread titles or directories, so
//! that it's safe to share.

use std::fmt::{self, Display, Write as _};
use std::iter;

use atuin_common::num::{Abbreviated, Grouped};
use atuin_common::string::ellipsis::{Indicator, Pos};
use atuin_common::string::{EllipsizeExt as _, Measure, Uppercase, display_width};
use ratatui::buffer::{Buffer, CellWidth as _};
use ratatui::layout::{Constraint, Margin, Position, Rect};
use ratatui::style::{Modifier, Style};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::command::client::wrapped::content::logotype::LOGOTYPE;
use crate::command::client::wrapped::facts::Facts;
use crate::command::client::wrapped::player::draw::{draw_frame, draw_painted_art, draw_stage};
use crate::command::client::wrapped::player::logo::Logo;
use crate::command::client::wrapped::player::palette::Palette;
use crate::command::client::wrapped::player::prose::{Piece, Prose, Role, prose};
use crate::command::client::wrapped::player::script::Flood;
use crate::command::client::wrapped::player::timing::{MIN_HEIGHT, MIN_WIDTH};
use crate::command::client::wrapped::scenes::archetype::Badge;
use crate::command::client::wrapped::scenes::{failures, manners, sleep, top_commands, totals};
use crate::command::client::wrapped::verdict::{Difference, Verdicts};
use crate::command::client::wrapped::wording::{Count, Noun, Talking};

/// The columns that the card takes up.
pub const CARD_WIDTH: u16 = 76;
/// The rows that the card takes up, which leave the prompt's row free on the smallest screen.
pub const CARD_HEIGHT: u16 = 22;
const _: () = assert!(CARD_WIDTH <= MIN_WIDTH && CARD_HEIGHT < MIN_HEIGHT);

/// The blank columns between the frame and the content, on each side.
const PADDING: u16 = 3;
/// The columns of the content, which is the card without its frame and padding.
const CONTENT_WIDTH: u16 = CARD_WIDTH - 2 * (1 + PADDING);
/// The columns from the start of a row's label to the start of its value.
const LABEL_WIDTH: u16 = 14;
/// The columns that a row's value can take up.
const VALUE_ROOM: u16 = CONTENT_WIDTH - LABEL_WIDTH;
/// The column of the content at which the second archetype of a line starts.
const SECOND_ARCHETYPE: u16 = 36;
/// The columns from the start of the second archetype's label to the start of its name.
const SECOND_LABEL_WIDTH: u16 = 11;
/// The rows of the header, which are as many as the logotype's.
const HEADER_ROWS: u16 = 6;
/// The blank columns between the logo and the title.
const TITLE_GAP: u16 = 3;

/// The highlights of the year on one card, which ends the film.
pub struct SummaryCard {
    year: i16,
    /// The lines below the header.
    lines: Vec<Line>,
}

/// A line of the card below the header.
enum Line {
    Blank,
    /// A highlight with its label.
    Row {
        label: &'static str,
        value: Prose,
    },
    /// One or two archetypes side by side.
    Archetypes {
        left: Labeled,
        right: Option<Labeled>,
    },
}

/// An archetype with the label that names its kind.
#[derive(Debug, Clone, Copy)]
struct Labeled {
    label: &'static str,
    badge: Badge,
}

/// How a run of the card's text looks.
#[derive(Debug, Clone, Copy)]
enum Look {
    Role(Role),
    /// The colors of an archetype's flood.
    Flood(Flood),
}

impl SummaryCard {
    /// The card of the year that `facts` and `verdicts` describe.
    pub fn new(facts: &Facts, verdicts: &Verdicts) -> Self {
        let mut lines = Vec::new();
        add_section(&mut lines, |lines| stats(facts, verdicts, lines));
        add_section(&mut lines, |lines| archetypes(verdicts, lines));
        add_section(&mut lines, |lines| threads(facts, lines));
        Self {
            year: facts.year.year,
            lines,
        }
    }

    /// Draws the card in the middle of `area`, with the logo image if there's one, and with the
    /// logotype otherwise.
    pub fn draw(&self, logo: Option<&mut Logo>, palette: &Palette, area: Rect, buf: &mut Buffer) {
        let card = area.centered(Constraint::Length(CARD_WIDTH), Constraint::Length(CARD_HEIGHT));
        let card = card.intersection(buf.area);
        draw_stage(palette, card, buf);
        draw_frame(card, palette, buf);
        let content = card.inner(Margin::new(1 + PADDING, 1));
        let lines = u16::try_from(self.lines.len()).unwrap_or(u16::MAX);
        let rows = HEADER_ROWS.saturating_add(1).saturating_add(lines);
        let top = content.y + content.height.saturating_sub(rows) / 2;
        let header = Rect {
            y: top,
            height: HEADER_ROWS,
            ..content
        };
        self.draw_header(logo, palette, header.intersection(content), buf);
        let below = (top + HEADER_ROWS + 1..content.bottom()).zip(&self.lines);
        for (y, line) in below {
            let mut row = CellRow {
                buf,
                palette,
                row: Rect {
                    y,
                    height: 1,
                    ..content
                },
                x: content.x,
            };
            let _ = line.write(&mut row);
        }
    }

    /// The labels of the card's rows and archetypes, in the order of the card.
    #[cfg(test)]
    pub fn labels(&self) -> impl Iterator<Item = &'static str> {
        self.lines
            .iter()
            .flat_map(|line| match line {
                Line::Blank => [None, None],
                Line::Row { label, .. } => [Some(*label).filter(|label| !label.is_empty()), None],
                Line::Archetypes { left, right } => {
                    [Some(left.label), right.map(|right| right.label)]
                }
            })
            .flatten()
    }

    /// The card as box-drawn plain text, with the title in place of the logo.
    pub fn text(&self) -> impl Display + '_ {
        fmt::from_fn(|f| {
            let rule = Repeat('─', usize::from(CARD_WIDTH - 2));
            writeln!(f, "╭{rule}╮")?;
            text_line(f, |_| Ok(()))?;
            text_line(f, |row| {
                let title = fmt::from_fn(|f| write!(f, "ATUIN WRAPPED {}", self.year));
                let width = u16::try_from(display_width(&title)).unwrap_or(u16::MAX);
                row.move_to(CONTENT_WIDTH.saturating_sub(width) / 2)?;
                row.write(title, Look::Role(Role::Plain))
            })?;
            for line in iter::once(&Line::Blank).chain(&self.lines).chain([&Line::Blank]) {
                text_line(f, |row| line.write(row))?;
            }
            writeln!(f, "╰{rule}╯")
        })
    }

    /// Draws the logo, or the logotype, on the left of `header`, and the title on the right.
    fn draw_header(
        &self,
        logo: Option<&mut Logo>,
        palette: &Palette,
        header: Rect,
        buf: &mut Buffer,
    ) {
        let slot = Rect {
            width: LOGOTYPE.width.min(header.width),
            ..header
        };
        match logo {
            Some(logo) => {
                let size = logo.shape().fit(slot.as_size());
                let rect = Rect {
                    y: slot.y + slot.height.saturating_sub(size.height) / 2,
                    width: size.width,
                    height: size.height,
                    ..slot
                };
                logo.render(rect, buf);
            }
            None => draw_painted_art(&LOGOTYPE, slot, palette, buf),
        }
        let title_x = slot.right() + TITLE_GAP;
        let title = Rect {
            x: title_x,
            width: header.right().saturating_sub(title_x),
            ..header
        };
        let middle = title.y + HEADER_ROWS / 2;
        let wrapped = Style::new().add_modifier(Modifier::BOLD);
        let year = palette.role(Role::Value);
        draw_spaced(
            "WRAPPED",
            title,
            middle - 1,
            |along| wrapped.fg(palette.heading.at(along)),
            buf,
        );
        draw_spaced(self.year, title, middle, |_| year, buf);
    }
}

/// Adds the lines that `section` pushes to `lines`, after a blank line if both the lines before
/// and the section have any.
fn add_section(lines: &mut Vec<Line>, section: impl FnOnce(&mut Vec<Line>)) {
    let start = lines.len();
    section(lines);
    if start > 0 && lines.len() > start {
        lines.insert(start, Line::Blank);
    }
}

/// Pushes the rows of the user's and the agents' commands, the user's top command and the
/// terminal age.
fn stats(facts: &Facts, verdicts: &Verdicts, lines: &mut Vec<Line>) {
    let history = &facts.history;
    if history.user.commands > 0 {
        lines.push(row("You", user(history.user.commands, verdicts.difference)));
    }
    if history.agent.commands > 0 {
        lines.push(row("Your agents", agents(history.agent.commands, verdicts.difference)));
    }
    lines.extend(top_command(facts).map(|value| row("Top command", value)));
    if let Some(age) = &verdicts.age {
        let room = Measure::Columns(usize::from(VALUE_ROOM));
        let same = age.same_age_as.ellipsize(room, Pos::End, Indicator::UNICODE);
        lines.push(row("Terminal age", prose!("**{years}**", years = age.age)));
        lines.push(row("Same age as", prose!("{thing}", thing = same)));
    }
}

/// The user's `commands`, with the user's share of all of the commands if the `difference` is
/// that share.
fn user(commands: u64, difference: Option<Difference>) -> Prose {
    let shown = Grouped(commands);
    let unit = Noun::new(commands, "command");
    match difference {
        Some(Difference::UserShare(part)) => {
            prose!("**{n}** {noun}, **{share}** of the total", n = shown, noun = unit, share = part,)
        }
        _ => prose!("**{n}** {noun}", n = shown, noun = unit),
    }
}

/// The agents' `commands`, and how they compare with the user's if the verdicts have a
/// `difference` between the sides.
fn agents(commands: u64, difference: Option<Difference>) -> Prose {
    let shown = Grouped(commands);
    let unit = Noun::new(commands, "command");
    match difference {
        None | Some(Difference::UserShare(_)) => prose!("**{n}** {noun}", n = shown, noun = unit),
        Some(Difference::Same) => prose!("**{n}** {noun}, as many as you", n = shown, noun = unit),
        Some(Difference::SlightlyMore) => {
            prose!("**{n}** {noun}, slightly more than you", n = shown, noun = unit)
        }
        Some(Difference::SlightlyFewer) => {
            prose!("**{n}** {noun}, slightly fewer than you", n = shown, noun = unit)
        }
        Some(Difference::TimesMore(times)) => prose!(
            "**{n}** {noun}, **{factor}x** more than you",
            n = shown,
            noun = unit,
            factor = times,
        ),
        Some(Difference::TimesFewer(times)) => prose!(
            "**{n}** {noun}, you ran **{factor}x** more",
            n = shown,
            noun = unit,
            factor = times,
        ),
        Some(Difference::AgentsShare(part)) => {
            prose!("**{n}** {noun}, **{share}** of the total", n = shown, noun = unit, share = part,)
        }
    }
}

/// The user's most-run command and how many times it ran, or `None` if the user didn't run any
/// commands.
fn top_command(facts: &Facts) -> Option<Prose> {
    let times = Count::new(facts.history.user.top.first()?.count, "time");
    let room = usize::from(VALUE_ROOM).saturating_sub(", ".len() + display_width(&times));
    let top = top_commands::user_top(facts, room)?;
    Some(prose!(
        "`{command}`, **{count}** {noun}",
        command = top.command,
        count = Grouped(top.count),
        noun = Noun::new(top.count, "time"),
    ))
}

/// Pushes the lines of the archetypes, two to a line, in the order of the film.
fn archetypes(verdicts: &Verdicts, lines: &mut Vec<Line>) {
    let labeled = |label| move |badge| Labeled { label, badge };
    let present = [
        verdicts.commands.map(totals::badge).map(labeled("Commands")),
        verdicts.failures.map(failures::badge).map(labeled("Failures")),
        verdicts.sleep.map(sleep::badge).map(labeled("Sleep")),
        verdicts.manners.map(manners::badge).map(labeled("Manners")),
    ];
    let mut present = present.into_iter().flatten();
    while let Some(left) = present.next() {
        lines.push(Line::Archetypes {
            left,
            right: present.next(),
        });
    }
}

/// Pushes the row of the user's threads and the row under it with the time that the user spent
/// talking in them,
/// unless the user didn't start any threads.
fn threads(facts: &Facts, lines: &mut Vec<Line>) {
    let Some(threads) = facts.threads.as_ref().filter(|threads| threads.started > 0) else {
        return;
    };
    let started = u64::from(threads.started);
    let shown = Grouped(started);
    let unit = Noun::new(started, "thread");
    let count = if threads.tokens == 0 {
        prose!("**{n}** {thread}", n = shown, thread = unit)
    } else {
        prose!(
            "**{n}** {thread}, **{tokens}** {token}",
            n = shown,
            thread = unit,
            tokens = Abbreviated(threads.tokens),
            token = Noun::new(threads.tokens, "token"),
        )
    };
    let spent =
        prose!("**{talking}** talking to agents", talking = Talking::new(threads.talking).short());
    lines.extend([row("Threads", count), row("", spent)]);
}

const fn row(label: &'static str, value: Prose) -> Line {
    Line::Row { label, value }
}

impl Line {
    /// Writes the line to `to`, from the start of the content.
    fn write(&self, to: &mut impl Canvas) -> fmt::Result {
        match self {
            Self::Blank => Ok(()),
            Self::Row { label, value } => {
                to.write(label, Look::Role(Role::Muted))?;
                to.move_to(LABEL_WIDTH)?;
                write_prose(value, to)
            }
            Self::Archetypes { left, right } => {
                left.write(LABEL_WIDTH, to)?;
                if let Some(right) = right {
                    to.move_to(SECOND_ARCHETYPE)?;
                    right.write(SECOND_ARCHETYPE + SECOND_LABEL_WIDTH, to)?;
                }
                Ok(())
            }
        }
    }
}

impl Labeled {
    /// Writes the label, and the name from column `name` of the content on the archetype's
    /// flood.
    ///
    /// The flood reaches one column past the name on each side, so that the name lines up with
    /// the values above it.
    fn write(self, name: u16, to: &mut impl Canvas) -> fmt::Result {
        to.write(self.label, Look::Role(Role::Muted))?;
        to.move_to(name.saturating_sub(1))?;
        let shown = fmt::from_fn(|f| write!(f, " {} ", Uppercase(self.badge.name)));
        to.write(shown, Look::Flood(self.badge.flood))
    }
}

fn write_prose(prose: &Prose, to: &mut impl Canvas) -> fmt::Result {
    for piece in prose.pieces() {
        if let Piece::Text { text, role } = piece {
            to.write(text, Look::Role(*role))?;
        }
    }
    Ok(())
}

/// Where a line of the card goes: a row of a buffer, or a line of the text version.
trait Canvas {
    /// Moves on to `column` of the content.
    fn move_to(&mut self, column: u16) -> fmt::Result;

    /// Writes `text` with `look` at the current column, and moves on past it.
    fn write(&mut self, text: impl Display, look: Look) -> fmt::Result;
}

/// A row of the card's content in a buffer.
struct CellRow<'a> {
    buf: &'a mut Buffer,
    palette: &'a Palette,
    row: Rect,
    /// The cell that the next text starts in.
    x: u16,
}

impl Canvas for CellRow<'_> {
    fn move_to(&mut self, column: u16) -> fmt::Result {
        self.x = self.row.x.saturating_add(column);
        Ok(())
    }

    fn write(&mut self, text: impl Display, look: Look) -> fmt::Result {
        let style = match look {
            Look::Role(role) => self.palette.role(role),
            Look::Flood(flood) => {
                let flood = self.palette.depth.quantize_flood(flood);
                let style = Style::new().fg(flood.foreground).bg(flood.background);
                style.add_modifier(Modifier::BOLD)
            }
        };
        write!(Cells { row: self, style }, "{text}")
    }
}

/// Writes text into the cells of a [`CellRow`], cut at the end of the row.
struct Cells<'r, 'a> {
    row: &'r mut CellRow<'a>,
    style: Style,
}

impl fmt::Write for Cells<'_, '_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let CellRow { buf, row, x, .. } = &mut *self.row;
        for glyph in fitting(s, row.right().saturating_sub(*x)) {
            buf.set_stringn(*x, row.y, glyph.symbol, usize::from(glyph.width), self.style);
            *x += glyph.width;
        }
        Ok(())
    }
}

/// Writes a line of the text version with `content`, padded to the card's width inside the frame.
fn text_line(
    f: &mut fmt::Formatter<'_>,
    content: impl FnOnce(&mut TextRow<'_, '_>) -> fmt::Result,
) -> fmt::Result {
    let padding = Repeat(' ', usize::from(PADDING));
    write!(f, "│{padding}")?;
    let mut row = TextRow { f, column: 0 };
    content(&mut row)?;
    row.move_to(CONTENT_WIDTH)?;
    writeln!(f, "{padding}│")
}

/// A line of the content in the text version, cut at the end of the content.
struct TextRow<'r, 'f> {
    f: &'r mut fmt::Formatter<'f>,
    /// The column that the next text starts in.
    column: u16,
}

impl Canvas for TextRow<'_, '_> {
    fn move_to(&mut self, column: u16) -> fmt::Result {
        let spaces = column.min(CONTENT_WIDTH).saturating_sub(self.column);
        self.column += spaces;
        write!(self.f, "{}", Repeat(' ', usize::from(spaces)))
    }

    fn write(&mut self, text: impl Display, _look: Look) -> fmt::Result {
        write!(self, "{text}")
    }
}

impl fmt::Write for TextRow<'_, '_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for glyph in fitting(s, CONTENT_WIDTH.saturating_sub(self.column)) {
            self.f.write_str(glyph.symbol)?;
            self.column += glyph.width;
        }
        Ok(())
    }
}

/// A grapheme that a row shows, and the columns that the grapheme takes up.
struct Glyph<'a> {
    symbol: &'a str,
    width: u16,
}

/// The graphemes of `text` that a row shows in `room` columns, as [`Buffer::set_stringn`] picks
/// them: the graphemes that take up columns and hold no control characters, up to the first one
/// that doesn't fit.
///
/// Both versions of the card write through this, so that they cut a value in the same place.
fn fitting(text: &str, room: u16) -> impl Iterator<Item = Glyph<'_>> {
    let mut left = room;
    text.graphemes(true)
        .filter(|symbol| !symbol.contains(char::is_control))
        .map(|symbol| Glyph {
            symbol,
            width: symbol.cell_width(),
        })
        .filter(|glyph| glyph.width > 0)
        .map_while(move |glyph| {
            left = left.checked_sub(glyph.width)?;
            Some(glyph)
        })
}

/// `char` written `count` times.
struct Repeat(char, usize);

impl Display for Repeat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (0..self.1).try_for_each(|_| f.write_char(self.0))
    }
}

/// Draws the letters of `text` with a space between each two, centered in `area` on row `y`,
/// each in the style that `style` gives for the letter's place, from 0 for the first letter to 1
/// for the last.
///
/// Every letter of `text` has to take up one column.
fn draw_spaced(
    text: impl Display,
    area: Rect,
    y: u16,
    style: impl Fn(f32) -> Style,
    buf: &mut Buffer,
) {
    let letters = u16::try_from(display_width(&text)).unwrap_or(u16::MAX);
    let width = letters.saturating_mul(2).saturating_sub(1);
    let mut spaced = Spaced {
        buf,
        start: (area.x + area.width.saturating_sub(width) / 2, y).into(),
        index: 0,
        last: f32::from(letters.saturating_sub(1).max(1)),
        style,
    };
    let _ = write!(spaced, "{text}");
}

/// Draws the letters that are written to it with a space between each two.
struct Spaced<'a, S> {
    buf: &'a mut Buffer,
    /// The cell of the first letter.
    start: Position,
    /// The place of the next letter, counted from 0.
    index: u16,
    /// The place of the last letter, or 1 if there's only one letter.
    last: f32,
    /// The style for the place of a letter, from 0 for the first letter to 1 for the last.
    style: S,
}

impl<S: Fn(f32) -> Style> fmt::Write for Spaced<'_, S> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for letter in s.chars() {
            let x = self.start.x.saturating_add(self.index.saturating_mul(2));
            if let Some(cell) = self.buf.cell_mut((x, self.start.y)) {
                let style = (self.style)(f32::from(self.index) / self.last);
                cell.set_char(letter).set_style(style);
            }
            self.index = self.index.saturating_add(1);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use clap::ValueEnum as _;
    use jiff::civil::{Time, date};
    use jiff::tz::TimeZone;
    use rstest::{fixture, rstest};
    use unicode_width::UnicodeWidthStr as _;

    use super::*;
    use crate::command::client::wrapped::content::same_age::SAME_AGE;
    use crate::command::client::wrapped::demo::DemoProfile;
    use crate::command::client::wrapped::facts::history::{AuthorStats, CommandCount};
    use crate::command::client::wrapped::period::WrappedYear;
    use crate::command::client::wrapped::player::palette::ColorDepth;
    use crate::command::client::wrapped::player::script::Step;
    use crate::command::client::wrapped::verdict::{
        CommandsArchetype, FailuresArchetype, MannersArchetype, SleepSchedule, Window,
    };

    /// Where the card sits on the smallest screen: in the middle, above the prompt's row.
    const CARD: Rect = Rect::new(2, 1, CARD_WIDTH, CARD_HEIGHT);

    #[fixture]
    fn year() -> WrappedYear {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        WrappedYear::resolve(Some(2026), &now).unwrap()
    }

    /// The facts of every demo profile, each with the profile.
    fn profiles(year: &WrappedYear) -> impl Iterator<Item = Profiled> {
        DemoProfile::value_variants().iter().map(|&profile| Profiled {
            profile,
            facts: profile.facts(year.clone()),
        })
    }

    /// The facts of a demo profile.
    struct Profiled {
        profile: DemoProfile,
        facts: Facts,
    }

    fn card(facts: &Facts) -> SummaryCard {
        SummaryCard::new(facts, &Verdicts::of(facts))
    }

    /// The card drawn on the smallest screen at `depth`, with `logo` if there's one.
    fn drawn(card: &SummaryCard, logo: Option<&mut Logo>, depth: ColorDepth) -> Buffer {
        let palette = Palette::new(depth);
        let area = Rect::new(0, 0, MIN_WIDTH, MIN_HEIGHT);
        let mut buf = Buffer::empty(area);
        draw_stage(&palette, area, &mut buf);
        card.draw(logo, &palette, area, &mut buf);
        buf
    }

    /// The text of each row of `rect` in `buf`, untrimmed, without the cells that a wide
    /// grapheme hides.
    fn rows(buf: &Buffer, rect: Rect) -> Vec<String> {
        let row = |y: u16| {
            let mut text = String::new();
            let mut x = rect.left();
            while x < rect.right() {
                let cell = &buf[(x, y)];
                text.push_str(cell.symbol());
                x += cell.cell_width().max(1);
            }
            text
        };
        (rect.top()..rect.bottom()).map(row).collect()
    }

    /// Checks that the text version of `card` and the drawn card show the same body, in whole
    /// frames, with nothing in the padding.
    fn assert_inside_the_frame(card: &SummaryCard) {
        let lines = text_lines(card);
        let drawn = rows(&drawn(card, None, ColorDepth::TrueColor), CARD);
        assert_eq!(body(&lines), body(&drawn));
        let padding = " ".repeat(usize::from(PADDING));
        for line in lines.iter().chain(&drawn) {
            assert_eq!(line.width(), usize::from(CARD_WIDTH), "{line:?}");
            if line.starts_with('│') {
                let inside = line.trim_start_matches('│').trim_end_matches('│');
                assert!(inside.starts_with(&padding) && inside.ends_with(&padding), "{line:?}");
            }
        }
    }

    /// The card's text version, line by line.
    fn text_lines(card: &SummaryCard) -> Vec<String> {
        card.text().to_string().lines().map(str::to_owned).collect()
    }

    /// Whether `row` is a row of the card's header, which shows the logo and the title.
    fn is_header(row: &str) -> bool {
        let block = |c: char| ('\u{2580}'..='\u{259F}').contains(&c);
        row.contains("W R A P P E D") || row.contains("WRAPPED") || row.chars().any(block)
    }

    /// Whether `row` has anything between the card's borders.
    fn has_content(row: &str) -> bool {
        row.trim_matches(|c: char| c == '│' || c == ' ').chars().count() > 0
    }

    /// The rows of the card's body, which hold the highlights below the header.
    fn body<'a>(rows: impl IntoIterator<Item = &'a String>) -> Vec<&'a str> {
        let inside = rows.into_iter().map(String::as_str);
        inside.filter(|row| row.starts_with('│') && has_content(row) && !is_header(row)).collect()
    }

    /// Every profile's card fits on the smallest screen, above the prompt, in a whole frame.
    #[rstest]
    fn card_fits_80x24(
        year: WrappedYear,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        for Profiled { profile, facts } in profiles(&year) {
            let buf = drawn(&card(&facts), None, depth);
            let palette = Palette::new(depth);
            for position in buf.area.positions() {
                let cell = &buf[position];
                if !CARD.contains(position) {
                    assert_eq!(cell.symbol(), " ", "{profile:?} at {position:?}");
                    assert_eq!(cell.bg, palette.stage, "{profile:?} at {position:?}");
                }
            }
            let rows = rows(&buf, CARD);
            let last = rows.len() - 1;
            assert!(rows[0].starts_with('╭') && rows[0].ends_with('╮'), "{profile:?}: {rows:#?}");
            assert!(rows[last].starts_with('╰') && rows[last].ends_with('╯'), "{profile:?}");
            for row in &rows[1..last] {
                assert!(row.starts_with('│') && row.ends_with('│'), "{profile:?}: {row:?}");
                // Nothing touches the frame.
                let inside: Vec<char> = row.chars().collect();
                let len = inside.len();
                assert!(inside[1] == ' ' && inside[len - 2] == ' ', "{profile:?}: {row:?}");
            }
            assert!(body(&rows).len() >= 3, "{profile:?}: {rows:#?}");
        }
    }

    /// The text version is box-drawn plain text as wide as the card, with the rows of the card's
    /// body.
    #[rstest]
    fn text_has_the_rows_of_the_card(year: WrappedYear) {
        for Profiled { profile, facts } in profiles(&year) {
            let card = card(&facts);
            let text = card.text().to_string();
            assert!(!text.contains('\x1b'), "{profile:?}: {text}");
            assert!(text.ends_with('\n'), "{profile:?}: {text}");
            let lines = text_lines(&card);
            for line in &lines {
                assert_eq!(line.width(), usize::from(CARD_WIDTH), "{profile:?}: {line:?}");
            }
            let last = lines.len() - 1;
            assert!(lines[0].starts_with('╭') && lines[0].ends_with('╮'), "{profile:?}");
            assert!(lines[last].starts_with('╰') && lines[last].ends_with('╯'), "{profile:?}");
            assert!(lines[1..last].iter().all(|line| line.starts_with('│') && line.ends_with('│')));
            let title = lines.iter().filter(|line| line.contains("ATUIN WRAPPED 2026")).count();
            assert_eq!(title, 1, "{profile:?}: {text}");

            let drawn = rows(&drawn(&card, None, ColorDepth::TrueColor), CARD);
            assert_eq!(body(&lines), body(&drawn), "{profile:?}");
        }
    }

    /// The private words of `facts`: quotes, thread titles, directories, the longest command and
    /// the commands of the sleep schedule's ticker.
    fn private_words(facts: &Facts) -> Vec<String> {
        let history = &facts.history;
        let mut words = Vec::new();
        if let Some(threads) = &facts.threads {
            let summaries = threads.longest.iter().chain(&threads.shortest);
            words.extend(summaries.map(|summary| summary.title.clone()));
        }
        if let Some(manners) = &facts.manners {
            let quotes = manners.berated_quote.iter().chain(&manners.kind_quote);
            words.extend(quotes.map(|quote| quote.text.clone()));
        }
        words.extend(history.first_command.iter().map(|first| first.cwd.clone()));
        words.extend(history.longest_command.clone());
        let sampled = history.sampled_commands.iter().map(|sampled| sampled.command.clone());
        // A one-word sample, such as `ls`, can also be a top command.
        words.extend(sampled.filter(|command| command.contains(' ')));
        words.retain(|word| word.trim().chars().count() > 1);
        words
    }

    /// The card and its text leave out quotes, thread titles, directories and everything else that
    /// the viewer might not want to share.
    #[rstest]
    fn card_text_has_no_private_text(year: WrappedYear) {
        let mut checked = 0;
        for Profiled { profile, facts } in profiles(&year) {
            let card = card(&facts);
            let text = card.text().to_string();
            let drawn = rows(&drawn(&card, None, ColorDepth::TrueColor), CARD).join("\n");
            assert!(!text.is_empty(), "{profile:?}");
            for word in private_words(&facts) {
                checked += 1;
                assert!(!text.contains(&word), "{profile:?}: {word:?} in {text}");
                assert!(!drawn.contains(&word), "{profile:?}: {word:?} in {drawn}");
            }
        }
        assert!(checked > 40, "{checked}");
    }

    /// The labels of the rows that the text version shows.
    fn labels(card: &SummaryCard) -> Vec<&'static str> {
        const LABELS: [&str; 10] = [
            "You ",
            "Your agents",
            "Top command",
            "Terminal age",
            "Same age as",
            "Commands",
            "Failures",
            "Sleep",
            "Manners",
            "Threads",
        ];
        let text = card.text().to_string();
        LABELS
            .into_iter()
            .filter(|label| {
                text.contains(&format!("│   {label}")) || { text.contains(&format!("  {label}  ")) }
            })
            .collect()
    }

    /// Facts that a year can lack.
    #[derive(Debug, Clone, Copy)]
    enum Missing {
        Nothing,
        AgentCommands,
        TopCommand,
        Age,
        CommandsArchetype,
        Failures,
        Sleep,
        Manners,
        Archetypes,
        Threads,
    }

    impl Missing {
        /// Takes the missing facts away from `facts` and `verdicts`.
        fn take_away(self, facts: &mut Facts, verdicts: &mut Verdicts) {
            match self {
                Self::Nothing => {}
                Self::AgentCommands => {
                    facts.history.agent = AuthorStats::default();
                    verdicts.comparison = None;
                    verdicts.difference = None;
                }
                Self::TopCommand => facts.history.user.top.clear(),
                Self::Age => verdicts.age = None,
                Self::CommandsArchetype => verdicts.commands = None,
                Self::Failures => verdicts.failures = None,
                Self::Sleep => verdicts.sleep = None,
                Self::Manners => verdicts.manners = None,
                Self::Archetypes => {
                    verdicts.commands = None;
                    verdicts.failures = None;
                    verdicts.sleep = None;
                    verdicts.manners = None;
                }
                Self::Threads => facts.threads = None,
            }
        }
    }

    /// A row whose facts are missing is left out, and the other rows stay.
    #[rstest]
    #[case::nothing(Missing::Nothing, &[])]
    #[case::agent_commands(Missing::AgentCommands, &["Your agents"])]
    #[case::top_command(Missing::TopCommand, &["Top command"])]
    #[case::age(Missing::Age, &["Terminal age", "Same age as"])]
    #[case::commands_archetype(Missing::CommandsArchetype, &["Commands"])]
    #[case::failures(Missing::Failures, &["Failures"])]
    #[case::sleep(Missing::Sleep, &["Sleep"])]
    #[case::manners(Missing::Manners, &["Manners"])]
    #[case::archetypes(Missing::Archetypes, &["Commands", "Failures", "Sleep", "Manners"])]
    #[case::threads(Missing::Threads, &["Threads"])]
    fn card_omits_missing_rows(
        year: WrappedYear,
        #[case] without: Missing,
        #[case] missing: &[&str],
    ) {
        let mut facts = DemoProfile::Typical.facts(year);
        let mut verdicts = Verdicts::of(&facts);
        let all = labels(&SummaryCard::new(&facts, &verdicts));
        assert_eq!(all.len(), 10, "{all:?}");

        without.take_away(&mut facts, &mut verdicts);
        let card = SummaryCard::new(&facts, &verdicts);
        let expected: Vec<_> = all.into_iter().filter(|label| !missing.contains(label)).collect();
        assert_eq!(labels(&card), expected);
        // The card still shows the rows that are left.
        let drawn = rows(&drawn(&card, None, ColorDepth::TrueColor), CARD);
        assert_eq!(body(&text_lines(&card)), body(&drawn));
    }

    /// A user who didn't run any commands, but whose agents did, gets the agents' row without a
    /// comparison.
    #[rstest]
    fn agents_alone_read_as_a_plain_count(year: WrappedYear) {
        let mut facts = DemoProfile::AgentHeavy.facts(year);
        facts.history.user = AuthorStats::default();
        let verdicts = Verdicts::of(&facts);
        let card = SummaryCard::new(&facts, &verdicts);

        let lines = text_lines(&card);
        assert!(!labels(&card).contains(&"You "), "{lines:#?}");
        let agents = format!("Your agents   {} commands", Grouped(facts.history.agent.commands));
        let row = lines.iter().find(|line| line.contains("Your agents")).unwrap();
        assert_eq!(row.trim_matches(['│', ' ']), agents);
        let drawn = rows(&drawn(&card, None, ColorDepth::TrueColor), CARD);
        assert_eq!(body(&lines), body(&drawn));
    }

    /// On a thin year, the card shows the share of the commands that the totals scene tells, on
    /// the row of the side that ran most of them, and neither of them shows a rate that reads as
    /// zero.
    #[rstest]
    #[case::user_dominates(
        30,
        3,
        ["You           30 commands, 90.9% of the total", "Your agents   3 commands"],
        "You ran 90.9% of your commands."
    )]
    #[case::agents_dominate(
        3,
        9_400,
        ["You           3 commands", "Your agents   9,400 commands, 99.9% of the total"],
        "Your agents ran 99.9% of your commands."
    )]
    fn thin_years_tell_the_share_alike(
        year: WrappedYear,
        #[case] user: u64,
        #[case] agent: u64,
        #[case] expected_rows: [&str; 2],
        #[case] answer: &str,
    ) {
        let mut facts = DemoProfile::Typical.facts(year);
        facts.history.user.commands = user;
        facts.history.agent.commands = agent;
        let verdicts = Verdicts::of(&facts);
        let card = text_lines(&SummaryCard::new(&facts, &verdicts));
        let scene = totals::scene(&facts, &verdicts).expect("both sides ran commands");
        let told: Vec<String> = scene
            .steps
            .iter()
            .filter_map(|step| match step {
                Step::Line(prose) | Step::Reveal { prose, .. } | Step::Boxed { prose, .. } => {
                    Some(prose.to_string())
                }
                _ => None,
            })
            .collect();

        let row = |label: &str| {
            let line = card.iter().find(|line| line.contains(label)).unwrap();
            line.trim_matches(['│', ' ']).to_owned()
        };
        assert_eq!([row("You "), row("Your agents")], expected_rows);
        assert!(told.iter().any(|line| line == answer), "{told:#?}");
        assert!(!card.iter().chain(&told).any(|line| line.contains("0.0")), "{card:#?}{told:#?}");
    }

    /// The terminal age keeps its rows when the verdict doesn't name any habits.
    #[rstest]
    fn age_without_habits_keeps_its_rows(year: WrappedYear) {
        let facts = DemoProfile::Typical.facts(year);
        let mut verdicts = Verdicts::of(&facts);
        let age = verdicts.age.as_mut().unwrap();
        age.habits.tools.clear();
        let years = age.age;
        let thing = age.same_age_as;
        let card = SummaryCard::new(&facts, &verdicts);

        let lines = text_lines(&card);
        let row = |label: &str| {
            let line = lines.iter().find(|line| line.contains(label)).unwrap();
            line.trim_matches(['│', ' ']).to_owned()
        };
        assert_eq!(row("Terminal age"), format!("Terminal age  {years}"));
        assert_eq!(row("Same age as"), format!("Same age as   {thing}"));
    }

    /// Extreme values stay inside the frame, and the text version cuts them where the drawn
    /// card does.
    #[rstest]
    fn extreme_values_stay_inside_the_frame(year: WrappedYear) {
        let mut facts = DemoProfile::Typical.facts(year);
        // The verdicts add the counts up, so the counts leave room for the sum.
        facts.history.user.commands = u64::MAX / 2;
        facts.history.agent.commands = u64::MAX / 2 - 1;
        facts.history.user.top = vec![CommandCount {
            command: "x".repeat(200),
            count: u64::MAX,
        }];
        let threads = facts.threads.as_mut().unwrap();
        threads.started = u32::MAX;
        threads.tokens = u64::MAX;
        threads.talking = Duration::MAX;
        let mut verdicts = Verdicts::of(&facts);
        verdicts.commands = Some(CommandsArchetype::Symbiosis);
        verdicts.failures = Some(FailuresArchetype::TrainingData);
        verdicts.sleep = Some(SleepSchedule::NeedsHelp(Window {
            start: Time::midnight(),
            end: Time::midnight(),
        }));
        verdicts.manners = Some(MannersArchetype::TortureChamber);
        let age = verdicts.age.as_mut().unwrap();
        age.age = u8::MAX;
        age.same_age_as =
            "the longest thing that anyone could be the same age as, which goes on and on";
        let card = SummaryCard::new(&facts, &verdicts);

        assert_inside_the_frame(&card);
        let lines = text_lines(&card);
        let full = lines.iter().filter(|line| line.contains("Your agents")).count();
        assert_eq!(full, 1, "{lines:#?}");
    }

    /// The text version and the drawn card cut a value that is too long in the same place,
    /// leave out control characters and graphemes without width, and never split a wide
    /// grapheme.
    #[rstest]
    #[case::ascii("x".repeat(80))]
    #[case::wide_straddling_the_end(format!("a{}", "字".repeat(40)))]
    #[case::wide_fitting_the_end("字".repeat(40))]
    #[case::control_characters(format!("\x1b[31mred\x07{}", "y".repeat(80)))]
    #[case::zero_width(format!("a\u{200B}b{}", "z".repeat(80)))]
    fn text_and_cells_cut_alike(year: WrappedYear, #[case] long: String) {
        let card = SummaryCard {
            year: year.year,
            lines: vec![row("Value", prose!("{value}", value = long))],
        };
        assert_inside_the_frame(&card);
        let text = card.text().to_string();
        assert!(!text.contains(['\x1b', '\x07']), "{text}");
    }

    /// The threads row leaves out the tokens if none were counted.
    #[rstest]
    fn threads_without_tokens_leave_the_tokens_out(year: WrappedYear) {
        let mut facts = DemoProfile::Typical.facts(year);
        facts.threads.as_mut().unwrap().tokens = 0;
        let lines = text_lines(&card(&facts));
        let threads = lines.iter().find(|line| line.contains("Threads")).unwrap();
        assert_eq!(threads.trim_matches(['│', ' ']), "Threads       48 threads");
    }

    /// The time talking to agents sits under the threads row, with a blank label.
    #[rstest]
    fn talking_time_sits_under_the_thread_count(year: WrappedYear) {
        let facts = DemoProfile::Typical.facts(year);
        let talking = Talking::new(facts.threads.as_ref().unwrap().talking).short();
        let card = card(&facts);
        let lines = text_lines(&card);
        let at = lines.iter().position(|line| line.contains("Threads")).unwrap();
        let value_column = lines[at].find("48 threads").unwrap();
        assert_eq!(lines[at + 1].trim_matches(['│', ' ']), format!("{talking} talking to agents"));
        assert_eq!(lines[at + 1].find(&talking.to_string()).unwrap(), value_column);
        let drawn = rows(&drawn(&card, None, ColorDepth::TrueColor), CARD);
        assert_eq!(body(&lines), body(&drawn));
    }

    /// Threads facts without any started threads leave out the threads section.
    #[rstest]
    fn threads_without_started_threads_are_left_out(year: WrappedYear) {
        let mut facts = DemoProfile::Typical.facts(year);
        facts.threads.as_mut().unwrap().started = 0;
        let card = card(&facts);
        let labels = labels(&card);
        assert!(!labels.contains(&"Threads"), "{labels:?}");
        assert!(labels.contains(&"Your agents"), "{labels:?}");
    }

    /// Without agents, the card leaves out the rows about agents and threads, and keeps the rest.
    #[rstest]
    fn solo_card_leaves_the_agents_out(year: WrappedYear) {
        let card = card(&DemoProfile::Solo.facts(year));
        assert_eq!(labels(&card), [
            "You ",
            "Top command",
            "Terminal age",
            "Same age as",
            "Commands",
            "Failures",
            "Sleep",
        ]);
    }

    /// The command of the code piece of `prose`.
    fn code(pieces: &[Piece]) -> Option<&str> {
        pieces.iter().find_map(|piece| match piece {
            Piece::Text {
                text,
                role: Role::Code,
            } => Some(text.as_str()),
            _ => None,
        })
    }

    /// How the card shows a top command that the scene's list cuts.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Cut {
        /// The card shows the command as the list shows it.
        AsListed,
        /// The list is wider than the card's row, so the card cuts the command shorter.
        Shorter,
    }

    /// The top command shows as the top-commands scene shows it, cut where the scene cuts it.
    #[rstest]
    #[case::short_beside_the_agents(DemoProfile::Typical, "git".to_owned(), Cut::AsListed)]
    #[case::short_alone(DemoProfile::Solo, "git".to_owned(), Cut::AsListed)]
    #[case::long_beside_the_agents(DemoProfile::Typical, "x".repeat(90), Cut::AsListed)]
    #[case::long_alone(DemoProfile::Solo, "x".repeat(90), Cut::Shorter)]
    fn top_command_reads_as_the_list_shows_it(
        year: WrappedYear,
        #[case] profile: DemoProfile,
        #[case] command: String,
        #[case] cut: Cut,
    ) {
        let mut facts = profile.facts(year);
        facts.history.user.top[0] = CommandCount {
            command,
            count: 4_321,
        };
        let verdicts = Verdicts::of(&facts);
        let scene = top_commands::scene(&facts, &verdicts).expect("the profile has top commands");
        let listed = scene.steps.iter().find_map(|step| match step {
            Step::Columns(columns) => {
                code(columns.lists[0].items[0].entry.pieces()).map(str::to_owned)
            }
            _ => None,
        });
        let listed = listed.expect("the scene lists the user's commands");

        let card = SummaryCard::new(&facts, &verdicts);
        let text = card.text().to_string();
        let row = text.lines().find(|line| line.contains("Top command")).expect("a top command");
        let (_, value) = row.split_once("Top command").expect("the row has its label");
        let (shown, _) = value.trim_start().split_once(", 4,321 times").expect("a count");
        match cut {
            Cut::AsListed => assert_eq!(shown, listed),
            Cut::Shorter => {
                let kept = shown.strip_suffix('…').expect("the command is cut");
                assert!(listed.starts_with(kept) && kept.len() < listed.len() - 1, "{shown}");
            }
        }
    }

    /// Every thing that a terminal age can be as old as fits on the card in full.
    #[rstest]
    fn every_same_age_thing_fits(year: WrappedYear) {
        let facts = DemoProfile::Typical.facts(year);
        let mut verdicts = Verdicts::of(&facts);
        for entry in SAME_AGE {
            if let Some(age) = &mut verdicts.age {
                age.same_age_as = entry.thing;
            }
            let card = SummaryCard::new(&facts, &verdicts);
            let drawn = rows(&drawn(&card, None, ColorDepth::TrueColor), CARD);
            assert!(drawn.iter().any(|row| row.contains(entry.thing)), "{drawn:#?}");
        }
    }

    /// Every archetype's name fits in either column, next to the longest names of the other
    /// kinds, with or without the commands archetype.
    #[rstest]
    fn every_archetype_name_fits(year: WrappedYear) {
        let facts = DemoProfile::Typical.facts(year);
        let window = Window {
            start: Time::midnight(),
            end: Time::midnight(),
        };
        let commands = [
            None,
            Some(CommandsArchetype::PromptEngineer),
            Some(CommandsArchetype::Symbiosis),
            Some(CommandsArchetype::Artisan),
        ];
        let failures = [
            FailuresArchetype::Agentmogged,
            FailuresArchetype::TrainingData,
            FailuresArchetype::HumanLlm,
        ];
        let sleep = [
            SleepSchedule::NightOwl(window),
            SleepSchedule::EarlyBird(window),
            SleepSchedule::ResponsibleAdult(window),
            SleepSchedule::NeedsHelp(window),
            SleepSchedule::AllHours,
        ];
        let manners = [
            MannersArchetype::TortureChamber,
            MannersArchetype::Grandmother,
            MannersArchetype::ToxicEx,
            MannersArchetype::Politician,
        ];
        let mut verdicts = Verdicts::of(&facts);
        for commands in commands {
            for failures in failures {
                for sleep in sleep {
                    for manners in manners {
                        verdicts.commands = commands;
                        verdicts.failures = Some(failures);
                        verdicts.sleep = Some(sleep);
                        verdicts.manners = Some(manners);
                        let card = SummaryCard::new(&facts, &verdicts);
                        let lines = text_lines(&card);
                        let drawn = rows(&drawn(&card, None, ColorDepth::TrueColor), CARD);
                        assert_eq!(body(&lines), body(&drawn));
                        let names = [
                            commands.map(totals::badge),
                            Some(super::failures::badge(failures)),
                            Some(super::sleep::badge(sleep)),
                            Some(super::manners::badge(manners)),
                        ];
                        for badge in names.into_iter().flatten() {
                            let name = format!(" {} ", badge.name.to_uppercase());
                            assert!(lines.iter().any(|line| line.contains(&name)), "{lines:#?}");
                        }
                        // A name never runs into the label of the archetype on its right.
                        for line in &lines {
                            assert!(!line.contains(" Failures") || line.contains("  Failures  "));
                            assert!(!line.contains(" Manners") || line.contains("  Manners  "));
                        }
                    }
                }
            }
        }
    }

    /// The badges of the typical profile's archetypes.
    fn typical_badges(facts: &Facts) -> [Badge; 4] {
        let verdicts = Verdicts::of(facts);
        [
            totals::badge(verdicts.commands.expect("a commands archetype")),
            failures::badge(verdicts.failures.expect("a failures archetype")),
            sleep::badge(verdicts.sleep.expect("a sleep schedule")),
            manners::badge(verdicts.manners.expect("a manners archetype")),
        ]
    }

    /// The cell where `text` starts in `buf`.
    fn find(buf: &Buffer, text: &str) -> Position {
        let area = buf.area;
        let rows = rows(buf, area);
        for (y, row) in (area.top()..).zip(&rows) {
            if let Some(at) = row.find(text) {
                let x = u16::try_from(row[..at].width()).unwrap();
                return Position::new(x, y);
            }
        }
        panic!("{text:?} isn't in {rows:#?}");
    }

    /// Each archetype's name shows in capitals on the archetype's flood, at both color depths.
    #[rstest]
    fn archetype_names_wear_their_floods(
        year: WrappedYear,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let facts = DemoProfile::Typical.facts(year);
        let buf = drawn(&card(&facts), None, depth);
        for badge in typical_badges(&facts) {
            let name = badge.name.to_uppercase();
            let at = find(&buf, &name);
            let flood = depth.quantize_flood(badge.flood);
            let width = u16::try_from(name.width()).unwrap();
            for x in at.x - 1..=at.x + width {
                let cell = &buf[(x, at.y)];
                assert_eq!(cell.bg, flood.background, "{name} at {x}");
            }
            assert_eq!(buf[at].fg, flood.foreground, "{name}");
        }
    }

    /// The numbers show in the value color, the labels in the muted color and the top command in
    /// the code color.
    #[rstest]
    fn card_uses_the_palette_roles(
        year: WrappedYear,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let facts = DemoProfile::Typical.facts(year);
        let palette = Palette::new(depth);
        let buf = drawn(&card(&facts), None, depth);
        let fg = |text: &str| buf[find(&buf, text)].fg;
        let commands = Grouped(facts.history.user.commands).to_string();
        assert_eq!(fg(&format!("{commands} commands")), palette.value);
        assert_eq!(fg("Your agents"), palette.muted);
        assert_eq!(fg("Top command"), palette.muted);
        let top = &facts.history.user.top[0].command;
        assert_eq!(fg(&format!("{top}, ")), palette.code);
        assert_eq!(buf[CARD.as_position()].fg, palette.frame);
    }

    /// The card shows the logo image where the terminal can show images, and the logotype
    /// elsewhere, in the card's header.
    #[rstest]
    fn card_shows_the_logo(year: WrappedYear) {
        let facts = DemoProfile::Typical.facts(year);
        let card = card(&facts);
        let header = Rect::new(CARD.x + 1, CARD.y + 1, CARD.width - 2, 8);

        let mut logo = Logo::kitty(7);
        let buf = drawn(&card, Some(&mut logo), ColorDepth::TrueColor);
        let image = |position: &Position| buf[*position].symbol().contains('\u{10EEEE}');
        let placed: Vec<Position> = buf.area.positions().filter(image).collect();
        assert!(!placed.is_empty());
        assert!(placed.iter().all(|&position| header.contains(position)), "{placed:?}");
        assert!(!rows(&buf, CARD).iter().any(|row| row.contains(LOGOTYPE.truecolor.glyphs[2])));

        let buf = drawn(&card, None, ColorDepth::TrueColor);
        let at = find(&buf, LOGOTYPE.truecolor.glyphs[2]);
        assert!(header.contains(at), "{at:?}");
        assert!(rows(&buf, header).iter().any(|row| row.contains("W R A P P E D")));
        assert!(rows(&buf, header).iter().any(|row| row.contains("2 0 2 6")));
    }
}
