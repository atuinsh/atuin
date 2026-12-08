//! The archetype cards' moving collages: Vox-style paper cut-outs from real photos (design 15).
//!
//! `draw` picks the card from the screen's flood and Taylor's verdicts, asks the card's own file
//! for its cut-outs, and hands them to the GPU as `Piece`s under her text. A card's file is a pure
//! function of its `CardParams` and a `Moment` (time since the flood settled, size, clear rects,
//! inks) to `Cutout`s. The helpers here give every card the same hand: poses hold for a frame of
//! 12 fps like stop-motion, moves are keyed with easing, pieces come in from an edge once the
//! flood has settled and the name has landed, and each depth drifts by its own parallax.

mod agentmogged;
mod all_hours;
mod artisan;
pub(crate) mod assets;
mod early_bird;
mod grandmother;
mod human_llm;
mod needs_help;
mod night_owl;
mod politician;
mod prompt_engineer;
mod responsible_adult;
mod symbiosis;
mod terminal_age;
mod torture_chamber;
mod toxic_ex;
mod training_data;
mod white_rabbit;

use std::f32::consts::TAU;

use atuin_wrapped_film::wire::{
    CommandsArchetype, FailuresArchetype, FloodKind, MannersArchetype, Sleep, Verdicts,
};
use unicode_width::UnicodeWidthStr as _;

use self::assets::Element;
use super::build::LayerBuilder;
use super::{Cx, motion};
use crate::atlas::{AtlasLayout, GlyphKey};
use crate::reel::view::{CellRect, FloodView};
use crate::spec::{CLEAR_RECTS, Lin, Piece, Rect};

/// Stop-motion: a pose holds for one frame of this rate.
const STEP_FPS: f32 = 12.0;
/// Seconds after the flood settles that the first piece starts in: her name has landed.
pub(crate) const ENTRANCE_START_S: f32 = 0.6;
/// Seconds a piece takes to come in.
const ENTRANCE_S: f32 = 0.6;
/// Cells of pure flood kept around her text and her prompt.
const CLEAR_CELLS: f32 = 2.0;
/// The share of the height her text's clear rect is taken to reach at least, and the cells her
/// prompt's clear rect takes across and up from the bottom before it shows.
const TEXT_BOTTOM_SHARE: f32 = 0.66;
const PROMPT_CELLS: [f32; 2] = [27.0, 3.0];
/// The family's paper and ink (design 15).
const PAPER: u32 = 0x00f3_eee4;
const INK: u32 = 0x001b_1b1f;
/// How far the ink leans towards the flood, and the flood's darker and lighter tints.
const INK_FLOOD_SHARE: f32 = 0.2;
const DEEP_SHARE: f32 = 0.28;
const LIGHT_SHARE: f32 = 0.22;
/// A cut-out's defaults: its tear in px, its fibre rim in px, its shadow's opacity and its dot
/// screen's period in px.
const TEAR_PX: f32 = 1.6;
const FIBRE_PX: f32 = 1.8;
const SHADOW: f32 = 0.3;
const DOT_PX: f32 = 4.5;
/// Px a cut-out's tear and shadow reach past its cut line, at most: the shader drops its shadow
/// 5 px and softens it 5 px more.
pub(crate) const SPILL_PX: f32 = 12.0;

/// The archetype cards, one per verdict Taylor's film reveals with a flood.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, clap::ValueEnum)]
pub(crate) enum Card {
    PromptEngineer,
    Symbiosis,
    Artisan,
    Agentmogged,
    TrainingData,
    HumanLlm,
    NightOwl,
    EarlyBird,
    ResponsibleAdult,
    NeedsHelp,
    AllHours,
    TortureChamber,
    Grandmother,
    ToxicEx,
    Politician,
    TerminalAge,
}

impl Card {
    /// The card of a screen flooded with `flood`; `None` for a flood that reveals no archetype
    /// and for a verdict this build doesn't know.
    pub(crate) fn of(flood: FloodKind, verdicts: &Verdicts) -> Option<Self> {
        match flood {
            FloodKind::PromptEngineer => Some(Self::PromptEngineer),
            FloodKind::Symbiosis => Some(Self::Symbiosis),
            FloodKind::Artisan => Some(Self::Artisan),
            FloodKind::Agentmogged => Some(Self::Agentmogged),
            FloodKind::TrainingData => Some(Self::TrainingData),
            FloodKind::HumanLlm => Some(Self::HumanLlm),
            FloodKind::Sleep => Self::of_sleep(verdicts.sleep.as_ref()?),
            FloodKind::Manners => Self::of_manners(verdicts.manners?),
            FloodKind::Age => verdicts.age.as_ref().map(|_| Self::TerminalAge),
            // the game's win and loss, and floods newer than this build
            FloodKind::Failures | FloodKind::Other => None,
        }
    }

