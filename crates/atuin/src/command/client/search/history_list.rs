use std::time::Duration;

use atuin_client::history::History;
use atuin_client::settings::{UiColumn, UiColumnType};
use atuin_client::theme::{Meaning, Theme};
use atuin_common::string::align::Alignment;
use atuin_common::string::ellipsis::{Indicator, Pos};
use atuin_common::string::{EllipsizeExt as _, EscapeNonPrintablePosixExt as _, Measure};
use atuin_common::time::{DateTimeExt, DurationExt, TimestampExt};
use easy_cast::Conv;
use itertools::Itertools;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use ratatui::backend::FromCrossterm;
use ratatui::buffer::Buffer;
use ratatui::crossterm::style;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, StatefulWidget, Widget};

use super::engines::{AnySearchEngine, Highlighter, SearchEngine as _};
use super::syntax;

pub struct HistoryHighlighter<'a> {
    search_input: &'a str,
    highlighter: Highlighter<'a>,
}

impl<'a> HistoryHighlighter<'a> {
    pub fn new(engine: &AnySearchEngine, search_input: &'a str) -> Self {
        Self {
            search_input,
            highlighter: engine.highlighter(search_input),
        }
    }

    pub fn get_highlight_indices(&mut self, command: &str) -> Vec<usize> {
        (self.highlighter)(command)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EmptyHistoryRow {
    Hidden,
    Prompt,
}

#[allow(clippy::struct_excessive_bools)]
pub struct HistoryList<'a> {
    history: &'a [History],
    block: Option<Block<'a>>,
    inverted: bool,
    /// Apply an alternative highlighting to the selected row
    alternate_highlight: bool,
    now: &'a dyn Fn() -> Timestamp,
    /// Time zone absolute timestamps are rendered in
    tz: &'a TimeZone,
    indicator: &'a str,
    theme: &'a Theme,
    history_highlighter: HistoryHighlighter<'a>,
    show_numeric_shortcuts: bool,
    syntax_highlight: bool,
    empty_history_row: EmptyHistoryRow,
    /// Columns to display (in order, after the indicator)
    columns: &'a [UiColumn],
}

#[derive(Default)]
pub struct ListState {
    offset: usize,
    selected: usize,
    max_entries: usize,
}

impl ListState {
    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    pub fn offset(&self) -> usize {
        self.offset
    }

    pub fn select(&mut self, index: usize) {
        self.selected = index;
    }
}

impl StatefulWidget for HistoryList<'_> {
    type State = ListState;

    fn render(mut self, area: Rect, buf: &mut Buffer, state: &mut Self::State) {
        let list_area = self.block.take().map_or(area, |b| {
            let inner_area = b.inner(area);
            b.render(area, buf);
            inner_area
        });

        if list_area.width < 1 || list_area.height < 1 {
            return;
        }

        if self.history.is_empty() {
            state.offset = 0;
            state.max_entries = 0;

            // Ultracompact mode renders the prompt as part of the selected
            // history row. Preserve that prompt when the current filter has no
            // matches so the UI does not appear blank.
            if self.empty_history_row == EmptyHistoryRow::Prompt {
                DrawState {
                    buf,
                    list_area,
                    x: 0,
                    y: 0,
                    state,
                    inverted: self.inverted,
                    alternate_highlight: self.alternate_highlight,
                    now: &self.now,
                    tz: self.tz,
                    indicator: self.indicator,
                    theme: self.theme,
                    history_highlighter: self.history_highlighter,
                    show_numeric_shortcuts: self.show_numeric_shortcuts,
                    syntax_highlight: self.syntax_highlight,
                    columns: self.columns,
                }
                .render_empty_row();
            }

            return;
        }

        let list_height = usize::conv(list_area.height);

        let (start, end) = self.get_items_bounds(state.selected, state.offset, list_height);
        state.offset = start;
        state.max_entries = end - start;

        let mut s = DrawState {
            buf,
            list_area,
            x: 0,
            y: 0,
            state,
            inverted: self.inverted,
            alternate_highlight: self.alternate_highlight,
            now: &self.now,
            tz: self.tz,
            indicator: self.indicator,
            theme: self.theme,
            history_highlighter: self.history_highlighter,
            show_numeric_shortcuts: self.show_numeric_shortcuts,
            syntax_highlight: self.syntax_highlight,
            columns: self.columns,
        };

        for item in self.history.iter().skip(state.offset).take(end - start) {
            s.render_row(item);

            // reset line
            s.y += 1;
            s.x = 0;
        }
    }
}

