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
use unicode_width::UnicodeWidthChar as _;

use super::engines::{AnySearchEngine, SearchEngine};
use super::syntax;

pub struct HistoryHighlighter<'a> {
    pub engine: &'a AnySearchEngine,
    pub search_input: &'a str,
}

impl HistoryHighlighter<'_> {
    pub fn get_highlight_indices(&self, command: &str) -> Vec<usize> {
        self.engine.get_highlight_indices(command, self.search_input)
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

    /// Width each expanding column gets once the indicator, fixed columns, and gaps are reserved.
    fn expand_width(self) -> u16 {
        let separator_count =
            u16::try_from(self.columns.len().saturating_sub(1)).unwrap_or(u16::MAX);
        let fixed: u16 = self
            .columns
            .iter()
            .filter(|c| !c.expand)
            .fold(0u16, |acc, c| acc.saturating_add(c.width));
        let expand_count =
            u16::try_from(self.columns.iter().filter(|c| c.expand).count()).unwrap_or(u16::MAX);
        let remaining = self.width.saturating_sub(
            Self::INDICATOR_WIDTH.saturating_add(fixed).saturating_add(separator_count),
        );
        remaining.checked_div(expand_count).unwrap_or(0)
    }

    fn column_width(self, column: &UiColumn) -> u16 {
        if column.expand {
            self.expand_width()
        } else {
            column.width
        }
    }

    /// Cells the command text gets before it is ellipsized, or `None` without a command column.
    pub fn command_width(self) -> Option<u16> {
        let command = self.columns.iter().position(|c| c.column_type == UiColumnType::Command)?;
        let start = self.columns[..command]
            .iter()
            .map(|c| self.column_width(c).saturating_add(1))
            .fold(Self::INDICATOR_WIDTH, u16::saturating_add);
        let col_width = self.column_width(&self.columns[command]);
        Some(col_width.min(self.width.saturating_sub(start)))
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

    fn command(&mut self, h: &History, width: u16) {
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

        // Stay within both the allocated column width and the remaining row width.
        let col_start = self.x;
        let col_width = width.min(self.list_area.width.saturating_sub(col_start));
        let col_end = col_start.saturating_add(col_width);
        let avail = usize::conv(col_width);

        // Truncate long commands from the middle to show both start and end,
        // so users can identify commands even in narrow terminals (issue #3596).
        let ellipsized =
            normalized.ellipsize(Measure::Columns(avail), Pos::Middle, Indicator::UNICODE);
        let display = ellipsized.to_string();
        for (i, ch) in display.char_indices() {
            if self.x >= col_end {
                break;
            }
            // Stop when a character needs more cells than remain in the column.
            let char_width = ch.width().unwrap_or(0);
            if char_width > usize::conv(col_end.saturating_sub(self.x)) {
                break;
            }

            // Map each output cell back to its source byte and test the existing
            // highlight set; a cell on the spliced ellipsis maps to None and is
            // never highlighted (this is why the "…" is never bolded).
            let source_byte = ellipsized.source_index(i);
            let highlighted = source_byte.is_some_and(|b| highlight_indices.contains(&b));
            let mut char_style = source_byte
                .and_then(|b| syntax.get(b))
                .map_or(style, |&meaning| self.theme.as_style(meaning));
            if highlighted {
                if row_highlighted {
                    char_style = self.theme.as_style(Meaning::AlertWarn);
                }
                char_style.attributes.set(style::Attribute::Bold);
            }

            let mut ch_buf = [0u8; 4];
            self.draw_until(
                ch.encode_utf8(&mut ch_buf),
                Style::from_crossterm(char_style),
                col_end,
            );
        }

        // Pad unused width so later columns align and alternate highlighting spans the column.
        let pad_width = usize::conv(col_end.saturating_sub(self.x));
        if pad_width > 0 {
            let pad_style = Style::from_crossterm(self.theme.as_style(Meaning::Base));
            self.draw_until(&" ".repeat(pad_width), pad_style, col_end);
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

    fn draw(&mut self, s: &str, style: Style) {
        self.draw_until(s, style, self.list_area.width);
    }

    fn draw_until(&mut self, s: &str, mut style: Style, max_x: u16) {
        let bound = max_x.min(self.list_area.width);
        let w = usize::conv(bound.saturating_sub(self.x));
        if w == 0 {
            return;
        }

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

        self.x += self.buf.set_stringn(cx, cy, s, w, style).0 - cx;
    }
}

#[cfg(test)]
mod tests {
    use atuin_client::database::DbSearchMode;
    use atuin_client::settings::{UiColumn, UiColumnType};
    use atuin_client::theme::ThemeManager;
    use jiff::tz::TimeZone;
    use rstest::rstest;

    use super::*;
    use crate::command::client::search::engines::db;

    fn render_line(
        history: &[History],
        columns: &[UiColumn],
        width: u16,
        alternate_highlight: bool,
    ) -> (Buffer, String) {
        let now_ts = "2026-11-25T00:00:10Z".parse::<Timestamp>().unwrap();
        let now = move || now_ts;
        let mut themes = ThemeManager::builtin_only();
        let theme = themes.load_theme("default");
        let engine = AnySearchEngine::Db(db::Search(DbSearchMode::Prefix));
        let highlighter = HistoryHighlighter {
            engine: &engine,
            search_input: "",
        };

        let tz = TimeZone::UTC;
        let widget = HistoryList::new(
            history,
            true,
            alternate_highlight,
            &now,
            &tz,
            " > ",
            theme,
            highlighter,
            false,
            false,
            columns,
        );

        let area = Rect::new(0, 0, width, u16::try_from(history.len()).unwrap_or(1));
        let mut buf = Buffer::empty(area);
        let mut state = ListState::default();
        widget.render(area, &mut buf, &mut state);

        let row: String = (0..width).map(|x| buf[(x, 0)].symbol()).collect();
        (buf, row)
    }

    fn sample_history(command: &str) -> History {
        let ts = "2026-11-25T00:00:05Z".parse::<Timestamp>().unwrap();
        let mut history: History = History::capture()
            .timestamp(ts)
            .command(command)
            .cwd("/home/user/project")
            .build()
            .into();
        history.duration = 12_000_000;
        history.exit = 0;
        history
    }

    #[rstest]
    fn expanding_command_first_right_aligns_trailing_column() {
        let history = vec![sample_history("ls")];
        let columns = vec![UiColumn::new(UiColumnType::Command), UiColumn::new(UiColumnType::Time)];
        let (_, row) = render_line(&history, &columns, 30, false);

        // indicator (3) + expanded command (17) + gap (1) + time (9) = 30
        assert_eq!(row.chars().count(), 30);
        assert!(row.starts_with(" > ls"), "row was: {row:?}");
        assert!(row.ends_with("   5s ago"), "time column not right-aligned: {row:?}");
    }

    #[rstest]
    fn expanding_command_first_truncates_instead_of_overwriting_trailing_column() {
        let history =
            vec![sample_history("echo very-long-command-that-should-be-ellipsized-before-time")];
        let columns = vec![UiColumn::new(UiColumnType::Command), UiColumn::new(UiColumnType::Time)];
        let (_, row) = render_line(&history, &columns, 40, false);

        assert_eq!(row.chars().count(), 40);
        assert!(row.contains('…'), "expected truncated command ellipsis in {row:?}");
        assert!(row.ends_with("    5s ago"), "trailing time overwritten: {row:?}");
    }

    #[rstest]
    fn expanding_command_in_middle_aligns_both_sides() {
        let history = vec![sample_history("git status")];
        let columns = vec![
            UiColumn::new(UiColumnType::Duration),
            UiColumn::new(UiColumnType::Command),
            UiColumn::new(UiColumnType::Time),
        ];
        let (_, row) = render_line(&history, &columns, 40, false);

        assert_eq!(row.chars().count(), 40);
        assert!(row.starts_with(" >  12ms git status"), "row was: {row:?}");
        assert!(row.ends_with("    5s ago"), "row was: {row:?}");
    }

    #[rstest]
    fn fixed_width_command_respects_width_before_expanding_directory() {
        let history = vec![sample_history("cargo test --workspace")];
        let columns = vec![
            UiColumn {
                column_type: UiColumnType::Command,
                width: 10,
                expand: false,
            },
            UiColumn {
                column_type: UiColumnType::Directory,
                width: 20,
                expand: true,
            },
        ];
        let (_, row) = render_line(&history, &columns, 35, false);

        // indicator (3) + command (10) + gap (1) + directory (21) = 35
        assert!(row.starts_with(" > cargo…pace "), "row was: {row:?}");
        assert!(row.ends_with("/home/user/project   "), "directory shifted/truncated: {row:?}");
    }

    #[rstest]
    fn alternate_highlight_spans_padded_expanding_command() {
        let history = vec![sample_history("ls")];
        let columns = vec![UiColumn::new(UiColumnType::Command), UiColumn::new(UiColumnType::Time)];
        let (buf, row) = render_line(&history, &columns, 30, true);

        assert!(row.ends_with("   5s ago"), "row was: {row:?}");
        for x in 3..30 {
            assert!(
                buf[(x, 0)].modifier.contains(Modifier::REVERSED),
                "expected REVERSED modifier at col {x} in {row:?}"
            );
        }
    }

    #[rstest]
    fn narrow_viewport_with_expanding_command_before_fixed_does_not_panic() {
        let history = vec![sample_history("echo hello world")];
        let columns = vec![UiColumn::new(UiColumnType::Command), UiColumn::new(UiColumnType::Time)];
        let (_, row) = render_line(&history, &columns, 10, false);

        assert_eq!(row.chars().count(), 10);
        assert_eq!(row, " >     5s ");
    }

    #[rstest]
    fn two_expanding_columns_share_remaining_width() {
        let history = vec![sample_history("echo hello world")];
        let columns = vec![
            UiColumn::new(UiColumnType::Command),
            UiColumn {
                column_type: UiColumnType::Directory,
                width: 20,
                expand: true,
            },
        ];
        let (_, row) = render_line(&history, &columns, 30, false);

        // indicator (3) + gap (1) => 26 remaining, 13 each.
        assert_eq!(row.chars().count(), 30);
        assert_eq!(row, " > echo h… world …user/project");
    }

    #[rstest]
    fn combining_mark_does_not_truncate_command_before_trailing_column() {
        let history = vec![sample_history("echo cafe\u{0301} more")];
        let columns = vec![UiColumn::new(UiColumnType::Command), UiColumn::new(UiColumnType::Time)];
        let (_, row) = render_line(&history, &columns, 30, false);

        assert_eq!(row.chars().count(), 30);
        assert!(row.contains("more"), "arguments after combining mark dropped: {row:?}");
        assert!(row.ends_with("   5s ago"), "time column not right-aligned: {row:?}");
    }

    #[rstest]
    fn wide_cjk_command_before_time_keeps_alignment() {
        let history = vec![sample_history("echo 你好世界你好世界你好世界")];
        let columns = vec![UiColumn::new(UiColumnType::Command), UiColumn::new(UiColumnType::Time)];
        let (buf, _) = render_line(&history, &columns, 30, false);

        // Trailing 9 cells (cols 21..30) must hold "   5s ago" right at the edge.
        let tail: String = (21..30).map(|x| buf[(x, 0)].symbol()).collect();
        assert_eq!(tail, "   5s ago");
    }
}
