//! The geometry and styles that measuring and placing steps share.

use ratatui::layout::{Rect, Size};

use super::text::Text;
use crate::command::client::wrapped::content::heading_art::HEADING;
use crate::command::client::wrapped::player::prose::Role;
use crate::command::client::wrapped::player::script::ImageShape;
use crate::command::client::wrapped::player::timing::{
    ART_MARGIN, BOX_PADDING, COLUMN_MARGIN, COLUMN_MAX_WIDTH, HEADING_SPACING, LOGO_ROWS,
    MIN_HEIGHT,
};

/// A horizontal stretch of the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Band {
    pub x: u16,
    pub width: u16,
}

/// Where a line sits in a band.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Center,
    Start,
}

impl Band {
    /// The text column of a screen.
    pub const fn column(area: Rect) -> Self {
        let width = column_width(area.width);
        Self {
            x: area.x.saturating_add((area.width - width) / 2),
            width,
        }
    }

    /// Where something `width` columns wide starts when it sits in the band.
    pub const fn align(self, width: u16, align: Align) -> u16 {
        match align {
            Align::Center => self.x.saturating_add(self.width.saturating_sub(width) / 2),
            Align::Start => self.x,
        }
    }

    /// The `index`-th of `count` bands of equal width that sit side by side in this band,
    /// `gap` columns apart.
    pub fn split(self, index: u16, count: u16, gap: u16) -> Self {
        let gaps = gap.saturating_mul(count.saturating_sub(1));
        let width = self.width.saturating_sub(gaps) / count.max(1);
        let total = width.saturating_mul(count).saturating_add(gaps);
        let offset = index.saturating_mul(width.saturating_add(gap));
        Self {
            x: self.align(total, Align::Center).saturating_add(offset),
            width,
        }
    }
}

/// How the lines of a text step look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextStyle {
    Body,
    /// Bold uppercase, with the letters spaced apart.
    Heading,
    /// Muted.
    Subtitle,
    /// The words of a quotation.
    Quote,
}

impl TextStyle {
    /// The blank columns after each glyph.
    pub const fn spacing(self) -> u16 {
        match self {
            Self::Heading => HEADING_SPACING,
            Self::Body | Self::Subtitle | Self::Quote => 0,
        }
    }

    /// The role that a glyph of `role` has in this style.
    pub const fn role(self, role: Role) -> Role {
        match (self, role) {
            (Self::Heading, Role::Plain) => Role::Emphasis,
            (Self::Subtitle, Role::Plain) => Role::Muted,
            (Self::Quote, Role::Plain) => Role::Quoted,
            _ => role,
        }
    }
}

/// The width of the text column of a screen `width` columns wide.
pub const fn column_width(width: u16) -> u16 {
    let width = width.saturating_sub(COLUMN_MARGIN);
    if width < COLUMN_MAX_WIDTH {
        width
    } else {
        COLUMN_MAX_WIDTH
    }
}

/// The columns that a box's border and padding take up on each side.
pub const BOX_BORDER: u16 = BOX_PADDING + 1;

/// The columns that a box's text can take up in a column `width` columns wide.
pub const fn box_inner(width: u16) -> u16 {
    width.saturating_sub(2 * BOX_BORDER)
}

/// The bar beside each row of a quotation's words.
pub const QUOTE_BAR: &str = "▎";
/// The columns that the bar beside a quotation and the gap after the bar take up.
pub const QUOTE_INDENT: u16 = 2;

/// The columns that a quotation's words can take up in a column `width` columns wide.
///
/// A quotation and its bar are no wider than the text of a box, so the quotation sits inside the
/// column's edges.
pub const fn quote_inner(width: u16) -> u16 {
    box_inner(width).saturating_sub(QUOTE_INDENT)
}

/// Whether a screen `width` columns wide shows art `art_width` columns wide in block characters,
/// with room to spare on each side.
pub const fn art_fits(art_width: u16, width: u16) -> bool {
    width >= art_width.saturating_add(2 * ART_MARGIN)
}

/// The cells that the logo image of `shape` takes up on a screen that covers `area`.
///
/// The image grows with the screen's height, and is never wider than the heading.
pub fn logo_image_size(shape: ImageShape, area: Rect) -> Size {
    shape.fit(Size::new(heading_width(area), logo_rows(area.height)))
}

/// The columns that the heading takes up on a screen that covers `area`, in block letters, or in
/// spaced letters on a screen too narrow for them.
fn heading_width(area: Rect) -> u16 {
    if art_fits(HEADING.width, area.width) {
        return HEADING.width;
    }
    let text = Text::plain(HEADING.text, Role::Plain);
    let lines = text.lines(Band::column(area).width, TextStyle::Heading.spacing());
    lines.map(|line| line.width).max().unwrap_or(0)
}

/// The rows that the logo image takes up at most on a screen `height` rows tall.
fn logo_rows(height: u16) -> u16 {
    let rows = u32::from(LOGO_ROWS) * u32::from(height) / u32::from(MIN_HEIGHT);
    u16::try_from(rows).unwrap_or(u16::MAX).max(LOGO_ROWS)
}
