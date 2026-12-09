//! Night owl: the White Rabbit, wide awake in the small hours, raps his pocket watch in front of
//! a big crescent cut from the full moon; the hands sit at the small hour her window reaches.

use jiff::civil::{Time, time};

use super::assets::Element;
use super::white_rabbit::{Hands, Raps, Rig, dot_px, first_within};
use super::{CardParams, Cutout, Depth, Edge, Moment, entrance, sway};

/// The small hours, from midnight to five, and what the hands show when she has no window.
const SMALL_HOURS: [Time; 2] = [time(0, 0, 0, 0), time(5, 0, 0, 0)];
const FALLBACK: Time = time(3, 0, 0, 0);
/// Two unhurried raps, then a long look: he is up, not late.
const RAPS: Raps = Raps {
    first_s: 0.0,
    count: 2,
    every_s: 0.33,
    bout_s: 3.4,
};
/// The moon's middle behind the rabbit, in his image's px; its size in his px; its lean and
/// rocking in radians.
const MOON_AT: [f32; 2] = [450.0, 215.0];
const MOON_SIZE: f32 = 450.0;
const MOON_TURN: f32 = 2.6;
const MOON_ROCK: f32 = 0.04;
const MOON_ROCK_S: f32 = 7.0;
/// The moon's middle in its image's px.
const MOON_MIDDLE: [f32; 2] = [160.0, 160.0];

pub(super) fn cutouts(params: &CardParams, m: &Moment) -> Vec<Cutout> {
    let shown = params.sleep.map_or(FALLBACK, |window| {
        first_within([window.end, window.start], SMALL_HOURS[0], SMALL_HOURS[1])
            .unwrap_or(window.end)
    });
    let inks = &m.inks;
    let rig = Rig::new(m)
        .spanning([MOON_AT[0] - MOON_SIZE / 2.0, MOON_AT[0] + MOON_SIZE / 2.0])
        .hands(Hands::at(shown))
        .raps(RAPS);
    let moon = Cutout::new(Element::Moon, inks)
        .pinned(
            MOON_MIDDLE,
            rig.at_px(MOON_AT),
            MOON_TURN + MOON_ROCK * sway(m.t, MOON_ROCK_S, 0.0),
            MOON_SIZE * rig.scale() / Element::Moon.asset().size[0],
        )
        .inked(inks.deep, inks.light)
        .tone(1.4, 0.12)
        .halftone(1.0, dot_px(rig.scale()))
        .depth(Depth::Back)
        .moved(Edge::Top.offset(m.size, entrance(m, 0.0)));
    let mut pieces = vec![moon];
    pieces.extend(rig.pose().pieces([]));
    pieces
}
