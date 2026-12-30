//! Kitty's Unicode placeholders, which place an image in the cell grid one cell at a time.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

/// The character that stands for a cell of an image.
const PLACEHOLDER: char = '\u{10EEEE}';

/// The combining marks that number the rows and columns of the placeholders, in the order of
/// Kitty's `rowcolumn-diacritics.txt`, which the [spec] links to.
///
/// [spec]: https://sw.kovidgoyal.net/kitty/graphics-protocol/#unicode-placeholders
const DIACRITICS: [char; 297] = [
    '\u{305}',
    '\u{30D}',
    '\u{30E}',
    '\u{310}',
    '\u{312}',
    '\u{33D}',
    '\u{33E}',
    '\u{33F}',
    '\u{346}',
    '\u{34A}',
    '\u{34B}',
    '\u{34C}',
    '\u{350}',
    '\u{351}',
    '\u{352}',
    '\u{357}',
    '\u{35B}',
    '\u{363}',
    '\u{364}',
    '\u{365}',
    '\u{366}',
    '\u{367}',
    '\u{368}',
    '\u{369}',
    '\u{36A}',
    '\u{36B}',
    '\u{36C}',
    '\u{36D}',
    '\u{36E}',
    '\u{36F}',
    '\u{483}',
    '\u{484}',
    '\u{485}',
    '\u{486}',
    '\u{487}',
    '\u{592}',
    '\u{593}',
    '\u{594}',
    '\u{595}',
    '\u{597}',
    '\u{598}',
    '\u{599}',
    '\u{59C}',
    '\u{59D}',
    '\u{59E}',
    '\u{59F}',
    '\u{5A0}',
    '\u{5A1}',
    '\u{5A8}',
    '\u{5A9}',
    '\u{5AB}',
    '\u{5AC}',
    '\u{5AF}',
    '\u{5C4}',
    '\u{610}',
    '\u{611}',
    '\u{612}',
    '\u{613}',
    '\u{614}',
    '\u{615}',
    '\u{616}',
    '\u{617}',
    '\u{657}',
    '\u{658}',
    '\u{659}',
    '\u{65A}',
    '\u{65B}',
    '\u{65D}',
    '\u{65E}',
    '\u{6D6}',
    '\u{6D7}',
    '\u{6D8}',
    '\u{6D9}',
    '\u{6DA}',
    '\u{6DB}',
    '\u{6DC}',
    '\u{6DF}',
    '\u{6E0}',
    '\u{6E1}',
    '\u{6E2}',
    '\u{6E4}',
    '\u{6E7}',
    '\u{6E8}',
    '\u{6EB}',
    '\u{6EC}',
    '\u{730}',
    '\u{732}',
    '\u{733}',
    '\u{735}',
    '\u{736}',
    '\u{73A}',
    '\u{73D}',
    '\u{73F}',
    '\u{740}',
    '\u{741}',
    '\u{743}',
    '\u{745}',
    '\u{747}',
    '\u{749}',
    '\u{74A}',
    '\u{7EB}',
    '\u{7EC}',
    '\u{7ED}',
    '\u{7EE}',
    '\u{7EF}',
    '\u{7F0}',
    '\u{7F1}',
    '\u{7F3}',
    '\u{816}',
    '\u{817}',
    '\u{818}',
    '\u{819}',
    '\u{81B}',
    '\u{81C}',
    '\u{81D}',
    '\u{81E}',
    '\u{81F}',
    '\u{820}',
    '\u{821}',
    '\u{822}',
    '\u{823}',
    '\u{825}',
    '\u{826}',
    '\u{827}',
    '\u{829}',
    '\u{82A}',
    '\u{82B}',
    '\u{82C}',
    '\u{82D}',
    '\u{951}',
    '\u{953}',
    '\u{954}',
    '\u{F82}',
    '\u{F83}',
    '\u{F86}',
    '\u{F87}',
    '\u{135D}',
    '\u{135E}',
    '\u{135F}',
    '\u{17DD}',
    '\u{193A}',
    '\u{1A17}',
    '\u{1A75}',
    '\u{1A76}',
    '\u{1A77}',
    '\u{1A78}',
    '\u{1A79}',
    '\u{1A7A}',
    '\u{1A7B}',
    '\u{1A7C}',
    '\u{1B6B}',
    '\u{1B6D}',
    '\u{1B6E}',
    '\u{1B6F}',
    '\u{1B70}',
    '\u{1B71}',
    '\u{1B72}',
    '\u{1B73}',
    '\u{1CD0}',
    '\u{1CD1}',
    '\u{1CD2}',
    '\u{1CDA}',
    '\u{1CDB}',
    '\u{1CE0}',
    '\u{1DC0}',
    '\u{1DC1}',
    '\u{1DC3}',
    '\u{1DC4}',
    '\u{1DC5}',
    '\u{1DC6}',
    '\u{1DC7}',
    '\u{1DC8}',
    '\u{1DC9}',
    '\u{1DCB}',
    '\u{1DCC}',
    '\u{1DD1}',
    '\u{1DD2}',
    '\u{1DD3}',
    '\u{1DD4}',
    '\u{1DD5}',
    '\u{1DD6}',
    '\u{1DD7}',
    '\u{1DD8}',
    '\u{1DD9}',
    '\u{1DDA}',
    '\u{1DDB}',
    '\u{1DDC}',
    '\u{1DDD}',
    '\u{1DDE}',
    '\u{1DDF}',
    '\u{1DE0}',
    '\u{1DE1}',
    '\u{1DE2}',
    '\u{1DE3}',
    '\u{1DE4}',
    '\u{1DE5}',
    '\u{1DE6}',
    '\u{1DFE}',
    '\u{20D0}',
    '\u{20D1}',
    '\u{20D4}',
    '\u{20D5}',
    '\u{20D6}',
    '\u{20D7}',
    '\u{20DB}',
    '\u{20DC}',
    '\u{20E1}',
    '\u{20E7}',
    '\u{20E9}',
    '\u{20F0}',
    '\u{2CEF}',
    '\u{2CF0}',
    '\u{2CF1}',
    '\u{2DE0}',
    '\u{2DE1}',
    '\u{2DE2}',
    '\u{2DE3}',
    '\u{2DE4}',
    '\u{2DE5}',
    '\u{2DE6}',
    '\u{2DE7}',
    '\u{2DE8}',
    '\u{2DE9}',
    '\u{2DEA}',
    '\u{2DEB}',
    '\u{2DEC}',
    '\u{2DED}',
    '\u{2DEE}',
    '\u{2DEF}',
    '\u{2DF0}',
    '\u{2DF1}',
    '\u{2DF2}',
    '\u{2DF3}',
    '\u{2DF4}',
    '\u{2DF5}',
    '\u{2DF6}',
    '\u{2DF7}',
    '\u{2DF8}',
    '\u{2DF9}',
    '\u{2DFA}',
    '\u{2DFB}',
    '\u{2DFC}',
    '\u{2DFD}',
    '\u{2DFE}',
    '\u{2DFF}',
    '\u{A66F}',
    '\u{A67C}',
    '\u{A67D}',
    '\u{A6F0}',
    '\u{A6F1}',
    '\u{A8E0}',
    '\u{A8E1}',
    '\u{A8E2}',
    '\u{A8E3}',
    '\u{A8E4}',
    '\u{A8E5}',
    '\u{A8E6}',
    '\u{A8E7}',
    '\u{A8E8}',
    '\u{A8E9}',
    '\u{A8EA}',
    '\u{A8EB}',
    '\u{A8EC}',
    '\u{A8ED}',
    '\u{A8EE}',
    '\u{A8EF}',
    '\u{A8F0}',
    '\u{A8F1}',
    '\u{AAB0}',
    '\u{AAB2}',
    '\u{AAB3}',
    '\u{AAB7}',
    '\u{AAB8}',
    '\u{AABE}',
    '\u{AABF}',
    '\u{AAC1}',
    '\u{FE20}',
    '\u{FE21}',
    '\u{FE22}',
    '\u{FE23}',
    '\u{FE24}',
    '\u{FE25}',
    '\u{FE26}',
    '\u{10A0F}',
    '\u{10A38}',
    '\u{1D185}',
    '\u{1D186}',
    '\u{1D187}',
    '\u{1D188}',
    '\u{1D189}',
    '\u{1D1AA}',
    '\u{1D1AB}',
    '\u{1D1AC}',
    '\u{1D1AD}',
    '\u{1D242}',
    '\u{1D243}',
    '\u{1D244}',
];

