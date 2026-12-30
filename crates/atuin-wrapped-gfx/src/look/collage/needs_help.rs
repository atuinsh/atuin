//! Needs help: the White Rabbit raps his watch frantically until its mainspring pops out of the
//! case with a boing; the hands spin on from the start of her window, out of step with each
//! other, and the watch shakes on its chain.

use std::f32::consts::TAU;

use jiff::civil::{Time, time};

use super::assets::Element;
use super::white_rabbit::{Hands, Raps, Rig, WATCH_AT, brass, frame_jitter, minutes};
use super::{CardParams, Cutout, Moment, keyed, stepped};
use crate::look::motion;

/// What the hands start from when she has no window.
const FALLBACK: Time = time(6, 0, 0, 0);
/// Rap after rap, barely a breath between bouts.
const RAPS: Raps = Raps {
    first_s: 0.0,
    count: 6,
    every_s: 0.25,
    bout_s: 1.75,
};
/// Radians the watch jitters by each frame.
const SHAKE: f32 = 0.03;
/// The hands' speeds in turns a second, the hour hand's backwards.
const MINUTE_SPEED: f32 = 1.3;
const HOUR_SPEED: f32 = -0.4;
/// A rough-torn disc behind the watch, in the rabbit's image px across, its tear and its
/// jitter in px.
const DISC_SIZE: f32 = 420.0;
const DISC_TEAR_PX: f32 = 4.0;
const DISC_SHAKE_PX: f32 = 1.5;
/// Where the spring leaves the case, in the watch's image px, and its lean off the case.
const SPRING_ROOT: [f32; 2] = [62.0, 205.0];
const SPRING_LEAN: f32 = -0.8;
/// The spring's foot in its own px, and its length as a share of the watch's height.
const SPRING_FOOT: [f32; 2] = [30.0, 236.0];
const SPRING_SHARE: f32 = 0.6;
/// The spring's length as a share of its own, keyed in seconds after it pops: out, over, back.
const SPRING_KEYS: [(f32, f32); 6] =
    [(0.0, 0.0), (0.15, 1.22), (0.3, 0.82), (0.45, 1.1), (0.6, 0.94), (0.8, 1.0)];
/// When the spring pops, after the rabbit arrives, and its wobble after.
const POP_AT_S: f32 = 0.9;
const WOBBLE: f32 = 0.14;
const WOBBLE_S: f32 = 1.1;

pub(super) fn cutouts(params: &CardParams, m: &Moment) -> Vec<Cutout> {
    let start = params.sleep.map_or(FALLBACK, |window| window.start);
    let rig = Rig::new(m)
        .spanning([WATCH_AT[0] - DISC_SIZE / 2.0, WATCH_AT[0] + DISC_SIZE / 2.0])
        .raps(RAPS)
        .shake(SHAKE);
    let spin = stepped(rig.since_rest().max(0.0));
    let hands = Hands::of_minutes(minutes(start));
    let hands = Hands {
        hour: hands.hour + HOUR_SPEED * spin,
        minute: hands.minute + MINUTE_SPEED * spin,
    };
    let posed = rig.hands(hands).pose();
    let popped = rig.since_rest() - POP_AT_S;
    let length = keyed(popped, &SPRING_KEYS, motion::linear);
    let spring = (length > 0.0).then(|| {
        let [_, wh] = Element::Watch.asset().size;
        let [_, sh] = Element::Spring.asset().size;
        let wobble = WOBBLE * (TAU * stepped(popped.max(0.0)) / WOBBLE_S).sin();
        let inks = &m.inks;
        Cutout::new(Element::Spring, inks)
            .pinned(
                SPRING_FOOT,
                posed.watch.point(SPRING_ROOT),
                posed.watch.turn + SPRING_LEAN + wobble,
                length * SPRING_SHARE * wh * posed.watch.scale / sh,
            )
            .inked(inks.ink, brass())
            .halftone(0.5, 3.0)
            .tone(0.6, 0.0)
            .torn(0.4, 0.8)
    });
    let disc = rig
        .backdrop(rig.at_px(WATCH_AT), DISC_SIZE, m.inks.ink, m.inks.deep)
        .torn(DISC_TEAR_PX, 2.4)
        .moved([DISC_SHAKE_PX * frame_jitter(m.t + 0.5), DISC_SHAKE_PX * frame_jitter(m.t)]);
    let mut pieces = vec![disc];
    pieces.extend(posed.pieces(spring));
    pieces
}
