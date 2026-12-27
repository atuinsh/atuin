//! The seam between the player and what it plays.

use std::num::NonZeroU16;
use std::time::{Duration, Instant};

use atuin_wrapped_film::wire::{ActionId, Answer, GameResult, ToSidecar};

use crate::gpu::RenderError;
use crate::look::AmbientRate;
use crate::pixels::Pixels;
use crate::sixel::ScenePalette;
use crate::size::{Grid, PixelSize};
use crate::term::parse::Key;

/// Where the next frame goes: the grid the film lays out on and the rung's render size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameGeometry {
    pub grid: Grid,
    pub render: PixelSize,
}

/// What a key or a parent's message did to the film.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FilmAction {
    /// Something changed: draw at once.
    Moved,
    /// q, Esc or Ctrl-\.
    Quit,
    /// Ctrl-C.
    Interrupt,
    /// Ctrl-Z.
    Suspend,
    /// The viewer picked an option with this action: drain the pipeline, then tell the parent.
    Act(ActionId),
    /// The parent sent `stop`.
    Stop,
    Ignored,
}

/// What the film tells `ended`.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct FilmResult {
    pub scene: Option<String>,
    pub answers: Vec<Answer>,
    pub acted: Vec<ActionId>,
    pub game: Option<GameResult>,
}

/// What the player plays: a picture per instant, moved by keys and the parent's messages.
pub(crate) trait Film {
    /// Equal specs draw equal pictures, so the player sends nothing for an equal spec.
    type Spec: PartialEq;

    /// What the film shows at `now`; pure but for the media clock's step.
    fn spec(&mut self, now: Instant, at: FrameGeometry) -> Self::Spec;
    /// The pixels stay valid until the next call.
    fn render(&mut self, spec: &Self::Spec, size: PixelSize) -> Result<Pixels<'_>, RenderError>;
    fn on_key(&mut self, key: Key, now: Instant) -> FilmAction;
    fn on_parent(&mut self, message: ToSidecar, now: Instant) -> FilmAction;
    /// A key at the end of the last screen ended the film.
    fn finished(&self) -> bool;
    /// The media clock is stopped: waiting for a report, or suspended.
    fn frozen(&self) -> bool;
    fn suspend(&mut self, now: Instant);
    fn resume(&mut self, now: Instant);
    /// How often ambient motion moves in a hold, at start and after a medium change (design 09
    /// §9.3).
    fn set_ambient(&mut self, ambient: AmbientRate);
    /// The scene on screen, as an index into the scenes known so far (0 is the intro).
    fn scene(&self) -> usize;
    fn scene_count(&self) -> usize;
    fn scene_name(&self, index: usize) -> Option<&str>;
    /// A sixel palette for scene `index`, from renders of its screens.
    fn palette(&mut self, index: usize, registers: NonZeroU16) -> ScenePalette;
    fn result(&self) -> FilmResult;
}

/// The parent process, as the player sees it.
pub(crate) trait Parent {
    /// The first frame on screen was answered `since_spawn` after the process started.
    fn started(&self, since_spawn: Duration);
    /// The viewer picked `id`; the writer is between jobs and starts nothing but a suspend or the
    /// teardown until the parent reports.
    fn act(&self, id: ActionId);
}
