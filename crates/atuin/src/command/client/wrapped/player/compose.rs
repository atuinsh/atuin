//! Composing a screen: laying out its steps in their final form, and timing when each piece of
//! the screen appears.

mod clock;
mod columns;
mod composer;
mod composition;
mod layout;
mod measure;
mod seed;
mod text;
mod wrap_cursor;

#[cfg(test)]
mod tests;

use ratatui::layout::Rect;

use self::composer::Composer;
pub use self::composition::{
    Appearance, Blocker, Composition, EffectKind, Playhead, Segment, TimedCell, TypingRun,
};
pub use self::layout::{BOX_BORDER, box_inner, column_width};
#[cfg(test)]
pub use self::measure::tallest;
use self::seed::seed;
pub use self::wrap_cursor::WrapCursor;
use super::script::{Engulf, Step};
use super::timing::MIN_WIDTH;

/// The columns that a line of text can take up on every screen that the film plays on.
pub const LINE_ROOM: u16 = column_width(MIN_WIDTH);
/// The columns that the text of a box can take up on every screen that the film plays on.
pub const BOX_ROOM: u16 = box_inner(LINE_ROOM);

/// Lays out one screen's steps like [`compose_before`], for a screen that no engulf follows.
#[cfg(test)]
pub fn compose(steps: &[Step], answers: &[usize], area: Rect) -> Composition {
    compose_before(steps, answers, None, area)
}

/// Lays out one screen's steps in its final form, with the time at which each piece appears.
///
/// `answers[i]` is the option that the viewer picked for the screen's `i`-th choice. An
/// answered choice has its option's `then` steps inlined, and the first unanswered choice ends
/// the screen. The screen is centered vertically on its tallest possible height, so answering a
/// choice moves nothing that is already on the screen.
///
/// When no unanswered choice ends the screen, the last segment ends with [`Blocker::End`], even
/// if `steps` end with a `WaitForKey`. A game ends its segment with [`Blocker::Game`].
///
/// `engulf` is the engulf that floods the screen when the viewer moves on, if one follows the
/// screen. The prompt that names what the engulf reveals then sits after everything else, one
/// blank row below the last line, and the screen is centered with the prompt.
pub fn compose_before(
    steps: &[Step],
    answers: &[usize],
    engulf: Option<Engulf>,
    area: Rect,
) -> Composition {
    let mut composer = Composer::new(area, seed(steps));
    let flow = composer.steps(steps, &mut answers.iter());
    if let Some(engulf) = engulf {
        composer.reveal_prompt(engulf, flow);
    }
    composer.finish(flow)
}
