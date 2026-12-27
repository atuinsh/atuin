//! Toxic Ex: a couple's photo torn down the middle, a Victorian young woman on the left half and
//! Robonaut 2 on the right. The halves come in whole, snap apart, drift back to almost
//! touching, snap apart again, and then keep drifting apart and back: it's complicated.

use super::assets::Element;
use super::{CardParams, Cutout, Depth, Edge, Moment, entrance, keyed, since_rest, sway};
use crate::look::motion;

/// The halves' size in their px, the bottom of the tear on each, and the photo's whole width
/// once they're joined.
const HALF: [f32; 2] = [382.0, 484.0];
const TEAR_FOOT: [[f32; 2]; 2] = [[366.0, 484.0], [10.0, 484.0]];
const JOINED_W: f32 = 738.0;
/// The photo's height at most as a share of the band above her text, and its width as a share
/// of the render's.
const BAND_SHARE: f32 = 0.84;
const WIDTH_SHARE: f32 = 0.72;
/// Px kept between the photo and her text.
const TEXT_GAP_PX: f32 = 8.0;
/// How far apart, 0 joined to 1 torn apart, keyed in seconds from the halves' rest: whole, snap
/// apart, drift back to almost touching, snap apart again.
const APART_KEYS: [(f32, f32); 7] =
    [(0.0, 0.0), (0.5, 0.0), (0.66, 1.0), (1.5, 1.0), (2.5, 0.08), (3.1, 0.08), (3.26, 1.0)];
/// After the keys, the calm loop: apart between these, over this period.
const CALM_APART: [f32; 2] = [0.3, 1.0];
const CALM_S: f32 = 6.0;
/// At 1 apart: the gap between the halves as a share of the photo's width, and each half's
/// turn away from the other, in radians, about its tear's foot.
const GAP_SHARE: f32 = 0.1;
const TURN: f32 = 0.08;

pub(super) fn cutouts(_params: &CardParams, m: &Moment) -> Vec<Cutout> {
    let [width, _] = m.size;
    let band = m.above().y1;
    let inks = &m.inks;
    let scale = (BAND_SHARE * band / HALF[1]).min(WIDTH_SHARE * width / JOINED_W);
    let apart = apart(since_rest(m, 0.0));
    let foot = [width / 2.0, band - TEXT_GAP_PX];
    let gap = GAP_SHARE * JOINED_W * scale * apart;
    let half = |side: usize| {
        let (element, out) = if side == 0 {
            (Element::PrintHuman, -1.0)
        } else {
            (Element::PrintRobot, 1.0)
        };
        Cutout::new(element, inks)
            .pinned(
                TEAR_FOOT[side],
                [foot[0] + out * gap / 2.0, foot[1]],
                out * TURN * apart,
                scale,
            )
            .depth(Depth::Middle)
    };
    vec![
        half(0).tone(1.7, -0.06).moved(Edge::Left.offset(m.size, entrance(m, 0.0))),
        half(1).tone(1.3, -0.06).moved(Edge::Right.offset(m.size, entrance(m, 0.0))),
    ]
}

/// How far apart the halves are at `rest`, 0 joined to 1 torn apart.
fn apart(rest: f32) -> f32 {
    let last = APART_KEYS[APART_KEYS.len() - 1].0;
    if rest <= last {
        return keyed(rest, &APART_KEYS, motion::out_quad);
    }
    // the calm loop starts from fully apart, at the top of the sine
    let [low, high] = CALM_APART;
    let swing = sway(rest - last, CALM_S, 0.25);
    motion::lerp(low, high, 0.5 + 0.5 * swing)
}
