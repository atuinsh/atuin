//! "GO!" and the decimal point in the ANSI Shadow block font, for the typing game's countdown and
//! its seconds left. They're as tall as the digits of [`super::heading_art`].

/// "GO!" in the block font.
pub const GO: [&str; 6] = [
    " ██████╗  ██████╗ ██╗",
    "██╔════╝ ██╔═══██╗██║",
    "██║  ███╗██║   ██║██║",
    "██║   ██║██║   ██║╚═╝",
    "╚██████╔╝╚██████╔╝██╗",
    " ╚═════╝  ╚═════╝ ╚═╝",
];

/// A decimal point in the block font.
pub const POINT: [&str; 6] = ["   ", "   ", "   ", "   ", "██╗", "╚═╝"];

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use unicode_width::UnicodeWidthStr as _;

    use super::{GO, POINT};
    use crate::command::client::wrapped::content::heading_art::digit_art;

    #[rstest]
    #[case::go(GO)]
    #[case::point(POINT)]
    fn art_rows_have_equal_width(#[case] art: [&str; 6]) {
        let width = art[0].width();
        assert!(art.iter().all(|row| row.width() == width), "{art:?}");
        assert_eq!(art.len(), digit_art(0).len(), "the art is as tall as the digits");
    }
}
