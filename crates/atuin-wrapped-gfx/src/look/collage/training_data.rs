//! Training data: Elektro's head, Westinghouse's 1939 robot, drops in over her text and eats
//! her commands: paper strips, each a printed line with a stamped tick, are pushed in from the right
//! in stop-motion steps, and his jaw drops and chews as each one goes into his mouth. The strips
//! pass behind his head over the mouth's dark inside, so the open mouth is the only place they
//! show.

use atuin_wrapped_film::wire::Rgb;

use super::assets::Element;
use super::{CardParams, Cutout, Depth, Edge, Moment, SPILL_PX, entrance, since_rest};
use crate::look::motion;
use crate::spec::Lin;

/// The head's silhouette in its image's px: left, top, right, bottom.
const HEAD_BOX: [f32; 4] = [43.0, 33.0, 381.0, 426.0];
/// Where the jaw's image sits in the head's, and the mouth: the upper lip's right corner, and
/// the slope of the lips in radians clockwise.
const JAW_AT: [f32; 2] = [204.0, 274.0];
const MOUTH: [f32; 2] = [341.0, 290.0];
/// The jaw's left edge and its lowest point, in its px.
const JAW_EDGE: [f32; 2] = [5.0, 147.5];
const LIPS_TURN: f32 = 0.04;
/// The mouth's inside in the head's image px: its middle and its width, filling the jaw's
/// notch from the upper lip down.
const INSIDE_AT: [f32; 2] = [275.0, 326.0];
const INSIDE_W: f32 = 128.0;
/// The head's height as a share of the band over her text, the margin over her text as a share
/// of the band, and px kept under the screen's top.
const HEAD_BAND_SHARE: f32 = 1.0;
const FLOOR_SHARE: f32 = 0.05;
const EDGE_PX: f32 = 12.0;
/// The mouth's x as a share of the screen's width.
const MOUTH_X_SHARE: f32 = 0.42;
/// How far the jaw drops open in head px, and how much of that a chew closes.
const JAW_OPEN: f32 = 52.0;
const CHEW_SHARE: f32 = 0.55;
/// A strip's height in head px; its length follows its image's 6:1.
const STRIP_H: f32 = 42.0;
/// The strip image's px: its view box, and where its printed lines and tick sit.
const STRIP_SIZE: [f32; 2] = [240.0, 40.0];
const LINES: [([f32; 2], f32); 2] = [([18.0, 14.0], 1.15), ([18.0, 27.0], 0.8)];
const TICK_AT: [f32; 2] = [200.0, 20.0];
/// The gap between strips, in strip lengths; at most this many strips show.
const GAP_SHARE: f32 = 0.3;
const STRIPS_MAX: u8 = 5;
/// Seconds after the head that the strips slide in.
const STRIPS_DELAY: f32 = 0.15;
/// The feed: seconds from the head's rest to its first push, between pushes, and of a push;
/// two pushes move a strip on by its length and the gap.
const FEED_AT_S: f32 = 0.5;
const PUSH_EVERY_S: f32 = 0.75;
const PUSH_S: f32 = 0.25;
/// The red of the stamp.
const STAMP: u32 = 0x00c2_2b2b;

