//! The Atuin logo as an image, for terminals that can show images.

use image::{DynamicImage, ImageFormat, Pixel as _, Rgba, RgbaImage};
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::{Constraint, Rect, Size};
use ratatui::style::{Color, Style};
use ratatui::widgets::Widget as _;
use ratatui_image::errors::Errors;
use ratatui_image::picker::cap_parser::QueryStdioOptions;
use ratatui_image::picker::{Picker, ProtocolType};
use ratatui_image::protocol::Protocol;
use ratatui_image::protocol::kitty::Kitty;
use ratatui_image::protocol::sixel::Sixel;
use ratatui_image::{FilterType, FontSize, Image, Resize};
use tachyonfx::ToRgbComponents as _;

use super::script::ImageShape;
use super::timing::IMAGE_QUERY_TIMEOUT;
use super::tmux::Tmux;

mod iterm2;
mod kitty;

/// The turtle with the "Atuin" wordmark to its right, rendered from `assets/wrapped/logo.svg`.
const PNG: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/wrapped/logo.png"));

/// The logo, ready to draw with the image protocol of the terminal.
pub struct Logo {
    protocol: ImageProtocol,
    terminal: Terminal,
    /// The size of the terminal's cells in pixels.
    cell: FontSize,
    source: RgbaImage,
    /// The logo as it was last encoded, which later frames reuse.
    encoded: Option<Encoded>,
    /// The buffer of [`Logo::render_part`], which holds whether each cell has gone, row by row.
    gone: Vec<bool>,
}

/// The image protocols that the logo can be shown with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImageProtocol {
    Sixel,
    /// The Kitty protocol, which keeps the image with `image_id` until it's deleted.
    Kitty {
        image_id: u32,
    },
    Iterm2,
}

#[cfg(test)]
impl Logo {
    /// A logo that the terminal shows with the Kitty protocol as image `image_id`, in cells of
    /// 10 × 20 pixels.
    pub fn kitty(image_id: u32) -> Self {
        Self::new(ImageProtocol::Kitty { image_id }, Terminal::Other, FontSize::new(10, 20))
    }
}

/// The logo encoded for an area and a backdrop.
struct Encoded {
    area: Size,
    backdrop: Color,
    /// The image, or `None` if the protocol failed to encode it.
    image: Option<Protocol>,
}

impl Logo {
    /// Asks the terminal which image protocol it supports, and returns `None` if the terminal
    /// can't show images.
    ///
    /// The terminal answers on stdin, so this has to run before anything else reads input. The
    /// call blocks until the terminal answers, or for half a second if it never does. Inside
    /// tmux, the film never shows images.
    pub fn detect(tmux: &Tmux) -> Option<Self> {
        // ratatui-image 12 runs `tmux set -p allow-passthrough on` from every `Picker`
        // constructor if `$TERM` or `$TERM_PROGRAM` names tmux, and it never turns the option
        // back off. Over SSH, `$TERM` can name tmux on a host whose tmux server is unrelated to
        // this terminal. The logo doesn't build a `Picker` inside tmux for these reasons.
        // Recheck what the constructors run whenever ratatui-image is upgraded.
        if matches!(tmux, Tmux::Inside { .. }) {
            return None;
        }
        let options = QueryStdioOptions {
            timeout_ms: i32::try_from(IMAGE_QUERY_TIMEOUT.as_millis()).unwrap_or(i32::MAX),
            ..QueryStdioOptions::default()
        };
        // Escapes for tmux have to be wrapped, which the logo doesn't do.
        let picker = Picker::from_query_stdio_with_options(options)
            .ok()
            .filter(|picker| !picker.tmux_detected())?;
        let terminal = Terminal::from_env();
        let protocol = protocol(picker.protocol_type(), terminal)?;
        Some(Self::new(protocol, terminal, picker.font_size()))
    }

