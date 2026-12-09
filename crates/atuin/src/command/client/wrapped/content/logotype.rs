//! The Atuin wordmark in block elements, with colors of its own in each cell.
//!
//! `crates/atuin/assets/wrapped/logotype/generate.py` writes the cells into `logotype/cells.rs`.
//! The README next to the generator explains how the cells are made and how to preview them.

mod cells;

pub use self::cells::LOGOTYPE;

#[cfg(test)]
mod tests {
    use ratatui::style::Color;
    use rstest::rstest;
    use unicode_width::UnicodeWidthStr as _;

    use super::LOGOTYPE;
    use crate::command::client::wrapped::content::heading_art::HEADING;
    use crate::command::client::wrapped::content::painted_art::Painting;
    use crate::command::client::wrapped::player::timing::{ART_MARGIN, MIN_WIDTH};

    #[rstest]
    fn logotype_rows_have_equal_width(
        #[values(LOGOTYPE.truecolor, LOGOTYPE.ansi256)] painting: Painting,
    ) {
        assert!((4..=6).contains(&painting.glyphs.len()), "{:#?}", painting.glyphs);
        assert_eq!(painting.keys.len(), painting.glyphs.len());
        // Both depths take up the same rect.
        assert_eq!(painting.glyphs.len(), LOGOTYPE.truecolor.glyphs.len());
        for row in painting.glyphs.iter().chain(painting.keys) {
            assert_eq!(row.width(), usize::from(LOGOTYPE.width), "{row:?}");
        }
        // The logotype fits above the heading on the narrowest screen.
        const { assert!(LOGOTYPE.width + 2 * ART_MARGIN <= MIN_WIDTH) };
        const { assert!(LOGOTYPE.width <= HEADING.width) };
        // No column at either edge is blank.
        let marked = |column: usize| {
            painting.keys.iter().any(|row| row.chars().nth(column).is_some_and(|key| key != ' '))
        };
        assert!(marked(0) && marked(usize::from(LOGOTYPE.width) - 1));
    }

    /// Every terminal font has the block elements, which are one column wide everywhere. A cell
    /// of one color is a space on that background.
    #[rstest]
    fn logotype_uses_only_block_elements(
        #[values(LOGOTYPE.truecolor, LOGOTYPE.ansi256)] painting: Painting,
    ) {
        let allowed = |c: char| c == ' ' || ('\u{2580}'..='\u{259F}').contains(&c);
        for row in painting.glyphs {
            assert!(row.chars().all(allowed), "{row:?}");
        }
        assert_eq!(LOGOTYPE.text, "Atuin");
    }

    /// The colors of every style of `painting`, without the stage.
    fn colors(painting: Painting) -> impl Iterator<Item = Color> {
        painting.styles.iter().flat_map(|style| [style.fg, style.bg]).flatten()
    }

    /// The 256-color logotype is drawn as it is, without the film's matcher.
    #[rstest]
    fn logotype_256_uses_only_indexed_colors() {
        for color in colors(LOGOTYPE.ansi256) {
            assert!(matches!(color, Color::Indexed(16..=255)), "{color:?}");
        }
    }

    #[rstest]
    fn logotype_truecolor_uses_only_rgb() {
        for color in colors(LOGOTYPE.truecolor) {
            assert!(matches!(color, Color::Rgb(..)), "{color:?}");
        }
    }

    #[rstest]
    fn logotype_style_keys_are_all_defined(
        #[values(LOGOTYPE.truecolor, LOGOTYPE.ansi256)] painting: Painting,
    ) {
        let defined: Vec<char> = painting.styles.iter().map(|style| style.key).collect();
        let mut unique = defined.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), defined.len(), "{defined:?}");
        assert!(!defined.contains(&' '), "a blank key is a blank cell on the stage");
        for (glyphs, keys) in painting.glyphs.iter().zip(painting.keys) {
            for (glyph, key) in glyphs.chars().zip(keys.chars()) {
                if key == ' ' {
                    assert_eq!(glyph, ' ', "{glyphs:?} {keys:?}");
                } else {
                    assert!(defined.contains(&key), "{key:?} in {keys:?}");
                }
            }
        }
        // A style draws something: a glyph in its foreground, or a background of its own.
        for style in painting.styles {
            assert!(style.fg.is_some() || style.bg.is_some(), "{style:?}");
        }
    }
}
