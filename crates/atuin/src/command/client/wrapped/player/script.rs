//! The data model of a scene: a script of steps.

use std::iter;
use std::ops::Range;
use std::path::PathBuf;
use std::time::Duration;

use ratatui::layout::Size;
use ratatui::style::Color;

use super::draw::{PROMPT_REVEAL_AGE, PROMPT_REVEAL_ARCHETYPE, PROMPT_REVEAL_SLEEP};
use super::game::TypingGame;
use super::prose::Prose;

/// One scene of the film.
#[derive(Debug, Clone)]
pub struct Scene {
    /// The name that tests and the shader film use to tell scenes apart.
    #[cfg_attr(
        not(any(test, all(unix, feature = "wrapped-gfx"))),
        expect(dead_code, reason = "only tests and the shader film read scene names")
    )]
    pub name: &'static str,
    pub steps: Vec<Step>,
    pub ending: Ending,
}

impl Scene {
    /// The scene's screens, as the ranges of the steps that make them up, without empty screens.
    ///
    /// A `NewScreen` ends a screen. An `Engulf` also ends a screen, and starts the next one.
    pub fn screens(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        // The steps between two screens: a `NewScreen` itself, or nothing before an `Engulf`.
        let changes = self.steps.iter().enumerate().filter_map(|(index, step)| match step {
            Step::NewScreen => Some(index..index + 1),
            Step::Engulf(_) => Some(index..index),
            _ => None,
        });
        let end = self.steps.len();
        let mut start = 0;
        changes.chain(iter::once(end..end)).filter_map(move |between| {
            let screen = start..between.start;
            start = between.end;
            (!screen.is_empty()).then_some(screen)
        })
    }

    /// The engulf that floods the scene's `screen` when the viewer moves on, if one does.
    #[cfg(test)]
    pub fn engulf_after(&self, screen: &Range<usize>) -> Option<Engulf> {
        match self.steps.get(screen.end) {
            Some(&Step::Engulf(engulf)) => Some(engulf),
            _ => None,
        }
    }
}

/// How a scene hands over to the next scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    WaitForKey,
    AutoAdvance(Duration),
    /// The last screen waits for a key. Each earlier screen that holds a choice moves on by itself
    /// after the delay, once the viewer has answered the choice and the screen has played to its
    /// end.
    AdvanceAfterAnswer(Duration),
    /// The scene ends the film: it holds until the viewer quits or goes back, and the film draws
    /// its final card on the scene's last screen.
    Final,
}

/// Where the rows of a boxed text break.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wrap {
    /// Between words, and between graphemes inside a word that is too wide for a row.
    Words,
    /// Between graphemes, as a terminal wraps a command.
    Graphemes,
}

/// One step of a scene script.
#[derive(Debug, Clone)]
pub enum Step {
    Line(Prose),
    Heading(Prose),
    Subtitle(Prose),
    /// Shows the prose in a box, wrapped as `wrap` says.
    Boxed {
        prose: Prose,
        wrap: Wrap,
    },
    Blank,
    /// Waits without typing for the given time.
    Pause(Duration),
    /// Shows the prose at once as a dramatic reveal, optionally washing the screen with `flood`.
    ///
    /// The `lead`, if there is one, types before the reveal, and the reveal continues the lead's
    /// line.
    Reveal {
        lead: Option<Prose>,
        prose: Prose,
        flood: Option<Flood>,
    },
    /// Shows lists side by side.
    Columns(Columns),
    /// Shows a quotation, with a bar beside its words.
    Quote(Quotation),
    /// Clears the screen and starts a fresh page.
    #[cfg_attr(not(test), expect(dead_code, reason = "only tests start screens this way"))]
    NewScreen,
    /// Starts a fresh screen on the engulf's flood, which grows over the screen before it.
    ///
    /// The flood grows only between screens of one scene. A scene that starts with an `Engulf`
    /// shows its first screen on the flood at once. The screen before the flood ends on the prompt
    /// that names what the engulf reveals.
    ///
    /// The fresh screen holds the bare flood for a beat before its next step, and its text shows
    /// in the flood's colors.
    Engulf(Engulf),
    /// Holds the screen until the user presses a key.
    #[cfg_attr(not(test), expect(dead_code, reason = "scenes wait for keys through their ending"))]
    WaitForKey,
    Choice(Choice),
    /// Shows a piece of art at once.
    Art(Art),
    /// Plays the typing game, which takes the screen over once the steps before it have played,
    /// and holds the playback until the game is over.
    Game(TypingGame),
    /// Cycles through the ticker's entries a few rows at a time, for as long as the screen shows.
    ///
    /// Every [`TICKER_STEP`](super::timing::TICKER_STEP), a new entry fades in on the bottom row
    /// and the rows above it move up, so the entry on the top row fades out and leaves. The
    /// entries loop. A ticker with fewer entries than [`TICKER_ROWS`](super::ticker::TICKER_ROWS)
    /// shows them all and then holds still.
    ///
    /// The next step starts once the ticker is full. The ticker holds full until the rest of its
    /// segment has played, and then cycles, so a screen that shows complete shows the ticker full,
    /// from its first entry. A ticker without entries shows nothing.
    ///
    /// Known gap: the ticker cycles only in its own segment. If a key or a choice goes on to a
    /// later segment of the same screen, the ticker jumps back to its first entries and holds
    /// still there.
    Ticker(Ticker),
}