    fn new(protocol: ImageProtocol, terminal: Terminal, cell: FontSize) -> Self {
        Self {
            protocol,
            terminal,
            cell,
            source: decode(),
            encoded: None,
            gone: Vec::new(),
        }
    }

    /// The size of the logo's image and of the terminal's cells.
    pub fn shape(&self) -> ImageShape {
        let side = |pixels: u32| u16::try_from(pixels).unwrap_or(u16::MAX);
        ImageShape {
            image: Size::new(side(self.source.width()), side(self.source.height())),
            cell: Size::new(self.cell.width, self.cell.height),
        }
    }

    /// Draws the logo as large as fits in `area`, centered, on the background that `buf` has
    /// under `area`.
    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        let area = area.intersection(buf.area);
        if area.is_empty() {
            return;
        }
        let backdrop = buf[area.as_position()].bg;
        let encoded = match self.encoded.take() {
            Some(encoded) if encoded.area == area.as_size() && encoded.backdrop == backdrop => {
                encoded
            }
            _ => self.encode(area.as_size(), backdrop),
        };
        if let Some(image) = &encoded.image {
            let size = image.size();
            let rect =
                area.centered(Constraint::Length(size.width), Constraint::Length(size.height));
            Image::new(image).render(rect, buf);
            if let ImageProtocol::Kitty { image_id } = self.protocol {
                kitty::name_every_cell(rect, image_id, buf);
            }
        }
        self.encoded = Some(encoded);
    }

    /// Draws the logo like [`Logo::render`] on `stage`, except in the cells of `area` for which
    /// `gone` holds, which show `stage` alone.
    ///
    /// `gone` judges each cell of `area` as `buf` holds it before the call. Every image protocol
    /// that the logo uses places the image in the cell grid, so overwriting a cell takes only that
    /// cell's part of the image away.
    pub fn render_part(
        &mut self,
        area: Rect,
        stage: Style,
        buf: &mut Buffer,
        gone: impl Fn(&Cell) -> bool,
    ) {
        let area = area.intersection(buf.area);
        self.gone.clear();
        self.gone.extend(area.positions().map(|position| gone(&buf[position])));
        // The image goes on a clear stage, as it does before the leave, so the cells that keep
        // the image match the frame before. The terminal then isn't sent a sixel or iTerm2 image
        // again, which would bring back the cells that have gone.
        for position in area.positions() {
            clear(&mut buf[position], stage);
        }
        if self.gone.iter().all(|&gone| gone) {
            return;
        }
        self.render(area, buf);
        for (position, _) in area.positions().zip(&self.gone).filter(|&(_, &gone)| gone) {
            clear(&mut buf[position], stage);
        }
    }

    /// Makes the next render encode the image anew, so that the terminal receives it again.
    pub fn forget_encoded(&mut self) {
        self.encoded = None;
    }

    #[cfg(test)]
    pub fn is_encoded(&self) -> bool {
        self.encoded.is_some()
    }

    /// The escape sequence that deletes the logo's image from the terminal, if the terminal keeps
    /// the image after its cells change.
    pub fn eraser(&self) -> Option<String> {
        let ImageProtocol::Kitty { image_id } = self.protocol else {
            return None;
        };
        // Delete every placement of the image, and the image itself.
        Some(format!("\x1b_Ga=d,d=I,i={image_id},q=2\x1b\\"))
    }

    /// The logo as large as fits in `area` cells, on `backdrop`.
    fn encode(&self, area: Size, backdrop: Color) -> Encoded {
        let size = self.shape().fit(area);
        let image = image(&self.source, self.protocol, self.terminal, self.cell, size, backdrop)
            .inspect_err(|err| tracing::debug!(%err, "the logo image failed to encode"))
            .ok();
        Encoded {
            area,
            backdrop,
            image,
        }
    }
}

/// The terminals that the logo handles in their own way, as their environment names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Terminal {
    ITerm2,
    VsCode,
    Other,
}

