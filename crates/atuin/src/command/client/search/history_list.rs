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
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, StatefulWidget, Widget};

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
    /// Apply the Vim Normal reverse-video style to the selected row.
    alternate_highlight: bool,
    /// Paint a configured background across the selected row without reversing its text colors.
    selected_row_background: Option<Color>,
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
                    selected_row_background: self.selected_row_background,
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
            selected_row_background: self.selected_row_background,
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
            if s.is_selected_row() {
                s.paint_selected_row_background();
            }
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
            selected_row_background: theme.selection_background().map(Color::from_crossterm),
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
    selected_row_background: Option<Color>,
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
        self.paint_selected_row_background();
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
            && self.selected_row_background.is_none()
            && self.is_selected_row()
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
        for (i, ch) in display.char_indices() {
            if self.x > self.list_area.width {
                return;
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
            self.draw(ch.encode_utf8(&mut ch_buf), Style::from_crossterm(char_style));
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

    fn is_selected_row(&self) -> bool {
        usize::conv(self.y) + self.state.offset == self.state.selected
    }

    fn paint_selected_row_background(&mut self) {
        let Some(background) = self.selected_row_background else {
            return;
        };
        let y = if self.inverted {
            self.list_area.top() + self.y
        } else {
            self.list_area.bottom() - self.y - 1
        };

        // Paint the full row first so the background also reaches empty cells after short commands.
        self.buf.set_style(
            Rect::new(self.list_area.left(), y, self.list_area.width, 1),
            Style::default().bg(background),
        );
    }

    fn draw(&mut self, s: &str, mut style: Style) {
        let cx = self.list_area.left() + self.x;

        let cy = if self.inverted {
            self.list_area.top() + self.y
        } else {
            self.list_area.bottom() - self.y - 1
        };

        if self.is_selected_row() {
            if let Some(background) = self.selected_row_background {
                // An explicit background replaces reverse video, which would swap foregrounds too.
                style = style.bg(background);
            } else if self.alternate_highlight {
                style = style.add_modifier(Modifier::REVERSED);
            }
        }

        let w = usize::conv(self.list_area.width - self.x);
        self.x += self.buf.set_stringn(cx, cy, s, w, style).0 - cx;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use atuin_client::settings::{SearchMode, Settings};
    use atuin_client::theme::ThemeManager;
    use crossterm::style::ContentStyle;
    use rstest::{fixture, rstest};

    use super::*;

    struct Rendering {
        history: Vec<History>,
        theme: Theme,
        engine: AnySearchEngine,
        columns: Vec<UiColumn>,
    }

    #[fixture]
    fn rendering() -> Rendering {
        let mut manager = ThemeManager::builtin_only();
        let default = manager.load_theme("default");
        let theme = Theme::new("test".to_owned(), None, default.styles.clone());
        let history = (0..3)
            .map(|_| {
                let mut history: History = History::import()
                    .timestamp(Timestamp::UNIX_EPOCH)
                    .command("echo \"$HOME\"")
                    .build()
                    .into();
                history.shell = Some("zsh".to_owned());
                history
            })
            .collect();
        Rendering {
            history,
            theme,
            engine: super::super::engines::engine(SearchMode::Fuzzy, &Arc::new(Settings::utc())),
            columns: vec![UiColumn::new(UiColumnType::Command)],
        }
    }

    impl Rendering {
        fn render(&self, alternate: bool, inverted: bool, syntax: bool) -> Buffer {
            let area = Rect::new(2, 2, 32, 2);
            let mut buffer = Buffer::empty(Rect::new(0, 0, 40, 6));
            let mut state = ListState::default();
            state.select(2);
            HistoryList::new(
                &self.history,
                inverted,
                alternate,
                &|| Timestamp::UNIX_EPOCH,
                &TimeZone::UTC,
                " > ",
                &self.theme,
                HistoryHighlighter {
                    engine: &self.engine,
                    search_input: "echo",
                },
                false,
                syntax,
                &self.columns,
            )
            .render(area, &mut buffer, &mut state);
            assert_eq!(state.offset(), 1);
            buffer
        }
    }

    #[rstest]
    fn theme_background_covers_only_selected_row_and_preserves_text(
        mut rendering: Rendering,
        #[values(false, true)] alternate: bool,
        #[values(false, true)] inverted: bool,
        #[values(false, true)] syntax: bool,
    ) {
        let background = Color::Rgb(54, 58, 79);
        rendering.theme.styles.insert(Meaning::Selection, ContentStyle {
            foreground_color: Some(crossterm::style::Color::Red),
            background_color: Some(crossterm::style::Color::Rgb {
                r: 54,
                g: 58,
                b: 79,
            }),
            ..ContentStyle::default()
        });
        let buffer = rendering.render(alternate, inverted, syntax);
        let y = if inverted {
            3
        } else {
            2
        };
        for x in 2..34 {
            assert_eq!(buffer[(x, y)].bg, background);
            assert!(!buffer[(x, y)].modifier.contains(Modifier::REVERSED));
            assert_ne!(buffer[(x, 5 - y)].bg, background);
        }
        assert_eq!(buffer[(5, y)].symbol(), "e");
        assert_eq!(
            buffer[(5, y)].fg,
            if syntax {
                Color::LightGreen
            } else {
                Color::Reset
            }
        );
        assert!(buffer[(5, y)].modifier.contains(Modifier::BOLD));
        assert_eq!(buffer[(34, y)].bg, Color::Reset);
        assert_eq!(buffer[(1, y)].bg, Color::Reset);
    }

    #[rstest]
    fn missing_selection_background_keeps_legacy_highlighting(
        rendering: Rendering,
        #[values(false, true)] alternate: bool,
        #[values(false, true)] inverted: bool,
    ) {
        let buffer = rendering.render(alternate, inverted, false);
        let y = if inverted {
            3
        } else {
            2
        };
        let cell = &buffer[(10, y)];
        assert_eq!(cell.bg, Color::Reset);
        assert_eq!(cell.modifier.contains(Modifier::REVERSED), alternate);
        assert_eq!(
            cell.fg,
            if alternate {
                Color::Reset
            } else {
                Color::Red
            }
        );
    }

    #[rstest]
    fn empty_ultracompact_prompt_uses_theme_background(
        mut rendering: Rendering,
        #[values(false, true)] inverted: bool,
    ) {
        let background = Color::Blue;
        rendering.theme.styles.insert(Meaning::Selection, ContentStyle {
            background_color: Some(crossterm::style::Color::DarkBlue),
            ..ContentStyle::default()
        });
        let area = Rect::new(2, 2, 32, 2);
        let mut buffer = Buffer::empty(Rect::new(0, 0, 40, 6));
        HistoryList::new(
            &[],
            inverted,
            false,
            &|| Timestamp::UNIX_EPOCH,
            &TimeZone::UTC,
            " > ",
            &rendering.theme,
            HistoryHighlighter {
                engine: &rendering.engine,
                search_input: "unmatched",
            },
            false,
            true,
            &rendering.columns,
        )
        .ultracompact(true)
        .render(area, &mut buffer, &mut ListState::default());
        let y = if inverted {
            2
        } else {
            3
        };
        for x in 2..34 {
            assert_eq!(buffer[(x, y)].bg, background);
        }
        assert_eq!(buffer[(5, y)].symbol(), "u");
    }
}
