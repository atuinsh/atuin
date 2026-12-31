pub(super) mod bindings;
pub mod browser;
mod output;

use std::time::Duration;

use atuin_client::history::HistoryStats;
use atuin_common::num::DisplayCompactExt as _;
use atuin_common::time::DurationExt as _;
use jiff::civil::Date;
use ratatui::Frame;
use ratatui::backend::FromCrossterm as _;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::symbols::block;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Bar, BarChart, BarGroup, Block, BorderType, Borders, Padding, Paragraph};

use super::super::theme::{Meaning, Theme};

#[derive(Clone, Copy)]
struct Styles {
    base: Style,
    muted: Style,
    important: Style,
}

fn panel(title: impl Into<Line<'static>>, styles: Styles) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(styles.muted)
        .title_style(styles.important)
        .title(title)
}

/// Unknown exit codes (negative sentinel values) are not failures or successes.
fn success_rate(stats: &HistoryStats) -> String {
    let (mut success, mut known) = (0_u128, 0_u128);
    for &(exit, count) in &stats.exits {
        if exit < 0 {
            continue;
        }
        let count = u128::try_from(count).unwrap_or(0);
        known += count;
        if exit == 0 {
            success += count;
        }
    }

    if known == 0 {
        return "—".into();
    }
    let tenths = (success * 1000 + known / 2) / known;
    format!("{}.{:01}%", tenths / 10, tenths % 10)
}

fn monthly_durations(durations: &[(String, i64)]) -> Vec<(Date, i64)> {
    let mut durations: Vec<_> = durations
        .iter()
        .filter_map(|(date, duration)| {
            Date::strptime("%d-%m-%Y", date).ok().map(|date| (date, *duration))
        })
        .collect();
    durations.sort_by_key(|(date, _)| *date);
    durations
}

/// One bar of a chart, with the text that states its value.
struct Column {
    label: String,
    value: u64,
    text: String,
}

