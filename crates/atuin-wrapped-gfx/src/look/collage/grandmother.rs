//! Grandmother: Robonaut 2, kept warm. A beanie cut from a knitting basket's work in progress,
//! a little ball of the basket's yarn for its pompom, drops onto the robot's dome with a small
//! bounce, and a big ball of the same yarn rolls into the corner under her text and rocks
//! there.

use super::assets::Element;
use super::{
    CardParams, Cutout, Depth, Edge, Moment, SPILL_PX, Side, entrance, fit, keyed, since_rest, sway,
};
use crate::look::motion;

/// The bust's height as a share of the band above her text, and at most this share of the
/// width; its bottom edge's middle, its dome's width and where the hat's brim sits, in its px.
const BUST_SHARE: f32 = 0.7;
const BUST_WIDTH_SHARE: f32 = 0.5;
const BUST_BOTTOM: [f32; 2] = [256.0, 304.0];
const HEAD_W: f32 = 154.0;
const BROW: [f32; 2] = [256.0, 72.0];
/// The middle of the brim's bottom edge and its width, in the hat's px; the brim is drawn this
/// much wider than the dome, and leans this far, in radians clockwise.
const BRIM: [f32; 2] = [140.0, 232.0];
const BRIM_W: f32 = 232.0;
const HAT_SHARE: f32 = 1.14;
const HAT_TURN: f32 = -0.08;
/// The top of the hat's dome in its px, where the pompom sits; the pompom's width against the
/// brim's.
const CROWN: [f32; 2] = [140.0, 30.0];
const POMPOM_SHARE: f32 = 0.42;
/// The hat's height above its rest in px, keyed in seconds from its landing: a small bounce.
const HAT_KEYS: [(f32, f32); 4] = [(0.0, 0.0), (0.12, -9.0), (0.24, 0.0), (0.32, -2.0)];
/// The yarn's middle bottom in its px; its size as a share of the corner under her text, left
/// of her prompt, and its x as a share of the corner's width.
const YARN_FOOT: [f32; 2] = [132.0, 180.0];
const YARN_SHARE: f32 = 0.66;
const YARN_X: f32 = 0.5;
/// The yarn's rock once it rests: radians and period.
const YARN_ROCK: f32 = 0.05;
const YARN_ROCK_S: f32 = 3.4;
/// Each piece's start after the first, in seconds: the robot rises, the yarn rolls in, the hat
/// drops.
const BUST_DELAY: f32 = 0.0;
const YARN_DELAY: f32 = 0.12;
const HAT_DELAY: f32 = 0.4;

pub(super) fn cutouts(_params: &CardParams, m: &Moment) -> Vec<Cutout> {
    let [width, _] = m.size;
    let band = m.above().y1;
    let inks = &m.inks;
    // her text hides the bust's cut bottom edge
    let scale = (BUST_SHARE * band / BUST_BOTTOM[1])
        .min(BUST_WIDTH_SHARE * width / 512.0)
        .min(m.widest_on_text(512.0, SPILL_PX));
    let bust = Cutout::new(Element::Bust, inks)
        .pinned(BUST_BOTTOM, [width / 2.0, band - 1.0], 0.0, scale)
        .depth(Depth::Middle)
        .tone(1.2, -0.1);
    let bounce = keyed(since_rest(m, HAT_DELAY), &HAT_KEYS, motion::out_quad);
    let brow = bust.point(BROW);
    let hat = Cutout::new(Element::KnitHat, inks)
        .pinned(BRIM, [brow[0], brow[1] + bounce], HAT_TURN, HAT_SHARE * HEAD_W * scale / BRIM_W)
        .depth(Depth::Front)
        .tone(1.5, 0.12);
    let [yarn_w, yarn_h] = Element::Yarn.asset().size;
    let pompom = Cutout::new(Element::Yarn, inks)
        .pinned(
            [yarn_w / 2.0, yarn_h * 0.62],
            hat.point(CROWN),
            HAT_TURN,
            POMPOM_SHARE * BRIM_W * hat.scale / yarn_w,
        )
        .depth(Depth::Front)
        .tone(1.3, 0.05);
    let corner = m.corner(Side::Left);
    let yarn_scale = YARN_SHARE * fit([yarn_w, yarn_h], [corner.width(), corner.height()]);
    let foot = [corner.x0 + YARN_X * corner.width(), corner.y1 - 0.06 * corner.height()];
    let rock = YARN_ROCK * sway(since_rest(m, YARN_DELAY).max(0.0), YARN_ROCK_S, 0.0);
    let yarn = Cutout::new(Element::Yarn, inks)
        .pinned(YARN_FOOT, foot, rock, yarn_scale)
        .depth(Depth::Front)
        .tone(1.3, 0.05);
    let drop = Edge::Top.offset(m.size, entrance(m, HAT_DELAY));
    // the robot rises from behind her text, which hides it until it clears the text's top
    let rise = [0.0, BUST_BOTTOM[1] * scale * entrance(m, BUST_DELAY)];
    vec![
        bust.moved(rise),
        yarn.moved(Edge::Left.offset(m.size, entrance(m, YARN_DELAY))),
        hat.moved(drop),
        pompom.moved(drop),
    ]
}