impl Terminal {
    /// Reads the environment that iTerm2 and VS Code set. `$LC_TERMINAL` is also forwarded over
    /// SSH.
    ///
    /// VS Code passes on the `$LC_TERMINAL` of an iTerm2 that launched it, so a `$TERM_PROGRAM`
    /// that names VS Code comes first.
    fn from_env() -> Self {
        let names = |variable: &str, terminal: &str| {
            atuin_common::env::var(variable).is_ok_and(|value| value.contains(terminal))
        };
        if names("TERM_PROGRAM", "vscode") {
            Self::VsCode
        } else if names("LC_TERMINAL", "iTerm") || names("TERM_PROGRAM", "iTerm") {
            Self::ITerm2
        } else {
            Self::Other
        }
    }
}

/// The protocol that shows the logo in `terminal`, which the picker found to support
/// `picked`, or `None` if the logo can't be an image.
fn protocol(picked: ProtocolType, terminal: Terminal) -> Option<ImageProtocol> {
    Some(match picked {
        ProtocolType::Halfblocks => return None,
        // VS Code reports sixel and Kitty support if its images are on. Otherwise the picker
        // guesses iTerm2's protocol from `$TERM_PROGRAM`, and VS Code drops the image.
        ProtocolType::Iterm2 if terminal == Terminal::VsCode => return None,
        // iTerm2 advertises sixel, but its own protocol is sharper on Retina screens.
        ProtocolType::Sixel if terminal == Terminal::ITerm2 => ImageProtocol::Iterm2,
        ProtocolType::Sixel => ImageProtocol::Sixel,
        // Kitty identifies an image by a number that isn't 0.
        ProtocolType::Kitty => ImageProtocol::Kitty {
            image_id: rand::random::<u32>().max(1),
        },
        ProtocolType::Iterm2 => ImageProtocol::Iterm2,
    })
}

/// Empties `cell`, which then shows `stage`.
fn clear(cell: &mut Cell, stage: Style) {
    cell.reset();
    cell.set_style(stage);
}

/// `source` as an image in `protocol` that takes up `size` cells of `cell` pixels, on `backdrop`.
fn image(
    source: &RgbaImage,
    protocol: ImageProtocol,
    terminal: Terminal,
    cell: FontSize,
    size: Size,
    backdrop: Color,
) -> Result<Protocol, Errors> {
    let (red, green, blue) = backdrop.to_rgb();
    let clear = Rgba([red, green, blue, 0]);
    let canvas = DynamicImage::ImageRgba8(on_backdrop(source, clear));

    let resize = Resize::Scale(Some(FilterType::Lanczos3));
    let picture = resize.resize(&canvas, picture_cell(protocol, terminal, cell), size, Some(clear));
    // The logo is never drawn as an image inside tmux.
    let in_tmux = false;
    Ok(match protocol {
        ImageProtocol::Sixel => Protocol::Sixel(Sixel::new(picture, size, in_tmux)?),
        ImageProtocol::Kitty { image_id } => {
            let (compress, shared_memory) = (false, false);
            let kitty = Kitty::new(picture, size, image_id, in_tmux, compress, shared_memory);
            Protocol::Kitty(kitty?)
        }
        ImageProtocol::Iterm2 => Protocol::ITerm2(iterm2::image(&picture, size)?),
    })
}

/// The size in pixels of a cell of the picture that `protocol` shows, for a `terminal` whose
/// cells measure `cell`.
///
/// iTerm2 reports the size of every cell in points, with every protocol, and counts the pixels of
/// an iTerm2 picture in points too. Other terminals report physical pixels.
fn picture_cell(protocol: ImageProtocol, terminal: Terminal, cell: FontSize) -> FontSize {
    if terminal == Terminal::ITerm2 || protocol == ImageProtocol::Iterm2 {
        FontSize::new(
            cell.width.saturating_mul(iterm2::PIXELS_PER_POINT),
            cell.height.saturating_mul(iterm2::PIXELS_PER_POINT),
        )
    } else {
        cell
    }
}

