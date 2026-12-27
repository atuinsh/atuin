//! All hours: the White Rabbit's watch never rests, its hands running round and round, while the
//! engraved sun and the crescent moon wheel over beside him and swap places, again and again.

use std::f32::consts::PI;

use super::assets::Element;
use super::white_rabbit::{Hands, Raps, Rig, brass, dot_px};
use super::{CardParams, Cutout, Depth, Edge, Moment, entrance, since_rest, stepped};
use crate::look::motion;

/// The minute hand's speed in turns a second; the hour hand keeps time with it.
const MINUTE_SPEED: f32 = 0.75;
/// Two raps a bout, as if it might stop.
const RAPS: Raps = Raps {
    first_s: 0.0,
    count: 2,
    every_s: 0.25,
    bout_s: 2.6,
};
/// The wheel's hub behind the rabbit and its reach, in his image's px.
const HUB: [f32; 2] = [600.0, 240.0];
const REACH: f32 = 120.0;
/// The sun's and the moon's sizes in the rabbit's image px.
const SUN_SIZE: f32 = 200.0;
const MOON_SIZE: f32 = 210.0;
/// The sun's and the moon's middles in their images' px.
const SUN_MIDDLE: [f32; 2] = [232.0, 240.0];
const MOON_MIDDLE: [f32; 2] = [160.0, 160.0];
/// The swap: every `SWAP_EVERY_S` the wheel turns half over in `SWAP_S`, stepped.
const SWAP_EVERY_S: f32 = 2.6;
const SWAP_S: f32 = 0.7;
/// The wheel's rest tilt, in radians.
const TILT: f32 = -0.35;

pub(super) fn cutouts(_params: &CardParams, m: &Moment) -> Vec<Cutout> {
    let inks = &m.inks;
    let rig = Rig::new(m)
        .spanning([HUB[0] - REACH - SUN_SIZE / 2.0, HUB[0] + REACH + SUN_SIZE / 2.0])
        .raps(RAPS);
    let minute = MINUTE_SPEED * stepped(rig.since_rest().max(0.0));
    let hands = Hands {
        hour: minute / 12.0,
        minute,
    };
    let turn = TILT + PI * swaps(since_rest(m, 0.0));
    let hub = rig.at_px(HUB);
    let reach = REACH * rig.scale();
    let wheel_in = Edge::Top.offset(m.size, entrance(m, 0.0));
    let end = |side: f32| {
        let (s, c) = turn.sin_cos();
        [hub[0] + side * reach * c + wheel_in[0], hub[1] + side * reach * s + wheel_in[1]]
    };
    let sun = Cutout::new(Element::Sun, inks)
        .pinned(SUN_MIDDLE, end(-1.0), 0.0, SUN_SIZE * rig.scale() / Element::Sun.asset().size[0])
        .inked(inks.ink, brass())
        .tone(1.2, 0.12)
        .depth(Depth::Back);
    let moon = Cutout::new(Element::Moon, inks)
        .pinned(
            MOON_MIDDLE,
            end(1.0),
            -0.35,
            MOON_SIZE * rig.scale() / Element::Moon.asset().size[0],
        )
        .inked(inks.deep, inks.light)
        .tone(1.4, 0.12)
        .halftone(1.0, dot_px(rig.scale()))
        .depth(Depth::Back);
    let mut pieces = vec![sun, moon];
    pieces.extend(rig.hands(hands).pose().pieces([]));
    pieces
}

/// How many half turns the wheel has made `t` seconds after it came to rest, stepped.
fn swaps(t: f32) -> f32 {
    if t < 0.0 {
        return 0.0;
    }
    let done = (t / SWAP_EVERY_S).floor();
    let into = stepped(t - done * SWAP_EVERY_S) - (SWAP_EVERY_S - SWAP_S);
    done + motion::in_out_sine(motion::progress(into, 0.0, SWAP_S))
}
