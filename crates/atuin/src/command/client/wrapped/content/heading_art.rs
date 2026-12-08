//! "WRAPPED" and the digits in the ANSI Shadow block font, precomputed so that the film draws
//! them as plain text.

use ratatui::layout::Size;

/// Letters drawn in block characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockArt {
    /// The rows of the letters, which each take up `width` columns.
    pub rows: &'static [&'static str],
    pub width: u16,
    /// The letters as plain text, for a screen too narrow for the block characters.
    pub text: &'static str,
}

impl BlockArt {
    /// The columns and rows that the art takes up.
    pub fn size(&self) -> Size {
        Size::new(self.width, u16::try_from(self.rows.len()).unwrap_or(u16::MAX))
    }
}

/// The heading of the intro.
pub const HEADING: BlockArt = BlockArt {
    rows: &[
        "██╗    ██╗██████╗  █████╗ ██████╗ ██████╗ ███████╗██████╗ ",
        "██║    ██║██╔══██╗██╔══██╗██╔══██╗██╔══██╗██╔════╝██╔══██╗",
        "██║ █╗ ██║██████╔╝███████║██████╔╝██████╔╝█████╗  ██║  ██║",
        "██║███╗██║██╔══██╗██╔══██║██╔═══╝ ██╔═══╝ ██╔══╝  ██║  ██║",
        "╚███╔███╔╝██║  ██║██║  ██║██║     ██║     ███████╗██████╔╝",
        " ╚══╝╚══╝ ╚═╝  ╚═╝╚═╝  ╚═╝╚═╝     ╚═╝     ╚══════╝╚═════╝ ",
    ],
    width: 58,
    text: "WRAPPED",
};

/// The digits in the block font, which are as tall as [`HEADING`].
const DIGITS: [[&str; 6]; 10] = [
    [" ██████╗ ", "██╔═████╗", "██║██╔██║", "████╔╝██║", "╚██████╔╝", " ╚═════╝ "],
    [" ██╗", "███║", "╚██║", " ██║", " ██║", " ╚═╝"],
    ["██████╗ ", "╚════██╗", " █████╔╝", "██╔═══╝ ", "███████╗", "╚══════╝"],
    ["██████╗ ", "╚════██╗", " █████╔╝", " ╚═══██╗", "██████╔╝", "╚═════╝ "],
    ["██╗  ██╗", "██║  ██║", "███████║", "╚════██║", "     ██║", "     ╚═╝"],
    ["███████╗", "██╔════╝", "███████╗", "╚════██║", "███████║", "╚══════╝"],
    [" ██████╗ ", "██╔════╝ ", "███████╗ ", "██╔═══██╗", "╚██████╔╝", " ╚═════╝ "],
    ["███████╗", "╚════██║", "    ██╔╝", "   ██╔╝ ", "   ██║  ", "   ╚═╝  "],
    [" █████╗ ", "██╔══██╗", "╚█████╔╝", "██╔══██╗", "╚█████╔╝", " ╚════╝ "],
    [" █████╗ ", "██╔══██╗", "╚██████║", " ╚═══██║", " █████╔╝", " ╚════╝ "],
];
/// The rows of `digit` in the block font.
///
/// # Panics
///
/// Panics if `digit` is more than 9.
pub fn digit_art(digit: u8) -> [&'static str; 6] {
    assert!(digit < 10, "a digit is 0 to 9, not {digit}");
    DIGITS[usize::from(digit)]
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use unicode_width::UnicodeWidthStr as _;

    use super::{BlockArt, HEADING, digit_art};

    /// Whether every row of `art` takes up its width.
    fn assert_rows_have_equal_width(art: &BlockArt) {
        for row in art.rows {
            assert_eq!(row.width(), usize::from(art.width), "{row:?}");
        }
    }

    #[rstest]
    fn heading_rows_have_equal_width() {
        assert_eq!(HEADING.rows.len(), 6);
        assert_rows_have_equal_width(&HEADING);
    }

    #[rstest]
    fn digit_rows_have_equal_width(#[values(0, 1, 2, 3, 4, 5, 6, 7, 8, 9)] digit: u8) {
        let rows = digit_art(digit);
        let width = rows[0].width();
        assert!(width > 0);
        assert!(rows.iter().all(|row| row.width() == width), "{rows:?}");
    }

    #[rstest]
    #[should_panic(expected = "a digit is 0 to 9")]
    fn digit_art_rejects_ten() {
        let _ = digit_art(10);
    }
}