/// Decodes the logo's PNG.
fn decode() -> RgbaImage {
    image::load_from_memory_with_format(PNG, ImageFormat::Png)
        .expect("the logo is a valid PNG")
        .into_rgba8()
}

/// `image` blended onto the color of `clear`, with the pixels that are transparent in `image`
/// set to `clear`.
///
/// Protocols without transparency show the color of `clear` in those pixels. Protocols with
/// transparency show the cells' own background there. Either way, the soft edges of `image` blend
/// into the backdrop.
fn on_backdrop(image: &RgbaImage, clear: Rgba<u8>) -> RgbaImage {
    let backdrop = clear.map_with_alpha(|channel| channel, |_| u8::MAX);
    RgbaImage::from_fn(image.width(), image.height(), |x, y| {
        let pixel = image.get_pixel(x, y);
        if pixel[3] == 0 {
            return clear;
        }
        let mut blended = backdrop;
        blended.blend(pixel);
        // Blending onto an opaque backdrop gives an opaque pixel, which rounding can miss.
        blended[3] = u8::MAX;
        blended
    })
}

#[cfg(test)]
mod tests {
    use atuin_common::env::MockEnv;
    use base64::Engine as _;
    use image::{Rgba, RgbaImage};
    use ratatui::buffer::{Buffer, CellDiffOption};
    use ratatui::layout::{Position, Rect, Size};
    use ratatui::style::{Color, Style};
    use ratatui_image::FontSize;
    use ratatui_image::picker::ProtocolType;
    use ratatui_image::protocol::Protocol;
    use rstest::{fixture, rstest};

    use super::{ImageProtocol, Logo, Terminal, decode, on_backdrop, picture_cell, protocol};
    use crate::command::client::wrapped::player::palette::{ColorDepth, Palette};
    use crate::command::client::wrapped::player::script::LogoForm;

    const STAGE: Color = Color::Rgb(0x0f, 0x0c, 0x18);

    /// The logo's source, from which `logo.png` is rendered.
    const SVG: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/wrapped/logo.svg"));

    /// The column of the logo image from which the wordmark starts, clear of the turtle.
    const WORDMARK_LEFT: u32 = 310;

    /// The brand blue as RGB.
    fn brand() -> [u8; 3] {
        let Color::Rgb(r, g, b) = Palette::new(ColorDepth::TrueColor).brand else {
            panic!("a truecolor palette has RGB colors");
        };
        [r, g, b]
    }

    #[fixture]
    fn area() -> Rect {
        Rect::new(3, 2, 40, 5)
    }

    /// A buffer a little larger than `area`, filled with `backdrop`.
    fn stage(area: Rect, backdrop: Color) -> Buffer {
        let mut buf = Buffer::empty(Rect::new(0, 0, area.right() + 3, area.bottom() + 2));
        buf.set_style(buf.area, Style::new().bg(backdrop));
        buf
    }

    /// A logo that the terminal shows in `protocol`, in cells of 10 × 20 pixels.
    fn logo(protocol: ImageProtocol) -> Logo {
        Logo::new(protocol, Terminal::Other, FontSize::new(10, 20))
    }

    fn kitty(image_id: u32) -> Logo {
        Logo::kitty(image_id)
    }

    /// The cells that hold Kitty's placeholder for an image.
    fn placeholders(buf: &Buffer) -> Vec<Position> {
        buf.area.positions().filter(|&p| buf[p].symbol().contains('\u{10EEEE}')).collect()
    }

    #[rstest]
    fn kitty_cells_name_the_erased_image(area: Rect) {
        let mut buf = stage(area, STAGE);
        kitty(0x0012_3456).render(area, &mut buf);
        let cells = placeholders(&buf);
        assert!(!cells.is_empty());
        assert!(cells.iter().all(|&p| area.contains(p)), "{cells:?}");
        // Kitty finds the image by the color of its placeholder cells.
        assert!(cells.iter().all(|&p| buf[p].fg == Color::Rgb(0x12, 0x34, 0x56)));
    }

