//! What Taylor's film looks like: the reel's view to a frame spec (design 14).
//!
//! A frame is a pure function of the view, the film and the size. In a hold with nothing but
//! ambient motion, `Look::frame` rewinds the view to the last ambient step (every time since
//! something, minus the lag), so ticks between steps give equal specs and send nothing (design
//! 09 §9.3); a scene's look reads that rewound view and needs no clock of its own. On the
//! pacer's still rung the rewind stops [`STILL_AFTER`] past the hold's newest change, so a
//! settled hold sends nothing at all.

pub(crate) mod build;
pub(crate) mod card;
pub(crate) mod collage;
pub(crate) mod generic;
pub(crate) mod motion;
pub(crate) mod palette;
pub(crate) mod scenes;
pub(crate) mod stage;
mod teaser;
pub(crate) mod text;

use std::sync::Arc;
use std::time::Duration;

use atuin_wrapped_film::wire::Palette;
use bytemuck::Zeroable as _;

use self::build::LayerBuilder;
use self::palette::LookPalette;
use self::stage::Stage;
use crate::atlas::AtlasLayout;
use crate::reel::FilmData;
use crate::reel::view::{Hold, LeaveKind, Leaving, Note, ReelView, SceneAt, ScreenView};
use crate::size::PixelSize;
use crate::spec::{CLEAR_RECTS, FrameSpec, Globals, Layer, Transition};

/// The sweep's soft edge and the engulf's fade, in cells (W/player/effects.rs:123-137,203-226).
const SWEEP_EDGE_CELLS: f32 = 16.0;
/// In her leave each mark fades out over this share of it, from its own random moment.
const DISSOLVE_FADE_SHARE: f32 = 0.35;

/// How long a still hold moves after its newest change: longer than every settle the look draws,
/// the slowest being a collage cut-out's entrance 2.3 s after its flood.
const STILL_AFTER: Duration = Duration::from_secs(3);

/// How often ambient motion moves during a hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AmbientRate {
    Fps30,
    Fps10,
    Fps2,
    /// 2 fps until [`STILL_AFTER`] past the hold's newest change, then not at all: the pacer's
    /// last rung.
    Still,
}

impl AmbientRate {
    pub(crate) const fn per_second(self) -> u32 {
        match self {
            Self::Fps30 => 30,
            Self::Fps10 => 10,
            Self::Fps2 | Self::Still => 2,
        }
    }

    /// `t` floored to this rate.
    pub(crate) fn quantize(self, t: Duration) -> Duration {
        const NANOS: u128 = 1_000_000_000;
        let rate = u128::from(self.per_second());
        let at = t.as_nanos() * rate / NANOS * NANOS / rate;
        Duration::from_nanos(u64::try_from(at).unwrap_or(u64::MAX))
    }
}

/// The clocks a frame reads, in seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct LookClock {
    pub media: f32,
    pub ambient: f32,
}

pub(crate) struct Look {
    atlas: Arc<AtlasLayout>,
    palette: LookPalette,
    ambient: AmbientRate,
}

impl Look {
    pub(crate) fn new(atlas: Arc<AtlasLayout>, palette: &Palette, ambient: AmbientRate) -> Self {
        Self {
            atlas,
            palette: LookPalette::new(palette),
            ambient,
        }
    }

    pub(crate) const fn set_ambient(&mut self, ambient: AmbientRate) {
        self.ambient = ambient;
    }

    pub(crate) const fn palette(&self) -> &LookPalette {
        &self.palette
    }

    /// The frame for `view` at render size `size`. Pure.
    pub(crate) fn frame(&self, view: &ReelView<'_>, data: &FilmData, size: PixelSize) -> FrameSpec {
        let (clock, rewound) = self.clock(view);
        let view = rewound.as_ref().unwrap_or(view);
        let stage = Stage::new(size, view.grid);
        let current = Cx {
            view,
            screen: &view.screen,
            data,
            stage: &stage,
            clock,
            palette: &self.palette,
            atlas: &self.atlas,
        };
        let layer = draw_layer(&current);
        let leaving = view.leaving.as_ref().map(|leaving| {
            let cx = Cx {
                screen: &leaving.screen,
                ..current
            };
            let mut layer = draw_layer(&cx);
            if matches!(leaving.kind, LeaveKind::Dissolve | LeaveKind::Finale) {
                dissolve(&mut layer, leaving.progress, scene_seed(leaving.scene.name));
            }
            layer
        });
        let globals = globals(&current, &layer, leaving.as_ref(), view.leaving.as_ref());
        FrameSpec {
            globals,
            current: layer,
            leaving,
        }
    }

