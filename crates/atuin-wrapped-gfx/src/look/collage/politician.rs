//! Politician: a photo op. Robonaut 2 shakes a man's hand above her text, pumping it for the
//! flashes popping at the card's top corners, while below her text a hand slides in from the
//! side the man stands on, its fingers crossed.

use super::assets::Element;
use super::{CardParams, Cutout, Depth, Edge, Moment, entrance, keyed, since_rest, sway};
use crate::look::motion;

/// The clasped hands' middle in the handshake's px, and its height.
const GRIP: [f32; 2] = [290.0, 190.0];
const SHAKE_H: f32 = 320.0;
/// The handshake's height as a share of the band above her text, and at most this share of the
/// width; the grip's height down the band.
const SHAKE_SHARE: f32 = 1.0;
const SHAKE_WIDTH_SHARE: f32 = 0.6;
const GRIP_DOWN: f32 = 0.56;
/// The handshake's pump: px up and down, keyed in seconds from each flash.
const PUMP_KEYS: [(f32, f32); 5] = [(0.0, 0.0), (0.1, -1.0), (0.2, 0.6), (0.3, -0.5), (0.42, 0.0)];
const PUMP_PX: f32 = 7.0;
/// Seconds after the handshake rests that the flashes pop, then the calm loop's period between
/// pops, which alternate corners.
const FLASH_AT_S: [f32; 2] = [0.2, 0.75];
const FLASH_EVERY_S: f32 = 3.2;
/// A flash's life in seconds, its size as a share of the band, and where it pops: shares of the
/// width across and of the band down, for the left corner and the right.
const FLASH_S: f32 = 0.34;
const FLASH_SHARE: f32 = 0.6;
const FLASH_AT: [[f32; 2]; 2] = [[0.1, 0.3], [0.9, 0.24]];
/// The crossed fingers' wrist, at the right edge of their image, in its px; their width as a
/// share of the render's at most, and as a multiple of the handshake's scale.
const WRIST: [f32; 2] = [512.0, 150.0];
const FINGERS_WIDTH_SHARE: f32 = 0.34;
const FINGERS_SHARE: f32 = 0.72;
/// How far below her text the wrist sits, as a share of the room under it, and its lean.
const FINGERS_DOWN: f32 = 0.42;
const FINGERS_TURN: f32 = -0.1;
/// The fingers' fidget in the calm loop: radians, and its period.
const FIDGET: f32 = 0.03;
const FIDGET_S: f32 = 2.6;
/// Each piece's start after the first, in seconds: the handshake drops in, the fingers sneak
/// in late.
const SHAKE_DELAY: f32 = 0.0;
const FINGERS_DELAY: f32 = 1.1;

pub(super) fn cutouts(_params: &CardParams, m: &Moment) -> Vec<Cutout> {
    let [width, height] = m.size;
    let band = m.above().y1;
    let inks = &m.inks;
    let scale = (SHAKE_SHARE * band / SHAKE_H).min(SHAKE_WIDTH_SHARE * width / 512.0);
    let rest = since_rest(m, SHAKE_DELAY);
    let since_flash = since_flash(rest);
    let pump =
        since_flash.map_or(0.0, |(_, since)| PUMP_PX * keyed(since, &PUMP_KEYS, motion::out_quad));
    let shake = Cutout::new(Element::Handshake, inks)
        .pinned(GRIP, [width / 2.0, GRIP_DOWN * band + pump], 0.0, scale)
        .depth(Depth::Middle)
        .tone(1.35, -0.06);
    let mut pieces = vec![shake.moved(Edge::Top.offset(m.size, entrance(m, SHAKE_DELAY)))];
    if let Some((corner, since)) = since_flash.filter(|&(_, since)| since < FLASH_S) {
        pieces.push(flash(m, band, corner, since));
    }
    let text = m.clear[0];
    let below = if text.is_empty() {
        height * 0.5
    } else {
        text.y1
    };
    let fingers_rest = since_rest(m, FINGERS_DELAY).max(0.0);
    let fidget = FIDGET * sway(fingers_rest, FIDGET_S, 0.0).signum();
    let fingers_scale = (FINGERS_SHARE * scale).min(FINGERS_WIDTH_SHARE * width / 512.0);
    let fingers = Cutout::new(Element::CrossedFingers, inks)
        .pinned(
            WRIST,
            [width, motion::lerp(below, height, FINGERS_DOWN)],
            FINGERS_TURN + fidget,
            fingers_scale,
        )
        .depth(Depth::Front)
        .tone(1.4, 0.02);
    pieces.push(fingers.moved(Edge::Right.offset(m.size, entrance(m, FINGERS_DELAY))));
    pieces
}

/// The latest flash at `rest`: its corner (0 left, 1 right) and the seconds since it popped;
/// `None` before the first.
fn since_flash(rest: f32) -> Option<(usize, f32)> {
    let calm = rest - FLASH_AT_S[1] - FLASH_EVERY_S;
    if calm >= 0.0 {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a non-negative count of flashes"
        )]
        let count = (calm / FLASH_EVERY_S).floor() as usize;
        return Some((count % 2, calm.rem_euclid(FLASH_EVERY_S)));
    }
    let corner = FLASH_AT_S.iter().rposition(|&at| rest >= at)?;
    Some((corner, rest - FLASH_AT_S[corner]))
}

/// A camera flash at `corner`, `since` seconds after it popped: a paper starburst, opening and
/// then shrinking away.
fn flash(m: &Moment, band: f32, corner: usize, since: f32) -> Cutout {
    let [width, _] = m.size;
    let life = since / FLASH_S;
    let open = if life < 0.3 {
        motion::out_quad(life / 0.3)
    } else {
        1.0 - (life - 0.3) / 0.7
    };
    let size = FLASH_SHARE * band * open.max(0.05);
    let at = [FLASH_AT[corner][0] * width, FLASH_AT[corner][1] * band];
    Cutout::new(Element::Star, &m.inks)
        .pinned([50.0, 50.0], at, 0.2 * (corner as f32 - 0.5), size / 100.0)
        .tone(0.0, 0.0)
        .torn(0.8, 1.0)
        .depth(Depth::Front)
}
