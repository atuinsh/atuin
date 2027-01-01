//! The card that ends the film, and the notice that tells the viewer whether the card was copied.

use std::time::Duration;

use async_trait::async_trait;
use eyre::Result;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::draw::{NOTICE_COPIED, NOTICE_COPY_FAILED};
use super::logo::Logo;
use super::palette::Palette;
use super::playback::{Prompt, PromptPlace, Shine};
use super::timing::{NOTICE, PROMPT_FADE};

/// The card that the film draws on the last screen of a scene with
/// [`Ending::Final`](super::script::Ending::Final). The viewer can copy the card.
///
/// The card is [`Send`] and [`Sync`], so that the future that plays the film is `Send` too.
#[async_trait]
pub trait FinalCard: Send + Sync {
    /// Draws the card in the middle of `area`, with the logo image if the terminal can show
    /// images.
    fn draw(&self, logo: Option<&mut Logo>, palette: &Palette, area: Rect, buf: &mut Buffer);

    /// Puts the card on the clipboard as text.
    async fn copy(&self) -> Result<()>;
}

/// A line that shows in place of the prompt for [`NOTICE`], to tell the viewer how a copy went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Notice {
    text: &'static str,
    shown: Duration,
}

impl Notice {
    /// The notice that tells the viewer whether a copy succeeded.
    pub fn of_copy(copied: &Result<()>) -> Self {
        let text = match copied {
            Ok(()) => NOTICE_COPIED,
            Err(_) => NOTICE_COPY_FAILED,
        };
        Self {
            text,
            shown: Duration::ZERO,
        }
    }

    pub const fn tick(&mut self, dt: Duration) {
        self.shown = self.shown.saturating_add(dt);
    }

    /// Whether the notice has shown for [`NOTICE`], after which the prompt comes back.
    pub fn has_ended(&self) -> bool {
        self.shown >= NOTICE
    }

    /// The notice as a prompt on the bottom row, which shows at once and stays quiet.
    pub const fn prompt(&self) -> Prompt {
        Prompt {
            text: self.text,
            place: PromptPlace::Bottom,
            shown: PROMPT_FADE,
            shine: Shine::Never,
        }
    }
}