    #[rstest]
    fn logo_is_as_tall_as_the_area_and_centered(area: Rect) {
        let mut buf = stage(area, STAGE);
        kitty(7).render(area, &mut buf);
        let cells = placeholders(&buf);
        let top = cells.iter().map(|p| p.y).min().unwrap();
        let bottom = cells.iter().map(|p| p.y).max().unwrap();
        assert_eq!((top, bottom), (area.top(), area.bottom() - 1));
        let left = cells.iter().map(|p| p.x).min().unwrap();
        let right = cells.iter().map(|p| p.x).max().unwrap();
        let margin_left = left - area.x;
        let margin_right = area.right() - 1 - right;
        assert!(margin_left > 0 && margin_left.abs_diff(margin_right) <= 1, "{left} {right}");
    }

    /// The image fills the cells that its shape fits in a room, so that a screen can keep exactly
    /// those cells free for it.
    #[rstest]
    fn image_fills_its_fitted_cells(
        #[values(
            Size::new(76, 5),
            Size::new(58, 8),
            Size::new(58, 20),
            Size::new(13, 5),
            Size::new(200, 3)
        )]
        room: Size,
    ) {
        let mut logo = kitty(7);
        let rect = Rect::from((Position::new(3, 2), logo.shape().fit(room)));
        let mut buf = stage(Rect::new(0, 0, 220, 30), STAGE);
        logo.render(rect, &mut buf);
        let cells = placeholders(&buf);
        assert_eq!(cells.len(), usize::from(rect.width) * usize::from(rect.height), "{rect:?}");
        assert!(cells.iter().all(|&cell| rect.contains(cell)), "{rect:?}");
    }

    /// The source paints the wordmark, which is its last path, in the brand blue, and the turtle
    /// keeps its dark outline.
    #[rstest]
    fn logo_svg_wordmark_is_brand_blue() {
        let [r, g, b] = brand();
        let fill = format!(r##"fill="#{r:02x}{g:02x}{b:02x}""##);
        let wordmark = SVG.rsplit("<path").next().expect("the logo has paths");
        assert!(wordmark.contains(&fill), "{wordmark}");
        assert!(SVG.contains(r##"fill="#263238""##), "the turtle keeps its outline");
    }

    /// The image's wordmark is the brand blue, which the dark stage shows clearly.
    #[rstest]
    fn logo_png_wordmark_is_brand_blue() {
        let brand = brand();
        let mut opaque = 0;
        for (x, y, pixel) in decode().enumerate_pixels() {
            let [r, g, b, alpha] = pixel.0;
            if x >= WORDMARK_LEFT && alpha == u8::MAX {
                assert_eq!([r, g, b], brand, "({x}, {y})");
                opaque += 1;
            }
        }
        assert!(opaque > 10_000, "{opaque}");
    }

    /// The tests' image form describes the tests' Kitty logo.
    #[rstest]
    fn test_image_form_matches_the_kitty_logo() {
        assert_eq!(LogoForm::Image(kitty(7).shape()), LogoForm::IMAGE);
    }

    /// Every placeholder names its own row and column, because Kitty places a placeholder
    /// without them after the cell on its left, and a cell that a leave erases would shift the
    /// rest of its row.
    #[rstest]
    fn kitty_cells_name_their_row_and_column(area: Rect) {
        let mut logo = kitty(7);
        let mut buf = stage(area, STAGE);
        let rect = Rect::new(4, 3, 38, 5);
        logo.render(rect, &mut buf);
        // The first cell also carries the transmission of the image.
        let names: Vec<&str> = rect
            .positions()
            .map(|position| buf[position].symbol())
            .map(|symbol| &symbol[symbol.find('\u{10EEEE}').expect("a placeholder")..])
            .collect();
        for name in &names {
            assert_eq!(name.chars().count(), 4, "{name:?}");
        }
        let mut distinct = names.clone();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(distinct.len(), names.len());
    }

    /// A leave erases the image cell by cell with every protocol: the cells that have gone show
    /// the stage, and the others keep the image.
    #[rstest]
    fn image_cells_erase_cell_by_cell(
        #[values(
            ImageProtocol::Kitty { image_id: 7 },
            ImageProtocol::Sixel,
            ImageProtocol::Iterm2
        )]
        protocol: ImageProtocol,
    ) {
        let area = Rect::new(0, 0, 30, 6);
        let rect = Rect::new(2, 1, 13, 2);
        let mut logo = Logo::new(protocol, Terminal::Other, FontSize::new(10, 20));
        let stage_style = Style::new().fg(Color::White).bg(STAGE);
        let mut buf = stage(area, STAGE);
        // The first frame draws the image whole.
        logo.render_part(rect, stage_style, &mut buf, |_| false);
        let whole = buf.clone();
        assert_ne!(whole[rect.as_position()].symbol(), " ");

        // The marks say which cells have gone: the first cell, and a cell in the second row.
        let gone = [rect.as_position(), Position::new(rect.x + 5, rect.y + 1)];
        let mut buf = stage(area, STAGE);
        for position in rect.positions() {
            let mark = if gone.contains(&position) {
                " "
            } else {
                "x"
            };
            buf[position].set_symbol(mark);
        }
        logo.render_part(rect, stage_style, &mut buf, |cell| cell.symbol() == " ");
        for position in rect.positions() {
            let cell = &buf[position];
            if gone.contains(&position) {
                assert_eq!(cell.symbol(), " ", "{position:?}");
                assert_eq!(cell.bg, STAGE, "{position:?}");
                assert_eq!(cell.diff_option, CellDiffOption::None, "{position:?}");
            } else {
                assert_eq!(cell, &whole[position], "{position:?}");
            }
        }
    }

    /// The sequence that iTerm2 receives for a logo in `area`, and the cells of the logo.
    fn iterm2_sequence(area: Rect) -> (String, Size) {
        let mut logo = logo(ImageProtocol::Iterm2);
        let mut buf = stage(area, STAGE);
        logo.render(area, &mut buf);
        let Some(Protocol::ITerm2(iterm2)) = logo.encoded.and_then(|encoded| encoded.image) else {
            panic!("the logo encodes for iTerm2");
        };
        (iterm2.data, iterm2.size)
    }

    #[rstest]
    #[case::wide(Rect::new(0, 0, 40, 5))]
    #[case::tall(Rect::new(0, 0, 13, 9))]
    #[case::single_row(Rect::new(0, 0, 30, 1))]
    fn iterm2_logo_is_drawn_at_twice_the_cell_size(#[case] area: Rect) {
        let (data, cells) = iterm2_sequence(area);
        let (_, base64) = data.split_once("doNotMoveCursor=1:").expect("the file sequence");
        let base64 = base64.strip_suffix('\x07').expect("the sequence ends with BEL");
        let png = base64::engine::general_purpose::STANDARD.decode(base64).expect("base64");
        let picture = image::load_from_memory_with_format(&png, image::ImageFormat::Png).unwrap();
        // The cells are 10 × 20 pixels.
        assert_eq!(picture.width(), 2 * 10 * u32::from(cells.width));
        assert_eq!(picture.height(), 2 * 20 * u32::from(cells.height));
    }

    #[rstest]
    #[case::wide(Rect::new(0, 0, 40, 5))]
    #[case::tall(Rect::new(0, 0, 13, 9))]
    fn iterm2_size_is_given_in_cells(#[case] area: Rect) {
        let (data, cells) = iterm2_sequence(area);
        let (header, _) = data.split_once("doNotMoveCursor=1:").expect("the file sequence");
        let sequence = format!("width={};height={};", cells.width, cells.height);
        assert!(header.contains(&sequence), "{header:?}");
        assert!(!header.contains("px"), "{header:?}");
    }

    #[rstest]
    #[case::sixel(ImageProtocol::Sixel, Terminal::Other, 1)]
    #[case::kitty(ImageProtocol::Kitty { image_id: 7 }, Terminal::Other, 1)]
    #[case::iterm2_protocol(ImageProtocol::Iterm2, Terminal::Other, 2)]
    #[case::kitty_in_iterm2(ImageProtocol::Kitty { image_id: 7 }, Terminal::ITerm2, 2)]
    #[case::iterm2_in_iterm2(ImageProtocol::Iterm2, Terminal::ITerm2, 2)]
    fn pictures_have_the_pixels_that_the_terminal_counts(
        #[case] protocol: ImageProtocol,
        #[case] terminal: Terminal,
        #[case] factor: u16,
    ) {
        let cell = picture_cell(protocol, terminal, FontSize::new(7, 17));
        assert_eq!((cell.width, cell.height), (7 * factor, 17 * factor));
    }

    /// The Kitty transmission names the picture's pixels (`s`, `v`) and the cells (`c`, `r`).
    #[rstest]
    #[case::kitty(Terminal::Other, 1)]
    #[case::kitty_in_iterm2(Terminal::ITerm2, 2)]
    fn kitty_picture_has_the_pixels_of_its_terminal(
        #[case] terminal: Terminal,
        #[case] factor: u32,
    ) {
        let area = Rect::new(0, 0, 40, 5);
        let mut logo =
            Logo::new(ImageProtocol::Kitty { image_id: 7 }, terminal, FontSize::new(10, 20));
        let mut buf = stage(area, STAGE);
        logo.render(area, &mut buf);
        let symbol = area
            .positions()
            .map(|position| buf[position].symbol())
            .find(|symbol| symbol.contains("a=T"))
            .expect("the first cell carries the transmission");
        let field = |name: &str| -> u32 {
            let start = symbol.find(&format!(",{name}=")).expect(name) + name.len() + 2;
            let digits = symbol[start..].split(',').next().unwrap();
            digits.parse().unwrap()
        };
        let (columns, rows) = (field("c"), field("r"));
        assert_eq!(columns, u32::from(logo.encoded.unwrap().image.unwrap().size().width));
        assert_eq!(field("s"), factor * 10 * columns);
        assert_eq!(field("v"), factor * 20 * rows);
    }

    #[rstest]
    #[case::iterm2_sixel(ProtocolType::Sixel, Terminal::ITerm2, Some(ImageProtocol::Iterm2))]
    #[case::iterm2_iterm2(ProtocolType::Iterm2, Terminal::ITerm2, Some(ImageProtocol::Iterm2))]
    #[case::iterm2_halfblocks(ProtocolType::Halfblocks, Terminal::ITerm2, None)]
    #[case::other_sixel(ProtocolType::Sixel, Terminal::Other, Some(ImageProtocol::Sixel))]
    #[case::other_iterm2(ProtocolType::Iterm2, Terminal::Other, Some(ImageProtocol::Iterm2))]
    #[case::other_halfblocks(ProtocolType::Halfblocks, Terminal::Other, None)]
    #[case::vscode_sixel(ProtocolType::Sixel, Terminal::VsCode, Some(ImageProtocol::Sixel))]
    #[case::vscode_iterm2(ProtocolType::Iterm2, Terminal::VsCode, None)]
    #[case::vscode_halfblocks(ProtocolType::Halfblocks, Terminal::VsCode, None)]
    fn protocol_follows_the_picker_and_the_terminal(
        #[case] picked: ProtocolType,
        #[case] terminal: Terminal,
        #[case] expected: Option<ImageProtocol>,
    ) {
        assert_eq!(protocol(picked, terminal), expected);
    }

    #[rstest]
    fn kitty_stays_kitty_in_every_terminal(
        #[values(Terminal::ITerm2, Terminal::VsCode, Terminal::Other)] terminal: Terminal,
    ) {
        let chosen = protocol(ProtocolType::Kitty, terminal);
        assert!(matches!(chosen, Some(ImageProtocol::Kitty { image_id }) if image_id != 0));
    }

    #[rstest]
    #[case::vscode(Some("vscode"), None, Terminal::VsCode)]
    #[case::vscode_launched_from_iterm2(Some("vscode"), Some("iTerm2"), Terminal::VsCode)]
    #[case::iterm2(Some("iTerm.app"), Some("iTerm2"), Terminal::ITerm2)]
    #[case::iterm2_over_ssh(None, Some("iTerm2"), Terminal::ITerm2)]
    #[case::other(Some("Apple_Terminal"), None, Terminal::Other)]
    fn terminal_is_named_by_its_environment(
        #[case] term_program: Option<&str>,
        #[case] lc_terminal: Option<&str>,
        #[case] expected: Terminal,
    ) {
        let env = MockEnv::install();
        for (name, value) in [("TERM_PROGRAM", term_program), ("LC_TERMINAL", lc_terminal)] {
            if let Some(value) = value {
                env.set(name, value);
            }
        }
        assert_eq!(Terminal::from_env(), expected);
    }

    #[rstest]
    fn forgetting_the_encoded_image_makes_the_next_render_encode_again(area: Rect) {
        let mut logo = kitty(7);
        logo.render(area, &mut stage(area, Color::Black));
        assert!(logo.is_encoded());
        logo.forget_encoded();
        assert!(!logo.is_encoded());
    }

    #[rstest]
    fn kitty_eraser_deletes_the_image() {
        assert_eq!(kitty(7).eraser().as_deref(), Some("\x1b_Ga=d,d=I,i=7,q=2\x1b\\"));
    }

    #[rstest]
    fn only_kitty_needs_an_eraser(
        #[values(ImageProtocol::Sixel, ImageProtocol::Iterm2)] protocol: ImageProtocol,
    ) {
        assert_eq!(logo(protocol).eraser(), None);
    }

    #[rstest]
    fn image_cells_are_rewritten_once_the_logo_goes(
        area: Rect,
        #[values(
            ImageProtocol::Sixel,
            ImageProtocol::Kitty { image_id: 7 },
            ImageProtocol::Iterm2
        )]
        protocol: ImageProtocol,
    ) {
        let backdrop = stage(area, STAGE);
        let mut shown = backdrop.clone();
        let mut logo = logo(protocol);
        logo.render(area, &mut shown);
        let encoded = logo.encoded.as_ref().expect("the logo is encoded");
        let image = encoded.image.as_ref().expect("the logo encodes in every protocol");
        let size = image.size();
        assert!(size.width > 0 && size.height > 0, "{size:?}");

        // The terminal overwrites every cell of the image, which removes the image.
        let rewritten = shown.diff(&backdrop);
        assert_eq!(rewritten.len(), usize::from(size.width) * usize::from(size.height));
        assert!(rewritten.iter().all(|&(x, y, _)| area.contains(Position::new(x, y))));
    }

    #[rstest]
    #[case::transparent([200, 100, 50, 0], [10, 20, 30, 0])]
    #[case::opaque([200, 100, 50, 255], [200, 100, 50, 255])]
    #[case::half([210, 120, 30, 128], [110, 70, 30, 255])]
    fn pixels_blend_onto_the_backdrop(#[case] pixel: [u8; 4], #[case] expected: [u8; 4]) {
        let image = RgbaImage::from_pixel(1, 1, Rgba(pixel));
        let blended = on_backdrop(&image, Rgba([10, 20, 30, 0]));
        assert_eq!(blended.get_pixel(0, 0), &Rgba(expected));
    }

    #[rstest]
    fn empty_area_draws_nothing() {
        let area = Rect::new(2, 2, 0, 5);
        let mut buf = stage(area, STAGE);
        let before = buf.clone();
        kitty(7).render(area, &mut buf);
        assert_eq!(buf, before);
    }
}