    /// The clocks for `view`, and in a quiet hold the view rewound to the last ambient step.
    fn clock<'f>(&self, view: &ReelView<'f>) -> (LookClock, Option<ReelView<'f>>) {
        if !quiet(view) {
            let media = view.media.as_secs_f32();
            let clock = LookClock {
                media,
                ambient: media,
            };
            return (clock, None);
        }
        let lag = self
            .still_lag(view)
            .unwrap_or_else(|| view.media.saturating_sub(self.ambient.quantize(view.media)));
        let at = view.media.saturating_sub(lag).as_secs_f32();
        let clock = LookClock {
            media: at,
            ambient: at,
        };
        (clock, Some(rewound(view, lag)))
    }

    /// How far back a still hold stands: to [`STILL_AFTER`] past its newest change, so every
    /// later tick draws the same frame; `None` until then.
    fn still_lag(&self, view: &ReelView<'_>) -> Option<Duration> {
        match self.ambient {
            AmbientRate::Still => newest_change(view).checked_sub(STILL_AFTER),
            AmbientRate::Fps30 | AmbientRate::Fps10 | AmbientRate::Fps2 => None,
        }
    }
}

/// What the stage reads. For the leaving layer, `screen` is the leaving one.
pub(crate) struct Cx<'a> {
    pub view: &'a ReelView<'a>,
    pub screen: &'a ScreenView<'a>,
    pub data: &'a FilmData,
    pub stage: &'a Stage,
    pub clock: LookClock,
    pub palette: &'a LookPalette,
    pub atlas: &'a AtlasLayout,
}

impl Cx<'_> {
    /// Whether this is the current layer, not the leaving one.
    pub(crate) fn is_current(&self) -> bool {
        std::ptr::eq(self.screen, &raw const self.view.screen)
    }
}

/// Her stage for `cx.screen`.
fn draw_layer(cx: &Cx<'_>) -> Layer {
    let mut out = LayerBuilder::new();
    generic::draw(cx, &mut out);
    card::draw(cx, &mut out);
    collage::draw(cx, &mut out);
    out.finish()
}

/// Her leave within a scene (W/player/effects.rs:139-153): each mark of `layer` fades out at
/// its own random moment, `progress` of the way through.
fn dissolve(layer: &mut Layer, progress: f32, seed: u32) {
    let fade = |index: usize| {
        let mark = u32::try_from(index).unwrap_or(u32::MAX).wrapping_mul(0x9e37_79b9) ^ seed;
        let start = motion::unit_hash(mark) * (1.0 - DISSOLVE_FADE_SHARE);
        1.0 - motion::in_out_sine(motion::progress(progress, start, DISSOLVE_FADE_SHARE))
    };
    for (index, glyph) in layer.glyphs.iter_mut().enumerate() {
        glyph.color[3] *= fade(index);
    }
    for (index, shape) in layer.shapes.iter_mut().enumerate() {
        shape.color[3] *= fade(index.wrapping_add(layer.glyphs.len()));
    }
    let marks = layer.glyphs.len().wrapping_add(layer.shapes.len());
    for (index, piece) in layer.pieces.iter_mut().enumerate() {
        piece.style[3] *= fade(index.wrapping_add(marks));
    }
}

/// Whether the reel holds with nothing but ambient motion on screen (design 09 §9.3).
fn quiet(view: &ReelView<'_>) -> bool {
    let holding = match view.scene.hold {
        Hold::Key | Hold::Choice | Hold::Action | Hold::End => true,
        Hold::Typing | Hold::Game => false,
    };
    let screen = &view.screen;
    let settling = screen.items.iter().any(|item| {
        item.land.is_some_and(|land| land < 1.0)
            || item.frame.is_some_and(|frame| frame.progress < 1.0)
    });
    let card_fading =
        view.card.as_ref().is_some_and(|card| card.since_shown.as_secs_f32() < card::FADE_S);
    let moving = view.leaving.is_some()
        || card_fading
        || screen.game.is_some()
        || screen.flood.is_some_and(|flood| flood.progress < 1.0)
        || screen.tickers.iter().any(|ticker| ticker.cycling)
        || settling;
    holding && !moving
}

/// `view` as it was `lag` ago: every time since something earlier by `lag`, down to zero.
fn rewound<'f>(view: &ReelView<'f>, lag: Duration) -> ReelView<'f> {
    let mut view = view.clone();
    view.media = view.media.saturating_sub(lag);
    each_since(&mut view, &mut |since| *since = since.saturating_sub(lag));
    let leaving = view.leaving.as_mut().map(|leaving| &mut *leaving.screen);
    for screen in [Some(&mut view.screen), leaving].into_iter().flatten() {
        if let Some(game) = &mut screen.game {
            game.left = game.left.saturating_add(lag).min(game.allowed);
        }
    }
    view
}