pub(super) fn cutouts(_params: &CardParams, m: &Moment) -> Vec<Cutout> {
    let [width, _] = m.size;
    // the top of her text holds still as her lines land, and her prompt is never above it
    let floor = m.text().y0 - FLOOR_SHARE * (m.text().y0 - EDGE_PX);
    let mouth_x = MOUTH_X_SHARE * width;
    let floor = floor.min(jaw_floor(m, mouth_x));
    let band = floor - EDGE_PX;
    let scale = HEAD_BAND_SHARE * band / (HEAD_BOX[3] - HEAD_BOX[1]);
    let head_at = [mouth_x - (MOUTH[0] - HEAD_BOX[0]) * scale, floor];
    let inks = &m.inks;
    let rise = Edge::Top.offset(m.size, entrance(m, 0.0));
    let head = Cutout::new(Element::ElektroHead, inks)
        .pinned([HEAD_BOX[0], HEAD_BOX[3]], head_at, 0.0, scale)
        .depth(Depth::Front)
        .tone(1.5, -0.04)
        .halftone(1.0, (7.0 * scale).clamp(3.0, 5.0));
    let rest = since_rest(m, 0.0);
    let pushes = pushes(rest);
    let open = JAW_OPEN * jaw(pushes);
    let jaw_at = head.point(JAW_AT);
    // the jaw's photo is the lip's flat grey, so it is lifted to the lit face's tone
    let jaw = Cutout::new(Element::ElektroJaw, inks)
        .pinned([0.0, 0.0], [jaw_at[0], jaw_at[1] + open * scale], 0.0, scale)
        .depth(Depth::Front)
        .tone(1.3, 0.2)
        .halftone(1.0, (7.0 * scale).clamp(3.0, 5.0));
    let [sheet_w, sheet_h] = Element::Sheet.asset().size;
    let inside = Cutout::new(Element::Sheet, inks)
        .pinned(
            [sheet_w / 2.0, sheet_h / 2.0],
            head.point(INSIDE_AT),
            0.0,
            INSIDE_W * scale / sheet_w,
        )
        .inked(inks.ink, inks.ink)
        .tone(0.0, 0.0)
        .torn(0.0, 0.0)
        .depth(Depth::Back);
    let mouth = head.point([MOUTH[0], MOUTH[1] + open / 2.0]);
    let mut pieces = vec![inside.moved(rise), head.moved(rise), jaw.moved(rise)];
    let strip_scale = STRIP_H * scale / STRIP_SIZE[1];
    let pitch = STRIP_SIZE[0] * strip_scale * (1.0 + GAP_SHARE);
    let stamp = Lin::from_srgb(Rgb::hex(STAMP));
    let along = super::turned([1.0, 0.0], LIPS_TURN);
    let slide = Edge::Right.offset(m.size, entrance(m, STRIPS_DELAY));
    // strip `k`'s left end starts `k + 1` pitches right of the mouth and moves half a pitch a
    // push; it is eaten once its right end passes the mouth
    let eaten = (pushes / 2.0).floor();
    for j in 0_u8..STRIPS_MAX {
        let k = eaten + f32::from(j) - 1.0;
        let s = (k + 1.0) * pitch - pushes * pitch / 2.0;
        if s > width - mouth[0] {
            break;
        }
        if k < 0.0 || s + STRIP_SIZE[0] * strip_scale < 0.0 {
            continue;
        }
        let at = [mouth[0] + along[0] * s + slide[0], mouth[1] + along[1] * s];
        let strip = Cutout::new(Element::Strip, inks)
            .pinned([0.0, STRIP_SIZE[1] / 2.0], at, LIPS_TURN, strip_scale)
            .depth(Depth::Middle)
            .tone(0.12, 0.0)
            .torn(0.8, 1.0);
        pieces.push(strip);
        // each strip's own command: its lines' lengths wander by its number
        let wander = 0.8 + 0.4 * (k * 0.618).fract();
        for (pin, length) in LINES {
            pieces.push(
                Cutout::new(Element::PrintedLine, inks)
                    .pinned([0.0, 5.0], strip.point(pin), LIPS_TURN, strip_scale * length * wander)
                    .inked(inks.ink, inks.ink)
                    .depth(Depth::Middle)
                    .tone(0.0, 0.0)
                    .torn(0.0, 0.0),
            );
        }
        pieces.push(
            Cutout::new(Element::Tick, inks)
                .pinned([30.0, 25.0], strip.point(TICK_AT), LIPS_TURN - 0.2, strip_scale * 0.5)
                .inked(stamp, stamp)
                .depth(Depth::Middle)
                .tone(0.0, 0.0)
                .torn(0.4, 0.0),
        );
    }
    pieces
}

/// The lowest the head's bottom stands, its mouth at `mouth_x`, for its open jaw to clear her
/// text, or to tuck under its top inside its clear rect, which then hides the jaw's bottom.
fn jaw_floor(m: &Moment, mouth_x: f32) -> f32 {
    let text = m.text();
    // the head's scale per px of the band, and the open jaw's reach left of the mouth and under
    // the head, in head px
    let per_px = HEAD_BAND_SHARE / (HEAD_BOX[3] - HEAD_BOX[1]);
    let left = MOUTH[0] - JAW_AT[0] - JAW_EDGE[0];
    let under = JAW_AT[1] + JAW_EDGE[1] + JAW_OPEN - HEAD_BOX[3];
    let clear = (text.y0 - SPILL_PX + under * per_px * EDGE_PX) / (1.0 + under * per_px);
    let inside = EDGE_PX + (mouth_x - text.x0 - SPILL_PX) / (left * per_px);
    clear.max(inside)
}

/// Pushes done at `rest` seconds from the head's rest, each eased in over `PUSH_S`.
fn pushes(rest: f32) -> f32 {
    let since = rest - FEED_AT_S;
    if since < 0.0 {
        return 0.0;
    }
    let done = (since / PUSH_EVERY_S).floor();
    done + motion::out_quad(motion::progress(since - done * PUSH_EVERY_S, 0.0, PUSH_S))
}

/// How far open the jaw is, 0 to 1: shut until the first strip nears, then open, closing a
/// little after each push as it chews.
fn jaw(pushes: f32) -> f32 {
    let opening = motion::out_quad(motion::progress(pushes, 0.6, 0.4));
    let chew = 1.0 - (pushes.fract() * std::f32::consts::PI).sin().abs();
    opening * (1.0 - CHEW_SHARE * chew * motion::progress(pushes, 1.0, 0.01))
}
