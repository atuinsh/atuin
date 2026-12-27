//! Measuring the rows that steps would take up, for the parts of a screen that aren't placed:
//! the options that the viewer didn't pick, and everything after an unanswered choice.

use ratatui::layout::{Rect, Size};

use super::columns;
use super::layout::{Band, TextStyle, art_fits, box_inner, logo_image_size, quote_inner};
use super::text::Text;
use crate::command::client::wrapped::content::heading_art::HEADING;
use crate::command::client::wrapped::content::logotype::LOGOTYPE;
use crate::command::client::wrapped::player::prose::{Prose, Role};
use crate::command::client::wrapped::player::script::{Art, LogoForm, Step};
use crate::command::client::wrapped::player::ticker::ticker_rows;

/// The rows that the steps take up on a screen that covers `area`, when each choice has its
/// tallest answer.
pub fn tallest(steps: &[Step], area: Rect) -> u16 {
    steps.iter().map(|step| height(step, area)).fold(0, u16::saturating_add)
}

/// The rows that a step takes up, when each choice in it has its tallest answer.
fn height(step: &Step, area: Rect) -> u16 {
    let width = Band::column(area).width;
    match step {
        Step::Line(prose) => rows(prose, TextStyle::Body, width),
        Step::Reveal { lead, prose, .. } => {
            let mut text = lead.as_ref().map(Text::from_prose).unwrap_or_default();
            text.append(Text::from_prose(prose));
            text.rows(width, TextStyle::Body.spacing())
        }
        Step::Heading(prose) => rows(&prose.to_uppercase(), TextStyle::Heading, width),
        Step::Subtitle(prose) => rows(prose, TextStyle::Subtitle, width),
        Step::Boxed { prose, wrap } => Text::from_prose(prose)
            .wrapped_rows(*wrap, box_inner(width), TextStyle::Body.spacing())
            .saturating_add(2),
        Step::Quote(quotation) => {
            let inner = quote_inner(width);
            rows(&quotation.words, TextStyle::Quote, inner).saturating_add(rows(
                &quotation.attribution,
                TextStyle::Body,
                inner,
            ))
        }
        Step::Blank => 1,
        Step::Columns(columns) => columns::height(&columns.lists),
        Step::Choice(choice) => choice
            .options
            .iter()
            .map(|option| tallest(&option.then, area))
            .max()
            .unwrap_or(0)
            .saturating_add(1),
        // The game draws on a screen of its own.
        Step::Pause(_) | Step::NewScreen | Step::Engulf(_) | Step::WaitForKey | Step::Game(_) => 0,
        Step::Art(Art::Heading) => {
            art_or_text(HEADING.size(), HEADING.text, TextStyle::Heading, area)
        }
        Step::Art(Art::Logo(LogoForm::Text)) => {
            art_or_text(LOGOTYPE.size(), LOGOTYPE.text, TextStyle::Body, area)
        }
        Step::Art(Art::Logo(LogoForm::Image(shape))) => logo_image_size(*shape, area).height,
        Step::Ticker(ticker) => ticker_rows(ticker.entries.len()),
    }
}

/// The rows that art of `size` takes up on a screen that covers `area`, in block characters, or
/// as its `text` in `style` on a screen too narrow for them.
fn art_or_text(size: Size, text: &str, style: TextStyle, area: Rect) -> u16 {
    if art_fits(size.width, area.width) {
        return size.height;
    }
    Text::plain(text, Role::Plain).rows(Band::column(area).width, style.spacing())
}

fn rows(prose: &Prose, style: TextStyle, width: u16) -> u16 {
    Text::from_prose(prose).rows(width, style.spacing())
}
