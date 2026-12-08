//! The collage's elements: a cut line each, and a greyscale photo unless it is plain paper.
//!
//! The files live in `assets/collage/<card>/<element>.{jpg,svg}`; `assets/collage/SOURCES.md`
//! names where every photo came from and says how to cut a new one. A photo decodes into its
//! own layer of a 512x512 greyscale texture array, top left aligned; the cut line is an SVG in
//! the photo's pixels (a plain paper shape's view box is its whole image) that the atlas turns
//! into an SDF entry.

use zune_jpeg::JpegDecoder;
use zune_jpeg::errors::DecodeErrors;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::deflated::{Deflated, deflated};
use crate::spec::Mask;

/// The photos' texture array is this many texels on a side; no photo's side is longer.
pub(crate) const PHOTO_SIDE: u32 = 512;

/// Every cut-out a card draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Element {
    /// Adam's hand and forearm, from Michelangelo's fresco.
    Adam,
    /// Robonaut 2's hand and sleeve, from a NASA photo.
    Robot,
    /// A cloud of round lumps.
    Cloud,
    /// A cloud of square steps with circuit traces off its edge.
    CloudCircuit,
    /// A four-and-four ray starburst.
    Star,
    /// R2's forearm and glove shaking hands, from a NASA photo; `ShakeHuman` clasps it.
    ShakeRobot,
    /// The astronaut's forearm and hand from the same photo, thumb over R2's glove.
    ShakeHuman,
    /// A round paper disc: one side of a Venn diagram.
    Disc,
    /// A 1940s Woodstock typewriter, its sheet cut off at the paper bail.
    Typewriter,
    /// A page of a 1927 typed letter: the prompt feeding out of the typewriter.
    Prompt,
    /// A speech bubble.
    Bubble,
    /// A hand holding a fountain pen, from a 1919 Swan Pen advertisement.
    PenHand,
    /// A bottle of fountain pen ink, from the typewriter's photo.
    Ink,
    /// A sheet of writing paper.
    Sheet,
    /// A short ink stroke: a pen line is a row of them.
    Stroke,
    /// A typist at her desk and Underwood, from a 1910s studio portrait.
    Typist,
    /// Elektro's head, Westinghouse's 1939 robot.
    Elektro,
    /// Elektro's head without its jaw, and the jaw: a mouth that opens.
    ElektroHead,
    ElektroJaw,
    /// A strip of paper, a printed line on it, and a stamped tick.
    Strip,
    PrintedLine,
    Tick,
    /// A DEC VT100 and its keyboard.
    Vt100,
    /// A chocolate birthday cake on its plate.
    Cake,
    /// A party hat's cone, and its pom-pom in the same view box.
    PartyHat,
    PomPom,
    /// A candle flame, its point up.
    Flame,
    /// A seven-segment numeral: a number candle.
    Digit0,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
    Digit5,
    Digit6,
    Digit7,
    Digit8,
    Digit9,
    /// Tenniel's White Rabbit, head to chest, his raised fist cut away.
    Rabbit,
    /// His raised arm from the same engraving: fist, a bare wrist and the sleeve.
    RabbitArm,
    /// A nickel pocket watch from Eaton's 1909 catalogue, its hands painted out.
    Watch,
    /// The watch's dial, cut from the same engraving.
    Dial,
    /// An hour and a minute hand pointing up from their pivot, in twice the watch's px.
    HourHand,
    MinuteHand,
    /// A watch chain seen edge on, hanging from its top.
    Chain,
    /// A paper disc, torn round.
    Backdrop,
    /// A crescent cut from the full moon.
    Moon,
    /// An engraved sun with a face and wavy rays.
    Sun,
    /// Its top half, cut straight below the eyes, to rise from behind a horizon.
    SunRising,
    /// A hill line, low at both ends.
    Horizon,
    /// A popped coil spring, standing up.
    Spring,
    /// Robonaut 2's head and shoulders, from a NASA photo.
    Bust,
    /// A cord and a cone lampshade.
    Lamp,
    /// The lamp's light: a cone widening down.
    LampLight,
    /// A spiky shout balloon, its tail down and out to the left, and to the right.
    ShoutLeft,
    ShoutRight,
    /// `#*!`.
    Grawlix,
    /// A beanie cut from a knitted hat in progress, from a photo of a knitting basket.
    KnitHat,
    /// A ball of yarn, from the same basket.
    Yarn,
    /// The left half of a torn photo: a Victorian carte de visite of a young woman.
    PrintHuman,
    /// Its right half: Robonaut 2, from a NASA photo.
    PrintRobot,
    /// Robonaut 2 shaking a man's hand, from a NASA photo.
    Handshake,
    /// A hand with crossed fingers.
    CrossedFingers,
}

