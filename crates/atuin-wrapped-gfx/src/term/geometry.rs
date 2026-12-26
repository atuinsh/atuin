//! Cell size, frame box and render size (04-detection.md §4.8, 06 §6.1, 08 §8.6, 09 §9.5).
//!
//! A frame is drawn at its box's device pixels, one image pixel to one screen pixel. Kitty scales
//! an image to its `c=`/`r=` cells, so a kitty frame is exactly its box's cells times the cell
//! size. Sixel shows images at their pixel size, so the image area is the grid minus the last row
//! (a sixel reaching the last row scrolls VTE, Konsole, mlterm and tmux). For both, a budget or a
//! cap below the window's pixels shrinks the box itself, centred at a cell origin, never the
//! frame inside it, and never below [`MIN_GRID`]'s cells, which the film lays its text out on.
//! [`check_fit`] says when that box wouldn't look right, so the film declines before it starts.
//!
//! [`PixelScale`] turns reported pixels into device pixels where the terminal reports points
//! (iTerm2 on a Retina display); every other terminal is taken at its word.

use std::num::NonZeroU16;

use super::WindowSize;
use crate::gpu::MAX_TEXTURE_DIMENSION;
use crate::size::{CellSize, FrameBox, Grid, PixelScale, PixelSize};

/// Limits for placing sixel images (06-sixel.md §6.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SixelLimits {
    pub max: Option<PixelSize>,
    pub max_text_rows: Option<NonZeroU16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    Kitty,
    Sixel(SixelLimits),
}

/// Where a frame goes and the size it is rendered at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub frame_box: FrameBox,
    pub render: PixelSize,
}

/// The smallest window the film plays in, in cells (Taylor's floor) and in pixels.
pub const MIN_GRID: (u16, u16) = (80, 24);
pub const MIN_AREA: (u16, u16) = (480, 270);
const TMUX_MADE_UP_CELL: (u16, u16) = (16, 32);

/// Sixel rows are drawn six pixels at a time.
const SIXEL_ROWS: u32 = 6;

/// Why a frame box wouldn't play the film the way it should.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Unfit {
    #[error(
        "a {cols}x{rows} cell frame needs {needed} px, and this terminal and GPU afford {budget}"
    )]
    Unaffordable {
        cols: u16,
        rows: u16,
        needed: u32,
        budget: u32,
    },
    #[error("the frame would cover {cols}x{rows} of the window's {room_cols}x{room_rows} cells")]
    Small {
        cols: u16,
        rows: u16,
        room_cols: u16,
        room_rows: u16,
    },
}

/// Whether `placement` plays the film the way it should: for kitty, its pixels within `budget`
/// (a sixel budget only paces), and at least [`MIN_GRID`]'s cells and half the image area each
/// way, so the film's text keeps a cell and the film isn't a stamp in the middle of the window.
///
/// # Errors
/// The [`Unfit`] reason when it doesn't.
pub fn check_fit(fit: Fit, grid: Grid, placement: Placement, budget: u32) -> Result<(), Unfit> {
    let cells = placement.frame_box.cells;
    let (cols, rows) = (cells.cols.get(), cells.rows.get());
    let needed =
        u32::from(placement.render.width().get()) * u32::from(placement.render.height().get());
    if fit == Fit::Kitty && needed > budget {
        return Err(Unfit::Unaffordable {
            cols,
            rows,
            needed,
            budget,
        });
    }
    let room = image_room(fit, grid);
    let (min_cols, min_rows) = MIN_GRID;
    let short = |used: u16, min: u16, room: NonZeroU16| {
        used < min.min(room.get()) || u32::from(used) * 2 < u32::from(room.get())
    };
    if short(cols, min_cols, room.cols) || short(rows, min_rows, room.rows) {
        return Err(Unfit::Small {
            cols,
            rows,
            room_cols: room.cols.get(),
            room_rows: room.rows.get(),
        });
    }
    Ok(())
}

/// The cells frames may cover: the whole grid for kitty, all but the last row for sixel.
fn image_room(fit: Fit, grid: Grid) -> Grid {
    match fit {
        Fit::Kitty => grid,
        Fit::Sixel(_) => Grid {
            rows: NonZeroU16::new(grid.rows.get().saturating_sub(1)).unwrap_or(NonZeroU16::MIN),
            ..grid
        },
    }
}

/// The share of `room` a box keeps at least on each side: enough for [`MIN_GRID`]'s cells, or
/// all of a smaller room.
fn least_share(room: Grid) -> f64 {
    let (min_cols, min_rows) = MIN_GRID;
    let share = |min: u16, room: NonZeroU16| (f64::from(min) / f64::from(room.get())).min(1.0);
    share(min_cols, room.cols).max(share(min_rows, room.rows))
}

