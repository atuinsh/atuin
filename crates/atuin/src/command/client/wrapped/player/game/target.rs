//! The graphemes of a game's target and the keys that the viewer typed, and how they wrap onto the
//! rows of the game's box.

use unicode_normalization::UnicodeNormalization as _;
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use crate::command::client::wrapped::player::compose::WrapCursor;

/// A grapheme as the game shows it, and the key that types it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Glyph<'t> {
    pub symbol: &'t str,
    pub width: u16,
    /// How the viewer types the grapheme.
    pub key: Key,
}

/// How the viewer types a grapheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// The key that equals the grapheme's NFC form, which is a single character.
    Char(char),
    /// No key types the grapheme, either because its NFC form is several characters, such as a
    /// flag, or because it stands in for a typed key that a cell can't show. The game types the
    /// first kind for the viewer when the target holds it.
    Automatic,
}

impl Glyph<'_> {
    pub fn is_space(self) -> bool {
        self.symbol == " "
    }
}

/// A grapheme of the target at its place in the wrapped target, in columns and rows from the
/// target's top left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed<'t> {
    pub glyph: Glyph<'t>,
    pub x: u16,
    pub y: u16,
}

/// The columns and rows that a wrapped target takes up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    /// The columns of the widest row.
    pub width: u16,
    /// The rows, which are at least one.
    pub rows: u16,
}

/// How a key that a cell can't show on its own shows, such as a lone combining accent.
const UNSHOWABLE: Glyph<'static> = Glyph {
    symbol: "\u{fffd}",
    width: 1,
    key: Key::Automatic,
};

/// The graphemes of `target` that a terminal cell can show. A tab shows and types as a space.
pub fn glyphs(target: &str) -> impl Iterator<Item = Glyph<'_>> + Clone {
    target.graphemes(true).filter_map(glyph)
}

/// A key that the viewer typed, as the game shows it.
pub fn typed_glyph(key: &str) -> Glyph<'_> {
    glyph(key).unwrap_or(UNSHOWABLE)
}

/// Wraps the graphemes of `target` onto rows `width` columns wide, as [`wrap_glyphs`] does.
pub fn wrap(target: &str, width: u16) -> impl Iterator<Item = Placed<'_>> {
    wrap_glyphs(glyphs(target), width)
}

/// Wraps `glyphs` onto rows `width` columns wide.
///
/// Rows break between graphemes, as [`WrapCursor`] does, so that every row but the last fills
/// the width. A space that doesn't fit at the end of a row starts the next row.
pub fn wrap_glyphs<'t>(
    glyphs: impl Iterator<Item = Glyph<'t>>,
    width: u16,
) -> impl Iterator<Item = Placed<'t>> {
    Placer {
        glyphs,
        cursor: WrapCursor::new(width),
    }
}

/// The size of `target` wrapped onto rows `width` columns wide.
pub fn size(target: &str, width: u16) -> Size {
    let mut size = Size { width: 0, rows: 1 };
    for placed in wrap(target, width) {
        let right = placed.x.saturating_add(placed.glyph.width).min(width);
        size.width = size.width.max(right);
        size.rows = placed.y.saturating_add(1);
    }
    size
}

fn glyph(grapheme: &str) -> Option<Glyph<'_>> {
    if matches!(grapheme, " " | "\t") {
        return Some(Glyph {
            symbol: " ",
            width: 1,
            key: Key::Char(' '),
        });
    }
    if grapheme.contains(char::is_control) {
        return None;
    }
    let width = u16::try_from(grapheme.width()).unwrap_or(u16::MAX);
    let mut chars = grapheme.nfc();
    let key = chars.next().filter(|_| chars.next().is_none()).map_or(Key::Automatic, Key::Char);
    (width > 0).then_some(Glyph {
        symbol: grapheme,
        width,
        key,
    })
}

/// The iterator that [`wrap`] returns.
struct Placer<I> {
    glyphs: I,
    cursor: WrapCursor,
}