/// One element's files.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Asset {
    /// Its directory under `assets/collage`.
    pub card: &'static str,
    pub name: &'static str,
    /// The JPEG; `None` for plain paper.
    pub photo: Option<&'static [u8]>,
    /// Its view box: the photo's width and height in px, or the paper shape's.
    pub size: [f32; 2],
    /// The cut line's SVG, deflated.
    pub cut: Deflated,
    pub mask: Mask,
}

/// `asset!("human-llm", "adam", photo, [512.0, 256.0])`: the element's JPEG and SVG, embedded.
macro_rules! asset {
    ($card:literal, $name:literal,photo, $size:expr) => {
        Asset {
            card: $card,
            name: $name,
            size: $size,
            photo: Some(include_bytes!(concat!(
                "../../../assets/collage/",
                $card,
                "/",
                $name,
                ".jpg"
            ))),
            cut: deflated!(concat!("assets/collage/", $card, "/", $name, ".svg")),
            mask: Mask::Cut,
        }
    };
    // another cut of `$photo`'s JPEG, named for the photo
    ($card:literal, $cut:literal,photo $photo:literal, $size:expr) => {
        Asset {
            card: $card,
            name: $photo,
            size: $size,
            photo: Some(include_bytes!(concat!(
                "../../../assets/collage/",
                $card,
                "/",
                $photo,
                ".jpg"
            ))),
            cut: deflated!(concat!("assets/collage/", $card, "/", $cut, ".svg")),
            mask: Mask::Cut,
        }
    };
    ($card:literal, $name:literal,paper, $size:expr) => {
        Asset {
            card: $card,
            name: $name,
            size: $size,
            photo: None,
            cut: deflated!(concat!("assets/collage/", $card, "/", $name, ".svg")),
            mask: Mask::Cut,
        }
    };
}

impl Element {
    pub(crate) const ALL: [Self; 62] = [
        Self::Adam,
        Self::Robot,
        Self::Cloud,
        Self::CloudCircuit,
        Self::Star,
        Self::ShakeRobot,
        Self::ShakeHuman,
        Self::Disc,
        Self::Typewriter,
        Self::Prompt,
        Self::Bubble,
        Self::PenHand,
        Self::Ink,
        Self::Sheet,
        Self::Stroke,
        Self::Typist,
        Self::Elektro,
        Self::ElektroHead,
        Self::ElektroJaw,
        Self::Strip,
        Self::PrintedLine,
        Self::Tick,
        Self::Vt100,
        Self::Cake,
        Self::PartyHat,
        Self::PomPom,
        Self::Flame,
        Self::Digit0,
        Self::Digit1,
        Self::Digit2,
        Self::Digit3,
        Self::Digit4,
        Self::Digit5,
        Self::Digit6,
        Self::Digit7,
        Self::Digit8,
        Self::Digit9,
        Self::Rabbit,
        Self::RabbitArm,
        Self::Watch,
        Self::Dial,
        Self::HourHand,
        Self::MinuteHand,
        Self::Chain,
        Self::Backdrop,
        Self::Moon,
        Self::Sun,
        Self::SunRising,
        Self::Horizon,
        Self::Spring,
        Self::Bust,
        Self::Lamp,
        Self::LampLight,
        Self::ShoutLeft,
        Self::ShoutRight,
        Self::Grawlix,
        Self::KnitHat,
        Self::Yarn,
        Self::PrintHuman,
        Self::PrintRobot,
        Self::Handshake,
        Self::CrossedFingers,
    ];