/// Placement for a pixel budget: the device pixels a kitty frame may have, or a sixel rung's
/// pixel count in reported pixels. `None` when the window is too small, or a kitty cell is wider
/// or taller than the renderer's [`MAX_TEXTURE_DIMENSION`].
#[must_use]
pub fn place(
    fit: Fit,
    grid: Grid,
    cell: CellSize,
    scale: PixelScale,
    budget: u32,
) -> Option<Placement> {
    if too_small(fit, grid, cell) {
        return None;
    }
    match fit {
        Fit::Kitty => place_kitty(grid, cell, scale, budget),
        Fit::Sixel(limits) => place_sixel(limits, grid, cell, scale, budget),
    }
}

/// The cell size from a window size, when it carries pixels.
#[must_use]
pub fn cell_from(size: WindowSize) -> Option<CellSize> {
    let px = size.px?;
    Some(CellSize {
        width: NonZeroU16::new(px.width().get() / size.grid.cols.get())?,
        height: NonZeroU16::new(px.height().get() / size.grid.rows.get())?,
    })
}

/// [`cell_from`], except the cell tmux makes up when the outer terminal gave it no pixel sizes
/// (04-detection.md §4.8).
#[must_use]
pub fn pane_cell(size: WindowSize, tmux: bool) -> Option<CellSize> {
    cell_from(size).filter(|&cell| is_real_cell(cell, tmux))
}

/// Whether `cell` is not tmux's made-up `16x32`: tmux reports it, in `16t` and in the window
/// size, when it doesn't know the client's cell size (tmux.h:124-125).
#[must_use]
pub fn is_real_cell(cell: CellSize, tmux: bool) -> bool {
    !tmux || (cell.width.get(), cell.height.get()) != TMUX_MADE_UP_CELL
}

/// Below 80x24 cells or 480x270 px of image area.
#[must_use]
pub fn too_small(fit: Fit, grid: Grid, cell: CellSize) -> bool {
    let (min_cols, min_rows) = MIN_GRID;
    if grid.cols.get() < min_cols || grid.rows.get() < min_rows {
        return true;
    }
    let (width, height) = image_area(fit, grid, cell, PixelScale::ONE);
    let (min_width, min_height) = MIN_AREA;
    width < u32::from(min_width) || height < u32::from(min_height)
}

/// The pixels frames may cover: the whole grid for kitty, all but the last row for sixel.
fn image_area(fit: Fit, grid: Grid, cell: CellSize, scale: PixelScale) -> (u32, u32) {
    let scale = u32::from(scale.get().get());
    let rows = match fit {
        Fit::Kitty => u32::from(grid.rows.get()),
        Fit::Sixel(_) => u32::from(grid.rows.get()).saturating_sub(1),
    };
    (
        u32::from(grid.cols.get())
            .saturating_mul(u32::from(cell.width.get()))
            .saturating_mul(scale),
        rows.saturating_mul(u32::from(cell.height.get())).saturating_mul(scale),
    )
}

/// The box keeps the grid's aspect within `budget`, but at least [`MIN_GRID`]'s cells and
/// 480x270 px, and each side at most [`MAX_TEXTURE_DIMENSION`] on its own; the frame is the box's
/// device pixels exactly.
fn place_kitty(grid: Grid, cell: CellSize, scale: PixelScale, budget: u32) -> Option<Placement> {
    let s = u32::from(scale.get().get());
    let cell_width = u32::from(cell.width.get()).saturating_mul(s);
    let cell_height = u32::from(cell.height.get()).saturating_mul(s);
    let (width, height) = image_area(Fit::Kitty, grid, cell, scale);
    let by_budget =
        (f64::from(budget) / (f64::from(width) * f64::from(height))).sqrt().max(least_share(grid));
    let (min_width, min_height) = MIN_AREA;
    let cols = box_side(grid.cols, by_budget, cell_width, min_width)?;
    let rows = box_side(grid.rows, by_budget, cell_height, min_height)?;
    let offset = |free: NonZeroU16, used: NonZeroU16| {
        NonZeroU16::new(free.get().saturating_sub(used.get()) / 2 + 1)
    };
    let px = |cells: NonZeroU16, cell: u32| u16::try_from(u32::from(cells.get()) * cell).ok();
    Some(Placement {
        frame_box: FrameBox {
            row: offset(grid.rows, rows)?,
            col: offset(grid.cols, cols)?,
            cells: Grid { cols, rows },
        },
        render: PixelSize::new(px(cols, cell_width)?, px(rows, cell_height)?).ok()?,
    })
}

/// The cells of one side of a kitty box: `cells` scaled by `k`, raised to reach `min_px` and
/// lowered to fit [`MAX_TEXTURE_DIMENSION`], never more than `cells`. `None` when not one cell
/// fits the texture.
fn box_side(cells: NonZeroU16, k: f64, cell_px: u32, min_px: u16) -> Option<NonZeroU16> {
    // The epsilon keeps `k = 1` from landing one cell short.
    let scaled = crate::num::floor_u32(f64::from(cells.get()) * k + 1e-6);
    let least = u32::from(min_px).div_ceil(cell_px.max(1));
    let most = MAX_TEXTURE_DIMENSION / cell_px.max(1);
    let side = scaled.max(least).min(most).min(u32::from(cells.get()));
    NonZeroU16::new(u16::try_from(side).ok()?)
}

