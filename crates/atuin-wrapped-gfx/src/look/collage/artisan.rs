//! Artisan: one careful line. A hand from a 1919 fountain pen advertisement comes in over a
//! sheet of writing paper and draws a single straight line across it, unhurried, a short ink
//! stroke per frame like stop-motion; then it lifts the pen and admires it, over a darker
//! blotter. In the corner under her text the bottle of ink stands by a neat pile of fresh
//! sheets.

use super::assets::Element;
use super::{
    CardParams, Cutout, Depth, Edge, Moment, SPILL_PX, Side, entrance, fit, keyed, since_rest, sway,
};
use crate::look::motion;

/// The pen's nib in the hand's image px.
const NIB: [f32; 2] = [5.0, 396.0];
/// The sheet's height as a share of the band above her text, its width at most this share of
/// the render's, its middle as shares of the width and the band, and its tilt: the hand over it
/// takes the rest of the band.
const SHEET_BAND_SHARE: f32 = 0.66;
const SHEET_WIDTH_SHARE: f32 = 0.4;
const SHEET_AT: [f32; 2] = [0.5, 0.63];
const SHEET_TURN: f32 = -0.035;
/// The blotter under the sheet: its size as a share of the sheet's, its middle's offset in the
/// sheet's image px, and its tilt.
const BLOTTER_SHARE: f32 = 1.12;
const BLOTTER_OFFSET: [f32; 2] = [26.0, 14.0];
const BLOTTER_TURN: f32 = 0.05;
/// The line's ends and height in the sheet's image px.
const LINE_FROM: [f32; 2] = [52.0, 120.0];
const LINE_TO: [f32; 2] = [232.0, 120.0];
/// The hand's height as a share of the sheet's.
const HAND_SHARE: f32 = 0.86;
/// The line's thickness as a share of the sheet's height and at least this many px, and how
/// far apart the strokes it is made of sit as a share of a stroke's length: they overlap.
const LINE_SHARE: f32 = 0.014;
const LINE_MIN_PX: f32 = 2.0;
const STROKE_STEP: f32 = 0.7;
/// Seconds the line takes, from the hand's rest.
const DRAW_S: f32 = 3.2;
/// The lift once it's drawn, in the hand's image px, keyed in seconds from the hand's rest,
/// and the lift's turn in radians.
const LIFT_KEYS: [(f32, f32); 3] = [(DRAW_S + 0.15, 0.0), (DRAW_S + 0.5, 1.0), (DRAW_S + 0.6, 1.0)];
const LIFT: [f32; 2] = [30.0, -24.0];
const LIFT_TURN: f32 = -0.06;
/// The hand's calm sway once it holds: radians, and its period.
const SWAY_TURN: f32 = 0.012;
const SWAY_S: f32 = 4.2;
/// The pile in the corner under her text, left of her prompt: a sheet's size as a share of the
/// corner, the pile's middle as shares of it, each sheet's offset in its image px and tilt,
/// back to front.
const PILE_SHARE: f32 = 0.62;
const PILE_AT: [f32; 2] = [0.42, 0.56];
const PILE: [([f32; 2], f32); 3] =
    [([-10.0, 12.0], 0.07), ([8.0, 4.0], -0.05), ([0.0, -6.0], 0.02)];
/// The ink bottle's height as a share of the corner, and its bottom's middle as shares of it.
const INK_SHARE: f32 = 0.8;
const INK_AT: [f32; 2] = [0.82, 0.94];
/// Each piece's start after the first, in seconds.
const BLOTTER_DELAY: f32 = 0.0;
const SHEET_DELAY: f32 = 0.04;
const PILE_DELAY: f32 = 0.08;
const INK_DELAY: f32 = 0.12;
const HAND_DELAY: f32 = 0.16;

pub(super) fn cutouts(_params: &CardParams, m: &Moment) -> Vec<Cutout> {
    let [width, _] = m.size;
    let band = m.above().y1;
    let [sheet_w, sheet_h] = Element::Sheet.asset().size;
    let middle = [SHEET_AT[0] * width, SHEET_AT[1] * band];
    let sheet_scale = (SHEET_BAND_SHARE * band / sheet_h)
        .min(SHEET_WIDTH_SHARE * width / sheet_w)
        .min(blotter_fit(m, middle[1]));
    // everything on the desk is placed against the sheet at rest; each piece comes in on its own
    let sheet = sheet_at(m, middle, sheet_scale);
    let rest = since_rest(m, HAND_DELAY);
    let drawn = motion::progress(rest, 0.0, DRAW_S);
    let from = sheet.point(LINE_FROM);
    let to = sheet.point(LINE_TO);
    let nib = [motion::lerp(from[0], to[0], drawn), motion::lerp(from[1], to[1], drawn)];
    let blotter =
        blotter_under(m, &sheet).moved(Edge::Top.offset(m.size, entrance(m, BLOTTER_DELAY)));
    let mut pieces = vec![blotter, sheet.moved(Edge::Top.offset(m.size, entrance(m, SHEET_DELAY)))];
    pieces.extend(strokes(m, from, to, drawn, sheet_scale * sheet_h));
    pieces.extend(pile(m));
    pieces.push(ink(m));
    pieces.push(hand(m, nib, rest, HAND_SHARE * sheet_scale * sheet_h));
    pieces
}

/// The sheet of writing paper, its middle at `at`.
fn sheet_at(m: &Moment, at: [f32; 2], scale: f32) -> Cutout {
    let [w, h] = Element::Sheet.asset().size;
    Cutout::new(Element::Sheet, &m.inks)
        .pinned([w / 2.0, h / 2.0], at, SHEET_TURN, scale)
        .depth(Depth::Back)
        .tone(0.25, 0.0)
}