    const fn of_sleep(sleep: &Sleep) -> Option<Self> {
        match sleep {
            Sleep::NightOwl { .. } => Some(Self::NightOwl),
            Sleep::EarlyBird { .. } => Some(Self::EarlyBird),
            Sleep::ResponsibleAdult { .. } => Some(Self::ResponsibleAdult),
            Sleep::NeedsHelp { .. } => Some(Self::NeedsHelp),
            Sleep::AllHours => Some(Self::AllHours),
            Sleep::Other => None,
        }
    }

    const fn of_manners(manners: MannersArchetype) -> Option<Self> {
        match manners {
            MannersArchetype::TortureChamber => Some(Self::TortureChamber),
            MannersArchetype::Grandmother => Some(Self::Grandmother),
            MannersArchetype::ToxicEx => Some(Self::ToxicEx),
            MannersArchetype::Politician => Some(Self::Politician),
            MannersArchetype::Other => None,
        }
    }

    /// Sets the verdict that reveals this card: a film for a card no fixture has.
    pub(crate) fn reveal_in(self, verdicts: &mut Verdicts) {
        let window = |start: &str, end: &str| (start.to_owned(), end.to_owned());
        match self {
            Self::PromptEngineer => verdicts.commands = Some(CommandsArchetype::PromptEngineer),
            Self::Symbiosis => verdicts.commands = Some(CommandsArchetype::Symbiosis),
            Self::Artisan => verdicts.commands = Some(CommandsArchetype::Artisan),
            Self::Agentmogged => verdicts.failures = Some(FailuresArchetype::Agentmogged),
            Self::TrainingData => verdicts.failures = Some(FailuresArchetype::TrainingData),
            Self::HumanLlm => verdicts.failures = Some(FailuresArchetype::HumanLlm),
            Self::NightOwl => {
                let (start, end) = window("14:00", "03:00");
                verdicts.sleep = Some(Sleep::NightOwl { start, end });
            }
            Self::EarlyBird => {
                let (start, end) = window("05:00", "13:00");
                verdicts.sleep = Some(Sleep::EarlyBird { start, end });
            }
            Self::ResponsibleAdult => {
                let (start, end) = window("09:00", "18:00");
                verdicts.sleep = Some(Sleep::ResponsibleAdult { start, end });
            }
            Self::NeedsHelp => {
                let (start, end) = window("06:00", "02:00");
                verdicts.sleep = Some(Sleep::NeedsHelp { start, end });
            }
            Self::AllHours => verdicts.sleep = Some(Sleep::AllHours),
            Self::TortureChamber => verdicts.manners = Some(MannersArchetype::TortureChamber),
            Self::Grandmother => verdicts.manners = Some(MannersArchetype::Grandmother),
            Self::ToxicEx => verdicts.manners = Some(MannersArchetype::ToxicEx),
            Self::Politician => verdicts.manners = Some(MannersArchetype::Politician),
            Self::TerminalAge => {}
        }
    }

    /// The card's cut-outs at `moment`, back to front within each depth.
    fn cutouts(self, params: &CardParams, moment: &Moment) -> Vec<Cutout> {
        match self {
            Self::HumanLlm => human_llm::cutouts(params, moment),
            Self::Symbiosis => symbiosis::cutouts(params, moment),
            Self::PromptEngineer => prompt_engineer::cutouts(params, moment),
            Self::Artisan => artisan::cutouts(params, moment),
            Self::Agentmogged => agentmogged::cutouts(params, moment),
            Self::TrainingData => training_data::cutouts(params, moment),
            Self::TerminalAge => terminal_age::cutouts(params, moment),
            Self::NightOwl => night_owl::cutouts(params, moment),
            Self::EarlyBird => early_bird::cutouts(params, moment),
            Self::ResponsibleAdult => responsible_adult::cutouts(params, moment),
            Self::NeedsHelp => needs_help::cutouts(params, moment),
            Self::AllHours => all_hours::cutouts(params, moment),
            Self::TortureChamber => torture_chamber::cutouts(params, moment),
            Self::Grandmother => grandmother::cutouts(params, moment),
            Self::ToxicEx => toxic_ex::cutouts(params, moment),
            Self::Politician => politician::cutouts(params, moment),
        }
    }
}

