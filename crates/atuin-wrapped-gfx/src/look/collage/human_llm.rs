//! Human LLM: the Creation of Adam. Adam's hand from Michelangelo's fresco reaches in from the
//! left and Robonaut 2's hand from the right, over her text; their index fingers close in
//! stepped moves to a hair apart, and a small paper starburst pulses in the gap. A torn
//! cloud sits behind each forearm: round lumps for Adam, square steps with circuit traces for
//! the robot.

use super::assets::Element;
use super::{CardParams, Cutout, Depth, Edge, Moment, entrance, keyed, since_rest, sway};
use crate::look::motion;

/// Adam's index fingertip in his image's px, and the middle of his forearm's torn end.
const ADAM_TIP: [f32; 2] = [490.0, 142.0];
const ADAM_END: [f32; 2] = [70.0, 130.0];
/// The robot's index fingertip, and the middle of its sleeve's torn end.
const ROBOT_TIP: [f32; 2] = [40.0, 186.0];
const ROBOT_END: [f32; 2] = [490.0, 300.0];
/// The pair's extent about the fingertips in Adam's image px, as posed: twice the longer arm
/// across, then above and below.
const ACROSS: f32 = 920.0;
const ABOVE: f32 = 178.0;
const BELOW: f32 = 168.0;
/// The robot is drawn this much smaller than Adam: its open palm is the taller.
const ROBOT_SHARE: f32 = 0.8;
/// The pair takes at most this share of the width, and of the band above her text.
const WIDTH_SHARE: f32 = 0.9;
const BAND_SHARE: f32 = 0.94;
/// Each hand's lean, in radians clockwise: the robot points down at Adam, as God does.
const ADAM_TURN: f32 = -0.05;
const ROBOT_TURN: f32 = -0.22;
/// The gap between the fingertips in Adam's image px, keyed in seconds from the hands' rest:
/// four stepped moves in, then a hair apart.
const GAP_KEYS: [(f32, f32); 9] = [
    (0.0, 150.0),
    (0.4, 150.0),
    (0.65, 100.0),
    (1.1, 100.0),
    (1.35, 58.0),
    (1.8, 58.0),
    (2.05, 26.0),
    (2.5, 26.0),
    (2.75, 0.0),
];
/// A hair: the last gap in px, whatever the size.
const HAIR_PX: f32 = 4.0;
/// When the starburst opens, from the hands' rest, and over how long.
const STAR_AT_S: f32 = 2.8;
const STAR_OPEN_S: f32 = 0.3;
/// The starburst's size in Adam's image px, and its slow pulse.
const STAR_SIZE: f32 = 64.0;
const STAR_PULSE: f32 = 0.08;
const STAR_PULSE_S: f32 = 2.4;
/// The hands' calm bob once they hold: px, and its period.
const BOB_PX: f32 = 1.5;
const BOB_S: f32 = 3.6;
/// Each piece's start after the first, in seconds: clouds drop in, then the hands slide in.
const CLOUD_DELAY: [f32; 2] = [0.0, 0.08];
const ADAM_DELAY: f32 = 0.16;
const ROBOT_DELAY: f32 = 0.24;
/// The clouds' width at most as a share of the render's, and how far from the forearm's end
/// their middle sits, as a share of the cloud.
const CLOUD_SHARE: f32 = 0.3;
const CLOUD_OFFSET: [f32; 2] = [0.18, -0.12];
/// Px kept between a cloud and her text, and inside the screen's edges.
const CLOUD_MARGIN_PX: f32 = 10.0;
const CLOUD_EDGE_PX: f32 = 12.0;