fn place_sixel(
    limits: SixelLimits,
    grid: Grid,
    cell: CellSize,
    scale: PixelScale,
    budget: u32,
) -> Option<Placement> {
    let fit = Fit::Sixel(limits);
    let (area_width, area_height) = image_area(fit, grid, cell, scale);
    let area = (area_width, floor_to(area_height, SIXEL_ROWS));
    let s = u32::from(scale.get().get());
    let cell_width = u32::from(cell.width.get()) * s;
    let cell_height = u32::from(cell.height.get()) * s;
    let caps = [
        limits.max.map(|max| ratio(u32::from(max.width().get()), area.0)),
        limits.max.map(|max| ratio(floor_to(u32::from(max.height().get()), SIXEL_ROWS), area.1)),
        limits.max_text_rows.map(|rows| {
            ratio(floor_to(u32::from(rows.get()).saturating_mul(cell_height), SIXEL_ROWS), area.1)
        }),
    ];
    let hard = caps.into_iter().flatten().fold(1.0, f64::min);
    let budget = u64::from(budget) * u64::from(s * s);
    let least = least_share(image_room(fit, grid));
    let (width, height) = render_size(area, hard, budget, least, SIXEL_ROWS)?;
    let cols = u32::from(width).div_ceil(cell_width);
    let rows = u32::from(height).div_ceil(cell_height);
    let text_rows = u32::from(grid.rows.get()).saturating_sub(1);
    let offset = |free: u32, used: u32| u16::try_from(free.saturating_sub(used) / 2 + 1).ok();
    Some(Placement {
        frame_box: FrameBox {
            row: NonZeroU16::new(offset(text_rows, rows)?)?,
            col: NonZeroU16::new(offset(u32::from(grid.cols.get()), cols)?)?,
            cells: Grid {
                cols: NonZeroU16::new(u16::try_from(cols).ok()?)?,
                rows: NonZeroU16::new(u16::try_from(rows).ok()?)?,
            },
        },
        render: PixelSize::new(width, height).ok()?,
    })
}

/// `area` scaled to at most `budget` pixels, at least 480x270 (or `area` when smaller), at most
/// `hard` (the caps the terminal can't exceed) and the renderer's [`MAX_TEXTURE_DIMENSION`] per
/// side; the width even and the height a multiple of `height_step`.
fn render_size(
    area: (u32, u32),
    hard: f64,
    budget: u64,
    least: f64,
    height_step: u32,
) -> Option<(u16, u16)> {
    let (width, height) = (f64::from(area.0), f64::from(area.1));
    let (min_width, min_height) = MIN_AREA;
    let by_budget = (budget as f64 / (width * height)).sqrt();
    let at_least =
        ratio(u32::from(min_width), area.0).max(ratio(u32::from(min_height), area.1)).max(least);
    let biggest = ratio(MAX_TEXTURE_DIMENSION, area.0).min(ratio(MAX_TEXTURE_DIMENSION, area.1));
    let k = by_budget.max(at_least).min(hard).min(biggest).min(1.0);
    // The epsilon keeps `480 / w * w` from landing on 479.99.
    let side = |v: f64| crate::num::floor_u32(v * k + 1e-6);
    let render_width = floor_to(side(width), 2);
    let render_height = floor_to(side(height), height_step);
    Some((u16::try_from(render_width).ok()?, u16::try_from(render_height).ok()?))
}

/// The grid the film lays out on at `placement`: the frame box's cells, but never fewer than
/// Taylor's 80x24 where the image area has them.
///
/// [`place`] keeps a box at 80x24 or more, so this only differs from the box when the renderer's
/// texture limit caps it below: her layout drops rows that fall off a smaller grid, so the text
/// shrinks instead, and [`check_fit`] keeps such a box from starting the film.
#[must_use]
pub fn layout_grid(fit: Fit, grid: Grid, placement: Placement) -> Grid {
    let (min_cols, min_rows) = MIN_GRID;
    let room = match fit {
        Fit::Kitty => grid,
        Fit::Sixel(_) => Grid {
            rows: NonZeroU16::new(grid.rows.get().saturating_sub(1)).unwrap_or(NonZeroU16::MIN),
            ..grid
        },
    };
    let at_least = |cells: NonZeroU16, min: u16, room: NonZeroU16| {
        NonZeroU16::new(min).map_or(cells, |min| cells.max(min)).min(room)
    };
    let cells = placement.frame_box.cells;
    Grid {
        cols: at_least(cells.cols, min_cols, room.cols),
        rows: at_least(cells.rows, min_rows, room.rows),
    }
}

/// `part / whole`, or 1 when `whole` is 0.
fn ratio(part: u32, whole: u32) -> f64 {
    if whole == 0 {
        return 1.0;
    }
    f64::from(part) / f64::from(whole)
}

const fn floor_to(v: u32, step: u32) -> u32 {
    v - v % step
}
