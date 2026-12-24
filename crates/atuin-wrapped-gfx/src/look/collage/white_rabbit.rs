//! The sleep cards' one motif: Tenniel's White Rabbit raps a big pocket watch hanging on its
//! chain beside his face, the "I'm late" meme in paper. Every sleep card builds the same `Rig`,
//! sets its hands from her hours and how hard he raps, and adds its own sky.
//!
//! The rig is laid out in the rabbit engraving's px: the watch hangs left of his nose from a
//! chain that runs up off the top of the screen, his raised arm is its own cut-out so his fist
//! can rap the watch's rim, and each rap kicks the watch into a small swing on its chain.

use std::f32::consts::TAU;

use jiff::civil::Time;

use super::assets::Element;
use super::{Cutout, Depth, Edge, Moment, STEP_FPS, entrance, since_rest, sway};
use crate::look::motion;
use crate::spec::Lin;

/// The rig's extent in the rabbit's image px: from the watch case's left edge to his back, and
/// his height.
const RIG_LEFT: f32 = -130.0;
const RIG_RIGHT: f32 = 453.0;
const RIG_HEIGHT: f32 = 512.0;
/// The rig takes at most this share of the band above her text, and with its sky of the width.
const BAND_SHARE: f32 = 0.94;
const WIDTH_SHARE: f32 = 0.7;
/// Px kept between the rabbit's torn chest and her text.
const FOOT_PX: f32 = 2.0;
/// The watch's dial centre in the rabbit's image px, and the watch's px in the rabbit's.
pub(super) const WATCH_AT: [f32; 2] = [-15.0, 285.0];
const WATCH_SHARE: f32 = 0.646;
/// The dial's centre and the top of the bow, in the watch's image px.
const DIAL: [f32; 2] = [186.0, 325.0];
const BOW_TOP: [f32; 2] = [184.0, 8.0];
/// The hands' pivots in their own px, drawn at twice the watch's.
const HOUR_PIVOT: [f32; 2] = [30.0, 176.0];
const MINUTE_PIVOT: [f32; 2] = [26.0, 268.0];
const HAND_SHARE: f32 = 0.5;
/// The chain's width in the watch's px, and its foot in its own px.
const CHAIN_WIDTH: f32 = 15.0;
const CHAIN_FOOT: [f32; 2] = [12.0, 240.0];
/// Where the chain hangs from, as a share of the band above the screen's top.
const ANCHOR_ABOVE: f32 = 0.08;
/// The fist's middle in the rabbit's image px, and how far a rap carries it towards the dial.
const FIST: [f32; 2] = [45.0, 380.0];
const RAP_REACH: f32 = 14.0;
/// A rap's pose on each stop-motion frame: in, home, back out.
const RAP_FRAMES: [f32; 3] = [0.55, 1.0, 0.35];
const FRAME_S: f32 = 1.0 / STEP_FPS;
/// A rap's kick to the watch: radians, and its swing's period and decay in seconds.
const KICK: f32 = 0.035;
const SWING_S: f32 = 1.3;
const SWING_DECAY_S: f32 = 0.9;
/// The watch's idle sway on its chain: radians, and its period.
const IDLE: f32 = 0.012;
const IDLE_S: f32 = 3.7;
/// The watch's case and chain: brass, the family's one accent.
const BRASS: u32 = 0x00d6_a54a;
/// Each piece's start after the first, in seconds: the watch drops in, then the rabbit hurries
/// in from the right.
const WATCH_DELAY: f32 = 0.06;
const RABBIT_DELAY: f32 = 0.16;

/// Minutes in an hour, and in the hour hand's turn.
pub(super) const HOUR_MINUTES: f32 = 60.0;
const DIAL_MINUTES: f32 = 720.0;

/// The hands, in turns past twelve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Hands {
    pub hour: f32,
    pub minute: f32,
}

impl Hands {
    /// The hands showing `time`.
    pub(super) fn at(time: Time) -> Self {
        Self::of_minutes(minutes(time))
    }

    /// The hands `minutes` past midnight.
    pub(super) fn of_minutes(minutes: f32) -> Self {
        Self {
            hour: minutes / DIAL_MINUTES,
            minute: minutes / HOUR_MINUTES,
        }
    }
}

/// `time` in minutes past midnight.
pub(super) fn minutes(time: Time) -> f32 {
    let seconds = f32::from(time.second()) / 60.0;
    f32::from(time.hour()) * HOUR_MINUTES + f32::from(time.minute()) + seconds
}

/// How the rabbit raps the watch: `count` raps `every_s` apart, a bout each `bout_s`, the first
/// `first_s` after he arrives.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Raps {
    pub first_s: f32,
    pub count: u8,
    pub every_s: f32,
    pub bout_s: f32,
}

impl Raps {
    /// How far into a rap the fist is `t` seconds after the first bout: 0 at rest, 1 home.
    fn reach(self, t: f32) -> f32 {
        if t < 0.0 {
            return 0.0;
        }
        let within = t.rem_euclid(self.bout_s);
        let rap = (within / self.every_s).floor();
        if rap >= f32::from(self.count) {
            return 0.0;
        }
        // `t` is floored to the frames, so `into` sits a hair either side of a frame's start
        let into = within - rap * self.every_s + FRAME_S / 100.0;
        (1_u8..)
            .zip(RAP_FRAMES)
            .find_map(|(frame, pose)| (into < f32::from(frame) * FRAME_S).then_some(pose))
            .unwrap_or(0.0)
    }

