//! Signed distances of flattened outlines, rendered into atlas cells.
//!
//! Each texel holds the exact distance from its centre to the nearest line of its entry, signed
//! by the nonzero winding rule (inside positive), mapped so `SPREAD` texels span 0.5 either way
//! of the 0.5 edge. Bands of atlas rows go to `std::thread::scope` threads round-robin; every
//! texel's value depends only on its entry, so the texels are the same on any thread count.

use std::num::NonZeroUsize;

use super::SPREAD;

/// Bands per thread: logo paths cost far more per texel than letters, so more, smaller bands
/// even the threads out.
const BANDS_PER_THREAD: usize = 8;

/// One entry to render: its texel rect in the atlas and its lines in that rect's texels, y down.
pub(super) struct Job {
    /// x, y, width, height.
    pub rect: [u32; 4],
    pub lines: Vec<[[f32; 2]; 2]>,
}

/// The atlas texels, `width * height`, with every job rendered into its rect.
pub(super) fn render(jobs: &[Job], width: u32, height: u32, threads: NonZeroUsize) -> Vec<u8> {
    let row_len = width as usize;
    let mut texels = vec![0_u8; row_len * height as usize];
    if texels.is_empty() {
        return texels;
    }
    let bands = threads.get().saturating_mul(BANDS_PER_THREAD);
    let band_rows = (height as usize).div_ceil(bands).max(1);
    let mut queues: Vec<Vec<(u32, &mut [u8])>> = (0..threads.get()).map(|_| Vec::new()).collect();
    let chunks = texels.chunks_mut(row_len * band_rows);
    for ((index, band), queue) in (0_u32..).zip(chunks).zip((0..threads.get()).cycle()) {
        let top = index.saturating_mul(u32::try_from(band_rows).unwrap_or(u32::MAX));
        queues[queue].push((top, band));
    }
    std::thread::scope(|scope| {
        for queue in queues {
            scope.spawn(move || {
                for (top, band) in queue {
                    render_band(jobs, band, top, width);
                }
            });
        }
    });
    texels
}

/// Renders the rows of every job that fall in `band`, whose first row is atlas row `top`.
fn render_band(jobs: &[Job], band: &mut [u8], top: u32, width: u32) {
    let row_len = width as usize;
    let rows = u32::try_from(band.len() / row_len.max(1)).unwrap_or(u32::MAX);
    let bottom = top.saturating_add(rows);
    for job in jobs {
        let [x, y, w, h] = job.rect;
        let (first, last) = (y.max(top), y.saturating_add(h).min(bottom));
        for row in first..last {
            let start = (row - top) as usize * row_len + x as usize;
            let Some(out) = band.get_mut(start..start + w as usize) else {
                continue;
            };
            let py = (row - y) as f32 + 0.5;
            for (column, texel) in (0_u32..).zip(out) {
                *texel = encode(signed_distance(&job.lines, [column as f32 + 0.5, py]));
            }
        }
    }
}

/// The distance from `p` to the nearest line, positive inside by the nonzero winding rule.
fn signed_distance(lines: &[[[f32; 2]; 2]], [px, py]: [f32; 2]) -> f32 {
    let mut nearest = f32::MAX;
    let mut winding = 0_i32;
    for &[[ax, ay], [bx, by]] in lines {
        let (dx, dy) = (bx - ax, by - ay);
        let len2 = dx * dx + dy * dy;
        let t = if len2 > 0.0 {
            (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (ex, ey) = (ax + dx * t - px, ay + dy * t - py);
        nearest = nearest.min(ex * ex + ey * ey);
        // A ray toward +x crosses this line.
        if (ay <= py) != (by <= py) && ax + (py - ay) / (by - ay) * dx > px {
            winding += if by > ay {
                1
            } else {
                -1
            };
        }
    }
    let distance = nearest.sqrt();
    if winding == 0 {
        -distance
    } else {
        distance
    }
}

/// `SPREAD` texels either side of the edge to 0..255 around 128.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to 0..=255 first"
)]
fn encode(signed: f32) -> u8 {
    let v = (0.5 + signed / (2.0 * SPREAD)).clamp(0.0, 1.0);
    (v * 255.0 + 0.5) as u8
}
