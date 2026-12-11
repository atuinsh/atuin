//! Protocol 1: one JSON object per line, tagged by `t` (design 02).
//!
//! Every enum a newer parent may extend ends in a `#[serde(other)]` variant, so an unknown
//! message, step, role or verdict parses and the side-car skips it. No struct denies unknown
//! fields.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A message from atuin to the side-car.
#[allow(clippy::large_enum_variant, reason = "`film` arrives once per run")]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ToSidecar {
    Film(FilmStart),
    Scenes(FilmScenes),
    Report(Report),
    Stop(Stop),
    #[serde(other)]
    Unknown,
}

/// A message from the side-car to atuin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum FromSidecar {
    Hello(Hello),
    Probing,
    Ready(Ready),
    Declined(Declined),
    Started(Started),
    Act(Act),
    Ended(Ended),
    #[serde(other)]
    Unknown,
}

/// An option's action, by the id the parent gave it. The parent keeps the action itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ActionId(pub u32);

/// The first message: everything the intro needs, sent before the facts load.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FilmStart {
    pub protocol: u16,
    pub year: i16,
    pub demo: bool,
    /// Taylor's intro scene, `intro(year, LogoForm::Text)` mapped as is.
    pub intro: Scene,
    #[serde(default)]
    pub strings: Strings,
    #[serde(default)]
    pub timing: Timing,
    #[serde(default)]
    pub palette: Palette,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FilmScenes {
    pub scenes: Vec<Scene>,
    pub facts: Facts,
    pub verdicts: Verdicts,
    /// The card that a scene ending in [`Ending::Final`] shows on its last screen.
    #[serde(default)]
    pub card: Option<Card>,
}

/// What the parent's action did, as the line Taylor's `perform` returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub id: ActionId,
    pub prose: Prose,
}

/// Taylor's summary card as she draws it inside its frame: her runs of text on its cells.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    /// The card's cells, frame included; it sits in the middle of the screen.
    pub cols: u16,
    pub rows: u16,
    /// Where her logo goes.
    pub logo: Option<CardRect>,
    pub runs: Vec<CardRun>,
    /// The card as box-drawn plain text, which is what copying it puts on the clipboard.
    pub text: String,
    /// What `c` asks for; the report's prose is the notice that replaces the prompt.
    pub copy: ActionId,
}

/// Cells of the card, from its top left cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardRect {
    pub col: u16,
    pub row: u16,
    pub cols: u16,
    pub rows: u16,
}

