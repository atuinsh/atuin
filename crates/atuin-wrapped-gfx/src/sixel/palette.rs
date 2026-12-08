//! Scene palettes: declared colours, a median-cut fill and the percent grid (06-sixel.md §6.2).

use std::ops::Range;

use crate::pixels::{Pixels, Rgb};

/// `steps` colours spaced evenly strictly between `from` and `to`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Ramp {
    pub from: Rgb,
    pub to: Rgb,
    pub steps: u8,
}

/// The colours a scene declares for its sixel palette, most important first.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct PaletteDecl {
    pub keys: Vec<Rgb>,
    pub ramps: Vec<Ramp>,
}

/// The most registers an index byte can name.
pub const MAX_REGISTERS: usize = 256;

/// `v` as a sixel percentage, rounded as libsixel's `(v * 100 + 127) / 255`.
pub fn percent(v: u8) -> u8 {
    u8::try_from((u16::from(v) * 100 + 127) / 255).unwrap_or(100)
}

/// The colour value a terminal shows for percentage `p`.
pub fn from_percent(p: u8) -> u8 {
    u8::try_from((u32::from(p) * 255 + 50) / 100).unwrap_or(u8::MAX)
}

/// `color` as the terminal will show it once sent as percentages.
pub fn snap(color: Rgb) -> Rgb {
    let snap = |v| from_percent(percent(v));
    Rgb(snap(color.0), snap(color.1), snap(color.2))
}

/// The declared colours that fit in `registers`, before snapping and without duplicates: the
/// keys then the ramps when all fit, otherwise the keys up to the count.
pub fn declared(decl: &PaletteDecl, registers: usize) -> Vec<Rgb> {
    let all = unique(decl.keys.iter().copied().chain(decl.ramps.iter().flat_map(ramp)));
    if all.len() <= registers {
        return all;
    }
    let mut keys = unique(decl.keys.iter().copied());
    keys.truncate(registers);
    keys
}

fn unique(colors: impl Iterator<Item = Rgb>) -> Vec<Rgb> {
    colors.fold(Vec::new(), |mut seen, color| {
        if !seen.contains(&color) {
            seen.push(color);
        }
        seen
    })
}

/// `ramp.steps` colours evenly spaced strictly between its ends.
fn ramp(ramp: &Ramp) -> impl Iterator<Item = Rgb> {
    let Ramp { from, to, steps } = *ramp;
    let parts = u32::from(steps) + 1;
    let mix = move |a: u8, b: u8, k: u32| {
        let mixed = (u32::from(a) * (parts - k) + u32::from(b) * k + parts / 2) / parts;
        u8::try_from(mixed).unwrap_or(u8::MAX)
    };
    (1..parts).map(move |k| Rgb(mix(from.0, to.0, k), mix(from.1, to.1, k), mix(from.2, to.2, k)))
}

/// One 5-bit-per-channel histogram cell and its pixel count.
#[derive(Debug, Clone, Copy)]
struct Bin {
    color: [u8; 3],
    count: u64,
}

/// At most `free` colours for the pixels of `samples` that `declared` rejects: median cut over a
/// 5-bit histogram (sixel.md §2.3). Not snapped.
pub fn fill(samples: &[Pixels<'_>], declared: impl Fn(Rgb) -> bool, free: usize) -> Vec<Rgb> {
    let mut bins = histogram(samples, declared);
    if free == 0 || bins.is_empty() {
        return Vec::new();
    }
    let mut boxes = Vec::with_capacity(free);
    boxes.push(0..bins.len());
    while boxes.len() < free {
        let Some((index, channel)) = widest(&bins, &boxes) else {
            break;
        };
        let Range { start, end } = boxes[index].clone();
        let part = &mut bins[start..end];
        part.sort_unstable_by_key(|bin| bin.color[channel]);
        let mid = start + median(part);
        boxes[index] = start..mid;
        boxes.push(mid..end);
    }
    boxes.into_iter().map(|range| mean(&bins[range])).collect()
}

fn histogram(samples: &[Pixels<'_>], declared: impl Fn(Rgb) -> bool) -> Vec<Bin> {
    let mut counts = vec![0_u64; 1 << 15];
    for &[r, g, b, _] in samples.iter().flat_map(|pixels| pixels.rgba().as_chunks::<4>().0) {
        let color = Rgb(r, g, b);
        if declared(color) {
            continue;
        }
        let key = usize::from(color.0 >> 3) << 10
            | usize::from(color.1 >> 3) << 5
            | usize::from(color.2 >> 3);
        counts[key] += 1;
    }
    let channel = |key: usize, shift: u32| u8::try_from(key >> shift & 31).unwrap_or(31);
    counts
        .into_iter()
        .enumerate()
        .filter(|&(_, count)| count > 0)
        .map(|(key, count)| Bin {
            color: [channel(key, 10), channel(key, 5), channel(key, 0)],
            count,
        })
        .collect()
}

/// The box to split next and its widest channel: the largest range times population among
/// boxes that can still be split.
fn widest(bins: &[Bin], boxes: &[Range<usize>]) -> Option<(usize, usize)> {
    boxes
        .iter()
        .enumerate()
        .filter(|(_, range)| range.len() >= 2)
        .filter_map(|(index, range)| {
            let part = &bins[range.clone()];
            let spread = |channel: usize| {
                let values = part.iter().map(|bin| bin.color[channel]);
                values.clone().max().unwrap_or(0) - values.min().unwrap_or(0)
            };
            let channel = (0..3).max_by_key(|&channel| spread(channel)).unwrap_or(0);
            let range = u64::from(spread(channel));
            let population: u64 = part.iter().map(|bin| bin.count).sum();
            (range > 0).then_some((range * population, index, channel))
        })
        .max_by_key(|&(score, ..)| score)
        .map(|(_, index, channel)| (index, channel))
}

/// The split point of a sorted box: the first index past half its population, kept off both
/// ends so neither half is empty.
fn median(part: &[Bin]) -> usize {
    let total: u64 = part.iter().map(|bin| bin.count).sum();
    let past_half = part
        .iter()
        .scan(0_u64, |seen, bin| {
            *seen += bin.count;
            Some(*seen * 2 >= total)
        })
        .position(|past| past)
        .map_or(1, |index| index + 1);
    past_half.clamp(1, part.len() - 1)
}

/// The population-weighted mean colour of a box, each bin at its cell's centre.
fn mean(part: &[Bin]) -> Rgb {
    let population: u64 = part.iter().map(|bin| bin.count).sum::<u64>().max(1);
    let channel = |channel: usize| {
        let sum: u64 =
            part.iter().map(|bin| (u64::from(bin.color[channel]) * 8 + 4) * bin.count).sum();
        u8::try_from(sum / population).unwrap_or(u8::MAX)
    };
    Rgb(channel(0), channel(1), channel(2))
}