/// How long ago the newest thing in `view` happened: the least time since anything in it.
fn newest_change(view: &ReelView<'_>) -> Duration {
    let mut newest = view.media;
    each_since(&mut view.clone(), &mut |since| newest = newest.min(*since));
    newest
}

/// Calls `f` on every time since something in `view`, the media clock aside.
fn each_since(view: &mut ReelView<'_>, f: &mut impl FnMut(&mut Duration)) {
    each_scene_since(&mut view.scene, &mut view.screen, f);
    if let Some(leaving) = &mut view.leaving {
        each_scene_since(&mut leaving.scene, &mut leaving.screen, f);
    }
    if let Some(prompt) = &mut view.prompt {
        f(&mut prompt.since_shown);
    }
    if let Some(card) = &mut view.card {
        f(&mut card.since_shown);
    }
    if let Some(Note::Counting { since, .. }) = &mut view.note {
        f(since);
    }
}

fn each_scene_since(
    scene: &mut SceneAt<'_>,
    screen: &mut ScreenView<'_>,
    f: &mut impl FnMut(&mut Duration),
) {
    f(&mut scene.since_scene);
    f(&mut scene.since_screen);
    for item in &mut screen.items {
        item.since_shown.iter_mut().for_each(&mut *f);
        let runs = item.rows.iter_mut().flat_map(|row| &mut row.runs);
        runs.flat_map(|run| &mut run.ages).for_each(&mut *f);
    }
    if let Some(choice) = &mut screen.choice {
        choice.since_picked.iter_mut().chain(&mut choice.since_report).for_each(&mut *f);
    }
    if let Some(game) = &mut screen.game {
        f(&mut game.since_phase);
        game.graphemes.iter_mut().filter_map(|g| g.since_stroke.as_mut()).for_each(&mut *f);
    }
    if let Some(flood) = &mut screen.flood {
        flood.since_done.iter_mut().for_each(&mut *f);
    }
}

/// The xxh3 of the scene's name, cut to 32 bits.
fn scene_seed(name: &str) -> u32 {
    let [a, b, c, d, ..] = xxhash_rust::xxh3::xxh3_64(name.as_bytes()).to_le_bytes();
    u32::from_le_bytes([a, b, c, d])
}

/// The frame's uniforms: the stage, both layers' floods and the leave.
fn globals(
    cx: &Cx<'_>,
    current: &Layer,
    leaving: Option<&Layer>,
    leave: Option<&Leaving<'_>>,
) -> Globals {
    let stage = cx.stage;
    let [width, height] = [stage.size.width().get(), stage.size.height().get()].map(f32::from);
    let feather = generic::FLOOD_FEATHER_CELLS * stage.cell[0];
    let mut globals = Globals {
        size_time: [width, height, cx.clock.media, cx.clock.ambient],
        cell: [
            stage.cell[0],
            stage.cell[1],
            f32::from(stage.grid.cols.get()),
            f32::from(stage.grid.rows.get()),
        ],
        stage: cx.palette.stage.with(0.0),
        transition: [Transition::None.id() as f32, 0.0, 0.0, 0.0],
        ..Globals::zeroed()
    };
    for (at, layer) in [Some(current), leaving].into_iter().enumerate() {
        let Some(layer) = layer else {
            continue;
        };
        for (slot, rect) in globals.clear.iter_mut().skip(at * CLEAR_RECTS).zip(layer.clear) {
            *slot = rect.packed();
        }
        let Some(flood) = layer.flood else {
            continue;
        };
        let front = motion::lerp(-feather / 2.0, width + feather / 2.0, flood.progress);
        globals.floods[at] = [front, feather, 1.0, 0.0];
        globals.flood_background[at] = flood.background.with(0.0);
        globals.flood_foreground[at] = flood.foreground.with(0.0);
    }
    if let Some(leave) = leave {
        let kind = match leave.kind {
            LeaveKind::Dissolve | LeaveKind::Finale => Transition::Dissolve,
            LeaveKind::Sweep => Transition::Sweep,
            LeaveKind::Engulf(_) => Transition::Engulf,
        };
        let edge = SWEEP_EDGE_CELLS * stage.cell[0];
        globals.transition = [kind.id() as f32, leave.progress.clamp(0.0, 1.0), edge, edge];
        // The engulf's background front is the flood's own edge.
        globals.floods[1][1] = feather;
    }
    globals
}
