//! The pieces that the pages of `atuin setup` draw with.

use std::borrow::Cow;

use atuin_common::string::wrap;
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};

pub(super) const ACCENT: Color = Color::LightGreen;
pub(super) const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Spaces sliced for paragraph indentation without allocating per line.
const SPACES: &str = "                                ";

/// Whether the cursor is on a widget or part of a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Focus {
    Focused,
    Unfocused,
}

impl Focus {
    /// Focused when `cursor` is on `item`.
    pub(super) fn at<T: PartialEq + Copy>(cursor: T, item: T) -> Self {
        if cursor == item {
            Self::Focused
        } else {
            Self::Unfocused
        }
    }
}

/// "atuin setup", then `after` on the same line.
pub(super) fn title<'a>(after: impl IntoIterator<Item = Span<'a>>) -> Vec<Line<'a>> {
    let mut title = vec![Span::raw("  "), "atuin".fg(ACCENT).bold(), " setup".bold()];
    title.extend(after);
    vec![Line::default(), Line::from(title), Line::default()]
}

/// Whether a list is open, as the arrow left of its row's checkbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fold {
    Open,
    Closed,
}

/// What's left of a row's checkbox: the margin and room for a list's arrow.
pub(super) fn lead(focus: Focus, fold: Option<Fold>) -> [Span<'static>; 3] {
    let [arrow, gap] = fold_arrow(focus, fold);
    [Span::raw("    "), arrow, gap]
}

/// A list's arrow, or room for one, and the gap after it.
///
/// When `focus` is [`Focus::Focused`], the arrow is underlined to indicate that Enter acts on it.
pub(super) fn fold_arrow(focus: Focus, fold: Option<Fold>) -> [Span<'static>; 2] {
    let arrow = match fold {
        Some(Fold::Open) => "▾",
        Some(Fold::Closed) => "▸",
        None => return [Span::raw(" "), Span::raw(" ")],
    };
    target(focus, Span::raw(arrow))
}

/// What Enter acts on, underlined when `focus` is [`Focus::Focused`], and the gap after it.
pub(super) fn target(focus: Focus, mark: Span<'_>) -> [Span<'_>; 2] {
    let mark = match focus {
        Focus::Focused => mark.underlined(),
        Focus::Unfocused => mark,
    };
    [mark, Span::raw(" ")]
}

/// The button at the bottom of a screen, that does what it says.
pub(super) fn button(focus: Focus, label: &'static str) -> Line<'static> {
    let style = match focus {
        Focus::Focused => Style::new().fg(Color::Black).bg(ACCENT).bold(),
        Focus::Unfocused => Style::new().fg(ACCENT),
    };
    let [margin, arrow, gap] = lead(focus, None);
    Line::from(vec![
        margin,
        arrow,
        gap,
        Span::styled(" ", style),
        Span::styled(label, style),
        Span::styled(" ", style),
    ])
}

/// The widest that wrapped text gets, so that the text fits in an 80-column terminal at the
/// deepest indent.
pub(super) const WRAP_COLUMNS: usize = 62;

/// `text`, wrapped to fit a screen `width` columns wide, each line `indent` columns in and in
/// `style`.
///
/// The lines leave the screen's last column free for a scrollbar.
pub(super) fn paragraph(
    text: &str,
    indent: usize,
    width: u16,
    style: Style,
) -> impl Iterator<Item = Line<'_>> {
    debug_assert!(indent <= SPACES.len(), "paragraph indent {indent} exceeds SPACES buffer");
    let columns = usize::from(width).saturating_sub(indent + 1).clamp(1, WRAP_COLUMNS);
    let pad = &SPACES[..indent.min(SPACES.len())];
    wrap(text, columns).map(move |line| Line::from(vec![Span::raw(pad), Span::styled(line, style)]))
}

pub(super) fn dim<'a>(text: impl Into<Cow<'a, str>>) -> Span<'a> {
    Span::raw(text).dim()
}

/// "enter toggle · ↑↓ move", the keys bold.
pub(super) fn hints(keys: &[(&'static str, &'static str)]) -> Line<'static> {
    let mut spans = Vec::with_capacity(1 + keys.len() * 4);
    spans.push(Span::raw("  "));
    for (i, &(key, what)) in keys.iter().enumerate() {
        if i > 0 {
            spans.push(dim("   "));
        }
        spans.push(Span::raw(key).bold());
        spans.push(dim(" "));
        spans.push(dim(what));
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    const TEXT: &str = "Atuin Hub allows you to share your threads, visualize stats, read your \
                        threads in the browser, and avoid storing your data on your computer.";

    /// A paragraph keeps the screen's last column free for the scrollbar, and wraps no wider than
    /// [`WRAP_COLUMNS`] on a wide screen.
    #[rstest]
    #[case::narrow(50, 10, 39)]
    #[case::standard(80, 10, WRAP_COLUMNS)]
    #[case::wide(200, 6, WRAP_COLUMNS)]
    fn a_paragraph_fits_the_screen(
        #[case] width: u16,
        #[case] indent: usize,
        #[case] columns: usize,
    ) {
        let lines: Vec<_> = paragraph(TEXT, indent, width, Style::new()).collect();
        for line in &lines {
            assert!(line.width() <= indent + columns, "{lines:#?}");
        }
        let words = lines.iter().flat_map(|line| line.spans[1].content.split_whitespace());
        assert!(words.eq(TEXT.split_whitespace()), "{lines:#?}");
    }
}