/// Text on one row of the card, from cell `col` of the card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardRun {
    pub col: u16,
    pub row: u16,
    pub text: String,
    pub look: CardLook,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CardLook {
    Role {
        role: Role,
    },
    /// Bold in a flood's foreground, on its background: an archetype's name.
    Flood {
        flood: Flood,
    },
    /// Bold in the heading's gradient, from its first letter to its last.
    Heading,
    /// Drawn as plain text.
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stop {
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u16,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ready {
    /// `kitty 0.47.1`.
    pub terminal: String,
    /// `kitty-shm`, `kitty-file`, `kitty-direct`, `kitty-placeholder` or `sixel`.
    pub backend: String,
    /// `local`, `tmux` or `remote`.
    pub route: String,
    /// `Apple M5 Pro (Metal)`.
    pub gpu: String,
    /// The start rung's rate.
    pub fps: u8,
    /// The start rung's render size in px; `[0, 0]` while the window is too small.
    pub render: [u32; 2],
    /// The grid, columns and rows.
    pub cells: [u16; 2],
    /// Base64 of the bytes that restore the terminal.
    pub teardown: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Declined {
    pub reason: DeclineReason,
    /// The side-car's own words, for debug logs.
    pub detail: String,
    /// The protocol range, only for `protocol`.
    pub min: Option<u16>,
    pub max: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeclineReason {
    Protocol,
    BadFilm,
    Platform,
    NotATerminal,
    Background,
    DumbTerminal,
    LinuxConsole,
    NoAnswer,
    NoGraphics,
    BrokenGraphics,
    /// The film isn't known to play well in the terminal.
    Unproven,
    TooSmall,
    TmuxPassthroughOff,
    TmuxNoGraphics,
    TmuxClients,
    NoGpu,
    SoftwareGpu,
    GpuSlow,
    GpuFailed,
    FirstFrame,
    TooSlow,
    SmallFrame,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Started {
    /// From spawn to the answer of the first frame on screen.
    pub ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Act {
    pub id: ActionId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ended {
    pub reason: EndReason,
    /// The scene on screen at the end.
    pub scene: Option<String>,
    pub answers: Vec<Answer>,
    pub acted: Vec<ActionId>,
    pub game: Option<GameResult>,
    /// Set with `failed`.
    pub error: Option<String>,
    pub stats: Stats,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndReason {
    Finished,
    Quit,
    Interrupted,
    Stopped,
    Signal,
    TerminalGone,
    Failed,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub scene: String,
    pub option: u8,
    pub label: String,
    pub action: Option<ActionId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameResult {
    pub outcome: GameOutcome,
    pub allowed_ms: u32,
    pub used_ms: u32,
    pub graphemes: u32,
    pub right: u32,
    pub wrong: u32,
    pub backspaces: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameOutcome {
    Typed,
    OutOfTime,
    GaveUp,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stats {
    pub backend: String,
    pub fps: u8,
    pub frames: u64,
    pub skipped: u64,
    pub rung_changes: u32,
}

/// One scene of Taylor's script.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scene {
    pub name: String,
    pub ending: Ending,
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Ending {
    WaitForKey,
    AutoAdvance {
        ms: u32,
    },
    /// Each screen but the scene's last that holds a choice moves on by itself `ms` after it has
    /// played, its choice answered; the last waits for a key. A side-car that predates it waits
    /// for a key on every screen.
    AdvanceAfterAnswer {
        ms: u32,
    },
    /// Ends the film: holds until the viewer quits or goes back, with the card on its last
    /// screen. A side-car that predates it waits for a key there instead.
    Final,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Step {
    Line {
        prose: Prose,
    },
    Heading {
        prose: Prose,
    },
    Subtitle {
        prose: Prose,
    },
    /// Shows `prose` in a box, wrapped as `wrap` says; a parent that predates `wrap` wraps
    /// between words.
    Boxed {
        prose: Prose,
        #[serde(default)]
        wrap: Wrap,
    },
    Blank,
    Pause {
        ms: u32,
    },
    /// Types `lead`, if any, then shows `prose` at once on the lead's line and lands it.
    Reveal {
        #[serde(default)]
        lead: Option<Prose>,
        prose: Prose,
        flood: Option<Flood>,
    },
    /// Lists side by side, laid out complete; their parts appear in the order of `cues`, and
    /// the parts no cue names appear at once after the last.
    Columns {
        columns: Vec<Column>,
        #[serde(default)]
        cues: Vec<Cue>,
    },
    /// Types `words` with an `accent` bar beside each of their rows, then `attribution` under
    /// them; all three are centred together.
    Quote {
        words: Prose,
        attribution: Prose,
        accent: Rgb,
    },
    NewScreen,
    /// Ends the screen before it and floods the next one, which it starts.
    Engulf {
        flood: Flood,
        reveals: Reveals,
    },
    WaitForKey,
    Choice {
        options: Vec<ChoiceOption>,
    },
    Art {
        art: Art,
    },
    Game {
        target: String,
        allowed_ms: u32,
    },
    /// Cycles through `entries` a few rows at a time for as long as the screen shows; the next
    /// step starts once it is full.
    Ticker {
        entries: Vec<TickerEntry>,
    },
    #[serde(other)]
    Unknown,
}

/// Text pieces and beats; a `\n` in a text piece breaks the line.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Prose(pub Vec<Piece>);

impl Prose {
    /// The text pieces, concatenated.
    #[must_use]
    pub fn text(&self) -> String {
        self.0
            .iter()
            .filter_map(|piece| match piece {
                Piece::Text { text, .. } => Some(text.as_str()),
                Piece::Beat { .. } => None,
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Piece {
    Text {
        text: String,
        role: Role,
    },
    Beat {
        beat: Beat,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Plain,
    Emphasis,
    Value,
    Code,
    Muted,
    Brand,
    /// Words that someone said, in italics; prose markup doesn't produce it.
    Quoted,
    #[serde(other)]
    Other,
}

/// Where the rows of a boxed text break (W/player/script.rs `Wrap`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Wrap {
    /// Between words, and between graphemes inside a word too wide for a row.
    #[default]
    Words,
    /// Between graphemes, as a terminal wraps a command.
    Graphemes,
    /// A wrap this side-car predates breaks between words.
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Beat {
    Short,
    Long,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Art {
    Heading,
    Logo,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Column {
    pub title: Prose,
    /// Each row's entry, such as a command and its count.
    pub items: Vec<Prose>,
    /// `labels[i]` sits before `items[i]` and can appear apart from it, such as its rank; a
    /// missing label is empty.
    #[serde(default)]
    pub labels: Vec<Prose>,
}

/// One moment in the reveal of a columns step's lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cue", rename_all = "snake_case")]
pub enum Cue {
    /// Types the part one grapheme at a time.
    Type {
        part: ListPart,
    },
    /// Shows the part whole.
    Show {
        part: ListPart,
    },
    /// Types the entry on row `item` of every list that has one, all together: each starts at
    /// once and takes `char_ms` a grapheme, with a cursor of its own. A side-car that predates it
    /// shows the entries at the end.
    TypeRow {
        item: u16,
    },
    Pause {
        ms: u32,
    },
    /// Does nothing.
    #[serde(other)]
    Other,
}

/// A part of a columns step's lists, by the list's and the row's index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ListPart {
    Title {
        list: u16,
    },
    Label {
        list: u16,
        item: u16,
    },
    Entry {
        list: u16,
        item: u16,
    },
}

/// One entry of a ticker: `label` muted and right-aligned, then `code` in the dimmed code colour.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TickerEntry {
    pub label: String,
    pub code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChoiceOption {
    pub label: String,
    pub then: Vec<Step>,
    pub action: Option<Action>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Action {
    pub id: ActionId,
    pub kind: ActionKind,
    /// The alias line, for display only.
    pub line: String,
    /// `~/.zshrc` for `append_line`, the `~` form her label already shows; `None` for `copy`.
    pub shown_path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    AppendLine,
    Copy,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Flood {
    pub kind: Option<FloodKind>,
    pub background: Rgb,
    pub foreground: Rgb,
}

/// Which of Taylor's floods, by the field of `Floods::full_color()` whose colours match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FloodKind {
    PromptEngineer,
    Symbiosis,
    Artisan,
    Agentmogged,
    TrainingData,
    HumanLlm,
    /// Her `out_of_time` flood, which she named `failures` before `d629c2d`.
    Failures,
    Sleep,
    Manners,
    Age,
    #[serde(other)]
    Other,
}

/// What an engulf reveals, which the prompt before it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reveals {
    Archetype,
    SleepSchedule,
    TerminalAge,
    #[serde(other)]
    Other,
}

/// An sRGB colour, `"#rrggbb"` on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Rgb(pub [u8; 3]);

#[derive(Debug, thiserror::Error)]
#[error("{0:?} is not a #rrggbb colour")]
pub struct RgbError(pub String);

impl Rgb {
    /// `Rgb::hex(0x0f0c18)` is `#0f0c18`.
    #[must_use]
    pub const fn hex(rgb: u32) -> Self {
        let [_, r, g, b] = rgb.to_be_bytes();
        Self([r, g, b])
    }
}

impl TryFrom<String> for Rgb {
    type Error = RgbError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        let Some(digits) = text.strip_prefix('#') else {
            return Err(RgbError(text));
        };
        if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(RgbError(text));
        }
        match u32::from_str_radix(digits, 16) {
            Ok(rgb) => Ok(Self::hex(rgb)),
            Err(_) => Err(RgbError(text)),
        }
    }
}

impl From<Rgb> for String {
    fn from(rgb: Rgb) -> Self {
        let [r, g, b] = rgb.0;
        format!("#{r:02x}{g:02x}{b:02x}")
    }
}

/// The year's facts (film.md §5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Facts {
    pub year: Year,
    pub history: History,
    pub threads: Option<Threads>,
    pub manners: Option<Manners>,
    pub slang: Option<Slang>,
    pub activity: Activity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Year {
    pub year: i16,
    pub start: String,
    pub end: String,
    pub days_counted: u16,
    pub tz: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct History {
    pub first_command: Option<FirstCommand>,
    pub user: AuthorStats,
    pub agent: AuthorStats,
    pub typo: Option<Typo>,
    pub longest_command: Option<String>,
    pub tools: Tools,
    pub user_activity: Activity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirstCommand {
    pub command: String,
    pub at: ZonedTime,
    pub duration_ns: Option<u64>,
    pub exit: Option<i64>,
    pub cwd: Option<String>,
}

/// `civil` is `2026-01-02T09:14:00`, `offset` `+01:00`, `tz` `Europe/Berlin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZonedTime {
    pub civil: String,
    pub offset: String,
    pub tz: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorStats {
    pub commands: u64,
    pub failures: u64,
    pub with_exit: u64,
    pub top_failing: Option<String>,
    pub top: Vec<CommandCount>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandCount {
    pub command: String,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Typo {
    pub typo: String,
    pub fix: String,
    pub count: u32,
    pub shell: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tools {
    pub user: BTreeMap<String, u64>,
    pub agent: BTreeMap<String, u64>,
    pub shells: BTreeMap<String, u64>,
    /// The agent threads the viewer started, by the tool of the agent that ran them.
    #[serde(default)]
    pub threads: BTreeMap<String, u64>,
}

/// The days active in each 15-minute slot of the local day (commands per slot before her
/// `9d3701c`); 96 numbers when well formed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Activity(pub Vec<u32>);

impl Activity {
    /// The 96 slots, or `None` for any other length.
    #[must_use]
    pub fn slots(&self) -> Option<&[u32; 96]> {
        self.0.as_slice().try_into().ok()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Threads {
    pub started: u32,
    pub messages: u64,
    pub tokens: u64,
    pub talking_ns: u64,
    pub longest: Option<ThreadSummary>,
    pub shortest: Option<ThreadSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadSummary {
    pub title: String,
    pub messages: u64,
    pub tokens: u64,
    /// When the thread's first message was written, at the year's offset, if the parent sent it.
    #[serde(default)]
    pub start: Option<String>,
    /// The time from the thread's first message to its last.
    #[serde(default)]
    pub span_ns: u64,
    /// The display name of the harness that ran the thread, if Atuin knows it.
    #[serde(default)]
    pub harness: Option<String>,
    /// The model that the thread last used, on one line, if the harness recorded one.
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manners {
    pub prompts: u32,
    pub berated: u32,
    pub kind: u32,
    pub berated_quote: Option<Quote>,
    pub kind_quote: Option<Quote>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quote {
    pub text: String,
    pub at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Slang {
    pub prompts: u32,
    pub skew_years: f64,
}

/// Taylor's verdicts on the facts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Verdicts {
    pub comparison: Option<Comparison>,
    pub commands: Option<CommandsArchetype>,
    pub failures: Option<FailuresArchetype>,
    pub rival: Option<Rival>,
    pub sleep: Option<Sleep>,
    pub manners: Option<MannersArchetype>,
    pub age: Option<Age>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Comparison {
    AgentsMore,
    AgentsFewer,
    Same,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandsArchetype {
    PromptEngineer,
    Symbiosis,
    Artisan,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailuresArchetype {
    Agentmogged,
    TrainingData,
    HumanLlm,
    #[serde(other)]
    Other,
}

/// Who the viewer's failure rate is held against, `Rival::of(history, year)` in Taylor's code.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Rival {
    Agents {
        rate: f64,
    },
    FrontierModel {
        rate: f64,
        archetype: FailuresArchetype,
    },
    #[serde(other)]
    Other,
}

/// `start` and `end` are `HH:MM` local times.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Sleep {
    NightOwl {
        start: String,
        end: String,
    },
    EarlyBird {
        start: String,
        end: String,
    },
    ResponsibleAdult {
        start: String,
        end: String,
    },
    NeedsHelp {
        start: String,
        end: String,
    },
    AllHours,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MannersArchetype {
    TortureChamber,
    Grandmother,
    ToxicEx,
    Politician,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Age {
    pub age: u8,
    pub same_age_as: String,
    pub range: AgeRange,
    /// Up to 2 lists, in the order that the age scene shows them.
    pub habits: Vec<Habits>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgeRange {
    Under25,
    From25To44,
    From45To64,
    Over65,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Habits {
    pub direction: HabitDirection,
    pub tools: Vec<ToolYear>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HabitDirection {
    Oldest,
    Youngest,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolYear {
    pub tool: String,
    pub year: i32,
}

/// The film's fixed words; defaults are Taylor's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Strings {
    pub prompt_start: String,
    pub prompt_continue: String,
    /// The prompt at every unanswered choice.
    pub prompt_choose: String,
    /// The prompt before an engulf that reveals [`Reveals::Archetype`].
    pub prompt_reveal_archetype: String,
    /// The prompt before an engulf that reveals [`Reveals::SleepSchedule`].
    pub prompt_reveal_sleep: String,
    /// The prompt before an engulf that reveals [`Reveals::TerminalAge`].
    pub prompt_reveal_age: String,
    /// The prompt under the card that ends the film.
    pub prompt_final: String,
    /// The quiet prompt while the viewer plays a game again.
    pub prompt_skip: String,
    pub size_note: String,
    pub counting: String,
    pub game_get_ready: String,
    pub game_go: String,
    /// Drawn letter-spaced.
    pub game_out_of_time: String,
    pub game_success: String,
    /// What follows the seconds left.
    pub game_seconds: String,
}

impl Default for Strings {
    fn default() -> Self {
        Self {
            prompt_start: "press space to start".to_owned(),
            prompt_continue: "press space to continue".to_owned(),
            prompt_choose: "press enter to choose".to_owned(),
            prompt_reveal_archetype: "press space to reveal your archetype".to_owned(),
            prompt_reveal_sleep: "press space to reveal your sleep schedule".to_owned(),
            prompt_reveal_age: "press space to reveal your terminal age".to_owned(),
            prompt_final: "press c to copy, q to quit".to_owned(),
            prompt_skip: "press esc to skip".to_owned(),
            size_note: "Make your terminal at least 80×24".to_owned(),
            counting: "Counting your commands…".to_owned(),
            game_get_ready: "Get ready to type!".to_owned(),
            game_go: "GO!".to_owned(),
            game_out_of_time: "OUT OF TIME".to_owned(),
            game_success: "You actually did it. Show-off.".to_owned(),
            game_seconds: "s".to_owned(),
        }
    }
}

/// Taylor's pacing and layout constants; defaults are hers.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Timing {
    pub char_ms: u32,
    /// The typing jitter, as a fraction of `char_ms`.
    pub jitter: f64,
    pub comma_ms: u32,
    pub stop_ms: u32,
    pub beat_short_ms: u32,
    pub beat_long_ms: u32,
    pub frame_draw_ms: u32,
    pub land_ms: u32,
    pub art_land_ms: u32,
    pub flood_ms: u32,
    /// The band behind an engulf's front, in columns, over which the old text fades.
    pub engulf_fade_cols: u16,
    pub list_item_ms: u32,
    /// The time between two entries of a ticker.
    pub ticker_step_ms: u32,
    /// The time a ticker's new entry takes to fade in, and its leaving entry to fade out.
    pub ticker_fade_ms: u32,
    pub leave_ms: u32,
    pub scene_leave_ms: u32,
    pub scene_gap_ms: u32,
    /// The time the film's last screen takes to dissolve before the final card.
    pub finale_leave_ms: u32,
    /// The time the empty stage holds between the film's last screen and the final card.
    pub finale_gap_ms: u32,
    pub auto_advance_ms: u32,
    pub prompt_fade_ms: u32,
    /// How long a notice, such as the card's copy report, shows in place of the prompt.
    pub notice_ms: u32,
    /// Enter or a number this soon after the same key doesn't answer a choice: a held key's repeats.
    pub choice_debounce_ms: u32,
    /// Enter or a number this soon after the key that brought a choice up doesn't answer it: a
    /// held key's first repeat.
    pub choice_arm_ms: u32,
    pub shine_sweep_ms: u32,
    pub shine_rest_ms: u32,
    /// The time after which the heading's colours repeat: its gradient, mirrored, flows right
    /// one heading's width every half of it.
    pub shimmer_flow_ms: u32,
    pub cursor_blink_ms: u32,
    pub blink_min_pause_ms: u32,
    pub max_frame_step_ms: u32,
    pub column_max_width: u16,
    pub column_margin: u16,
    pub heading_spacing: u16,
    pub box_padding: u16,
    pub list_gap: u16,
    pub option_padding: u16,
    pub option_gap: u16,
    pub art_margin: u16,
    pub logo_rows: u16,
    /// The most rows a ticker shows at once.
    pub ticker_rows: u16,
    /// The field a ticker's label is right-aligned in, in columns.
    pub ticker_label_cols: u16,
    /// The blank columns between a ticker's label and its code.
    pub ticker_gap: u16,
    /// The widest a ticker's code shows, in columns; longer code is cut with `…`.
    pub ticker_code_cols: u16,
    pub min_cols: u16,
    pub min_rows: u16,
    pub game: GameTiming,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            char_ms: 30,
            jitter: 0.3,
            comma_ms: 100,
            stop_ms: 230,
            beat_short_ms: 400,
            beat_long_ms: 930,
            frame_draw_ms: 170,
            land_ms: 600,
            art_land_ms: 1200,
            flood_ms: 700,
            engulf_fade_cols: 16,
            list_item_ms: 230,
            ticker_step_ms: 600,
            ticker_fade_ms: 200,
            leave_ms: 450,
            scene_leave_ms: 800,
            scene_gap_ms: 400,
            finale_leave_ms: 1500,
            finale_gap_ms: 1000,
            auto_advance_ms: 1670,
            prompt_fade_ms: 600,
            notice_ms: 1500,
            choice_debounce_ms: 150,
            choice_arm_ms: 700,
            shine_sweep_ms: 1400,
            shine_rest_ms: 2200,
            shimmer_flow_ms: 6000,
            cursor_blink_ms: 530,
            blink_min_pause_ms: 930,
            max_frame_step_ms: 100,
            column_max_width: 72,
            column_margin: 8,
            heading_spacing: 1,
            box_padding: 1,
            list_gap: 4,
            option_padding: 1,
            option_gap: 2,
            art_margin: 2,
            logo_rows: 5,
            ticker_rows: 5,
            ticker_label_cols: 7,
            ticker_gap: 2,
            ticker_code_cols: 36,
            min_cols: 80,
            min_rows: 24,
            game: GameTiming::default(),
        }
    }
}

/// The typing game's pacing; defaults are Taylor's.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameTiming {
    pub get_ready_ms: u32,
    pub bar_fill_ms: u32,
    pub count_from: u8,
    pub count_ms: u32,
    pub count_land_ms: u32,
    pub go_ms: u32,
    pub ending_ms: u32,
    /// The share of time left at which the bar turns to a warning.
    pub warn_left: f32,
    /// The share of time left at which the bar turns to an alarm.
    pub alarm_left: f32,
}

impl Default for GameTiming {
    fn default() -> Self {
        Self {
            get_ready_ms: 1200,
            bar_fill_ms: 900,
            count_from: 3,
            count_ms: 700,
            count_land_ms: 250,
            go_ms: 500,
            ending_ms: 1000,
            warn_left: 0.5,
            alarm_left: 0.2,
        }
    }
}

/// Taylor's true-colour palette; defaults are hers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Palette {
    pub stage: Rgb,
    pub text: Rgb,
    pub muted: Rgb,
    pub emphasis: Rgb,
    pub value: Rgb,
    pub code: Rgb,
    /// The code colour a third of the way to the stage, for code in the background.
    pub dim_code: Rgb,
    pub brand: Rgb,
    pub frame: Rgb,
    pub error: Rgb,
    pub warning: Rgb,
    /// The shimmer's ends: emphasis, then value.
    pub heading: [Rgb; 2],
    /// The game's lose flood, her `out_of_time`.
    pub failures_flood: Flood,
}

#[allow(clippy::unreadable_literal, reason = "colours read as #rrggbb")]
impl Default for Palette {
    fn default() -> Self {
        let emphasis = Rgb::hex(0xff6ec7);
        let value = Rgb::hex(0x5ef2c5);
        Self {
            stage: Rgb::hex(0x0f0c18),
            text: Rgb::hex(0xece8f4),
            muted: Rgb::hex(0x8a84a0),
            emphasis,
            value,
            code: Rgb::hex(0x8ab4ff),
            dim_code: Rgb::hex(0x617cb2),
            brand: Rgb::hex(0x0288d1),
            frame: Rgb::hex(0xb48cff),
            error: Rgb::hex(0xff5c7a),
            warning: Rgb::hex(0xffc233),
            heading: [emphasis, value],
            failures_flood: Flood {
                kind: Some(FloodKind::Failures),
                background: Rgb::hex(0xe0234a),
                foreground: Rgb::hex(0xffffff),
            },
        }
    }
}