pub(super) fn cutouts(_params: &CardParams, m: &Moment) -> Vec<Cutout> {
    let [width, height] = m.size;
    let text = m.clear[0];
    let band = if text.is_empty() {
        height * 0.5
    } else {
        text.y0
    };
    let scale = (WIDTH_SHARE * width / ACROSS).min(BAND_SHARE * band / (ABOVE + BELOW));
    let meet = [width / 2.0, f32::midpoint(band, (ABOVE - BELOW) * scale)];
    let rest = since_rest(m, ROBOT_DELAY);
    let gap = keyed(rest, &GAP_KEYS, motion::out_quad) * scale + HAIR_PX;
    let bob = if rest > GAP_KEYS[GAP_KEYS.len() - 1].0 {
        BOB_PX * sway(rest, BOB_S, 0.0)
    } else {
        0.0
    };
    let inks = &m.inks;
    let adam = |gap: f32| {
        Cutout::new(Element::Adam, inks)
            .pinned(ADAM_TIP, [meet[0] - gap / 2.0, meet[1] + bob], ADAM_TURN, scale)
            .depth(Depth::Front)
            .tone(1.35, 0.06)
    };
    let robot = |gap: f32| {
        Cutout::new(Element::Robot, inks)
            .pinned(
                ROBOT_TIP,
                [meet[0] + gap / 2.0, meet[1] + bob],
                ROBOT_TURN,
                scale * ROBOT_SHARE,
            )
            .depth(Depth::Front)
            .tone(1.7, -0.12)
            .halftone(1.0, (4.5 * scale).clamp(3.0, 5.0))
    };
    // the clouds sit behind where the forearms end up, and hold still as they close in
    let mut pieces = vec![
        cloud(m, Element::Cloud, adam(HAIR_PX).point(ADAM_END), -1.0)
            .inked(inks.ink, inks.light)
            .moved(Edge::Top.offset(m.size, entrance(m, CLOUD_DELAY[0]))),
        cloud(m, Element::CloudCircuit, robot(HAIR_PX).point(ROBOT_END), 1.0)
            .inked(inks.deep.mix(inks.ink, 0.45), inks.deep)
            .halftone(1.0, (7.0 * scale).clamp(4.0, 8.0))
            .tone(0.9, 0.25)
            .moved(Edge::Top.offset(m.size, entrance(m, CLOUD_DELAY[1]))),
        adam(gap).moved(Edge::Left.offset(m.size, entrance(m, ADAM_DELAY))),
        robot(gap).moved(Edge::Right.offset(m.size, entrance(m, ROBOT_DELAY))),
    ];
    let open = motion::out_quad(motion::progress(rest, STAR_AT_S, STAR_OPEN_S));
    if open > 0.0 {
        let pulse = 1.0 + STAR_PULSE * sway(rest - STAR_AT_S, STAR_PULSE_S, 0.0);
        let size = STAR_SIZE * scale * open * pulse;
        let star = Cutout::new(Element::Star, inks)
            .pinned(
                [50.0, 50.0],
                [meet[0], meet[1] + bob],
                0.1 * sway(rest, STAR_PULSE_S * 2.0, 0.0),
                size / 100.0,
            )
            .torn(0.6, 1.0)
            .tone(0.0, 0.0)
            .depth(Depth::Front);
        pieces.push(star);
    }
    pieces
}

/// A cloud behind a forearm's torn end at `end`, on the side `side` (-1 left, 1 right), kept
/// above her text.
fn cloud(m: &Moment, element: Element, end: [f32; 2], side: f32) -> Cutout {
    let [w, h] = element.asset().size;
    let room = m.above().y1 - CLOUD_MARGIN_PX - CLOUD_EDGE_PX;
    let scale = (CLOUD_SHARE * m.size[0] / w).min(room / h);
    let mut at =
        [end[0] + side * CLOUD_OFFSET[0] * w * scale, end[1] + CLOUD_OFFSET[1] * h * scale];
    let text = m.clear[0];
    let half = [w * scale / 2.0, h * scale / 2.0];
    at[0] = at[0].clamp(half[0] + CLOUD_EDGE_PX, m.size[0] - half[0] - CLOUD_EDGE_PX);
    at[1] = at[1].max(half[1] + CLOUD_EDGE_PX);
    let overlaps = !text.is_empty() && at[0] + half[0] > text.x0 && at[0] - half[0] < text.x1;
    if overlaps {
        at[1] = at[1].min(text.y0 - CLOUD_MARGIN_PX - half[1]);
    }
    Cutout::new(element, &m.inks)
        .pinned([w / 2.0, h / 2.0], at, 0.0, scale)
        .depth(Depth::Back)
        .tone(0.0, 0.0)
}