/// What a card's ideas read from Taylor's verdicts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct CardParams {
    /// Her hours at the terminal, for the sleep cards.
    pub sleep: Option<SleepWindow>,
    /// The terminal's age in whole years.
    pub age_years: Option<u8>,
}

/// The hours her screen says she was typically active, local time; `end` may pass midnight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SleepWindow {
    pub start: jiff::civil::Time,
    pub end: jiff::civil::Time,
}

impl CardParams {
    pub(crate) fn of(verdicts: &Verdicts) -> Self {
        let sleep = match verdicts.sleep.as_ref() {
            Some(
                Sleep::NightOwl { start, end }
                | Sleep::EarlyBird { start, end }
                | Sleep::ResponsibleAdult { start, end }
                | Sleep::NeedsHelp { start, end },
            ) => SleepWindow::parse(start, end),
            Some(Sleep::AllHours | Sleep::Other) | None => None,
        };
        Self {
            sleep,
            age_years: verdicts.age.as_ref().map(|age| age.age),
        }
    }
}

impl SleepWindow {
    /// `None` unless both are `HH:MM`.
    fn parse(start: &str, end: &str) -> Option<Self> {
        let time = |text: &str| jiff::civil::Time::strptime("%H:%M", text).ok();
        Some(Self {
            start: time(start)?,
            end: time(end)?,
        })
    }
}

/// What a card's scene is a function of, besides its params.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Moment {
    /// Seconds since the flood settled, floored to the stop-motion's frames.
    pub t: f32,
    /// The render's width and height in px.
    pub size: [f32; 2],
    /// Her text, then her prompt, each grown by two cells; empty when absent. Nothing draws
    /// inside them.
    pub clear: [Rect; CLEAR_RECTS],
    /// A cell's width and height in px.
    pub cell: [f32; 2],
    pub inks: Inks,
}

impl Moment {
    /// Her text's clear rect, or the screen's middle third when she has none.
    pub(crate) fn text(&self) -> Rect {
        let [width, height] = self.size;
        let text = self.clear[0];
        if !text.is_empty() {
            return text;
        }
        Rect {
            x0: width / 3.0,
            y0: height / 3.0,
            x1: 2.0 * width / 3.0,
            y1: 2.0 * height / 3.0,
        }
    }

    /// The band over her text, from the screen's top: the top of her text holds still as her
    /// lines land.
    pub(crate) fn above(&self) -> Rect {
        Rect::new(0.0, 0.0, self.size[0], self.text().y0)
    }

    /// The band under her text, to the screen's bottom; it starts at `TEXT_BOTTOM_SHARE` of the
    /// height at the least.
    ///
    /// Her lines land one by one, so her text's rect grows; a scene sized on the lines so far
    /// would jump as the next one lands.
    pub(crate) fn below(&self) -> Rect {
        let [width, height] = self.size;
        let top = self.text().y1.max(TEXT_BOTTOM_SHARE * height).min(height);
        Rect::new(0.0, top, width, height)
    }

    /// The corner of the band under her text on `side`, beside her prompt's clear rect.
    pub(crate) fn corner(&self, side: Side) -> Rect {
        let below = self.below();
        let prompt = self.prompt();
        match side {
            Side::Left => Rect::new(0.0, below.y0, prompt.x0.max(0.0), below.y1),
            Side::Right => Rect::new(prompt.x1.min(below.x1), below.y0, below.x1, below.y1),
        }
    }

    /// Her prompt's clear rect; before it shows, its place centred on the bottom rows, so a
    /// scene doesn't jump when it does.
    pub(crate) fn prompt(&self) -> Rect {
        let prompt = self.clear[1];
        if !prompt.is_empty() {
            return prompt;
        }
        let [width, height] = self.size;
        let [across, up] = [0, 1].map(|axis| PROMPT_CELLS[axis] * self.cell[axis]);
        Rect::new((width - across) / 2.0, height - up, f32::midpoint(width, across), height)
    }

