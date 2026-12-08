//! Terminal age: a DEC VT100 stands on her text and its birthday cake waits in the corner under
//! it. A paper party hat drops onto the terminal, then seven-segment number candles spelling
//! the terminal's age rise out of the cake one by one and light; their paper flames flicker in
//! stop-motion steps.

use atuin_wrapped_film::wire::Rgb;

use super::assets::Element;
use super::{CardParams, Cutout, Depth, Edge, Moment, Side, entrance, since_rest, sway};
use crate::look::motion;
use crate::spec::Lin;

/// The VT100's silhouette in its image's px: left, top, right, bottom; and where the hat sits.
const VT_BOX: [f32; 4] = [4.0, 5.0, 500.0, 422.0];
const HAT_ON: [f32; 2] = [262.0, 12.0];
/// The cake's silhouette in its image's px, and where the candles stand: the middle of the
/// top's back edge, hidden behind it.
const CAKE_BOX: [f32; 4] = [12.0, 22.0, 502.0, 320.0];
const CANDLES_ON: [f32; 2] = [262.0, 80.0];
/// The VT100's height as a share of the band over her text, its hat on top taking the rest, and
/// its middle's x as a share of the width.
const VT_BAND_SHARE: f32 = 0.62;
const VT_X: f32 = 0.36;
/// The cake's height as a share of the corner under her text, right of her prompt, its candles
/// and their flames taking the rest, and at most as a share of the corner's width.
const CAKE_CORNER_SHARE: f32 = 0.54;
const CAKE_WIDTH_SHARE: f32 = 0.86;
/// A candle's height as a share of the cake's; candles stand this share of a candle apart.
const CANDLE_CAKE_SHARE: f32 = 0.52;
const CANDLE_PITCH_SHARE: f32 = 0.74;
/// The hat's size against the VT100's, its tilt in radians clockwise, and the hat's and its
/// pom-pom's base in their image's px.
const HAT_SHARE: f32 = 1.7;
const HAT_TURN: f32 = -0.24;
const HAT_BASE: [f32; 2] = [50.0, 122.0];
/// A flame's height as a share of its candle's; the inner flame's share of the outer.
const FLAME_SHARE: f32 = 0.62;
const INNER_SHARE: f32 = 0.55;
/// The flame image's bottom, and a numeral image's top middle with its gap to the flame.
const FLAME_FOOT: [f32; 2] = [20.0, 64.0];
const WICK: [f32; 2] = [30.0, -8.0];
/// The margin over her text, as a share of the band; and px kept inside the screen's edges.
const FLOOR_SHARE: f32 = 0.05;
const EDGE_PX: f32 = 12.0;
/// Seconds from the cake's rest: the hat lands, each candle rises, each flame lights.
const HAT_LANDS_S: f32 = 0.45;
const HAT_FALL_S: f32 = 0.35;
const CANDLE_S: f32 = 1.0;
const CANDLE_EVERY_S: f32 = 0.3;
const CANDLE_RISE_S: f32 = 0.25;
const FLAME_S: f32 = 0.35;
const FLAME_LIGHT_S: f32 = 0.17;
/// The flicker: how far a flame's size and lean wander.
const FLICKER_SIZE: f32 = 0.1;
const FLICKER_TURN: f32 = 0.14;
/// The flames' and hat's red-orange.
const ACCENT: u32 = 0x00e2_5b2c;
/// The numerals, by value.
const DIGITS: [Element; 10] = [
    Element::Digit0,
    Element::Digit1,
    Element::Digit2,
    Element::Digit3,
    Element::Digit4,
    Element::Digit5,
    Element::Digit6,
    Element::Digit7,
    Element::Digit8,
    Element::Digit9,
];

