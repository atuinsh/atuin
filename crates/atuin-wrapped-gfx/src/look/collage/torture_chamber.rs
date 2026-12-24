//! Torture Chamber: an interrogation. Robonaut 2 sits under a bare lamp in its cone of light
//! over her text, while shout balloons full of `#*!` jab in from both bottom corners of the
//! card, from whoever is yelling off it; the robot flinches at each one and the lamp keeps
//! swinging.

use super::assets::Element;
use super::{
    CardParams, Cutout, Depth, Edge, Moment, SPILL_PX, Side, entrance, keyed, since_rest, sway,
};
use crate::look::motion;

/// The bust's height as a share of the band above her text, and at most this share of the
/// width.
const BUST_SHARE: f32 = 0.8;
const BUST_WIDTH_SHARE: f32 = 0.5;
/// The top of the robot's dome and the middle of its bottom edge, in the bust's px.
const BUST_TOP: [f32; 2] = [256.0, 3.0];
const BUST_BOTTOM: [f32; 2] = [256.0, 304.0];
/// The dome's width in the bust's px: the shade is drawn this much of it.
const HEAD_W: f32 = 154.0;
const SHADE_SHARE: f32 = 0.8;
/// The shade's rim, the middle of its bottom in the lamp's px, and its width.
const SHADE_RIM: [f32; 2] = [60.0, 862.0];
const SHADE_W: f32 = 108.0;
/// Px between the shade's rim and the dome, as a share of the bust's height.
const LAMP_GAP: f32 = 0.05;
/// The light's top edge, its middle and its width, in its px. Its image runs 20 of its px past
/// the bust's bottom while the lamp hangs still, so through the widest swing its end stays on
/// her text's clear rect, under the bust.
const LIGHT_TOP: [f32; 2] = [200.0, 0.0];
const LIGHT_TOP_W: f32 = 100.0;
/// The lamp's swing in radians: as it lands, and once it settles; the settling's length and the
/// swing's period.
const SWING_LANDING: f32 = 0.1;
const SWING_CALM: f32 = 0.035;
const SWING_SETTLE_S: f32 = 4.0;
const SWING_S: f32 = 2.8;
/// A balloon's tail tip and its body's middle, in its px, for the left and the right one.
const TAIL: [[f32; 2]; 2] = [[6.0, 146.0], [234.0, 146.0]];
const BODY: [[f32; 2]; 2] = [[124.0, 66.0], [116.0, 66.0]];
const BALLOON_W: f32 = 240.0;
const BALLOON_H: f32 = 150.0;
/// A balloon's width at most, as a share of its corner under her text, its height at most as a
/// share of the corner's, and its width at most in px.
const BALLOON_SHARE: f32 = 0.8;
const BALLOON_HEIGHT_SHARE: f32 = 0.78;
const BALLOON_MAX_PX: f32 = 360.0;
/// Where a balloon's tail tip sits: px in from the side and up from the bottom, then up as a
/// share of the band under her text, for the left and the right one.
const TAIL_IN_PX: f32 = 6.0;
const TAIL_UP_PX: f32 = 10.0;
const TAIL_UP_SHARE: [f32; 2] = [0.02, 0.14];
/// The grawlix's width as a share of the balloon's.
const GRAWLIX_SHARE: f32 = 0.5;
/// Seconds after the robot rests that each balloon jabs in, how long that takes, and the
/// seconds between jabs in the calm loop.
const JAB_AT_S: [f32; 2] = [0.25, 1.0];
const JAB_IN_S: f32 = 0.18;
const JAB_EVERY_S: f32 = 3.0;
/// A calm-loop jab: px it pushes in and its length.
const JAB_PX: f32 = 14.0;
const JAB_S: f32 = 0.34;
/// The robot's flinch at each jab: px and radians, over this long.
const FLINCH_PX: f32 = 5.0;
const FLINCH_TURN: f32 = 0.035;
const FLINCH_S: f32 = 0.34;
/// The lamp's light after it lands, in seconds from its rest: on, a flicker off, on for good.
const LIGHT_KEYS: [(f32, f32); 4] = [(0.15, 0.0), (0.16, 1.0), (0.3, 0.0), (0.4, 1.0)];
/// Each piece's start after the first, in seconds: the lamp drops, the robot rises.
const LAMP_DELAY: f32 = 0.0;
const BUST_DELAY: f32 = 0.1;