    pub(crate) const fn asset(self) -> Asset {
        match self {
            Self::Adam => asset!("human-llm", "adam", photo, [512.0, 256.0]),
            Self::Robot => asset!("human-llm", "robot", photo, [512.0, 452.0]),
            Self::Cloud => asset!("human-llm", "cloud", paper, [520.0, 280.0]),
            Self::CloudCircuit => asset!("human-llm", "cloud-circuit", paper, [520.0, 280.0]),
            Self::Star => asset!("human-llm", "star", paper, [100.0, 100.0]),
            Self::ShakeRobot => asset!("symbiosis", "robot", photo, [512.0, 285.0]),
            Self::ShakeHuman => asset!("symbiosis", "human", photo, [270.0, 250.0]),
            Self::Disc => asset!("symbiosis", "disc", paper, [200.0, 200.0]),
            Self::Typewriter => asset!("prompt-engineer", "typewriter", photo, [512.0, 444.0]),
            Self::Prompt => asset!("prompt-engineer", "prompt", photo, [341.0, 512.0]),
            Self::Bubble => asset!("prompt-engineer", "bubble", paper, [320.0, 220.0]),
            Self::PenHand => asset!("artisan", "hand", photo, [512.0, 403.0]),
            Self::Ink => asset!("artisan", "ink", photo, [240.0, 318.0]),
            Self::Sheet => asset!("artisan", "sheet", paper, [300.0, 214.0]),
            Self::Stroke => asset!("artisan", "stroke", paper, [40.0, 10.0]),
            Self::Typist => asset!("agentmogged", "typist", photo, [504.0, 500.0]),
            Self::Elektro => asset!("agentmogged", "elektro", photo, [440.0, 480.0]),
            Self::ElektroHead => asset!("training-data", "head", photo, [440.0, 480.0]),
            Self::ElektroJaw => asset!("training-data", "jaw", photo, [144.0, 160.0]),
            Self::Strip => asset!("training-data", "strip", paper, [240.0, 40.0]),
            Self::PrintedLine => asset!("training-data", "bar", paper, [100.0, 10.0]),
            Self::Tick => asset!("training-data", "tick", paper, [60.0, 50.0]),
            Self::Vt100 => asset!("terminal-age", "vt100", photo, [512.0, 450.0]),
            Self::Cake => asset!("terminal-age", "cake", photo, [512.0, 336.0]),
            Self::PartyHat => asset!("terminal-age", "hat", paper, [100.0, 130.0]),
            Self::PomPom => asset!("terminal-age", "pom", paper, [100.0, 130.0]),
            Self::Flame => asset!("terminal-age", "flame", paper, [40.0, 64.0]),
            Self::Digit0 => asset!("terminal-age", "digit-0", paper, [60.0, 100.0]),
            Self::Digit1 => asset!("terminal-age", "digit-1", paper, [60.0, 100.0]),
            Self::Digit2 => asset!("terminal-age", "digit-2", paper, [60.0, 100.0]),
            Self::Digit3 => asset!("terminal-age", "digit-3", paper, [60.0, 100.0]),
            Self::Digit4 => asset!("terminal-age", "digit-4", paper, [60.0, 100.0]),
            Self::Digit5 => asset!("terminal-age", "digit-5", paper, [60.0, 100.0]),
            Self::Digit6 => asset!("terminal-age", "digit-6", paper, [60.0, 100.0]),
            Self::Digit7 => asset!("terminal-age", "digit-7", paper, [60.0, 100.0]),
            Self::Digit8 => asset!("terminal-age", "digit-8", paper, [60.0, 100.0]),
            Self::Digit9 => asset!("terminal-age", "digit-9", paper, [60.0, 100.0]),
            Self::Rabbit => asset!("sleep", "rabbit", photo, [478.0, 512.0]),
            Self::RabbitArm => asset!("sleep", "arm", photo "rabbit", [478.0, 512.0]),
            Self::Watch => asset!("sleep", "watch", photo, [372.0, 512.0]),
            Self::Dial => asset!("sleep", "dial", photo "watch", [372.0, 512.0]),
            Self::HourHand => asset!("sleep", "hand-hour", paper, [60.0, 212.0]),
            Self::MinuteHand => asset!("sleep", "hand-minute", paper, [52.0, 316.0]),
            Self::Chain => asset!("sleep", "chain", paper, [24.0, 240.0]),
            Self::Backdrop => asset!("sleep", "backdrop", paper, [200.0, 200.0]),
            Self::Moon => asset!("sleep", "moon", photo, [320.0, 320.0]),
            Self::Sun => asset!("sleep", "sun", photo, [400.0, 480.0]),
            Self::SunRising => asset!("sleep", "sun-rising", photo "sun", [400.0, 480.0]),
            Self::Horizon => asset!("sleep", "horizon", paper, [1000.0, 80.0]),
            Self::Spring => asset!("sleep", "spring", paper, [60.0, 240.0]),
            Self::Bust => asset!("torture-chamber", "bust", photo, [512.0, 304.0]),
            Self::Lamp => asset!("torture-chamber", "lamp", paper, [120.0, 864.0]),
            Self::LampLight => asset!("torture-chamber", "cone", paper, [400.0, 400.0]),
            Self::ShoutLeft => asset!("torture-chamber", "shout-left", paper, [240.0, 150.0]),
            Self::ShoutRight => asset!("torture-chamber", "shout-right", paper, [240.0, 150.0]),
            Self::Grawlix => asset!("torture-chamber", "grawlix", paper, [130.0, 48.0]),
            Self::KnitHat => asset!("grandmother", "hat", photo, [280.0, 250.0]),
            Self::Yarn => asset!("grandmother", "yarn", photo, [270.0, 190.0]),
            Self::PrintHuman => asset!("toxic-ex", "human", photo, [382.0, 484.0]),
            Self::PrintRobot => asset!("toxic-ex", "robot", photo, [382.0, 484.0]),
            Self::Handshake => asset!("politician", "handshake", photo, [512.0, 320.0]),
            Self::CrossedFingers => asset!("politician", "fingers", photo, [512.0, 286.0]),
        }
    }