/// A piece of art that a screen shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Art {
    /// "WRAPPED" in a block font, which lands and shimmers, or in spaced letters on a screen too
    /// narrow for the block font.
    Heading,
    /// The Atuin logo, in the form that the terminal can show.
    Logo(LogoForm),
}

/// How a terminal shows the Atuin logo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogoForm {
    /// The turtle with the "Atuin" wordmark to its right, as an image of this shape. The screen
    /// keeps the image's cells free, and the image appears at once.
    Image(ImageShape),
    /// The "Atuin" wordmark in block characters, which appears complete. A screen too narrow for
    /// the block characters shows the word in bold letters.
    Text,
}

#[cfg(test)]
impl LogoForm {
    /// The image of the logo in cells of 10 × 20 pixels, which is how the tests' Kitty logo draws
    /// it.
    pub const IMAGE: Self = Self::Image(ImageShape {
        image: Size::new(1000, 266),
        cell: Size::new(10, 20),
    });
}

/// The size of an image and of the terminal's cells, which tell how many cells the image takes
/// up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageShape {
    /// The image's size in pixels.
    pub image: Size,
    /// The size of one of the terminal's cells in pixels.
    pub cell: Size,
}

impl ImageShape {
    /// The cells that the image takes up at its largest within `room` cells, in its own
    /// proportions.
    ///
    /// Fitting the image to the cells that this returns gives the same cells again.
    pub fn fit(self, room: Size) -> Size {
        let [image_width, image_height, cell_width, cell_height] =
            [self.image.width, self.image.height, self.cell.width, self.cell.height]
                .map(|side| u64::from(side.max(1)));
        let room_width = u64::from(room.width) * cell_width;
        let room_height = u64::from(room.height) * cell_height;
        // A room that is narrower than the image in proportion limits the image's width.
        if room_width * image_height <= room_height * image_width {
            let rows = (image_height * room_width).div_ceil(image_width * cell_height);
            Size::new(room.width, u16::try_from(rows).unwrap_or(room.height))
        } else {
            let columns = (image_width * room_height).div_ceil(image_height * cell_width);
            Size::new(u16::try_from(columns).unwrap_or(room.width), room.height)
        }
    }
}

/// Words that someone said, which `Step::Quote` shows.
///
/// The words show in italics, with a bar in the accent color beside each of their rows. The
/// attribution shows under the words, and starts in the same column as the words.
#[derive(Debug, Clone)]
pub struct Quotation {
    pub words: Prose,
    /// Who said the words, and when.
    pub attribution: Prose,
    /// The color of the bar, which the palette brings to the terminal's color depth.
    pub accent: Color,
}

/// Lists side by side, which are laid out complete before any of their parts appears.
#[derive(Debug, Clone)]
pub struct Columns {
    pub lists: Vec<ListColumn>,
    /// The order in which the parts of the lists appear.
    ///
    /// A part appears at the first cue that names it. The parts that no cue names appear at once
    /// after the last cue.
    pub cues: Vec<Cue>,
}

/// A titled list that `Step::Columns` shows.
#[derive(Debug, Clone)]
pub struct ListColumn {
    pub title: Prose,
    pub items: Vec<ListItem>,
}

/// One row of a list, whose label and entry sit side by side and can appear at different times.
#[derive(Debug, Clone)]
pub struct ListItem {
    /// The start of the row, such as a rank.
    pub label: Prose,
    /// The rest of the row, such as a command and its count.
    pub entry: Prose,
}

impl ListItem {
    /// The parts of the item from left to right.
    pub const fn parts(&self) -> [&Prose; 2] {
        [&self.label, &self.entry]
    }
}

/// One moment in the reveal of the lists of a `Step::Columns`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cue {
    /// Types the part one grapheme at a time.
    Type(ListPart),
    /// Types the entry of the item on the given row in every list that has one, all together.
    ///
    /// The entries start at the same moment and each take [`CHAR`](super::timing::CHAR) per
    /// grapheme, with a cursor each. The cue ends when the longest entry ends.
    TypeRow(usize),
    /// Shows the part whole.
    Show(ListPart),
    /// Waits for the given time.
    Pause(Duration),
}

/// A part of the lists of a `Step::Columns`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListPart {
    /// The title of the `list`-th list.
    Title {
        list: usize,
    },
    /// The label of an item.
    Label(ItemId),
    /// The entry of an item.
    #[cfg_attr(not(test), expect(dead_code, reason = "scenes type entries by row"))]
    Entry(ItemId),
}

/// An item of the lists of a `Step::Columns`: the `item`-th item of the `list`-th list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemId {
    pub list: usize,
    pub item: usize,
}