    /// What a piece under her text spanning `x0..x1` stands on: the screen's bottom, or the top
    /// of her prompt's clear rect when the span meets it.
    pub(crate) fn floor(&self, [x0, x1]: [f32; 2]) -> f32 {
        let height = self.size[1];
        let prompt = self.prompt();
        let meets = x0 < prompt.x1 && x1 > prompt.x0 && prompt.y0 >= self.text().y1;
        if meets {
            prompt.y0.min(height)
        } else {
            height
        }
    }

    /// The largest scale at which a piece `width` image px wide, centred on the screen, keeps
    /// `inset_px` inside the sides of her text's clear rect: one tucked under her text's top is
    /// hidden only where the rect spans it.
    pub(crate) fn widest_on_text(&self, width: f32, inset_px: f32) -> f32 {
        let text = self.text();
        let middle = self.size[0] / 2.0;
        let room = (middle - text.x0).min(text.x1 - middle) - inset_px;
        (2.0 * room / width).max(0.0)
    }
}

/// A side of the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Left,
    Right,
}

/// The largest scale at which a box of `size` fits `room`.
pub(crate) fn fit(size: [f32; 2], room: [f32; 2]) -> f32 {
    (room[0] / size[0]).min(room[1] / size[1]).max(0.0)
}

/// A card's colours: Taylor's flood and the family's paper and ink.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Inks {
    pub flood: Lin,
    /// Off-white `#f3eee4`.
    pub paper: Lin,
    /// `#1b1b1f` leaning a little towards the flood.
    pub ink: Lin,
    /// The flood a shade darker, and a shade lighter: background paper.
    pub deep: Lin,
    pub light: Lin,
}

impl Inks {
    fn of(flood: Lin) -> Self {
        let black = Lin([0.0; 3]);
        let white = Lin([1.0; 3]);
        let hex = |rgb| Lin::from_srgb(atuin_wrapped_film::wire::Rgb::hex(rgb));
        Self {
            flood,
            paper: hex(PAPER),
            ink: hex(INK).mix(flood, INK_FLOOD_SHARE),
            deep: flood.mix(black, DEEP_SHARE),
            light: flood.mix(white, LIGHT_SHARE),
        }
    }
}

/// How far back a cut-out sits: its parallax and its order, back first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Depth {
    Back,
    Middle,
    Front,
}

impl Depth {
    /// How much of the scene's drift this depth takes.
    const fn parallax(self) -> f32 {
        match self {
            Self::Back => 0.35,
            Self::Middle => 0.7,
            Self::Front => 1.0,
        }
    }
}

/// An edge a piece comes in from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Edge {
    Left,
    Right,
    Top,
}

impl Edge {
    /// How far off its rest a piece is when `remaining` of its entrance is left: the render's
    /// extent along the edge's axis, times `remaining`.
    pub(crate) fn offset(self, size: [f32; 2], remaining: f32) -> [f32; 2] {
        let [width, height] = size;
        match self {
            Self::Left => [-width * remaining, 0.0],
            Self::Right => [width * remaining, 0.0],
            Self::Top => [0.0, -height * remaining],
        }
    }
}

/// One paper cut-out: an element placed, turned, scaled and inked.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Cutout {
    pub element: Element,
    /// The image's centre in px.
    pub at: [f32; 2],
    /// Clockwise, in radians.
    pub turn: f32,
    /// Px per image px.
    pub scale: f32,
    pub depth: Depth,
    pub ink: Lin,
    pub paper: Lin,
    /// 0 a smooth duotone, 1 the 45-degree dot screen.
    pub halftone: f32,
    /// The dot screen's period in px.
    pub dot_px: f32,
    /// The photo's contrast, 1 as shot; plain paper's shade towards its bottom.
    pub contrast: f32,
    /// Added to the photo's tone, 0 to 1.
    pub brightness: f32,
    /// How far the torn edge wanders, in px; 0 a clean cut.
    pub tear_px: f32,
    /// The lighter fibre rim along the tear, in px.
    pub fibre_px: f32,
    /// The drop shadow's opacity.
    pub shadow: f32,
    pub opacity: f32,
}

