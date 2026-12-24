//! iTerm2's inline images, drawn at the resolution of a Retina screen.

use std::fmt::Write as _;
use std::io::Cursor;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use image::{DynamicImage, ImageFormat};
use ratatui::layout::Size;
use ratatui_image::errors::Errors;
use ratatui_image::protocol::iterm2::Iterm2;

/// How many pixels of the picture iTerm2 gets for each point of a cell.
///
/// iTerm2 reports the size of a cell in points, and a Retina screen has 2 pixels per point, so
/// the picture has one pixel for each pixel of the screen. A screen with 1 pixel per point
/// scales the picture down, which stays sharp. The factor is fixed because asking iTerm2 for the
/// scale takes a round trip on stdin before the film, and terminals that speak the iTerm2
/// protocol without answering that query, such as `WezTerm`, would add a timeout.
pub const PIXELS_PER_POINT: u16 = 2;

/// `picture` as an iTerm2 image that takes up `size` cells.
///
/// `picture` has to fill `size` exactly, so the image's own aspect ratio gives way to `size`.
pub fn image(picture: &DynamicImage, size: Size) -> Result<Iterm2, Errors> {
    let mut png = Vec::new();
    picture.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)?;

    // The base64 of the PNG takes 4 bytes for every 3, and the rest of the sequence is short.
    let mut data = String::with_capacity(png.len().div_ceil(3) * 4 + 256);
    clear_area(&mut data, size);
    write!(
        data,
        "\x1b]1337;File=inline=1;size={};width={};height={};preserveAspectRatio=0;\
         doNotMoveCursor=1:",
        png.len(),
        size.width,
        size.height,
    )
    .expect("writing to a String doesn't fail");
    STANDARD.encode_string(&png, &mut data);
    data.push('\x07');
    Ok(Iterm2 {
        data,
        size,
        is_tmux: false,
    })
}

/// Erases the cells of the image, and returns the cursor to the first of them.
///
/// `WezTerm` keeps the characters that the image covers, and shows them again if the image
/// leaves. `WezTerm` doesn't support DECERA, but it supports ECH and the cursor moves.
fn clear_area(data: &mut String, size: Size) {
    let Size { width, height } = size;
    if height == 1 {
        write!(data, "\x1b[{width}X").expect("writing to a String doesn't fail");
        return;
    }
    for _ in 0..height {
        write!(data, "\x1b[{width}X\x1b[1B").expect("writing to a String doesn't fail");
    }
    write!(data, "\x1b[{height}A").expect("writing to a String doesn't fail");
}