    /// Its layer in the photos' texture array: photos in `ALL` order.
    pub(crate) fn photo_layer(self) -> Option<u32> {
        self.asset().photo?;
        let before = Self::ALL.iter().take_while(|&&e| e != self);
        Some(before.filter(|e| e.asset().photo.is_some()).fold(0, |n, _| n + 1))
    }
}

/// Every photo, decoded into its own `PHOTO_SIDE` square layer, greyscale.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Photos {
    pub layers: u32,
    /// `layers` layers of `PHOTO_SIDE` rows of `PHOTO_SIDE` texels.
    pub texels: Vec<u8>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum PhotoError {
    #[error("the collage photo {card}/{name}.jpg does not decode: {source}")]
    Decode {
        card: &'static str,
        name: &'static str,
        #[source]
        source: DecodeErrors,
    },
    #[error("the collage photo {card}/{name}.jpg is {width}x{height}, over {PHOTO_SIDE} px")]
    TooBig {
        card: &'static str,
        name: &'static str,
        width: usize,
        height: usize,
    },
}

/// A decoded photo, one byte a texel, `width` texels to a row.
struct Grey {
    width: usize,
    height: usize,
    texels: Vec<u8>,
}

impl Grey {
    /// Decodes `jpeg` to its luma: the Y channel, if it is in colour.
    fn decode(jpeg: &[u8]) -> Result<Self, DecodeErrors> {
        let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::Luma);
        let mut decoder = JpegDecoder::new_with_options(ZCursor::new(jpeg), options);
        let texels = decoder.decode()?;
        #[expect(clippy::expect_used, reason = "decode read the headers")]
        let (width, height) = decoder.dimensions().expect("decode read the headers");
        Ok(Self {
            width,
            height,
            texels,
        })
    }
}

/// Decodes every element's photo, in `Element::ALL` order.
///
/// # Errors
/// A bundled JPEG does not decode or is larger than a layer.
pub(crate) fn photos() -> Result<Photos, PhotoError> {
    let side = PHOTO_SIDE as usize;
    let mut texels = Vec::new();
    let mut layers = 0;
    for asset in Element::ALL.map(Element::asset) {
        let Some(jpeg) = asset.photo else {
            continue;
        };
        let grey = Grey::decode(jpeg).map_err(|source| PhotoError::Decode {
            card: asset.card,
            name: asset.name,
            source,
        })?;
        if grey.width > side || grey.height > side {
            return Err(PhotoError::TooBig {
                card: asset.card,
                name: asset.name,
                width: grey.width,
                height: grey.height,
            });
        }
        let mut layer = vec![0_u8; side * side];
        for (row, line) in layer.chunks_exact_mut(side).zip(grey.texels.chunks_exact(grey.width)) {
            row[..grey.width].copy_from_slice(line);
        }
        texels.extend_from_slice(&layer);
        layers += 1;
    }
    Ok(Photos { layers, texels })
}