/// The darker blotter under `sheet`.
fn blotter_under(m: &Moment, sheet: &Cutout) -> Cutout {
    let [w, h] = Element::Sheet.asset().size;
    let inks = &m.inks;
    Cutout::new(Element::Sheet, inks)
        .pinned(
            [w / 2.0, h / 2.0],
            sheet.point([w / 2.0 + BLOTTER_OFFSET[0], h / 2.0 + BLOTTER_OFFSET[1]]),
            BLOTTER_TURN,
            BLOTTER_SHARE * sheet.scale,
        )
        .depth(Depth::Back)
        .inked(inks.deep.mix(inks.ink, 0.3), inks.deep)
        .halftone(1.0, (0.035 * sheet.scale * h).clamp(4.0, 7.0))
        .tone(0.8, 0.3)
}

/// The sheet's largest scale, its middle at `middle_y` and the screen's middle, at which the
/// blotter under it clears her text, or tucks under its top inside its clear rect, which then
/// hides the blotter's bottom edge.
fn blotter_fit(m: &Moment, middle_y: f32) -> f32 {
    let [w, h] = Element::Sheet.asset().size;
    let unit = blotter_under(m, &sheet_at(m, [0.0, 0.0], 1.0));
    let corners = [[0.0, 0.0], [w, 0.0], [0.0, h], [w, h]].map(|pin| unit.point(pin));
    let below = corners.iter().fold(0.0_f32, |low, corner| low.max(corner[1]));
    let across = corners.iter().fold(0.0_f32, |far, corner| far.max(corner[0].abs()));
    let clear = (m.above().y1 - middle_y - SPILL_PX) / below;
    clear.max(m.widest_on_text(2.0 * across, SPILL_PX))
}

/// The line from `from` to `to`, drawn `drawn` of the way: a row of short ink strokes, each a
/// little over the last, with no shadow since ink has none.
fn strokes(m: &Moment, from: [f32; 2], to: [f32; 2], drawn: f32, sheet_h: f32) -> Vec<Cutout> {
    let [w, h] = Element::Stroke.asset().size;
    let scale = (LINE_SHARE * sheet_h).max(LINE_MIN_PX) / h;
    let span = [to[0] - from[0], to[1] - from[1]];
    let length = span[0].hypot(span[1]);
    let turn = span[1].atan2(span[0]);
    let step = STROKE_STEP * w * scale;
    // a stroke shows once the nib has passed its far end
    std::iter::successors(Some(step / 2.0), |middle| Some(middle + step))
        .take_while(|middle| middle + step / 2.0 <= length * drawn)
        .map(|middle| {
            let along = middle / length;
            let at = [from[0] + span[0] * along, from[1] + span[1] * along];
            let stroke = Cutout::new(Element::Stroke, &m.inks)
                .pinned([w / 2.0, h / 2.0], at, turn, scale)
                .depth(Depth::Back)
                .inked(m.inks.ink, m.inks.ink)
                .tone(0.0, 0.0)
                .torn(0.0, 0.0);
            Cutout {
                shadow: 0.0,
                ..stroke
            }
        })
        .collect()
}

/// The hand with its nib at `nib`, `rest` seconds after it came to rest, `size` px tall.
fn hand(m: &Moment, nib: [f32; 2], rest: f32, size: f32) -> Cutout {
    let [_, h] = Element::PenHand.asset().size;
    let scale = size / h;
    let lift = keyed(rest, &LIFT_KEYS, motion::out_quad);
    let calm = if lift > 0.0 {
        SWAY_TURN * sway(rest, SWAY_S, 0.0)
    } else {
        0.0
    };
    let at = [nib[0] + LIFT[0] * lift * scale, nib[1] + LIFT[1] * lift * scale];
    Cutout::new(Element::PenHand, &m.inks)
        .pinned(NIB, at, LIFT_TURN * lift + calm, scale)
        .depth(Depth::Front)
        .tone(1.2, 0.08)
        .moved(Edge::Right.offset(m.size, entrance(m, HAND_DELAY)))
}

/// The pile of fresh sheets in the corner under her text.
fn pile(m: &Moment) -> Vec<Cutout> {
    let [sheet_w, sheet_h] = Element::Sheet.asset().size;
    let room = m.corner(Side::Left);
    let scale = PILE_SHARE * fit([sheet_w, sheet_h], [room.width(), room.height()]);
    let middle = [room.x0 + PILE_AT[0] * room.width(), room.y0 + PILE_AT[1] * room.height()];
    let slide = Edge::Left.offset(m.size, entrance(m, PILE_DELAY));
    PILE.iter()
        .map(|&(offset, turn)| {
            let at = [middle[0] + offset[0] * scale, middle[1] + offset[1] * scale];
            Cutout::new(Element::Sheet, &m.inks)
                .pinned([sheet_w / 2.0, sheet_h / 2.0], at, turn, scale)
                .depth(Depth::Back)
                .tone(0.25, 0.0)
                .moved(slide)
        })
        .collect()
}

/// The ink bottle standing beside the pile.
fn ink(m: &Moment) -> Cutout {
    let [w, h] = Element::Ink.asset().size;
    let room = m.corner(Side::Left);
    let scale = (INK_SHARE * room.height() / h).min(0.3 * room.width() / w);
    let foot = [room.x0 + INK_AT[0] * room.width(), room.y0 + INK_AT[1] * room.height()];
    Cutout::new(Element::Ink, &m.inks)
        .pinned([w / 2.0, h], foot, 0.0, scale)
        .depth(Depth::Middle)
        .tone(1.45, -0.04)
        .moved(Edge::Left.offset(m.size, entrance(m, INK_DELAY)))
}