    /// The watch's swing `t` seconds after the first bout: each rap of this bout and the last
    /// kicks it, and the kick dies away.
    fn swing(self, t: f32) -> f32 {
        if t < 0.0 {
            return 0.0;
        }
        let bout = (t / self.bout_s).floor();
        [bout - 1.0, bout]
            .into_iter()
            .filter(|&bout| bout >= 0.0)
            .flat_map(|bout| {
                (0..self.count).map(move |rap| bout * self.bout_s + f32::from(rap) * self.every_s)
            })
            .map(|at| t - at - FRAME_S)
            .filter(|&since| since >= 0.0)
            .map(|since| KICK * (-since / SWING_DECAY_S).exp() * (TAU * since / SWING_S).sin())
            .sum()
    }
}

/// The White Rabbit and his watch, placed in the band above her text.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Rig<'m> {
    m: &'m Moment,
    /// The scene's extent across in the rabbit's image px, the rig and its sky: centred on the
    /// screen.
    span: [f32; 2],
    hands: Hands,
    raps: Raps,
    /// Radians the watch jitters by, each frame.
    shake: f32,
}

/// The rig's cut-outs, posed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Posed {
    pub rabbit: Cutout,
    pub arm: Cutout,
    pub chain: Cutout,
    pub watch: Cutout,
    pub dial: Cutout,
    pub hands: [Cutout; 2],
}

impl<'m> Rig<'m> {
    /// The rig alone in the middle, showing noon, rapping thrice every few seconds.
    pub(super) const fn new(m: &'m Moment) -> Self {
        Self {
            m,
            span: [RIG_LEFT, RIG_RIGHT],
            hands: Hands {
                hour: 0.0,
                minute: 0.0,
            },
            raps: Raps {
                first_s: 0.0,
                count: 3,
                every_s: 0.25,
                bout_s: 2.6,
            },
            shake: 0.0,
        }
    }

    /// Widens the scene to take in a sky from `left` to `right` of the rabbit's image px.
    #[must_use]
    pub(super) const fn spanning(mut self, [left, right]: [f32; 2]) -> Self {
        self.span = [left.min(RIG_LEFT), right.max(RIG_RIGHT)];
        self
    }

    #[must_use]
    pub(super) const fn hands(mut self, hands: Hands) -> Self {
        self.hands = hands;
        self
    }

    #[must_use]
    pub(super) const fn raps(mut self, raps: Raps) -> Self {
        self.raps = raps;
        self
    }

    #[must_use]
    pub(super) const fn shake(mut self, shake: f32) -> Self {
        self.shake = shake;
        self
    }

    /// Seconds since the rabbit came to rest: his raps start then.
    pub(super) fn since_rest(&self) -> f32 {
        since_rest(self.m, RABBIT_DELAY)
    }

    /// Px per rabbit image px.
    pub(super) fn scale(&self) -> f32 {
        let [width, _] = self.m.size;
        let band = self.m.above().y1;
        let [left, right] = self.span;
        (BAND_SHARE * band / RIG_HEIGHT).min(WIDTH_SHARE * width / (right - left))
    }

    /// Where the rabbit image's point `p` sits once he has arrived.
    pub(super) fn at_px(&self, [x, y]: [f32; 2]) -> [f32; 2] {
        let scale = self.scale();
        let [left, right] = self.span;
        let rig_x = self.m.size[0] / 2.0 - scale * f32::midpoint(left, right);
        let top = self.m.above().y1 - FOOT_PX - scale * RIG_HEIGHT;
        [rig_x + scale * x, top + scale * y]
    }

    /// A torn paper disc `size` of the rabbit's image px across, centred on `at`, behind the
    /// rig: `paper` with `ink`'s dot screen thickening towards its foot.
    pub(super) fn backdrop(&self, at: [f32; 2], size: f32, ink: Lin, paper: Lin) -> Cutout {
        let m = self.m;
        let [w, h] = Element::Backdrop.asset().size;
        Cutout::new(Element::Backdrop, &m.inks)
            .pinned([w / 2.0, h / 2.0], at, 0.0, size * self.scale() / w)
            .inked(ink, paper)
            .halftone(1.0, dot_px(self.scale()))
            .tone(0.7, 0.0)
            .depth(Depth::Back)
            .moved(Edge::Top.offset(m.size, entrance(m, 0.0)))
    }

