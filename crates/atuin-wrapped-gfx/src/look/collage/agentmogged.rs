//! Agentmogged: a 1910s typist sits at her Underwood under her text while Elektro, Westinghouse's
//! 1939 robot, drops in head after head beside her until the stack towers over her. Where the
//! screen leaves a column beside her text the stack climbs it to the top; otherwise it stays in
//! the band under the text.

use super::assets::Element;
use super::{CardParams, Cutout, Depth, Edge, Moment, entrance, since_rest, sway};
use crate::look::motion;

/// The typist's silhouette in her image's px: left, top, right, bottom.
const TYPIST_BOX: [f32; 4] = [8.0, 10.0, 460.0, 495.0];
/// Elektro's head's silhouette in its image's px, and how much of the head below rests on.
const HEAD_BOX: [f32; 4] = [43.0, 33.0, 381.0, 426.0];
const HEAD_REST_SHARE: f32 = 0.93;
/// The typist's height as a share of the band under the text, and a head's width at most as a
/// share of her height, when the stack climbs a column.
const TYPIST_BAND_SHARE: f32 = 0.85;
const HEAD_TYPIST_SHARE: f32 = 0.62;
/// The typist's and a head's height as shares of the band, when the stack stays in it.
const BAND_TYPIST_SHARE: f32 = 0.5;
const BAND_HEAD_SHARE: f32 = 0.36;
/// The share of the width her text's clear rect is taken to reach at least: her widest line
/// may land after the stack has started.
const TEXT_RIGHT_SHARE: f32 = 0.86;
/// Px between the typist and the stack, and kept inside the screen's edges.
const GAP_PX: f32 = 10.0;
const EDGE_PX: f32 = 22.0;
/// The stack has at least this many heads, and at most.
const HEADS_MIN: u8 = 2;
const HEADS_MAX: u8 = 7;
/// Seconds from the typist's rest to the first head's landing, between landings, and of a fall.
const FIRST_HEAD_S: f32 = 0.25;
const HEAD_EVERY_S: f32 = 0.42;
const FALL_S: f32 = 0.34;
/// A landing's bounce in px of the head's height, and how long it lasts.
const BOUNCE_SHARE: f32 = 0.06;
const BOUNCE_S: f32 = 0.17;
/// Each head's lean and its sideways nudge, at most, in radians and head widths.
const LEAN: f32 = 0.07;
const NUDGE_SHARE: f32 = 0.05;
/// The settled stack's wobble: radians per head up the stack, and its period.
const WOBBLE: f32 = 0.006;
const WOBBLE_S: f32 = 3.4;

pub(super) fn cutouts(_params: &CardParams, m: &Moment) -> Vec<Cutout> {
    let on_bottom = Scene::of(m, m.size[1]);
    let floor = m.floor(on_bottom.span());
    let scene = if floor < m.size[1] {
        Scene::of(m, floor)
    } else {
        on_bottom
    };
    let inks = &m.inks;
    let typist = Cutout::new(Element::Typist, inks)
        .pinned(
            [TYPIST_BOX[2], TYPIST_BOX[3]],
            [scene.typist_right, floor],
            0.0,
            scene.typist_scale,
        )
        .depth(Depth::Front)
        .tone(1.25, 0.04)
        .moved(Edge::Left.offset(m.size, entrance(m, 0.0)));
    let rest = since_rest(m, 0.0);
    let head_rest = HEAD_REST_SHARE * scene.head_scale * (HEAD_BOX[3] - HEAD_BOX[1]);
    let mut pieces = vec![typist];
    for index in 0..HEADS_MAX {
        let bottom = floor - head_rest * f32::from(index);
        let fits = bottom - head_rest >= scene.ceiling;
        let landed = FIRST_HEAD_S + HEAD_EVERY_S * f32::from(index);
        let fall = motion::progress(rest, landed - FALL_S, FALL_S);
        if (index >= HEADS_MIN && !fits) || fall <= 0.0 {
            break;
        }
        let (lean, nudge) = jitter(index);
        let drop = (1.0 - fall * fall) * bottom;
        let bounce = if fall < 1.0 {
            0.0
        } else {
            BOUNCE_SHARE * head_rest * (1.0 - motion::progress(rest, landed, BOUNCE_S))
        };
        let wobble = WOBBLE * f32::from(index) * sway(rest, WOBBLE_S, 0.0);
        let at = [scene.stack_x + nudge * scene.head_w(), bottom - drop - bounce];
        pieces.push(
            Cutout::new(Element::Elektro, inks)
                .pinned(
                    [f32::midpoint(HEAD_BOX[0], HEAD_BOX[2]), HEAD_BOX[3]],
                    at,
                    lean + wobble,
                    scene.head_scale,
                )
                .depth(Depth::Middle)
                .tone(1.5, -0.04)
                .halftone(1.0, (6.0 * scene.head_scale).clamp(3.0, 4.5)),
        );
    }
    pieces
}

/// Where the typist and the stack stand over a floor.
struct Scene {
    typist_scale: f32,
    typist_right: f32,
    head_scale: f32,
    stack_x: f32,
    /// The stack's top may reach this far up.
    ceiling: f32,
}

impl Scene {
    fn of(m: &Moment, floor: f32) -> Self {
        let [width, _] = m.size;
        let top = m.below().y0;
        let band = floor - top;
        let [head_box_w, head_box_h] = [HEAD_BOX[2] - HEAD_BOX[0], HEAD_BOX[3] - HEAD_BOX[1]];
        // the stack climbs the column beside her text when a head fits it, else stays under it
        let column = width - m.text().x1.max(TEXT_RIGHT_SHARE * width) - 2.0 * EDGE_PX;
        let climbs = column >= BAND_HEAD_SHARE * band * head_box_w / head_box_h;
        let (typist_h, head_scale) = if climbs {
            let typist_h = TYPIST_BAND_SHARE * band;
            (typist_h, column.min(HEAD_TYPIST_SHARE * typist_h) / head_box_w)
        } else {
            (BAND_TYPIST_SHARE * band, BAND_HEAD_SHARE * band / head_box_h)
        };
        let typist_scale = typist_h / (TYPIST_BOX[3] - TYPIST_BOX[1]);
        let typist_w = typist_scale * (TYPIST_BOX[2] - TYPIST_BOX[0]);
        let head_w = head_scale * head_box_w;
        let (stack_x, ceiling) = if climbs {
            (width - EDGE_PX - column / 2.0, EDGE_PX)
        } else {
            let left = (width - typist_w - GAP_PX - head_w) / 2.0;
            (left + typist_w + GAP_PX + head_w / 2.0, top)
        };
        Self {
            typist_scale,
            typist_right: stack_x - head_w / 2.0 - GAP_PX,
            head_scale,
            stack_x,
            ceiling,
        }
    }

    fn head_w(&self) -> f32 {
        self.head_scale * (HEAD_BOX[2] - HEAD_BOX[0])
    }

    /// From the typist's left to the stack's right.
    fn span(&self) -> [f32; 2] {
        let typist_w = self.typist_scale * (TYPIST_BOX[2] - TYPIST_BOX[0]);
        [self.typist_right - typist_w, self.stack_x + self.head_w() / 2.0]
    }
}

/// A head's own lean and sideways nudge, the same on every run.
fn jitter(index: u8) -> (f32, f32) {
    let seed = u32::from(index);
    let lean = LEAN * (2.0 * motion::unit_hash(seed) - 1.0);
    let nudge = NUDGE_SHARE * (2.0 * motion::unit_hash(seed.wrapping_add(97)) - 1.0);
    (lean, nudge)
}