pub(super) fn cutouts(_params: &CardParams, m: &Moment) -> Vec<Cutout> {
    let [width, _] = m.size;
    let band = m.above().y1;
    let inks = &m.inks;
    let tall = BUST_SHARE * band / BUST_BOTTOM[1];
    // her text hides the bust's cut bottom edge, as it flinches too
    let on_text = m.widest_on_text(512.0, SPILL_PX + FLINCH_PX);
    let scale = tall.min(BUST_WIDTH_SHARE * width / 512.0).min(on_text);
    let rest = since_rest(m, BUST_DELAY);
    let flinch = flinch(rest);
    let bust = Cutout::new(Element::Bust, inks)
        .pinned(BUST_BOTTOM, [width / 2.0 + flinch[0], band - 1.0], flinch[1], scale)
        .depth(Depth::Middle)
        .tone(1.2, -0.1);
    let dome = bust.point(BUST_TOP);
    let lamp_scale = SHADE_SHARE * HEAD_W * scale / SHADE_W;
    let rim_y = dome[1] - LAMP_GAP * BUST_BOTTOM[1] * scale;
    let lamp_rest = since_rest(m, LAMP_DELAY);
    // a bust kept smaller than the band allows hangs under a longer cord, which swings through
    // a smaller angle so its light sweeps no further across the bust
    let swing = swing(lamp_rest) * (scale / tall).min(1.0);
    let pivot = [SHADE_RIM[0], SHADE_RIM[1] - rim_y / lamp_scale];
    let drop = Edge::Top.offset(m.size, entrance(m, LAMP_DELAY));
    let lamp = Cutout::new(Element::Lamp, inks)
        .pinned(pivot, [width / 2.0, 0.0], swing, lamp_scale)
        .inked(inks.ink, inks.ink)
        .tone(0.0, 0.0)
        .torn(0.6, 0.0)
        .depth(Depth::Middle);
    let on = keyed(lamp_rest, &LIGHT_KEYS, f32::round);
    let light = Cutout::new(Element::LampLight, inks)
        .pinned(LIGHT_TOP, lamp.point(SHADE_RIM), swing, SHADE_W * lamp_scale / LIGHT_TOP_W)
        .inked(inks.ink, inks.light)
        .tone(0.0, 0.0)
        .depth(Depth::Back);
    // the robot rises from behind her text, which hides it until it clears the text's top
    let rise = [0.0, BUST_BOTTOM[1] * scale * entrance(m, BUST_DELAY)];
    let mut pieces = vec![lamp.moved(drop), bust.moved(rise)];
    if on > 0.0 {
        pieces.insert(0, light);
    }
    let corners = [Side::Left, Side::Right].map(|side| m.corner(side));
    let room = corners.map(|corner| [corner.width(), corner.height()]);
    let balloon_scale = (BALLOON_SHARE * room[0][0].min(room[1][0]) / BALLOON_W)
        .min(BALLOON_HEIGHT_SHARE * room[0][1].min(room[1][1]) / BALLOON_H)
        .min(BALLOON_MAX_PX / BALLOON_W);
    for side in [0, 1] {
        pieces.extend(balloon(m, side, balloon_scale, rest));
    }
    pieces
}

/// The lamp's swing in radians at `rest` seconds after it lands: wide, then settling.
fn swing(rest: f32) -> f32 {
    if rest < 0.0 {
        return 0.0;
    }
    let settled = motion::out_quad(motion::progress(rest, 0.0, SWING_SETTLE_S));
    motion::lerp(SWING_LANDING, SWING_CALM, settled) * sway(rest, SWING_S, 0.0)
}

/// When the balloon on `side` (0 left, 1 right) starts jabbing in the calm loop, after the robot
/// rests: they take turns.
fn loop_start(side: usize) -> f32 {
    JAB_AT_S[1] + JAB_EVERY_S * (1.0 + side as f32) / 2.0
}

/// The balloon on `side` at `rest`: how far in it has come, 0 to 1, and the px it pushes past.
fn jab(side: usize, rest: f32) -> [f32; 2] {
    let entered = motion::out_quad(motion::progress(rest, JAB_AT_S[side], JAB_IN_S));
    let since = rest - loop_start(side);
    if since < 0.0 {
        return [entered, 0.0];
    }
    let keys = [(0.0, 0.0), (JAB_S * 0.4, 1.0), (JAB_S, 0.0)];
    [entered, JAB_PX * keyed(since.rem_euclid(JAB_EVERY_S), &keys, motion::out_quad)]
}

/// Seconds since the balloon on `side` last landed a jab; negative before its first.
fn since_landed(side: usize, rest: f32) -> f32 {
    let since = rest - loop_start(side);
    if since < 0.0 {
        rest - JAB_AT_S[side] - JAB_IN_S
    } else {
        since.rem_euclid(JAB_EVERY_S) - JAB_S * 0.4
    }
}

/// The robot's flinch at `rest`: its sideways px and its turn, away from the balloon that just
/// landed, easing back over `FLINCH_S`.
fn flinch(rest: f32) -> [f32; 2] {
    [0, 1].into_iter().fold([0.0, 0.0], |[x, turn], side| {
        let since = since_landed(side, rest);
        if !(0.0..FLINCH_S).contains(&since) {
            return [x, turn];
        }
        let away = if side == 0 {
            1.0
        } else {
            -1.0
        };
        let amount = away * (1.0 - since / FLINCH_S);
        [x + FLINCH_PX * amount, turn + FLINCH_TURN * amount]
    })
}

/// The balloon on `side` and its grawlix, its tail tip at the card's edge in the corner under
/// her text.
fn balloon(m: &Moment, side: usize, scale: f32, rest: f32) -> [Cutout; 2] {
    let inks = &m.inks;
    let [width, height] = m.size;
    let (element, edge, out) = if side == 0 {
        (Element::ShoutLeft, Edge::Left, -1.0)
    } else {
        (Element::ShoutRight, Edge::Right, 1.0)
    };
    let [entered, push] = jab(side, rest);
    let hidden = BALLOON_W * scale * (1.0 - entered);
    let x = if side == 0 {
        TAIL_IN_PX
    } else {
        width - TAIL_IN_PX
    };
    let up = TAIL_UP_PX + TAIL_UP_SHARE[side] * m.below().height();
    let tip = [x + out * (hidden - push), height - up];
    let turn = out * -0.06;
    let shout = Cutout::new(element, inks)
        .pinned(TAIL[side], tip, turn, scale)
        .tone(0.0, 0.0)
        .depth(Depth::Front);
    let grawlix_scale = GRAWLIX_SHARE * BALLOON_W * scale / 130.0;
    let grawlix = Cutout::new(Element::Grawlix, inks)
        .pinned([65.0, 24.0], shout.point(BODY[side]), turn, grawlix_scale)
        .inked(inks.ink, inks.ink)
        .tone(0.0, 0.0)
        .torn(0.4, 0.0)
        .depth(Depth::Front);
    let hide = if rest < JAB_AT_S[side] {
        edge.offset(m.size, 1.0)
    } else {
        [0.0, 0.0]
    };
    [shout.moved(hide), grawlix.moved(hide)]
}
