//! Symbiosis: a handshake inside a Venn diagram. One NASA photo of an astronaut shaking hands
//! with Robonaut 2 is cut in two along the clasp; R2's half slides in from the left and the
//! astronaut's from the right, over two paper discs, and they close in stepped moves until the
//! photo is whole again. Then they shake, three pumps about the clasp, and hold.

use super::assets::Element;
use super::{CardParams, Cutout, Depth, Edge, Moment, entrance, keyed, since_rest, sway};
use crate::look::motion;

/// The clasp in each half's image px: both halves are cut from one photo at the same scale,
/// so pinning them here at the same place, turn and scale puts the photo back together.
const ROBOT_CLASP: [f32; 2] = [433.0, 165.4];
const HUMAN_CLASP: [f32; 2] = [63.7, 219.4];
/// The pair's extent about the clasp in R2's image px when whole: left and right, then above
/// and below.
const LEFT: f32 = 433.0;
const RIGHT: f32 = 201.0;
const ABOVE: f32 = 214.0;
const BELOW: f32 = 115.0;
/// The pair takes at most this share of the width, and of the band above her text.
const WIDTH_SHARE: f32 = 0.8;
const BAND_SHARE: f32 = 0.9;
/// The halves' gap in R2's image px, keyed in seconds from the astronaut's rest: two stepped
/// moves in, then whole.
const GAP_KEYS: [(f32, f32); 5] =
    [(0.0, 130.0), (0.3, 130.0), (0.55, 60.0), (0.9, 60.0), (1.1, 0.0)];
/// The shake: the clasp's drop in R2's image px, keyed in seconds from the astronaut's rest.
const SHAKE_KEYS: [(f32, f32); 8] = [
    (1.35, 0.0),
    (1.55, 16.0),
    (1.75, -8.0),
    (1.95, 13.0),
    (2.15, -5.0),
    (2.35, 7.0),
    (2.55, 0.0),
    (2.7, 0.0),
];
/// How far the pair tips per px of drop, in radians: a wrist, not a lift.
const SHAKE_TURN: f32 = 0.0035;
/// The pair's calm bob once it holds: px, and its period.
const BOB_PX: f32 = 1.5;
const BOB_S: f32 = 3.6;
/// Each piece's start after the first, in seconds: the discs drop in, then the halves slide in.
const DISC_DELAY: [f32; 2] = [0.0, 0.08];
const ROBOT_DELAY: f32 = 0.16;
const HUMAN_DELAY: f32 = 0.24;
/// The discs' radius as a share of the band, at most this share of the width, and how far
/// apart their centres sit in radii.
const DISC_BAND_SHARE: f32 = 0.47;
const DISC_WIDTH_SHARE: f32 = 0.24;
const DISC_APART: f32 = 1.15;
/// Px kept between the discs and her text, and the screen's top.
const DISC_MARGIN_PX: f32 = 12.0;

pub(super) fn cutouts(_params: &CardParams, m: &Moment) -> Vec<Cutout> {
    let [width, _] = m.size;
    let band = m.above().y1;
    let scale = (WIDTH_SHARE * width / (LEFT + RIGHT)).min(BAND_SHARE * band / (ABOVE + BELOW));
    let clasp =
        [width / 2.0 + (LEFT - RIGHT) / 2.0 * scale, f32::midpoint(band, (ABOVE - BELOW) * scale)];
    let rest = since_rest(m, HUMAN_DELAY);
    let gap = keyed(rest, &GAP_KEYS, motion::out_quad) * scale;
    let drop = keyed(rest, &SHAKE_KEYS, motion::in_out_sine);
    let bob = if rest > SHAKE_KEYS[SHAKE_KEYS.len() - 1].0 {
        BOB_PX * sway(rest, BOB_S, 0.0)
    } else {
        0.0
    };
    let held = [clasp[0], clasp[1] + drop * scale + bob];
    let turn = SHAKE_TURN * drop;
    let inks = &m.inks;
    let robot = Cutout::new(Element::ShakeRobot, inks)
        .pinned(ROBOT_CLASP, [held[0] - gap / 2.0, held[1]], turn, scale)
        .depth(Depth::Front)
        .tone(1.5, -0.18)
        .halftone(1.0, (5.0 * scale).clamp(3.0, 5.0))
        .moved(Edge::Left.offset(m.size, entrance(m, ROBOT_DELAY)));
    let human = Cutout::new(Element::ShakeHuman, inks)
        .pinned(HUMAN_CLASP, [held[0] + gap / 2.0, held[1]], turn, scale)
        .depth(Depth::Front)
        .tone(1.55, -0.06)
        .moved(Edge::Right.offset(m.size, entrance(m, HUMAN_DELAY)));
    let [robot_disc, human_disc] = discs(m, clasp, band);
    vec![
        robot_disc
            .inked(inks.deep.mix(inks.ink, 0.35), inks.deep)
            .halftone(1.0, (7.0 * scale).clamp(4.0, 8.0))
            .tone(0.9, 0.25)
            .moved(Edge::Top.offset(m.size, entrance(m, DISC_DELAY[0]))),
        human_disc
            .inked(inks.ink, inks.light)
            .moved(Edge::Top.offset(m.size, entrance(m, DISC_DELAY[1]))),
        robot,
        human,
    ]
}

/// The Venn diagram's two discs behind the clasp, R2's on the left, kept above her text.
fn discs(m: &Moment, clasp: [f32; 2], band: f32) -> [Cutout; 2] {
    let [w, _] = Element::Disc.asset().size;
    let radius =
        (DISC_BAND_SHARE * band).min(DISC_WIDTH_SHARE * m.size[0]).min(band / 2.0 - DISC_MARGIN_PX);
    // the text wins over the top when a tiny render has room for neither
    let y = clasp[1].max(DISC_MARGIN_PX + radius).min(band - DISC_MARGIN_PX - radius);
    let apart = DISC_APART * radius / 2.0;
    [-1.0, 1.0].map(|side| {
        Cutout::new(Element::Disc, &m.inks)
            .pinned([w / 2.0, w / 2.0], [clasp[0] + side * apart, y], 0.0, 2.0 * radius / w)
            .depth(Depth::Back)
            .tone(0.0, 0.0)
    })
}