/// Formatted once when the database statistics change, independent of viewport size.
pub struct Stats {
    metrics: [(&'static str, String); 3],
    exits: Vec<Column>,
    exit_width: u16,
    weekdays: [Vec<Column>; 2],
    months: Vec<Column>,
}

impl From<HistoryStats> for Stats {
    fn from(mut stats: HistoryStats) -> Self {
        let metrics = [
            ("Total runs", stats.total.to_string()),
            ("Success rate¹", success_rate(&stats)),
            ("Avg runtime", Duration::from_nanos(stats.average_duration).display().to_string()),
        ];

        let exit_width = if stats.exits.iter().any(|(exit, _)| *exit < 0) {
            7
        } else {
            4
        };
        stats.exits.sort_by_key(|(exit, _)| *exit);
        let exits = stats
            .exits
            .iter()
            .map(|(exit, count)| {
                let count = u64::try_from(*count).unwrap_or(0);
                Column {
                    label: if *exit < 0 {
                        "Unknown".into()
                    } else {
                        exit.to_string()
                    },
                    value: count,
                    text: count
                        .display_compact(usize::from(exit_width))
                        .expect("an exit code's bar is at least four columns wide")
                        .to_string(),
                }
            })
            .collect();

        let mut days = [0; 7];
        for (day, count) in &stats.day_of_week {
            if let Ok(index) = day.parse::<usize>()
                && let Some(value) = days.get_mut(index)
            {
                *value = u64::try_from(*count).unwrap_or(0);
            }
        }
        let weekdays = [["S", "M", "T", "W", "T", "F", "S"], [
            "Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat",
        ]]
        .map(|labels| {
            labels
                .into_iter()
                .zip(days)
                .map(|(label, count)| Column {
                    label: label.into(),
                    value: count,
                    text: count.to_string(),
                })
                .collect()
        });

        let months = monthly_durations(&stats.duration_over_time)
            .into_iter()
            .map(|(date, duration)| Column {
                label: date.strftime("%m/%Y").to_string(),
                value: u64::try_from(duration).unwrap_or(0),
                text: Duration::saturating_from_nanos_i64(duration)
                    .display()
                    .largest_unit()
                    .to_string(),
            })
            .collect();

        Self {
            metrics,
            exits,
            exit_width,
            weekdays,
            months,
        }
    }
}

/// Aggregate-only: occurrence metadata and command context belong in Runs.
pub fn draw(f: &mut Frame<'_>, area: Rect, stats: &Stats, theme: &Theme) {
    let styles = Styles {
        base: Style::from_crossterm(theme.as_style(Meaning::Base)),
        muted: Style::from_crossterm(theme.as_style(Meaning::Annotation)),
        important: Style::from_crossterm(theme.as_style(Meaning::Important))
            .add_modifier(Modifier::BOLD),
    };
    let compact = area.height < 16 || area.width < 50;
    let areas = Layout::vertical([
        Constraint::Length(if compact {
            3
        } else {
            4
        }),
        Constraint::Min(0),
    ])
    .split(area);
    let metrics = &stats.metrics;
    if compact {
        let lines: Vec<_> = metrics
            .iter()
            .map(|(label, value)| {
                Line::from(vec![
                    Span::styled(format!("{label}  "), styles.muted),
                    Span::styled(value.as_str(), styles.important),
                ])
            })
            .collect();
        f.render_widget(Paragraph::new(lines), areas[0]);
        f.render_widget(Paragraph::new("¹ Known exits only").style(styles.muted), areas[1]);
    } else {
        let cards = Layout::horizontal([Constraint::Fill(1); 3]).split(areas[0]);
        for ((label, value), card) in metrics.iter().zip(cards.iter()) {
            f.render_widget(
                Paragraph::new(value.as_str())
                    .style(styles.important)
                    .block(panel(format!(" {label} "), styles).padding(Padding::horizontal(1))),
                *card,
            );
        }
        draw_charts(f, areas[1], stats, styles);
    }
}

/// Draws each column's text inside its bar, or on top of a bar that is shorter than one cell.
///
/// A short bar with text on top fills its cell, so its height is rounded up.
fn chart(
    f: &mut Frame<'_>,
    area: Rect,
    title: String,
    columns: &[Column],
    width: u16,
    styles: Styles,
) {
    const EIGHTHS_PER_CELL: u128 = 8;

    let panel = panel(title, styles);
    let inner = panel.inner(area);
    let bars: Vec<_> = columns
        .iter()
        .map(|column| {
            // Ratatui leans left when it can't center a label exactly. The extra space makes the
            // label lean right, which lines it up with the text above it.
            let spare = usize::from(width).saturating_sub(Span::raw(&column.label).width());
            let lean = if spare % 2 == 1 {
                " "
            } else {
                ""
            };
            // Ratatui can only place text inside a bar, so the text is drawn separately below.
            Bar::default()
                .label(format!("{lean}{}", column.label))
                .value(column.value)
                .text_value("")
        })
        .collect();
    f.render_widget(
        BarChart::default()
            .block(panel)
            .bar_width(width)
            .bar_gap(1)
            .bar_style(styles.important)
            .label_style(styles.muted)
            .data(BarGroup::default().bars(&bars)),
        area,
    );

    let bars_height = inner.height.saturating_sub(1);
    let Some(bottom) = (inner.y + bars_height).checked_sub(1).filter(|_| bars_height > 0) else {
        return;
    };
    let max = columns.iter().map(|column| column.value).max().unwrap_or(0).max(1);
    let starts = (inner.x..inner.right()).step_by(usize::from(width) + 1);
    for (x, column) in starts.zip(columns) {
        let text = Span::raw(column.text.as_str());
        let Some(spare) = u16::try_from(text.width()).ok().and_then(|text| width.checked_sub(text))
        else {
            continue;
        };
        if x + width > inner.right() {
            break;
        }
        let eighths =
            u128::from(column.value) * u128::from(bars_height) * EIGHTHS_PER_CELL / u128::from(max);
        let (y, style) = match eighths {
            EIGHTHS_PER_CELL.. => (bottom, styles.important.add_modifier(Modifier::REVERSED)),
            1.. if bars_height > 1 => {
                // A partly filled cell would leave a gap between the bar and its text.
                let bar = block::FULL.repeat(usize::from(width));
                f.buffer_mut().set_string(x, bottom, bar, styles.important);
                (bottom - 1, styles.base)
            }
            _ => (bottom, styles.base),
        };
        f.buffer_mut().set_string(x + spare.div_ceil(2), y, &column.text, style);
    }
}

fn draw_charts(f: &mut Frame<'_>, area: Rect, stats: &Stats, styles: Styles) {
    let areas = Layout::vertical([Constraint::Fill(1), Constraint::Fill(1), Constraint::Length(1)])
        .split(area);
    let top = Layout::horizontal([Constraint::Fill(1); 2]).split(areas[0]);

    let exits = &stats.exits;
    let exit_width = stats.exit_width;
    let capacity = usize::from(top[0].width.saturating_sub(2) / (exit_width + 1));
    let exit_bars = &exits[..capacity.min(exits.len())];
    let title = if exits.len() > capacity {
        format!(" Exit codes · {capacity}/{} shown ", exits.len())
    } else {
        " Exit codes ".into()
    };
    chart(f, top[0], title, exit_bars, exit_width, styles);

    // Single-character weekday labels let all seven days fit in a narrow terminal.
    let day_width = if top[1].width >= 30 {
        3
    } else {
        1
    };
    let day_bars = &stats.weekdays[usize::from(day_width == 3)];
    chart(f, top[1], " Runs by weekday (UTC) ".into(), day_bars, day_width, styles);

    let months = &stats.months;
    let capacity = usize::from(areas[1].width.saturating_sub(2) / 8);
    let bars = &months[months.len().saturating_sub(capacity)..];
    let title = if months.len() > capacity {
        format!(" Mean runtime / month · latest {capacity} of {} ", months.len())
    } else {
        " Mean runtime / month ".into()
    };
    if bars.is_empty() {
        f.render_widget(
            Paragraph::new("No runtime samples yet")
                .style(styles.muted)
                .block(panel(title, styles)),
            areas[1],
        );
    } else {
        chart(f, areas[1], title, bars, 7, styles);
    }

    f.render_widget(Paragraph::new("¹ Known exits only").style(styles.muted), areas[2]);
}

#[cfg(test)]
mod tests {
    use atuin_client::theme::ThemeManager;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use rstest::{fixture, rstest};

    use super::*;

    #[fixture]
    fn stats() -> HistoryStats {
        HistoryStats {
            total: 10,
            average_duration: 2_000_000_000,
            exits: vec![(-1, 2), (0, 6), (1, 2)],
            day_of_week: vec![("0".into(), 4), ("2".into(), 6)],
            duration_over_time: vec![
                ("01-02-2026".into(), 2_000_000_000),
                ("01-12-2025".into(), 1_000_000_000),
            ],
        }
    }

    #[rstest]
    #[case(vec![(0, 6), (1, 2), (-1, 2)], "75.0%")]
    #[case(vec![(-1, 10)], "—")]
    #[case(vec![], "—")]
    #[case(vec![(0, 1), (1, 2)], "33.3%")]
    fn success_uses_only_known_exits(
        mut stats: HistoryStats,
        #[case] exits: Vec<(i64, i64)>,
        #[case] expected: &str,
    ) {
        stats.exits = exits;
        assert_eq!(success_rate(&stats), expected);
    }

    #[rstest]
    fn months_are_chronological(stats: HistoryStats) {
        let months = monthly_durations(&stats.duration_over_time);
        assert!(months[0].0 < months[1].0);
        assert_eq!(months[0].1, 1_000_000_000);
    }

    #[rstest]
    #[case::inside_a_tall_bar(8, 2000, "2000", 0, true, "2000")]
    #[case::above_a_short_bar(8, 1000, "1000", 1, false, "████")]
    #[case::on_the_baseline_without_a_bar(8, 10, " 10 ", 0, false, " 10 ")]
    #[case::over_the_bar_without_a_row_above(4, 1000, "1000", 0, false, "1000")]
    fn count_moves_above_a_bar_too_short_to_hold_it(
        mut stats: HistoryStats,
        #[case] height: u16,
        #[case] count: i64,
        #[case] expected: &str,
        #[case] rows_up: u16,
        #[case] reversed: bool,
        #[case] expected_bottom: &str,
    ) {
        stats.exits = vec![(0, 7590), (2, count)];
        let stats = Stats::from(stats);
        let mut terminal = Terminal::new(TestBackend::new(50, height)).unwrap();
        let styles = Styles {
            base: Style::default(),
            muted: Style::default(),
            important: Style::default(),
        };
        terminal
            .draw(|f| {
                chart(f, f.area(), " Exit codes ".into(), &stats.exits, stats.exit_width, styles);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let (x, bottom) = (stats.exit_width + 2, height - 3);
        let y = bottom - rows_up;
        let row =
            |y| -> String { (x..x + stats.exit_width).map(|x| buffer[(x, y)].symbol()).collect() };
        assert_eq!((row(y).as_str(), row(bottom).as_str()), (expected, expected_bottom));
        assert_eq!(buffer[(x, y)].modifier.contains(Modifier::REVERSED), reversed);
    }

    #[rstest]
    #[case::one_column(7, 2, "  7 ", "  2 ")]
    #[case::two_columns(10, 12, " 10 ", " 12 ")]
    #[case::three_columns(759, 130, " 759", " 130")]
    fn count_lines_up_with_its_exit_code(
        mut stats: HistoryStats,
        #[case] count: i64,
        #[case] exit: i64,
        #[case] expected_count: &str,
        #[case] expected_exit: &str,
    ) {
        stats.exits = vec![(0, 759_000), (exit, count)];
        let stats = Stats::from(stats);
        let mut terminal = Terminal::new(TestBackend::new(50, 8)).unwrap();
        let styles = Styles {
            base: Style::default(),
            muted: Style::default(),
            important: Style::default(),
        };
        terminal
            .draw(|f| {
                chart(f, f.area(), " Exit codes ".into(), &stats.exits, stats.exit_width, styles);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let row = |y| -> String {
            let x = stats.exit_width + 2;
            (x..x + stats.exit_width).map(|x| buffer[(x, y)].symbol()).collect()
        };
        assert_eq!((row(5).as_str(), row(6).as_str()), (expected_count, expected_exit));
    }

    #[rstest]
    #[case(vec![], 4)]
    #[case(vec![(0, 0), (1, -1)], 4)]
    #[case(vec![(0, 759), (2, 200)], 4)]
    #[case(vec![(-1, 7), (0, 759)], 7)]
    #[case(vec![(0, i64::MAX)], 4)]
    fn exit_width_preserves_label_space(
        mut stats: HistoryStats,
        #[case] exits: Vec<(i64, i64)>,
        #[case] expected: u16,
    ) {
        stats.exits = exits;
        assert_eq!(Stats::from(stats).exit_width, expected);
    }

    #[rstest]
    #[case(50, 16, "Exit codes · 4/5 shown")]
    #[case(80, 24, "Exit codes")]
    #[case(49, 16, "Known exits only")]
    #[case(80, 15, "Known exits only")]
    fn exit_chart_fits_viewport(
        mut stats: HistoryStats,
        #[case] width: u16,
        #[case] height: u16,
        #[case] expected: &str,
    ) {
        stats.exits = vec![(137, 2), (130, 1), (2, 1000), (1, 2000), (0, 7590)];
        let stats = Stats::from(stats);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut themes = ThemeManager::builtin_only();
        let theme = themes.load_theme("(none)");
        terminal.draw(|f| draw(f, f.area(), &stats, theme)).unwrap();
        let buffer = terminal.backend().buffer();
        let text: String = buffer.content.iter().map(ratatui::buffer::Cell::symbol).collect();
        assert!(text.contains(expected), "{text}");
        if width >= 50 && height >= 16 {
            assert!(text.contains("7590"));
            assert!(text.contains("2000"));
        } else {
            assert!(!text.contains("Exit codes"));
        }
    }
}
