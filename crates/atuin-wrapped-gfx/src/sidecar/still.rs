//! `stills`: every screen of a film at rest, rendered to PNG; or one archetype card's screen at
//! a moment of its collage.

use std::io::{self, Write as _};
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use atuin_wrapped_film::Exit;
use atuin_wrapped_film::wire::{FilmScenes, FilmStart};

use super::{FixtureError, parse_size, read_fixture};
use crate::atlas::AtlasLayout;
use crate::cli::StillsArgs;
use crate::gpu::{self, GpuError, GpuOptions, RenderError};
use crate::look::collage::Card;
use crate::look::{AmbientRate, Look};
use crate::png;
use crate::reel::Reel;
use crate::reel::view::ReelView;
use crate::size::{Grid, PixelSize, SizeError};
use crate::spec::FrameSpec;

/// How long the GPU may take to start; stills have no parent waiting on them.
const GPU_BUDGET: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
enum StillError {
    #[error(transparent)]
    Fixture(#[from] FixtureError),
    #[error("{0:?} is not WIDTHxHEIGHT")]
    Size(String),
    #[error(transparent)]
    Pixels(#[from] SizeError),
    #[error("{0:?} is not COLSxROWS")]
    Grid(String),
    #[error(transparent)]
    Gpu(#[from] GpuError),
    #[error(transparent)]
    Render(#[from] RenderError),
    #[error("the film reveals no {0:?} card, even with its verdict set")]
    NoCard(Card),
    #[error("failed to write {path}: {source}", path = .path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// For every scene of the fixture: `sample_views`, `Look::frame`, render, write
/// `<out>/<NN>-<scene>-<screen>.png` (NN the scene index, the name's spaces as `-`).
pub(crate) fn run(args: &StillsArgs) -> u8 {
    let Err(err) = stills(args) else {
        return Exit::Finished.code();
    };
    let _ = writeln!(io::stderr(), "studio stills: {err}");
    Exit::Failed.code()
}

fn grid(text: &str) -> Option<Grid> {
    let (cols, rows) = parse_size(text)?;
    Some(Grid {
        cols: NonZeroU16::new(cols)?,
        rows: NonZeroU16::new(rows)?,
    })
}

fn stills(args: &StillsArgs) -> Result<(), StillError> {
    let (start, scenes, _reports) = read_fixture(&args.film)?;
    let (width, height) =
        parse_size(&args.size).ok_or_else(|| StillError::Size(args.size.clone()))?;
    let size = PixelSize::new(width, height)?;
    let grid = grid(&args.grid).ok_or_else(|| StillError::Grid(args.grid.clone()))?;
    let now = Instant::now();
    let gpu = gpu::start(GpuOptions {
        deadline: now.checked_add(GPU_BUDGET).unwrap_or(now),
        allow_software: args.software,
        debug: false,
    })?;
    if let Some(card) = args.card {
        let Some(scenes) = scenes else {
            return Err(StillError::NoCard(card));
        };
        let at = Duration::from_millis(args.at);
        let spec = card_frame(&gpu.atlas(), &start, &scenes, card, grid, at, size)
            .ok_or(StillError::NoCard(card))?;
        let mut renderer = gpu.renderer();
        let pixels = renderer.render(&spec, size)?;
        return std::fs::write(&args.out, png::encode_png(pixels)).map_err(|source| {
            StillError::Write {
                path: args.out.clone(),
                source,
            }
        });
    }
    let mut reel = Reel::new(start, now);
    if let Some(scenes) = scenes {
        reel.add_scenes(scenes, now);
    }
    let data = reel.data();
    let look = Look::new(gpu.atlas(), &data.palette, AmbientRate::Fps30);
    let mut renderer = gpu.renderer();
    std::fs::create_dir_all(&args.out).map_err(|source| StillError::Write {
        path: args.out.clone(),
        source,
    })?;
    for (index, scene) in data.scenes.iter().enumerate() {
        for view in reel.sample_views(index, grid) {
            let spec = look.frame(&view, data, size);
            let pixels = renderer.render(&spec, size)?;
            let name = scene.name.replace(' ', "-");
            let path = args.out.join(format!("{index:02}-{name}-{}.png", view.scene.screen));
            std::fs::write(&path, png::encode_png(pixels))
                .map_err(|source| StillError::Write { path, source })?;
        }
    }
    Ok(())
}

/// `card`'s screen `at` after its flood settled, under the film's own verdicts when they reveal
/// it, else under the card's; `None` when neither does.
pub(crate) fn card_frame(
    atlas: &Arc<AtlasLayout>,
    start: &FilmStart,
    scenes: &FilmScenes,
    card: Card,
    grid: Grid,
    at: Duration,
    size: PixelSize,
) -> Option<FrameSpec> {
    let now = Instant::now();
    [false, true].into_iter().find_map(|reveal| {
        let mut film = scenes.clone();
        if reveal {
            card.reveal_in(&mut film.verdicts);
        }
        let mut reel = Reel::new(start.clone(), now);
        reel.add_scenes(film, now);
        let view = card_view(&reel, card, grid, at)?;
        let data = reel.data();
        let look = Look::new(Arc::clone(atlas), &data.palette, AmbientRate::Fps30);
        Some(look.frame(&view, data, size))
    })
}

/// The screen that reveals `card`, complete, `at` after its flood settled.
fn card_view(reel: &Reel, card: Card, grid: Grid, at: Duration) -> Option<ReelView<'_>> {
    let verdicts = reel.data().verdicts.as_ref()?;
    let views = (0..reel.data().scenes.len()).flat_map(|index| reel.sample_views(index, grid));
    let mut view = views.into_iter().find(|view| {
        let kind = view.screen.flood.and_then(|flood| flood.kind);
        kind.and_then(|kind| Card::of(kind, verdicts)) == Some(card)
    })?;
    view.media = at;
    view.scene.since_screen = at;
    if let Some(flood) = &mut view.screen.flood {
        flood.since_done = Some(at);
    }
    Some(view)
}
