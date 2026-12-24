//! The shader film: Taylor's reel, our look, the GPU.

use std::num::NonZeroU16;
use std::time::Instant;

use atuin_wrapped_film::wire::{Flood, Step, ToSidecar};

use crate::film::{Film, FilmAction, FilmResult, FrameGeometry};
use crate::gpu::{RenderError, Renderer};
use crate::look::{AmbientRate, Look};
use crate::pixels::Pixels;
use crate::reel::{Reel, ReelAction};
use crate::sixel::ScenePalette;
use crate::size::{Grid, PixelSize};
use crate::spec::FrameSpec;
use crate::term::parse::Key;

/// The render size of a palette sample (design 09 §9.5).
const SAMPLE_SIZE: (u16, u16) = (320, 200);
/// The grid a palette sample lays its screen out on: Taylor's floor.
const SAMPLE_GRID: (u16, u16) = (80, 24);

pub(crate) struct ShaderFilm {
    reel: Reel,
    look: Look,
    renderer: Renderer,
}

impl ShaderFilm {
    pub(crate) const fn new(reel: Reel, look: Look, renderer: Renderer) -> Self {
        Self {
            reel,
            look,
            renderer,
        }
    }

    pub(crate) const fn reel(&self) -> &Reel {
        &self.reel
    }

    /// Plays the reel to `now`, all of a long step included, as [`Reel::catch_up`] does.
    pub(crate) fn catch_up(&mut self, now: Instant) {
        self.reel.catch_up(now);
    }

    /// Scene `index`'s screens, each fully shown, rendered at [`SAMPLE_SIZE`]; a failed render
    /// is left out, so the palette falls back on its declared colours.
    fn samples(&mut self, index: usize) -> (PixelSize, Vec<Vec<u8>>) {
        let (width, height) = SAMPLE_SIZE;
        let Ok(size) = PixelSize::new(width, height) else {
            unreachable!("SAMPLE_SIZE is not empty");
        };
        let Some(grid) = sample_grid() else {
            unreachable!("SAMPLE_GRID is not empty");
        };
        let data = self.reel.data();
        let frames = self
            .reel
            .sample_views(index, grid)
            .iter()
            .filter_map(|view| {
                let spec = self.look.frame(view, data, size);
                self.renderer
                    .render(&spec, size)
                    .inspect_err(
                        |err| tracing::warn!(%err, index, "failed to render a palette sample"),
                    )
                    .ok()
                    .map(|pixels| pixels.rgba().to_vec())
            })
            .collect();
        (size, frames)
    }
}

fn sample_grid() -> Option<Grid> {
    let (cols, rows) = SAMPLE_GRID;
    Some(Grid {
        cols: NonZeroU16::new(cols)?,
        rows: NonZeroU16::new(rows)?,
    })
}

impl Film for ShaderFilm {
    type Spec = FrameSpec;

    fn spec(&mut self, now: Instant, at: FrameGeometry) -> FrameSpec {
        self.reel.advance(now);
        let view = self.reel.view(now, at.grid);
        self.look.frame(&view, self.reel.data(), at.render)
    }

    fn render(&mut self, spec: &FrameSpec, size: PixelSize) -> Result<Pixels<'_>, RenderError> {
        self.renderer.render(spec, size)
    }

    fn on_key(&mut self, key: Key, now: Instant) -> FilmAction {
        film_action(self.reel.key(key, now))
    }

    fn on_parent(&mut self, message: ToSidecar, now: Instant) -> FilmAction {
        on_parent(&mut self.reel, message, now)
    }

    fn finished(&self) -> bool {
        self.reel.finished()
    }

    fn frozen(&self) -> bool {
        self.reel.frozen()
    }

    fn suspend(&mut self, now: Instant) {
        self.reel.suspend(now);
    }

    fn resume(&mut self, now: Instant) {
        self.reel.resume(now);
    }

    fn set_ambient(&mut self, ambient: AmbientRate) {
        self.look.set_ambient(ambient);
    }

    fn scene(&self) -> usize {
        self.reel.scene()
    }

    fn scene_count(&self) -> usize {
        self.reel.data().scenes.len()
    }

    fn scene_name(&self, index: usize) -> Option<&str> {
        self.reel.data().scenes.get(index).map(|scene| scene.name.as_str())
    }

    /// The wire palette's role colours, the scene's floods, white and black, then a median-cut
    /// fill from renders of the scene's screens.
    fn palette(&mut self, index: usize, registers: NonZeroU16) -> ScenePalette {
        let (size, frames) = self.samples(index);
        let samples: Vec<Pixels<'_>> =
            frames.iter().filter_map(|rgba| Pixels::new(size, rgba)).collect();
        let data = self.reel.data();
        let floods = data.scenes.get(index).map_or_else(Vec::new, |scene| floods(&scene.steps));
        let decl = self.look.palette().declared(&data.palette, &floods);
        ScenePalette::build(&decl, registers, &samples)
    }

    fn result(&self) -> FilmResult {
        let mut result = self.reel.result();
        if result.scene.is_none() {
            result.scene = self.scene_name(self.reel.scene()).map(str::to_owned);
        }
        result
    }
}

const fn film_action(action: ReelAction) -> FilmAction {
    match action {
        ReelAction::Moved => FilmAction::Moved,
        ReelAction::Quit => FilmAction::Quit,
        ReelAction::Interrupt => FilmAction::Interrupt,
        ReelAction::Suspend => FilmAction::Suspend,
        ReelAction::Act(id) => FilmAction::Act(id),
        ReelAction::Ignored => FilmAction::Ignored,
    }
}

/// What a parent's message does to `reel` (design 01 §1.4).
fn on_parent(reel: &mut Reel, message: ToSidecar, now: Instant) -> FilmAction {
    match message {
        ToSidecar::Scenes(scenes) => {
            reel.add_scenes(scenes, now);
            FilmAction::Moved
        }
        ToSidecar::Report(report) => {
            reel.report(report, now);
            FilmAction::Moved
        }
        ToSidecar::Stop(stop) => {
            if let Some(error) = &stop.error {
                tracing::warn!(error, "the parent stopped the film");
            }
            FilmAction::Stop
        }
        ToSidecar::Film(_) => {
            tracing::warn!("the parent sent a second `film`; ignored");
            FilmAction::Ignored
        }
        ToSidecar::Unknown => {
            tracing::warn!("the parent sent a message this side-car doesn't know; ignored");
            FilmAction::Ignored
        }
    }
}

/// The floods `steps` reveal or engulf with, picked options' steps included.
fn floods(steps: &[Step]) -> Vec<Flood> {
    steps
        .iter()
        .flat_map(|step| match step {
            Step::Reveal {
                flood: Some(flood), ..
            }
            | Step::Engulf { flood, .. } => vec![*flood],
            Step::Choice { options } => {
                options.iter().flat_map(|option| floods(&option.then)).collect()
            }
            Step::Line { .. }
            | Step::Heading { .. }
            | Step::Subtitle { .. }
            | Step::Boxed { .. }
            | Step::Blank
            | Step::Pause { .. }
            | Step::Reveal { flood: None, .. }
            | Step::Columns { .. }
            | Step::Quote { .. }
            | Step::NewScreen
            | Step::WaitForKey
            | Step::Art { .. }
            | Step::Game { .. }
            | Step::Ticker { .. }
            | Step::Unknown => Vec::new(),
        })
        .collect()
}