impl<'a> HistoryList<'a> {
    #[allow(clippy::too_many_arguments, clippy::fn_params_excessive_bools)]
    pub fn new(
        history: &'a [History],
        inverted: bool,
        alternate_highlight: bool,
        now: &'a dyn Fn() -> Timestamp,
        tz: &'a TimeZone,
        indicator: &'a str,
        theme: &'a Theme,
        history_highlighter: HistoryHighlighter<'a>,
        show_numeric_shortcuts: bool,
        syntax_highlight: bool,
        columns: &'a [UiColumn],
    ) -> Self {
        Self {
            history,
            block: None,
            inverted,
            alternate_highlight,
            now,
            tz,
            indicator,
            theme,
            history_highlighter,
            show_numeric_shortcuts,
            syntax_highlight,
            empty_history_row: EmptyHistoryRow::Hidden,
            columns,
        }
    }

    pub fn block(mut self, block: Block<'a>) -> Self {
        self.block = Some(block);
        self
    }

    pub fn ultracompact(mut self, ultracompact: bool) -> Self {
        self.empty_history_row = if ultracompact {
            EmptyHistoryRow::Prompt
        } else {
            EmptyHistoryRow::Hidden
        };
        self
    }

    fn get_items_bounds(&self, selected: usize, offset: usize, height: usize) -> (usize, usize) {
        let offset = offset.min(self.history.len().saturating_sub(1));

        let max_scroll_space = height.min(10).min(self.history.len() - selected);
        if offset + height < selected + max_scroll_space {
            let end = selected + max_scroll_space;
            (end - height, end)
        } else if selected < offset {
            (selected, selected + height)
        } else {
            (offset, offset + height)
        }
    }
}

/// Cell widths of one result row: the selection indicator, then each configured column.
#[derive(Clone, Copy)]
pub struct RowLayout<'a> {
    columns: &'a [UiColumn],
    width: u16,
}

impl<'a> RowLayout<'a> {
    /// Width of the indicator (`" > "`, a numeric shortcut, or blanks) that starts every row.
    const INDICATOR_WIDTH: u16 = 3;

    pub fn new(columns: &'a [UiColumn], width: u16) -> Self {
        Self { columns, width }
    }

    /// Width every expanding column gets once the indicator and the fixed columns are placed.
    fn expand_width(self) -> u16 {
        let fixed = self
            .columns
            .iter()
            .filter(|c| !c.expand)
            .map(|c| c.width.saturating_add(1))
            .fold(0, u16::saturating_add);
        self.width.saturating_sub(Self::INDICATOR_WIDTH.saturating_add(fixed))
    }

    fn column_width(self, column: &UiColumn) -> u16 {
        if column.expand {
            self.expand_width()
        } else {
            column.width
        }
    }

    /// Cells the command text gets before it is ellipsized, or `None` without a command column.
    ///
    /// The command runs to the end of the row whether or not its column expands.
    pub fn command_width(self) -> Option<u16> {
        let command = self.columns.iter().position(|c| c.column_type == UiColumnType::Command)?;
        let start = self.columns[..command]
            .iter()
            .map(|c| self.column_width(c).saturating_add(1))
            .fold(Self::INDICATOR_WIDTH, u16::saturating_add);
        Some(self.width.saturating_sub(start))
    }
}

#[allow(clippy::struct_excessive_bools)]
struct DrawState<'a> {
    buf: &'a mut Buffer,
    list_area: Rect,
    x: u16,
    y: u16,
    state: &'a ListState,
    inverted: bool,
    alternate_highlight: bool,
    now: &'a dyn Fn() -> Timestamp,
    /// Time zone absolute timestamps are rendered in
    tz: &'a TimeZone,
    indicator: &'a str,
    theme: &'a Theme,
    history_highlighter: HistoryHighlighter<'a>,
    show_numeric_shortcuts: bool,
    syntax_highlight: bool,
    columns: &'a [UiColumn],
}

// these encode the slices of `" > "`, `" {n} "`, or `"   "` in a compact form.
// Yes, this is a hack, but it makes me feel happy
static SLICES: &str = " > 1 2 3 4 5 6 7 8 9   ";