    pub(super) fn pose(self) -> Posed {
        let m = self.m;
        let inks = &m.inks;
        let band = m.above().y1;
        let scale = self.scale();
        let origin = self.at_px([0.0, 0.0]);
        let at = |p| self.at_px(p);
        let rest = self.since_rest();
        let rabbit_in = Edge::Right.offset(m.size, entrance(m, RABBIT_DELAY));
        let rabbit = Cutout::new(Element::Rabbit, inks)
            .pinned([0.0, 0.0], origin, 0.0, scale)
            .tone(1.25, 0.04)
            .moved(rabbit_in);
        let fist = at(FIST);
        let dial_rest = at(WATCH_AT);
        let towards = unit([dial_rest[0] - fist[0], dial_rest[1] - fist[1]]);
        let rapping = rest - self.raps.first_s;
        let reach = self.raps.reach(rapping) * RAP_REACH * scale;
        let arm = Cutout::new(Element::RabbitArm, inks)
            .pinned([0.0, 0.0], origin, 0.0, scale)
            .tone(1.25, 0.04)
            .moved([towards[0] * reach, towards[1] * reach])
            .moved(rabbit_in);
        let watch_scale = scale * WATCH_SHARE;
        let bow = at([
            WATCH_AT[0] + WATCH_SHARE * (BOW_TOP[0] - DIAL[0]),
            WATCH_AT[1] + WATCH_SHARE * (BOW_TOP[1] - DIAL[1]),
        ]);
        let anchor = [bow[0], -ANCHOR_ABOVE * band];
        let idle = IDLE * sway(m.t, IDLE_S, 0.0);
        let jitter = self.shake * frame_jitter(m.t);
        let swing = self.raps.swing(rapping) + idle + jitter;
        let on_chain = |p: [f32; 2]| {
            let [dx, dy] = super::turned([p[0] - anchor[0], p[1] - anchor[1]], swing);
            [anchor[0] + dx, anchor[1] + dy]
        };
        let watch_in = Edge::Top.offset(m.size, entrance(m, WATCH_DELAY));
        let brass = brass();
        let watch = Cutout::new(Element::Watch, inks)
            .pinned(DIAL, on_chain(dial_rest), swing, watch_scale)
            .inked(inks.ink, brass)
            .tone(1.3, 0.02)
            .halftone(0.35, dot_px(scale))
            .moved(watch_in);
        let dial = Cutout {
            shadow: 0.12,
            ..Cutout::new(Element::Dial, inks)
                .pinned(DIAL, on_chain(dial_rest), swing, watch_scale)
                .tone(1.2, 0.03)
                .torn(0.6, 0.8)
                .moved(watch_in)
        };
        let chain_scale = watch_scale * CHAIN_WIDTH / (2.0 * CHAIN_FOOT[0]);
        let chain = Cutout::new(Element::Chain, inks)
            .pinned(CHAIN_FOOT, on_chain(bow), swing, chain_scale)
            .inked(inks.ink, brass)
            .tone(0.75, 0.0)
            .torn(0.3, 0.5)
            .moved(watch_in);
        let centre = dial.point(DIAL);
        let hand = |element, pivot, turns: f32| {
            Cutout::new(element, inks)
                .pinned(pivot, centre, swing + turns * TAU, watch_scale * HAND_SHARE)
                .inked(inks.ink, inks.ink)
                .tone(0.0, 0.0)
                .torn(0.3, 0.4)
        };
        Posed {
            rabbit,
            arm,
            chain,
            watch,
            dial,
            hands: [
                hand(Element::HourHand, HOUR_PIVOT, self.hands.hour),
                hand(Element::MinuteHand, MINUTE_PIVOT, self.hands.minute),
            ],
        }
    }
}

impl Posed {
    /// Back to front: the rabbit, the watch on its chain with `behind_dial` tucked under the
    /// dial, the hands, then his arm over the case.
    pub(super) fn pieces(self, behind_dial: impl IntoIterator<Item = Cutout>) -> Vec<Cutout> {
        let mut pieces = vec![self.rabbit, self.chain, self.watch];
        pieces.extend(behind_dial);
        pieces.push(self.dial);
        pieces.extend(self.hands);
        pieces.push(self.arm);
        pieces.into_iter().map(|piece| piece.depth(Depth::Middle)).collect()
    }
}

/// Brass, the family's one accent: the watch's case and chain.
pub(super) fn brass() -> Lin {
    Lin::from_srgb(atuin_wrapped_film::wire::Rgb::hex(BRASS))
}

/// The dot screen's period in px for a rig drawn at `scale`: fine when small, never coarse.
pub(super) fn dot_px(scale: f32) -> f32 {
    (8.0 * scale).clamp(2.0, 4.5)
}

/// The first of `times` from `from` up to `to`, wrapping past midnight.
pub(super) fn first_within(times: [Time; 2], from: Time, to: Time) -> Option<Time> {
    times.into_iter().find(|&time| {
        if from <= to {
            from <= time && time < to
        } else {
            from <= time || time < to
        }
    })
}

/// A steady -1 to 1 for the stop-motion frame `t` falls in.
pub(super) fn frame_jitter(t: f32) -> f32 {
    let frame = (t.max(0.0) * STEP_FPS).round();
    // a frame count stays far below u32::MAX for any film
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "non-negative")]
    let frame = frame as u32;
    2.0 * motion::unit_hash(frame) - 1.0
}

fn unit([x, y]: [f32; 2]) -> [f32; 2] {
    let length = x.hypot(y).max(f32::EPSILON);
    [x / length, y / length]
}