/// Makes every placeholder in `rect` name its row and column within `rect`, and the high byte
/// of `image_id`.
///
/// Kitty places a placeholder that doesn't name its row and column after the placeholder on its
/// left. If a cell in the middle of a row stopped showing the image, the rest of the row would
/// shift, so every placeholder names its own place.
pub fn name_every_cell(rect: Rect, image_id: u32, buf: &mut Buffer) {
    let [high_byte, ..] = image_id.to_be_bytes();
    let Some(&high_byte) = DIACRITICS.get(usize::from(high_byte)) else {
        return;
    };
    let mut name = String::new();
    for position in rect.intersection(buf.area).positions() {
        let row = DIACRITICS.get(usize::from(position.y - rect.y));
        let column = DIACRITICS.get(usize::from(position.x - rect.x));
        let (Some(&row), Some(&column)) = (row, column) else {
            continue;
        };
        let cell = &mut buf[position];
        // The first cell of each row names its place already, and the first cell of the image
        // also carries the image's transmission.
        if !cell.symbol().chars().eq([PLACEHOLDER]) {
            continue;
        }
        name.clear();
        name.extend([PLACEHOLDER, row, column, high_byte]);
        cell.set_symbol(&name);
    }
}

#[cfg(test)]
mod tests {
    use image::DynamicImage;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::widgets::Widget as _;
    use ratatui_image::Image;
    use ratatui_image::protocol::Protocol;
    use ratatui_image::protocol::kitty::Kitty;
    use rstest::rstest;