/// The entries that a `Step::Ticker` cycles through.
#[derive(Debug, Clone)]
pub struct Ticker {
    pub entries: Vec<TickerEntry>,
}

/// One entry of a ticker: a short label in the muted color, and a line of code in the dimmed code
/// color.
///
/// The label is right-aligned in a field [`TICKER_LABEL`](super::ticker::TICKER_LABEL) columns
/// wide, and the code is cut to [`TICKER_COMMAND_WIDTH`](super::ticker::TICKER_COMMAND_WIDTH)
/// columns.
#[derive(Debug, Clone)]
pub struct TickerEntry {
    pub label: String,
    pub code: String,
}

/// A question for the user with several options.
#[derive(Debug, Clone)]
pub struct Choice {
    pub options: Vec<ChoiceOption>,
}

impl Choice {
    /// The option that the selection starts on: the first option without an action, or the
    /// first option if every option has an action.
    pub fn start(&self) -> usize {
        self.options.iter().position(|option| option.action.is_none()).unwrap_or(0)
    }
}

#[derive(Debug, Clone)]
pub struct ChoiceOption {
    pub label: String,
    /// Steps that play after the user picks this option.
    pub then: Vec<Step>,
    /// The side effect of picking the option.
    ///
    /// The selection starts on the first option without an action, so that a held enter can't set
    /// off an action. If every option has an action, the selection starts on the first option.
    pub action: Option<Action>,
}

/// A side effect that picking a choice option performs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    AppendLine {
        path: PathBuf,
        line: String,
    },
    Copy(String),
}

/// A full-screen color wash that accompanies a reveal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flood {
    pub background: Color,
    pub foreground: Color,
}

/// A flood that engulfs the screen before it, and what the flood reveals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Engulf {
    pub flood: Flood,
    pub reveals: Reveals,
}

/// What an engulf reveals, which the prompt before the engulf names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reveals {
    Archetype,
    SleepSchedule,
    TerminalAge,
}

impl Reveals {
    /// The prompt at the end of the screen that the engulf floods over.
    pub const fn prompt(self) -> &'static str {
        match self {
            Self::Archetype => PROMPT_REVEAL_ARCHETYPE,
            Self::SleepSchedule => PROMPT_REVEAL_SLEEP,
            Self::TerminalAge => PROMPT_REVEAL_AGE,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use proptest::prelude::*;
    use ratatui::layout::Size;
    use rstest::rstest;

    use super::{Ending, Engulf, ImageShape, Reveals, Scene, Step};
    use crate::command::client::wrapped::player::palette::Floods;
    use crate::command::client::wrapped::player::prose::prose;

    fn line() -> Step {
        Step::Line(prose!("words"))
    }

    fn engulf() -> Step {
        let Floods { sleep, .. } = Floods::full_color();
        Step::Engulf(Engulf {
            flood: sleep,
            reveals: Reveals::Archetype,
        })
    }

    /// A `NewScreen` ends a screen. An `Engulf` ends a screen and starts the next one, because the
    /// screen that it starts shows on its flood. Empty screens are left out.
    #[rstest]
    #[case::new_screen(vec![line(), Step::NewScreen, line()], vec![0..1, 2..3])]
    #[case::engulf(vec![line(), engulf(), line()], vec![0..1, 1..3])]
    #[case::new_screen_then_engulf(
        vec![line(), Step::NewScreen, engulf(), line()],
        vec![0..1, 2..4]
    )]
    #[case::empty_screens(
        vec![Step::NewScreen, line(), Step::NewScreen, Step::NewScreen, line(), Step::NewScreen],
        vec![1..2, 4..5]
    )]
    #[case::engulf_first(vec![engulf(), line(), Step::NewScreen], vec![0..2])]
    #[case::nothing(vec![], vec![])]
    fn screens_split_at_screen_changes(
        #[case] steps: Vec<Step>,
        #[case] screens: Vec<Range<usize>>,
    ) {
        let scene = Scene {
            name: "screens",
            steps,
            ending: Ending::WaitForKey,
        };
        assert_eq!(scene.screens().collect::<Vec<_>>(), screens);
    }

    proptest! {
        /// The image keeps within the room, fills the room along one side, and fits its own
        /// cells exactly.
        #[test]
        fn fit_keeps_within_the_room(
            image_width in 1..4000u16,
            image_height in 1..4000u16,
            cell_width in 1..40u16,
            cell_height in 1..80u16,
            room_width in 0..500u16,
            room_height in 0..200u16,
        ) {
            let shape = ImageShape {
                image: Size::new(image_width, image_height),
                cell: Size::new(cell_width, cell_height),
            };
            let room = Size::new(room_width, room_height);
            let fitted = shape.fit(room);
            prop_assert!(fitted.width <= room.width && fitted.height <= room.height, "{fitted:?}");
            prop_assert!(fitted.width == room.width || fitted.height == room.height, "{fitted:?}");
            prop_assert_eq!(shape.fit(fitted), fitted);
        }
    }
}
