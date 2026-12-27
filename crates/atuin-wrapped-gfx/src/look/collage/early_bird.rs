//! Early bird: dawn on the White Rabbit's watch. An engraved sun climbs from behind a torn paper
//! horizon in stepped moves, and the minute hand steps with it up to the hour her day starts.

use jiff::civil::{Time, time};

use super::assets::Element;
use super::white_rabbit::{Hands, Raps, Rig, brass, dot_px, first_within};
use super::{CardParams, Cutout, Depth, Edge, Moment, entrance, keyed, since_rest};
use crate::look::motion;

/// Dawn, from four to nine, and what the hands show when she has no window.
const DAWN: [Time; 2] = [time(4, 0, 0, 0), time(9, 0, 0, 0)];
const FALLBACK: Time = time(5, 30, 0, 0);
/// The minutes before her start the hands show while the sun is still down.
const CLIMB_MINUTES: f32 = 20.0;
/// Three brisk raps: up and at it.
const RAPS: Raps = Raps {
    first_s: 0.0,
    count: 3,
    every_s: 0.25,
    bout_s: 2.8,
};
/// The sun's size and its middle behind the rabbit, in his image's px.
const SUN_SIZE: f32 = 560.0;
const SUN_X: f32 = 430.0;
/// Where the sun's straight cut stands, in its image's px, and how far below the hill's top, in
/// the hill's px.
const SUN_FOOT: [f32; 2] = [232.0, 262.0];
const SUN_SUNK: f32 = 9.0;
/// The sun's size as a share of its full size, keyed in seconds from the horizon's rest: it
/// climbs from behind the hill in four stepped moves, then holds.
const SUN_KEYS: [(f32, f32); 8] = [
    (0.0, 0.0),
    (0.4, 0.0),
    (0.55, 0.4),
    (0.95, 0.4),
    (1.1, 0.65),
    (1.5, 0.65),
    (1.65, 0.88),
    (2.3, 1.0),
];

pub(super) fn cutouts(params: &CardParams, m: &Moment) -> Vec<Cutout> {
    let start = params.sleep.map_or(FALLBACK, |window| {
        first_within([window.start, window.end], DAWN[0], DAWN[1]).unwrap_or(window.start)
    });
    let [width, _] = m.size;
    let band = m.above().y1;
    let inks = &m.inks;
    let rig = Rig::new(m).spanning([SUN_X - SUN_SIZE / 2.0, SUN_X + SUN_SIZE / 2.0]).raps(RAPS);
    let [hw, hh] = Element::Horizon.asset().size;
    let horizon_scale = 1.04 * width / hw;
    let horizon = Cutout::new(Element::Horizon, inks)
        .pinned([hw / 2.0, hh], [width / 2.0, band - 1.0], 0.0, horizon_scale)
        .inked(inks.deep, inks.light)
        .halftone(1.0, dot_px(rig.scale()))
        .tone(0.0, 0.0)
        .depth(Depth::Back)
        .moved(Edge::Left.offset(m.size, entrance(m, 0.0)));
    let rise = keyed(since_rest(m, 0.0), &SUN_KEYS, motion::out_quad);
    let hill_x = (rig.at_px([SUN_X, 0.0])[0] - horizon.at[0]) / horizon_scale + hw / 2.0;
    let foot = horizon.point([hill_x, hill_top(hill_x) + SUN_SUNK]);
    let sun_scale = SUN_SIZE * rig.scale() / Element::Sun.asset().size[0];
    let sun = Cutout::new(Element::SunRising, inks)
        .pinned(SUN_FOOT, foot, 0.0, rise * sun_scale)
        .inked(inks.ink, brass())
        .tone(1.2, 0.12)
        .depth(Depth::Back);
    let to_go = CLIMB_MINUTES * (1.0 - rise) / 60.0;
    let hands = Hands::at(start);
    let hands = Hands {
        hour: hands.hour - to_go / 12.0,
        minute: hands.minute - to_go,
    };
    let mut pieces = vec![sun, horizon];
    pieces.extend(rig.hands(hands).pose().pieces([]));
    pieces
}

/// The hill's top at `x` in its own px, as the shape draws it.
fn hill_top(x: f32) -> f32 {
    34.0 - 16.0 * (std::f32::consts::PI * x / 1000.0 * 1.3 + 0.4).sin() - 5.0 * (x / 61.0).sin()
}
