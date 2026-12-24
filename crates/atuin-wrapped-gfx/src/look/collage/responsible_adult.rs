//! Responsible adult: the White Rabbit's watch steps neatly through her day, an hour a step from
//! the start of her window to its end, and stops there; he gives it one satisfied tap now and
//! then.

use jiff::civil::{Time, time};

use super::white_rabbit::{HOUR_MINUTES, Hands, Raps, Rig, WATCH_AT, minutes};
use super::{CardParams, Cutout, Moment};

/// Her window when she has none: nine to five.
const FALLBACK: [Time; 2] = [time(9, 0, 0, 0), time(17, 0, 0, 0)];
/// The hands step an hour every `HOUR_S`, starting `SWEEP_AT_S` after the rabbit has arrived.
const HOUR_S: f32 = 0.3;
const SWEEP_AT_S: f32 = 0.3;
/// Minutes in a day.
const DAY_MINUTES: f32 = 1440.0;
/// One tap `TAP_AFTER_S` after the hands stop, then one every few seconds.
const TAP_AFTER_S: f32 = 0.3;
const RAPS: Raps = Raps {
    first_s: 0.0,
    count: 1,
    every_s: 0.25,
    bout_s: 3.2,
};
/// A tidy paper disc behind the watch, in the rabbit's image px across.
const DISC_SIZE: f32 = 400.0;

pub(super) fn cutouts(params: &CardParams, m: &Moment) -> Vec<Cutout> {
    let [start, end] = params.sleep.map_or(FALLBACK, |window| [window.start, window.end]);
    let from = minutes(start);
    let day = (minutes(end) - from).rem_euclid(DAY_MINUTES);
    let rig = Rig::new(m).spanning([WATCH_AT[0] - DISC_SIZE / 2.0, WATCH_AT[0] + DISC_SIZE / 2.0]);
    let swept = ((rig.since_rest() - SWEEP_AT_S) / HOUR_S).floor().max(0.0) * HOUR_MINUTES;
    let shown = from + swept.min(day);
    let hours = (day / HOUR_MINUTES).ceil();
    let raps = Raps {
        first_s: SWEEP_AT_S + hours * HOUR_S + TAP_AFTER_S,
        ..RAPS
    };
    let inks = &m.inks;
    let disc = rig.backdrop(rig.at_px(WATCH_AT), DISC_SIZE, inks.deep, inks.light);
    let mut pieces = vec![disc];
    pieces.extend(rig.hands(Hands::of_minutes(shown)).raps(raps).pose().pieces([]));
    pieces
}
