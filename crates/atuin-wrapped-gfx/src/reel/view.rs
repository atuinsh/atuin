//! What the reel shows at one instant, in Taylor's cells (design 07 §7.1).

use std::borrow::Cow;
use std::time::Duration;

use atuin_wrapped_film::wire::{Action, Art, Card, Flood, FloodKind, Rgb, Role};

use crate::size::Grid;

/// A cell of the terminal grid, from the top left.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) struct Cell {
    pub col: u16,
    pub row: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct CellRect {
    pub at: Cell,
    pub cols: u16,
    pub rows: u16,
}

/// Which scene, by Taylor's scene name; an unknown name is `Generic`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SceneKind {
    Intro,
    Highlights,
    FirstCommand,
    Totals,
    TopCommands,
    Failures,
    Mistakes,
    Longest,
    Threads,
    ThreadPair,
    Sleep,
    Manners,
    Age,
    Outro,
    /// The scene that ends the film on her summary card.
    FinalCard,
    Generic,
}

impl SceneKind {
    /// `"intro"`, `"highlights"`, `"first command"`, `"totals"`, `"top commands"`, `"failures"`,
    /// `"mistakes"`, `"longest command"`, `"threads"`, `"longest and shortest threads"`, `"sleep
    /// schedule"`, `"manners"`, `"terminal age"`, `"outro"` (W/scenes/mod.rs, film.md §2), and
    /// `"final card"` (W/player/terminal.rs `Film::add_feature`).
    pub(crate) fn from_name(name: &str) -> Self {
        match name {
            "intro" => Self::Intro,
            "highlights" => Self::Highlights,
            "first command" => Self::FirstCommand,
            "totals" => Self::Totals,
            "top commands" => Self::TopCommands,
            "failures" => Self::Failures,
            "mistakes" => Self::Mistakes,
            "longest command" => Self::Longest,
            "threads" => Self::Threads,
            "longest and shortest threads" => Self::ThreadPair,
            "sleep schedule" => Self::Sleep,
            "manners" => Self::Manners,
            "terminal age" => Self::Age,
            "outro" => Self::Outro,
            "final card" => Self::FinalCard,
            _ => Self::Generic,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ReelView<'f> {
    /// The media clock.
    pub media: Duration,
    pub grid: Grid,
    pub scene: SceneAt<'f>,
    pub screen: ScreenView<'f>,
    pub leaving: Option<Leaving<'f>>,
    pub prompt: Option<PromptView<'f>>,
    pub note: Option<Note<'f>>,
    /// Her summary card, on the last screen of the scene that ends the film.
    pub card: Option<CardView<'f>>,
}

/// Her summary card in the middle of the screen (W/summary.rs).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CardView<'f> {
    pub card: &'f Card,
    /// The card's top left cell.
    pub at: Cell,
    /// The cells her logo image takes, fitted to its room on the card.
    pub logo: Option<CellRect>,
    pub since_shown: Duration,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SceneAt<'f> {
    /// 0 is the intro.
    pub index: usize,
    pub name: &'f str,
    pub kind: SceneKind,
    pub screen: u16,
    pub since_scene: Duration,
    pub since_screen: Duration,
    pub hold: Hold,
    /// Reached with Left: shown complete, prompts at once.
    pub revisited: bool,
}

/// What the screen waits on (W/player/playback/screen.rs:34-54).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hold {
    Typing,
    Key,
    Choice,
    Action,
    Game,
    End,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct ScreenView<'f> {
    pub items: Vec<Item<'f>>,
    pub choice: Option<ChoiceView<'f>>,
    pub game: Option<GameView<'f>>,
    pub flood: Option<FloodView>,
    /// Her typing cursors: after the last typed glyph, or one per line typing beside others.
    pub cursors: Vec<CursorView>,
    pub tickers: Vec<TickerView>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Item<'f> {
    /// The step that made it: its index in the screen's steps, then, inside a picked option,
    /// the option and the step's index in `then`, and so on.
    pub step: Vec<u16>,
    pub kind: ItemKind,
    pub rect: CellRect,
    pub rows: Vec<RowView<'f>>,
    /// `Boxed` only.
    pub frame: Option<FrameView>,
    /// `Quote` only: the bar's cells that have appeared, one beside each row of its words.
    pub bar: Vec<Cell>,
    /// `None` until the item's first glyph shows.
    pub since_shown: Option<Duration>,
    /// `Reveal` and `Art`: 0 to 1, 1 settled.
    pub land: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ItemKind {
    Line,
    Heading,
    Subtitle,
    Boxed,
    Reveal,
    ColumnTitle {
        column: u8,
    },
    ColumnItem {
        column: u8,
        index: u8,
    },
    /// A quotation, its bar in `accent`.
    Quote {
        accent: Rgb,
    },
    Art(Art),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FrameView {
    pub rect: CellRect,
    pub progress: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RowView<'f> {
    pub row: u16,
    pub runs: Vec<RunView<'f>>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RunView<'f> {
    /// The run's first cell.
    pub col: u16,
    /// The whole run; graphemes past `shown` are not on screen yet.
    pub text: &'f str,
    pub role: Role,
    /// The prose piece it came from.
    pub piece: u16,
    pub shown: u16,
    /// Per shown grapheme, time since it appeared.
    pub ages: Vec<Duration>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ChoiceView<'f> {
    pub row: u16,
    pub options: Vec<OptionView<'f>>,
    pub selected: u8,
    pub picked: Option<u8>,
    pub since_picked: Option<Duration>,
    /// When the picked option's report arrived.
    pub since_report: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct OptionView<'f> {
    pub col: u16,
    pub width: u16,
    pub label: &'f str,
    pub action: Option<&'f Action>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct GameView<'f> {
    pub phase: GamePhase,
    pub since_phase: Duration,
    pub target: &'f str,
    pub graphemes: Vec<GraphemeView<'f>>,
    pub left: Duration,
    pub allowed: Duration,
    /// The time bar's cells (her game layout, W/player/game/draw.rs).
    pub bar: CellRect,
    /// The target's box, which keeps its size whatever keys are typed.
    pub frame: CellRect,
    /// "Get ready to type!", the outcome text, centred from this cell.
    pub message: Option<(&'f str, Cell)>,
    /// The seconds-left number.
    pub number_at: Cell,
    /// 3, 2, 1 during the countdown.
    pub count: Option<u8>,
    pub cursor: Option<Cell>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GamePhase {
    GetReady,
    Countdown,
    Go,
    Typing,
    Won,
    Lost {
        gave_up: bool,
    },
    Done,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct GraphemeView<'f> {
    /// The key typed, or the target's grapheme past the keys.
    pub text: Cow<'f, str>,
    pub at: Cell,
    pub stroke: Stroke,
    pub since_stroke: Option<Duration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stroke {
    Untyped,
    Right,
    Wrong,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FloodView {
    pub kind: Option<FloodKind>,
    pub background: Rgb,
    pub foreground: Rgb,
    /// Her eased sweep, 0 to 1.
    pub progress: f32,
    pub since_done: Option<Duration>,
}

/// A ticker's lines on their rows (her `TimedTicker::draw`, W/player/ticker.rs).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TickerView {
    pub rect: CellRect,
    /// Where the codes start; the labels end a gap before.
    pub code_col: u16,
    pub lines: Vec<TickerLineView>,
    /// How far the lines have moved up into their rows since the last step, 0 to 1, 1 at rest.
    pub rise: f32,
    /// Whether it loops, so the hold it sits in never rests.
    pub cycling: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TickerLineView {
    pub row: u16,
    pub label: String,
    pub code: String,
    /// How far it has faded in, 0 for the stage, 1 for its own colours.
    pub alpha: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CursorView {
    pub at: Cell,
    pub visible: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Leaving<'f> {
    pub kind: LeaveKind,
    pub progress: f32,
    pub scene: SceneAt<'f>,
    pub screen: Box<ScreenView<'f>>,
    /// The prompt in its content, which leaves with it.
    pub prompt: Option<PromptView<'f>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LeaveKind {
    Dissolve,
    /// The next screen's flood grows over this one from the centre as a box (her
    /// `Transition::Engulf`).
    Engulf(Flood),
    Sweep,
    /// The film's last screen dissolves slowly before the final card (her `Transition::Finale`).
    Finale,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PromptView<'f> {
    pub text: &'f str,
    pub at: Cell,
    pub place: PromptPlace,
    pub since_shown: Duration,
    /// Fades in (after typed text); `false` shows at once (after a skip or a revisit).
    pub fade: bool,
    pub shine: Shine,
}

/// Where a prompt sits, which decides how it looks (her `PromptPlace`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PromptPlace {
    /// Centred on the bottom row, muted.
    Bottom,
    /// After the screen's content, in a colour of `flood`, the flood of the engulf it leads to;
    /// it leaves with the content.
    Content {
        flood: Flood,
    },
}

/// Whether a shine sweeps over a prompt once it has faded in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shine {
    /// To draw the eye to the prompt.
    Sweeps,
    /// The prompt stays quiet.
    Never,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Note<'f> {
    /// Past the intro before the scenes arrived.
    Counting {
        text: &'f str,
        at: Cell,
        since: Duration,
    },
}