impl DrawState<'_> {
    fn render_empty_row(&mut self) {
        self.index();
        self.draw(
            self.history_highlighter.search_input,
            Style::from_crossterm(self.theme.as_style(Meaning::Base)),
        );
    }

    /// Render a complete row for a history item based on configured columns.
    fn render_row(&mut self, h: &History) {
        self.index();

        let layout = RowLayout::new(self.columns, self.list_area.width);

        let style = self.theme.as_style(Meaning::Base);
        // Render each configured column
        for (idx, column) in self.columns.iter().enumerate() {
            if idx != 0 {
                self.draw(" ", Style::from_crossterm(style));
            }
            let width = layout.column_width(column);
            match column.column_type {
                UiColumnType::Duration => self.duration(h, width),
                UiColumnType::Time => self.time(h, width),
                UiColumnType::Datetime => self.datetime(h, width),
                UiColumnType::Directory => self.directory(h, width),
                UiColumnType::Host => self.host(h, width),
                UiColumnType::User => self.user(h, width),
                UiColumnType::Exit => self.exit_code(h, width),
                UiColumnType::Command => self.command(h, width),
            }
        }
    }

    fn index(&mut self) {
        if !self.show_numeric_shortcuts {
            let i = usize::conv(self.y) + self.state.offset;
            let is_selected = i == self.state.selected();
            let prompt: &str = if is_selected {
                self.indicator
            } else {
                "   "
            };
            self.draw(prompt, Style::default());
            return;
        }

        // these encode the slices of `" > "`, `" {n} "`, or `"   "` in a compact form.
        // Yes, this is a hack, but it makes me feel happy

        let i = usize::conv(self.y) + self.state.offset;
        let i = i.checked_sub(self.state.selected);
        let i = i.unwrap_or(10).min(10) * 2;
        let prompt: &str = if i == 0 {
            self.indicator
        } else {
            &SLICES[i..i + 3]
        };
        self.draw(prompt, Style::default());
    }

    fn duration(&mut self, h: &History, width: u16) {
        let style = self.theme.as_style(if h.success() {
            Meaning::AlertInfo
        } else {
            Meaning::AlertError
        });
        let duration = Duration::saturating_from_nanos_i64(h.duration);
        let formatted = duration.display().largest_unit().to_string();
        let w = usize::conv(width);
        // Right-align within the column, ellipsizing if it somehow overflows.
        let display = formatted.pad_ellipsize(
            Measure::Columns(w),
            Pos::End,
            Indicator::UNICODE,
            Alignment::End,
        );
        self.draw(&display, Style::from_crossterm(style));
    }

    fn time(&mut self, h: &History, width: u16) {
        let style = self.theme.as_style(Meaning::Guidance);

        let time = (self.now)().saturating_duration_since(h.timestamp).display().largest_unit();

        // Format as "Xs ago" right-aligned within column width
        let w = usize::conv(width);
        let time_str = format!("{time} ago");

        let display = time_str.pad_ellipsize(
            Measure::Columns(w),
            Pos::End,
            Indicator::UNICODE,
            Alignment::End,
        );
        self.draw(&display, Style::from_crossterm(style));
    }

    fn command(&mut self, h: &History, _width: u16) {
        let mut style = self.theme.as_style(Meaning::Base);
        let mut row_highlighted = false;
        if !self.alternate_highlight
            && (usize::conv(self.y) + self.state.offset == self.state.selected)
        {
            row_highlighted = true;
            // if not applying alternative highlighting to the whole row, color the command
            style = self.theme.as_style(Meaning::AlertError);
            style.attributes.set(style::Attribute::Bold);
        }

        // Build the normalized command string (whitespace-collapsed, control chars escaped)
        let normalized: String =
            h.command.escape_non_printable().split_ascii_whitespace().join(" ");

        let highlight_indices = self.history_highlighter.get_highlight_indices(&normalized);

        // The selected row keeps its single highlight color.
        let syntax = if self.syntax_highlight && !row_highlighted {
            syntax::classify(&normalized, h.shell.as_deref())
        } else {
            Vec::new()
        };

        // Calculate the available width for the command text.
        // `self.x` is already past the indicator and any preceding columns,
        // so the remaining width is how far we can draw.
        let avail = usize::conv(self.list_area.width.saturating_sub(self.x));

        // Truncate long commands from the middle to show both start and end,
        // so users can identify commands even in narrow terminals (issue #3596).
        let ellipsized =
            normalized.ellipsize(Measure::Columns(avail), Pos::Middle, Indicator::UNICODE);
        let display = ellipsized.to_string();
        let style_at = |i: usize| {
            // Map each output cell back to its source byte and test the existing
            // highlight set; a cell on the spliced ellipsis maps to None and is
            // never highlighted (this is why the "…" is never bolded).
            let source_byte = ellipsized.source_index(i);
            let highlighted = source_byte.is_some_and(|b| highlight_indices.contains(&b));
            (source_byte.and_then(|b| syntax.get(b)).copied(), highlighted)
        };

        let mut chars = display.char_indices().peekable();
        while let Some((start, ch)) = chars.next() {
            if self.x > self.list_area.width {
                return;
            }
            let run @ (meaning, highlighted) = style_at(start);
            let mut end = start + ch.len_utf8();
            // Draw a run of ASCII in one style with one call. Draw every other character on its
            // own, because ratatui merges the characters of a grapheme cluster. For example, the
            // two halves of a flag would become one symbol.
            while ch.is_ascii()
                && let Some((i, _)) =
                    chars.next_if(|&(i, next)| next.is_ascii() && style_at(i) == run)
            {
                end = i + 1;
            }

            let mut run_style = meaning.map_or(style, |meaning| self.theme.as_style(meaning));
            if highlighted {
                if row_highlighted {
                    run_style = self.theme.as_style(Meaning::AlertWarn);
                }
                run_style.attributes.set(style::Attribute::Bold);
            }
            self.draw(&display[start..end], Style::from_crossterm(run_style));
        }
    }

    /// Render the absolute datetime column (e.g., "2025-01-22 14:35")
    fn datetime(&mut self, h: &History, width: u16) {
        let style = self.theme.as_style(Meaning::Annotation);
        let formatted = self.tz.to_datetime(h.timestamp).display().ymd_hm().to_string();
        let w = usize::conv(width);
        let display = formatted.pad_ellipsize(
            Measure::Columns(w),
            Pos::End,
            Indicator::UNICODE,
            Alignment::Start,
        );
        self.draw(&display, Style::from_crossterm(style));
    }

    /// Render the directory column (working directory, truncated)
    fn directory(&mut self, h: &History, width: u16) {
        let style = self.theme.as_style(Meaning::Annotation);
        let w = usize::conv(width);
        let cwd = &h.cwd;
        // Elide from the left with "…" so the leaf directory stays visible;
        // pad to the column width when it already fits.
        let display = cwd.pad_ellipsize(
            Measure::Columns(w),
            Pos::Start,
            Indicator::UNICODE,
            Alignment::Start,
        );
        self.draw(&display, Style::from_crossterm(style));
    }

    /// Render the host column (just the hostname)
    fn host(&mut self, h: &History, width: u16) {
        let style = self.theme.as_style(Meaning::Annotation);
        let w = usize::conv(width);
        // Database stores hostname as "hostname:username"
        let host = h.cmd_origin.host().into_inner();
        let display =
            host.pad_ellipsize(Measure::Columns(w), Pos::End, Indicator::UNICODE, Alignment::Start);
        self.draw(&display, Style::from_crossterm(style));
    }

    /// Render the user column
    fn user(&mut self, h: &History, width: u16) {
        let style = self.theme.as_style(Meaning::Annotation);
        let w = usize::conv(width);
        // Database stores hostname as "hostname:username"
        let user = h.cmd_origin.user().into_inner();
        let display =
            user.pad_ellipsize(Measure::Columns(w), Pos::End, Indicator::UNICODE, Alignment::Start);
        self.draw(&display, Style::from_crossterm(style));
    }

    /// Render the exit code column
    fn exit_code(&mut self, h: &History, width: u16) {
        let style = if h.success() {
            self.theme.as_style(Meaning::AlertInfo)
        } else {
            self.theme.as_style(Meaning::AlertError)
        };
        let w = usize::conv(width);
        let display = format!("{:>w$}", h.exit);
        self.draw(&display, Style::from_crossterm(style));
    }

    fn draw(&mut self, s: &str, mut style: Style) {
        let cx = self.list_area.left() + self.x;

        let cy = if self.inverted {
            self.list_area.top() + self.y
        } else {
            self.list_area.bottom() - self.y - 1
        };

        if self.alternate_highlight
            && (usize::conv(self.y) + self.state.offset == self.state.selected)
        {
            style = style.add_modifier(Modifier::REVERSED);
        }

        let w = usize::conv(self.list_area.width - self.x);
        self.x += self.buf.set_stringn(cx, cy, s, w, style).0 - cx;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use atuin_client::settings::{SearchMode, Settings};
    use ratatui::style::Color;
    use rstest::{fixture, rstest};

    use super::super::engines;
    use super::*;

    /// A theme that colors each meaning with the ANSI value of a letter, for [`cells`] to show.
    #[fixture]
    fn theme() -> Theme {
        let styles = [
            (Meaning::Base, 'a'),
            (Meaning::AlertError, 'e'),
            (Meaning::AlertWarn, 'm'),
            (Meaning::SyntaxCommand, 'c'),
            (Meaning::SyntaxFlag, 'f'),
            (Meaning::SyntaxString, 's'),
            (Meaning::SyntaxOperator, 'o'),
        ]
        .map(|(meaning, letter)| {
            let style = style::ContentStyle {
                foreground_color: Some(style::Color::AnsiValue(letter as u8)),
                ..Default::default()
            };
            (meaning, style)
        });
        Theme::new("letters".to_owned(), None, HashMap::from(styles))
    }

    /// The text in row `y` after the indicator, and the style of each cell: the letter from
    /// [`theme`], in uppercase if the cell is bold, or `.` if nothing styled the cell.
    fn cells(buf: &Buffer, y: u16) -> (String, String) {
        (RowLayout::INDICATOR_WIDTH..buf.area.width)
            .map(|x| {
                let cell = &buf[(x, y)];
                let letter = match cell.fg {
                    Color::Indexed(letter) => char::from(letter),
                    _ => '.',
                };
                let bold = cell.modifier.contains(Modifier::BOLD);
                (
                    cell.symbol(),
                    if bold {
                        letter.to_ascii_uppercase()
                    } else {
                        letter
                    },
                )
            })
            .unzip()
    }

    #[rstest]
    #[case::match_across_syntax_colors(
        "git log --all|wc",
        "all|w",
        18,
        "git log --all|wc  ",
        "cccaaaaaffFFFOCc..",
        "EEEEEEEEEEMMMMME.."
    )]
    #[case::control_characters(
        "ls\t-la\nfoo\u{7}\u{9b}",
        "foo",
        20,
        "ls^I-la^Jfoo^GM-^[  ",
        "cccccccccCCCcccccc..",
        "EEEEEEEEEMMMEEEEEE.."
    )]
    #[case::wide_characters(
        "echo 日本 git",
        "本",
        14,
        "echo 日 本  git ",
        "ccccaa.A.aaaa.",
        "EEEEEE.M.EEEE."
    )]
    #[case::combining_marks(
        "echo cafe\u{301} e\u{301}x",
        "fe",
        14,
        "echo cafe ex  ",
        "ccccaaaAAaaa..",
        "EEEEEEEMMEEE.."
    )]
    #[case::match_inside_an_emoji(
        "echo a👨\u{200d}👩\u{200d}👧b",
        "👩",
        14,
        "echo a👨 👩 👧 b ",
        "ccccaaa.A.a.a.",
        "EEEEEEE.M.E.E."
    )]
    #[case::emoji_modifier_and_flag(
        "echo 👍🏽 ❤\u{fe0f} 🇳🇱",
        "🇱",
        16,
        "echo 👍 🏽  ❤ 🇳🇱  ",
        "ccccaa.a.aaaaA..",
        "EEEEEE.E.EEEEM.."
    )]
    #[case::halfwidth_voiced_mark("echo ｶﾞ", "echo", 8, "echo ｶﾞ ", "CCCCaaa.", "MMMMEEE.")]
    #[case::emoji_wider_than_measured(
        "echo 👨\u{200d}👩\u{200d}👧 ab",
        "ab",
        10,
        "echo 👨 👩  ",
        "ccccaa.a.a",
        "EEEEEE.E.E"
    )]
    #[case::elided_middle(
        "git commit -m 'hello world'",
        "world",
        16,
        "git comm… world'",
        "cccaaaaaasSSSSSs",
        "EEEEEEEEEEMMMMME"
    )]
    #[case::elided_wide_characters("日本日本日本", "本", 6, "日 …本  ", "c.aC..", "E.EM..")]
    #[case::one_column("git status", "git", 1, "…", "a", "E")]
    #[case::three_columns("git status", "git", 3, "g…s", "Caa", "MEE")]
    fn draws_each_character_in_its_own_style(
        theme: Theme,
        #[case] command: &str,
        #[case] query: &str,
        #[case] width: u16,
        #[case] text: &str,
        #[case] style: &str,
        #[case] selected_style: &str,
    ) {
        let entry: History =
            History::import().timestamp(Timestamp::UNIX_EPOCH).command(command).build().into();
        let history = [entry.clone(), entry];
        let engine = engines::engine(SearchMode::FullText, &Arc::new(Settings::utc()));
        let mut buf = Buffer::empty(Rect::new(0, 0, RowLayout::INDICATOR_WIDTH + width, 2));

        HistoryList::new(
            &history,
            true,
            false,
            &|| Timestamp::UNIX_EPOCH,
            &TimeZone::UTC,
            " > ",
            &theme,
            HistoryHighlighter::new(&engine, query),
            false,
            true,
            &[UiColumn::new(UiColumnType::Command)],
        )
        .render(buf.area, &mut buf, &mut ListState::default());

        assert_eq!(cells(&buf, 0), (text.to_owned(), selected_style.to_owned()));
        assert_eq!(cells(&buf, 1), (text.to_owned(), style.to_owned()));
    }
}
