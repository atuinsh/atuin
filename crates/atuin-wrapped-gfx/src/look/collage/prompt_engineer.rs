//! Prompt engineer: a never-ending prompt. A 1940s typewriter sits in the corner under her
//! text and its typed page runs up beside her text past the top of the screen, fed a line at a
//! time, fast while she types the beat and slower after; page after page follows, taped end to
//! end, so it never stops. In the other corner the agent's speech bubble answers, its three
//! dots bobbing while she types.

use super::assets::Element;
use super::{CardParams, Cutout, Depth, Edge, Moment, Side, entrance, fit, since_rest};

/// The paper bail's top in the typewriter's image px, where the page comes out, and the
/// sheet's left and right there.
const PLATEN_Y: f32 = 51.5;
const SHEET_X: [f32; 2] = [125.5, 385.5];
/// The page's share of the sheet's width.
const PAGE_FIT: f32 = 0.92;
/// One typed line on the page, in its image px.
const LINE_PITCH: f32 = 23.2;
/// The typewriter's height as a share of the corner under her text, left of her prompt.
const CORNER_SHARE: f32 = 0.9;
/// The share of the width her text's clear rect is taken to reach at least, from the left: her
/// widest line may land after the page is up.
const TEXT_LEFT_SHARE: f32 = 0.15;
/// Px kept inside the screen's edges and off her text.
const EDGE_PX: f32 = 12.0;
/// Lines typed for the beat and the seconds each takes, then the seconds a line takes once it
/// calms.
const BEAT_LINES: f32 = 20.0;
const BEAT_LINE_S: f32 = 1.0 / 6.0;
const CALM_LINE_S: f32 = 1.1;
/// The speech bubble's size as a share of the corner under her text, right of her prompt, and
/// its tilt in radians clockwise.
const BUBBLE_SHARE: f32 = 0.8;
const BUBBLE_TURN: f32 = -0.05;
/// The typing dots in the bubble's image px: their middles, their size and how high one hops,
/// and the seconds each hop holds.
const DOTS: [[f32; 2]; 3] = [[112.0, 93.0], [160.0, 93.0], [208.0, 93.0]];
const DOT_SIZE: f32 = 30.0;
const DOT_HOP: f32 = 12.0;
const DOT_HOP_S: f32 = 0.25;
/// Each piece's start after the first, in seconds.
const BUBBLE_DELAY: f32 = 0.0;
const TYPEWRITER_DELAY: f32 = 0.1;

pub(super) fn cutouts(_params: &CardParams, m: &Moment) -> Vec<Cutout> {
    let [width, height] = m.size;
    let [tw_w, tw_h] = Element::Typewriter.asset().size;
    // the page's right edge in the typewriter's px stays left of her text
    let page_right =
        f32::midpoint(SHEET_X[0], SHEET_X[1]) + PAGE_FIT * (SHEET_X[1] - SHEET_X[0]) / 2.0;
    let text_left = m.text().x0.min(TEXT_LEFT_SHARE * width) - EDGE_PX;
    let corner = m.corner(Side::Left);
    let scale = (CORNER_SHARE * corner.height() / tw_h)
        .min(text_left / page_right)
        .min(fit([tw_w, tw_h], [corner.width() - EDGE_PX, corner.height()]));
    let slide = Edge::Left.offset(m.size, entrance(m, TYPEWRITER_DELAY));
    let inks = &m.inks;
    let typewriter = Cutout::new(Element::Typewriter, inks)
        .pinned([0.0, tw_h], [EDGE_PX, height - EDGE_PX], 0.0, scale)
        .depth(Depth::Front)
        .tone(1.35, 0.14)
        .moved(slide);
    let bubble = bubble(m);
    let mut pieces = vec![bubble];
    pieces.extend(dots(m, &bubble));
    pieces.push(typewriter);
    let mouth = typewriter.point([f32::midpoint(SHEET_X[0], SHEET_X[1]), PLATEN_Y]);
    pieces.extend(pages(m, mouth, scale));
    pieces
}

/// The pages fed out of the typewriter's `mouth` by now, each a copy of the typed page taped
/// under the last; the ones still inside hide behind the typewriter, the ones past the top are
/// left out.
fn pages(m: &Moment, mouth: [f32; 2], typewriter_scale: f32) -> Vec<Cutout> {
    let [page_w, page_h] = Element::Prompt.asset().size;
    let scale = PAGE_FIT * (SHEET_X[1] - SHEET_X[0]) * typewriter_scale / page_w;
    let length = page_h * scale;
    // it comes in already reaching past the top
    let fed = mouth[1] + lines(since_rest(m, TYPEWRITER_DELAY)) * LINE_PITCH * scale;
    let first = ((fed - mouth[1] - length) / length).floor().max(0.0);
    std::iter::successors(Some(first), |k| Some(k + 1.0))
        .take_while(|k| k * length < fed)
        .map(|k| {
            let top = [mouth[0], mouth[1] - fed + k * length];
            Cutout::new(Element::Prompt, &m.inks)
                .pinned([page_w / 2.0, 0.0], top, 0.0, scale)
                .depth(Depth::Middle)
                .tone(1.7, 0.2)
        })
        .collect()
}

/// Lines typed `rest` seconds after the typewriter came to rest: one per `BEAT_LINE_S` for the
/// beat, then one per `CALM_LINE_S`.
fn lines(rest: f32) -> f32 {
    let beat_s = BEAT_LINES * BEAT_LINE_S;
    if rest < 0.0 {
        0.0
    } else if rest < beat_s {
        (rest / BEAT_LINE_S).floor()
    } else {
        BEAT_LINES + ((rest - beat_s) / CALM_LINE_S).floor()
    }
}

/// The agent's speech bubble, in the corner under her text right of her prompt: it answers
/// the typewriter across the screen.
fn bubble(m: &Moment) -> Cutout {
    let size = Element::Bubble.asset().size;
    let room = m.corner(Side::Right);
    let scale = BUBBLE_SHARE * fit(size, [room.width() - 2.0 * EDGE_PX, room.height()]);
    Cutout::new(Element::Bubble, &m.inks)
        .pinned(size.map(|side| side / 2.0), room.center(), BUBBLE_TURN, scale)
        .depth(Depth::Back)
        .inked(m.inks.ink, m.inks.light)
        .tone(0.0, 0.0)
        .moved(Edge::Right.offset(m.size, entrance(m, BUBBLE_DELAY)))
}

/// The bubble's three typing dots, one hopping at a time once she types.
fn dots(m: &Moment, bubble: &Cutout) -> [Cutout; 3] {
    let [w, _] = Element::Disc.asset().size;
    let rest = since_rest(m, TYPEWRITER_DELAY);
    let hopping = (rest >= 0.0).then(|| (rest / DOT_HOP_S).floor().rem_euclid(3.0));
    let index = [0.0, 1.0, 2.0];
    std::array::from_fn(|i| {
        let [x, y] = DOTS[i];
        let hop = if hopping == Some(index[i]) {
            DOT_HOP
        } else {
            0.0
        };
        Cutout::new(Element::Disc, &m.inks)
            .pinned(
                [w / 2.0, w / 2.0],
                bubble.point([x, y - hop]),
                0.0,
                DOT_SIZE * bubble.scale / w,
            )
            .depth(Depth::Back)
            .inked(m.inks.ink, m.inks.deep)
            .tone(0.0, 0.0)
            .torn(0.4, 0.8)
    })
}