pub(super) fn cutouts(params: &CardParams, m: &Moment) -> Vec<Cutout> {
    let [width, _] = m.size;
    // the top of her text holds still as her lines land, and her prompt is never above it
    let ground = m.text().y0;
    let band = ground - EDGE_PX;
    let floor = ground - FLOOR_SHARE * band;
    let vt_scale = VT_BAND_SHARE * band / (VT_BOX[3] - VT_BOX[1]);
    let left = VT_X * width - vt_scale * (VT_BOX[2] - VT_BOX[0]) / 2.0;
    let corner = m.corner(Side::Right);
    let cake_size = [CAKE_BOX[2] - CAKE_BOX[0], CAKE_BOX[3] - CAKE_BOX[1]];
    let cake_scale = (CAKE_CORNER_SHARE * corner.height() / cake_size[1])
        .min(CAKE_WIDTH_SHARE * corner.width() / cake_size[0]);
    let cake_foot = [corner.center()[0], corner.y1 - EDGE_PX];
    let inks = &m.inks;
    let accent = Lin::from_srgb(Rgb::hex(ACCENT));
    let vt = Cutout::new(Element::Vt100, inks)
        .pinned([VT_BOX[0], VT_BOX[3]], [left, floor], 0.0, vt_scale)
        .depth(Depth::Front)
        .tone(1.2, 0.02);
    let cake = Cutout::new(Element::Cake, inks)
        .pinned([f32::midpoint(CAKE_BOX[0], CAKE_BOX[2]), CAKE_BOX[3]], cake_foot, 0.0, cake_scale)
        .depth(Depth::Front)
        .tone(1.5, 0.2);
    let rest = since_rest(m, 0.1);
    let mut pieces = vec![
        vt.moved(Edge::Left.offset(m.size, entrance(m, 0.0))),
        cake.moved(Edge::Right.offset(m.size, entrance(m, 0.1))),
    ];
    let fall = motion::progress(rest, HAT_LANDS_S - HAT_FALL_S, HAT_FALL_S);
    if fall > 0.0 {
        let on = vt.point(HAT_ON);
        let drop = (1.0 - fall * fall) * on[1];
        let hat = |element| {
            Cutout::new(element, inks)
                .pinned(HAT_BASE, [on[0], on[1] - drop], HAT_TURN, vt_scale * HAT_SHARE)
                .depth(Depth::Front)
                .tone(0.0, 0.0)
        };
        pieces.push(
            hat(Element::PartyHat)
                .inked(inks.paper, accent)
                .tone(0.9, 0.2)
                .halftone(1.0, (9.0 * vt_scale).clamp(3.5, 6.0)),
        );
        pieces.push(hat(Element::PomPom).torn(1.0, 1.2));
    }
    let Some(age) = params.age_years else {
        return pieces;
    };
    let candle_h = CANDLE_CAKE_SHARE * cake_scale * (CAKE_BOX[3] - CAKE_BOX[1]);
    let digit_scale = candle_h / 100.0;
    let pitch = CANDLE_PITCH_SHARE * candle_h;
    let numerals = numerals(age);
    let on = cake.point(CANDLES_ON);
    let first = on[0] - pitch * (numerals.len() as f32 - 1.0) / 2.0;
    for (index, digit) in (0_u8..).zip(numerals) {
        let at = CANDLE_S + CANDLE_EVERY_S * f32::from(index);
        let risen = motion::out_quad(motion::progress(rest, at, CANDLE_RISE_S));
        if risen <= 0.0 {
            break;
        }
        let x = first + pitch * f32::from(index);
        let candle = Cutout::new(DIGITS[usize::from(digit)], inks)
            .pinned([30.0, 100.0], [x, on[1] + (1.0 - risen) * candle_h], 0.0, digit_scale)
            .depth(Depth::Middle)
            .tone(0.3, 0.0)
            .torn(0.8, 1.0);
        pieces.push(candle);
        let lit = motion::out_quad(motion::progress(rest, at + FLAME_S, FLAME_LIGHT_S));
        if lit <= 0.0 {
            continue;
        }
        let phase = 0.37 * f32::from(index);
        let flicker = 0.6 * sway(rest, 0.41, phase) + 0.4 * sway(rest, 0.23, phase * 1.7);
        let lean = FLICKER_TURN * (0.5 * sway(rest, 0.53, phase + 0.2) + 0.5 * flicker);
        let size = lit * FLAME_SHARE * candle_h / FLAME_FOOT[1] * (1.0 + FLICKER_SIZE * flicker);
        let foot = candle.point([wick_x(digit), WICK[1]]);
        let flame = |scale: f32, ink, paper| {
            Cutout::new(Element::Flame, inks)
                .pinned(FLAME_FOOT, foot, lean, scale)
                .inked(ink, paper)
                .depth(Depth::Middle)
                .tone(0.0, 0.0)
                .torn(0.6, 0.8)
        };
        pieces.push(flame(size, inks.ink, accent));
        pieces.push(flame(INNER_SHARE * size, inks.ink, inks.paper));
    }
    pieces
}

/// The numerals of `age`, most significant first.
fn numerals(age: u8) -> Vec<u8> {
    let digits = [age / 100, age / 10 % 10, age % 10];
    let skip = if age >= 100 {
        0
    } else if age >= 10 {
        1
    } else {
        2
    };
    digits[skip..].to_vec()
}

/// Where a numeral's wick stands in its image's px: over its top segment, or its right one.
const fn wick_x(digit: u8) -> f32 {
    match digit {
        1 => 53.5,
        _ => WICK[0],
    }
}
