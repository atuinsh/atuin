//! Art in block characters with colors of its own in each cell, at each color depth.

use ratatui::layout::Size;
use ratatui::style::Color;

/// Letters drawn in block characters with colors of their own in each cell, at each color depth.
///
/// Both depths take up the same columns and rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaintedArt {
    /// The columns that every row takes up.
    pub width: u16,
    /// The letters as plain text, for a screen too narrow for the block characters.
    pub text: &'static str,
    /// The cells for terminals that show RGB colors.
    pub truecolor: Painting,
    /// The cells for terminals that show 256 colors, in xterm-256 colors already.
    pub ansi256: Painting,
}

impl PaintedArt {
    /// The columns and rows that the art takes up.
    pub fn size(&self) -> Size {
        let rows = self.truecolor.glyphs.len();
        Size::new(self.width, u16::try_from(rows).unwrap_or(u16::MAX))
    }
}

/// The cells of a painted art at one color depth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Painting {
    /// The glyph of each cell, row by row.
    pub glyphs: &'static [&'static str],
    /// The key of each cell's style in `styles`, row by row. A space is a blank cell on the stage.
    pub keys: &'static [&'static str],
    /// The style of each key.
    pub styles: &'static [KeyedStyle],
}

/// The colors of the cells whose key is `key`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyedStyle {
    pub key: char,
    /// The color of the glyph, or `None` for the stage.
    pub fg: Option<Color>,
    /// The background, or `None` for the stage.
    pub bg: Option<Color>,
}

/// A cell of a painting that isn't blank, at its offset from the painting's top left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaintedCell {
    pub column: u16,
    pub row: u16,
    pub glyph: char,
    pub style: KeyedStyle,
}

impl Painting {
    /// The cells that aren't blank, row by row.
    pub fn cells(self) -> impl Iterator<Item = PaintedCell> {
        (0..).zip(self.glyphs.iter().zip(self.keys)).flat_map(move |(row, (glyphs, keys))| {
            (0..).zip(glyphs.chars().zip(keys.chars())).filter_map(move |(column, (glyph, key))| {
                let style = *self.styles.iter().find(|style| style.key == key)?;
                Some(PaintedCell {
                    column,
                    row,
                    glyph,
                    style,
                })
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use ratatui::style::Color;
    use rstest::rstest;

    use super::{KeyedStyle, PaintedCell, Painting};

    const INK: KeyedStyle = KeyedStyle {
        key: 'a',
        fg: Some(Color::Indexed(32)),
        bg: None,
    };
    const SOLID: KeyedStyle = KeyedStyle {
        key: 'b',
        fg: None,
        bg: Some(Color::Indexed(32)),
    };

    /// The cells of a painting are the cells of its rows with a key, at their offsets.
    #[rstest]
    fn cells_follow_the_rows() {
        let painting = Painting {
            glyphs: &["▀  ", " ▗ "],
            keys: &["ab ", " ab"],
            styles: &[INK, SOLID],
        };
        let cell = |column, row, glyph, style| PaintedCell {
            column,
            row,
            glyph,
            style,
        };
        let expected = [
            cell(0, 0, '▀', INK),
            cell(1, 0, ' ', SOLID),
            cell(1, 1, '▗', INK),
            cell(2, 1, ' ', SOLID),
        ];
        assert_eq!(painting.cells().collect::<Vec<_>>(), expected);
    }
}