    use super::{DIACRITICS, PLACEHOLDER, name_every_cell};

    /// The table numbers the rows as ratatui-image does, from the first row to the last row that
    /// the table can number.
    #[rstest]
    fn table_numbers_rows_as_ratatui_image_does() {
        let rows = u16::try_from(DIACRITICS.len()).unwrap();
        let rect = Rect::new(0, 0, 1, rows);
        let image_id = 0x0300_0007;
        let kitty =
            Kitty::new(DynamicImage::new_rgba8(1, 1), rect.as_size(), image_id, false, true, false)
                .expect("the image encodes");
        let mut buf = Buffer::empty(rect);
        Image::new(&Protocol::Kitty(kitty)).render(rect, &mut buf);

        for (y, &row) in (0..rows).zip(&DIACRITICS) {
            let symbol = buf[(0, y)].symbol();
            // The first cell also carries the transmission of the image.
            let name = &symbol[symbol.find(PLACEHOLDER).expect("a placeholder")..];
            let expected = String::from_iter([PLACEHOLDER, row, DIACRITICS[0], DIACRITICS[3]]);
            assert_eq!(name, expected, "row {y}");
        }
    }

    /// The first cell of each row names its place already, so the naming leaves that cell as it
    /// is and names the cells after it.
    #[rstest]
    fn named_cells_keep_their_names() {
        let rect = Rect::new(1, 1, 3, 2);
        let mut buf = Buffer::empty(Rect::new(0, 0, 6, 4));
        let first = String::from_iter([PLACEHOLDER, DIACRITICS[1], DIACRITICS[0], DIACRITICS[0]]);
        for position in rect.positions() {
            buf[position].set_symbol(&PLACEHOLDER.to_string());
        }
        buf[(1, 2)].set_symbol(&first);
        name_every_cell(rect, 7, &mut buf);
        assert_eq!(buf[(1, 2)].symbol(), first);
        let named = String::from_iter([PLACEHOLDER, DIACRITICS[1], DIACRITICS[2], DIACRITICS[0]]);
        assert_eq!(buf[(3, 2)].symbol(), named);
    }

    /// The high byte of the image's number names its last mark.
    #[rstest]
    fn cells_name_the_high_byte_of_the_image() {
        let rect = Rect::new(0, 0, 2, 1);
        let mut buf = Buffer::empty(rect);
        for position in rect.positions() {
            buf[position].set_symbol(&PLACEHOLDER.to_string());
        }
        name_every_cell(rect, 0x0300_0007, &mut buf);
        let named = String::from_iter([PLACEHOLDER, DIACRITICS[0], DIACRITICS[1], DIACRITICS[3]]);
        assert_eq!(buf[(1, 0)].symbol(), named);
    }
}