impl Cutout {
    /// `element` at the top left, upright, at its own size, in the card's ink and paper.
    pub(crate) const fn new(element: Element, inks: &Inks) -> Self {
        Self {
            element,
            at: [0.0, 0.0],
            turn: 0.0,
            scale: 1.0,
            depth: Depth::Middle,
            ink: inks.ink,
            paper: inks.paper,
            halftone: 0.0,
            dot_px: DOT_PX,
            contrast: 1.0,
            brightness: 0.0,
            tear_px: TEAR_PX,
            fibre_px: FIBRE_PX,
            shadow: SHADOW,
            opacity: 1.0,
        }
    }

    /// Turned `turn` radians clockwise and scaled `scale`, with its image's point `pin` on the
    /// screen's point `at`.
    #[must_use]
    pub(crate) fn pinned(mut self, pin: [f32; 2], at: [f32; 2], turn: f32, scale: f32) -> Self {
        let [w, h] = self.element.asset().size;
        let from_centre = [(pin[0] - w / 2.0) * scale, (pin[1] - h / 2.0) * scale];
        let [dx, dy] = turned(from_centre, turn);
        self.at = [at[0] - dx, at[1] - dy];
        self.turn = turn;
        self.scale = scale;
        self
    }

    /// Where its image's point `pin` lands on the screen.
    pub(crate) fn point(&self, pin: [f32; 2]) -> [f32; 2] {
        let [w, h] = self.element.asset().size;
        let from_centre = [(pin[0] - w / 2.0) * self.scale, (pin[1] - h / 2.0) * self.scale];
        let [dx, dy] = turned(from_centre, self.turn);
        [self.at[0] + dx, self.at[1] + dy]
    }

    #[must_use]
    pub(crate) const fn moved(mut self, d: [f32; 2]) -> Self {
        self.at = [self.at[0] + d[0], self.at[1] + d[1]];
        self
    }

    #[must_use]
    pub(crate) const fn depth(mut self, depth: Depth) -> Self {
        self.depth = depth;
        self
    }

    #[must_use]
    pub(crate) const fn inked(mut self, ink: Lin, paper: Lin) -> Self {
        self.ink = ink;
        self.paper = paper;
        self
    }

    /// A dot screen of `amount` (0 to 1) at `dot_px`.
    #[must_use]
    pub(crate) const fn halftone(mut self, amount: f32, dot_px: f32) -> Self {
        self.halftone = amount;
        self.dot_px = dot_px;
        self
    }

    #[must_use]
    pub(crate) const fn tone(mut self, contrast: f32, brightness: f32) -> Self {
        self.contrast = contrast;
        self.brightness = brightness;
        self
    }

    #[must_use]
    pub(crate) const fn torn(mut self, tear_px: f32, fibre_px: f32) -> Self {
        self.tear_px = tear_px;
        self.fibre_px = fibre_px;
        self
    }

    /// As the GPU draws it; `None` when the atlas lacks its cut line.
    fn piece(&self, atlas: &AtlasLayout, seed: f32) -> Option<Piece> {
        let asset = self.element.asset();
        let entry = atlas.get(GlyphKey::Cut(self.element))?;
        let [u0, v0, u1, v1] = entry.uv.map(|texel| texel as f32);
        let [width, height] = [atlas.width, atlas.height].map(|side| side as f32);
        let [w, h] = asset.size;
        let layer = self.element.photo_layer().map_or(-1.0, |layer| layer as f32);
        Some(Piece {
            place: [self.at[0], self.at[1], self.turn, self.scale],
            image: [w, h, layer, asset.mask.id() as f32],
            cut_uv: [u0 / width, v0 / height, u1 / width, v1 / height],
            cut_box: entry.bounds,
            ink: self.ink.with(self.halftone),
            paper: self.paper.with(self.contrast),
            style: [seed, self.tear_px, self.shadow, self.opacity],
            screen: [self.dot_px, self.brightness, self.fibre_px, 0.0],
        })
    }
}

/// `v` turned `turn` radians clockwise on the y-down screen.
pub(crate) fn turned([x, y]: [f32; 2], turn: f32) -> [f32; 2] {
    let (s, c) = turn.sin_cos();
    [c * x - s * y, s * x + c * y]
}

/// `t` floored to the stop-motion's frames.
pub(crate) fn stepped(t: f32) -> f32 {
    (t * STEP_FPS).floor() / STEP_FPS
}