impl<'t, I> Iterator for Placer<I>
where
    I: Iterator<Item = Glyph<'t>>,
{
    type Item = Placed<'t>;

    fn next(&mut self) -> Option<Placed<'t>> {
        let glyph = self.glyphs.next()?;
        let at = self.cursor.place(glyph.width);
        Some(Placed {
            glyph,
            x: at.x,
            y: at.y,
        })
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use ratatui::layout::Rect;
    use rstest::rstest;
    use unicode_width::UnicodeWidthStr as _;

    use super::{Key, glyphs, size, typed_glyph, wrap};
    use crate::command::client::wrapped::player::compose::{
        BOX_BORDER, box_inner, column_width, compose,
    };
    use crate::command::client::wrapped::player::prose::prose;
    use crate::command::client::wrapped::player::script::{Step, Wrap};

    /// The rows of `target` wrapped to `width`, with each grapheme at its column.
    fn rows(target: &str, width: u16) -> Vec<String> {
        let mut rows: Vec<String> = Vec::new();
        for placed in wrap(target, width) {
            let row = usize::from(placed.y);
            if rows.len() <= row {
                rows.resize(row + 1, String::new());
            }
            let line = &mut rows[row];
            let column = usize::from(placed.x);
            assert!(line.width() <= column, "{placed:?} overlaps {line:?}");
            line.extend(std::iter::repeat_n(' ', column - line.width()));
            line.push_str(placed.glyph.symbol);
        }
        rows
    }

    #[rstest]
    #[case::fits("ls -la", 10, &["ls -la"])]
    #[case::breaks_inside_a_word("ls -la /tmp", 8, &["ls -la /", "tmp"])]
    #[case::space_starts_the_next_row("git commit --amend", 10, &["git commit", " --amend"])]
    #[case::long_word("abcdefghij", 4, &["abcd", "efgh", "ij"])]
    #[case::long_word_after_a_word("ab cdefghij", 4, &["ab c", "defg", "hij"])]
    #[case::wide("日本語のテキスト", 6, &["日本語", "のテキ", "スト"])]
    #[case::wide_after_narrow("a日本", 4, &["a日", "本"])]
    #[case::spaces_in_a_row("a  b", 2, &["a ", " b"])]
    fn wrap_cases(#[case] target: &str, #[case] width: u16, #[case] expected: &[&str]) {
        assert_eq!(rows(target, width), expected);
    }

    #[rstest]
    fn every_grapheme_is_placed_once_in_order() {
        let target = "find . -name '*.rs' -exec grep -l unsafe {} + | xargs wc -l | sort -rn";
        let placed: String = wrap(target, 12).map(|placed| placed.glyph.symbol).collect();
        assert_eq!(placed, target);
    }

    #[rstest]
    #[case::plain("ls", &["l", "s"], &[Key::Char('l'), Key::Char('s')])]
    #[case::tab("a\tb", &["a", " ", "b"], &[Key::Char('a'), Key::Char(' '), Key::Char('b')])]
    #[case::control("a\u{7}b", &["a", "b"], &[Key::Char('a'), Key::Char('b')])]
    #[case::precomposed("é", &["é"], &[Key::Char('é')])]
    #[case::decomposed("e\u{301}", &["e\u{301}"], &[Key::Char('é')])]
    #[case::two_marks("a\u{323}\u{301}", &["a\u{323}\u{301}"], &[Key::Automatic])]
    #[case::zwj_emoji("👨\u{200d}👩\u{200d}👧", &["👨\u{200d}👩\u{200d}👧"], &[Key::Automatic])]
    #[case::flag("🇯🇵", &["🇯🇵"], &[Key::Automatic])]
    #[case::wide("日", &["日"], &[Key::Char('日')])]
    fn glyph_cases(#[case] target: &str, #[case] symbols: &[&str], #[case] keys: &[Key]) {
        let shown: Vec<&str> = glyphs(target).map(|glyph| glyph.symbol).collect();
        let typed: Vec<Key> = glyphs(target).map(|glyph| glyph.key).collect();
        assert_eq!(shown, symbols);
        assert_eq!(typed, keys);
    }

    #[rstest]
    #[case::letter("x", "x", 1)]
    #[case::wide("日", "日", 2)]
    #[case::tab("\t", " ", 1)]
    #[case::lone_accent("\u{301}", "\u{fffd}", 1)]
    #[case::control("\u{7}", "\u{fffd}", 1)]
    fn typed_keys_each_take_a_cell(#[case] key: &str, #[case] symbol: &str, #[case] width: u16) {
        let glyph = typed_glyph(key);
        assert_eq!((glyph.symbol, glyph.width), (symbol, width));
    }

    /// The cells of `target` boxed as a command, at their columns and rows from the box's text.
    fn boxed_cells(target: &str, screen: Rect) -> Vec<(u16, u16, String)> {
        let step = Step::Boxed {
            prose: prose!("`{t}`", t = target),
            wrap: Wrap::Graphemes,
        };
        let composition = compose(&[step], &[], screen);
        let [frame] = composition.frames.as_slice() else {
            panic!("expected one frame: {:#?}", composition.frames);
        };
        let (left, top) = (frame.rect.x + BOX_BORDER, frame.rect.y + 1);
        composition
            .cells
            .iter()
            .filter(|cell| !cell.symbol.is_empty())
            .map(|cell| (cell.x - left, cell.y - top, cell.symbol.clone()))
            .collect()
    }

    #[rstest]
    fn boxed_command_wraps_as_the_game_does(
        #[values(30, 41, 50, 80)] width: u16,
        #[values(
            "git commit -m 'a message with a handful of ordinary words' --signoff --amend",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa b",
            "echo 日本語のテキストを表示する 日本語のテキストを表示する 日本語のテキスト x",
            "ab  cd  ef  gh  ij  kl  mn  op  qr  st  uv  wx  yz  ab  cd  ef  gh  ij  kl  mn",
            "ls -la /usr/local/share/man/man1/some-quite-long-file-name.1.gz /tmp/other-name"
        )]
        target: &str,
    ) {
        let screen = Rect::new(0, 0, width, 24);
        let inner = box_inner(column_width(width));
        let game: Vec<_> =
            wrap(target, inner).map(|p| (p.x, p.y, p.glyph.symbol.to_owned())).collect();
        assert_eq!(boxed_cells(target, screen), game);
    }

    proptest! {
        /// The box is as wide as the target's widest row, so the target wrapped again at that
        /// width keeps every grapheme in its place.
        #[test]
        fn wrapping_at_the_widest_row_keeps_every_place(
            target in "[a-c 日\t-]{0,60}",
            width in 1_u16..30,
        ) {
            let wrapped: Vec<_> = wrap(&target, width).collect();
            let again: Vec<_> = wrap(&target, size(&target, width).width).collect();
            prop_assert_eq!(again, wrapped);
        }
    }

    #[rstest]
    fn wide_glyph_takes_two_columns() {
        let widths: Vec<u16> = glyphs("a日").map(|glyph| glyph.width).collect();
        assert_eq!(widths, [1, 2]);
    }
}