/// The value at `t` along `keys` of (seconds, value): eased between neighbours, held before the
/// first and after the last.
pub(crate) fn keyed(t: f32, keys: &[(f32, f32)], ease: fn(f32) -> f32) -> f32 {
    let Some(&(first_at, first)) = keys.first() else {
        return 0.0;
    };
    if t <= first_at {
        return first;
    }
    keys.windows(2)
        .find_map(|pair| {
            let [(a_at, a), (b_at, b)] = [pair[0], pair[1]];
            (t < b_at).then(|| motion::lerp(a, b, ease(motion::progress(t, a_at, b_at - a_at))))
        })
        .unwrap_or_else(|| keys.last().map_or(first, |&(_, last)| last))
}

/// How much of a piece's entrance is left at `m.t`, 1 (not in yet) to 0 (at rest), when it
/// starts `delay` seconds after the first piece.
pub(crate) fn entrance(m: &Moment, delay: f32) -> f32 {
    1.0 - motion::out_quad(motion::progress(m.t, ENTRANCE_START_S + delay, ENTRANCE_S))
}

/// The seconds since a piece starting `delay` after the first came to rest; negative before.
pub(crate) fn since_rest(m: &Moment, delay: f32) -> f32 {
    m.t - ENTRANCE_START_S - ENTRANCE_S - delay
}

/// A sine of `period_s` about 0, from -1 to 1, started at `phase` turns.
pub(crate) fn sway(t: f32, period_s: f32, phase: f32) -> f32 {
    (TAU * (t / period_s + phase)).sin()
}

/// The scene's slow drift, as `depth` takes it: the camera breathing, in px.
fn parallax(m: &Moment, depth: Depth) -> [f32; 2] {
    /// The drift's reach in px at the front, and its periods in seconds.
    const REACH_PX: [f32; 2] = [5.0, 3.0];
    const PERIOD_S: [f32; 2] = [13.0, 9.0];
    let share = depth.parallax();
    [0, 1].map(|axis| REACH_PX[axis] * share * sway(m.t, PERIOD_S[axis], 0.25 * axis as f32))
}

/// Draws the card of `cx.screen`, if its flood reveals one and has settled.
pub(crate) fn draw(cx: &Cx<'_>, out: &mut LayerBuilder) {
    let Some(flood) = cx.screen.flood.as_ref() else {
        return;
    };
    let (Some(kind), Some(since), Some(verdicts)) =
        (flood.kind, flood.since_done, cx.data.verdicts.as_ref())
    else {
        return;
    };
    let Some(card) = Card::of(kind, verdicts) else {
        return;
    };
    let clear = clear_rects(cx);
    out.clear(clear);
    let size = [cx.stage.size.width().get(), cx.stage.size.height().get()].map(f32::from);
    let moment = Moment {
        t: stepped(since.as_secs_f32()),
        size,
        clear,
        cell: cx.stage.cell,
        inks: Inks::of(flood_lin(flood)),
    };
    let mut cutouts = card.cutouts(&CardParams::of(verdicts), &moment);
    cutouts.sort_by_key(|cutout| cutout.depth);
    for (index, cutout) in (0_u16..).zip(&cutouts) {
        let drifted = cutout.moved(parallax(&moment, cutout.depth));
        if let Some(piece) = drifted.piece(cx.atlas, f32::from(index) + 1.0) {
            out.piece(piece);
        }
    }
}

fn flood_lin(flood: &FloodView) -> Lin {
    Lin::from_srgb(flood.background)
}

/// Her text and her prompt, each grown by `CLEAR_CELLS`.
fn clear_rects(cx: &Cx<'_>) -> [Rect; CLEAR_RECTS] {
    let stage = cx.stage;
    let text = cx
        .screen
        .items
        .iter()
        .map(|item| stage.cell_rect(item.rect))
        .fold(Rect::default(), Rect::union);
    let prompt = cx.view.prompt.as_ref().filter(|_| cx.is_current()).map(|prompt| {
        let cols = u16::try_from(prompt.text.width()).unwrap_or(u16::MAX);
        stage.cell_rect(CellRect {
            at: prompt.at,
            cols,
            rows: 1,
        })
    });
    let grow = stage.cell.map(|side| side * CLEAR_CELLS);
    [text, prompt.unwrap_or_default()].map(|rect| {
        if rect.is_empty() {
            rect
        } else {
            rect.grown(grow)
        }
    })
}
