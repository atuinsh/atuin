//! The kitty graphics protocol: command bytes, frame ids and the frame encoder (05-kitty.md).
//!
//! A frame is written to its medium first (a shared memory object, a temp file, or nothing for
//! direct frames), then turned into command bytes. Outside tmux the transmit goes to the hidden id
//! and only the place and delete sit inside the writer's synchronized update. Under tmux one
//! wrapped `a=T,U=1` replaces the image behind the placeholder text.
//!
//! The encoder also keeps the medium state machine of 05-kitty.md §5.7: a run of errors since the
//! last frame answered without one, and the media left to step down to.

mod direct;
pub mod name;
mod placeholder;
#[cfg(unix)]
pub mod shm;
#[cfg(unix)]
pub mod tempfile;

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::num::{NonZeroU8, NonZeroU32};
use std::path::PathBuf;
use std::time::Duration;

pub use name::{MediaName, Names};

use crate::outgoing::{FrameNo, Outgoing, Segment};
use crate::pixels::Pixels;
use crate::play::Acks;
use crate::play::report::{KittyReply, MediumChange};
use crate::seed::splitmix64;
use crate::size::{FrameBox, Grid, PixelSize};
use crate::term::parse::KittyAnswer;
use crate::term::{KittyMedium, KittyPlacement, Transient, Zlib, tmux};

/// Probe image ids (04-detection.md §4.3, §4.6): batch A, and batch B through tmux.
pub const PROBE_DIRECT: u32 = 101;
pub const PROBE_SHM: u32 = 102;
pub const PROBE_TEMP_FILE: u32 = 103;
pub const PROBE_TRANSIENT: u32 = 104;
pub const PROBE_ZLIB: u32 = 105;
pub const OUTER_DIRECT: u32 = 111;
pub const OUTER_SHM: u32 = 112;
pub const OUTER_TEMP_FILE: u32 = 113;
pub const OUTER_TRANSIENT: u32 = 114;

/// What an `a=q` probe loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Query<'a> {
    Direct,
    SharedMemory(&'a MediaName),
    TempFile(&'a MediaName),
    Transient,
    Zlib,
}

/// One `a=q` command, exactly as in 04-detection.md §4.3:
/// `ESC _Gi=<id>,s=1,v=1,a=q,t=d,f=24;AAAA ESC \` and so on.
#[must_use]
pub fn query(id: u32, what: Query<'_>) -> Vec<u8> {
    // Three zero bytes: one 1x1 RGB pixel, raw or zlib-compressed.
    const PIXEL: &str = "AAAA";
    const PIXEL_ZLIB: &str = "eJxjYGAAAAADAAE=";
    let (keys, payload) = match what {
        Query::Direct => (String::new(), PIXEL.to_owned()),
        Query::SharedMemory(name) | Query::TempFile(name) => (",S=3".to_owned(), name.payload()),
        Query::Transient => (",N=1".to_owned(), PIXEL.to_owned()),
        Query::Zlib => (",o=z".to_owned(), PIXEL_ZLIB.to_owned()),
    };
    let medium = match what {
        Query::SharedMemory(_) => 's',
        Query::TempFile(_) => 't',
        Query::Direct | Query::Transient | Query::Zlib => 'd',
    };
    format!("\x1b_Gi={id},s=1,v=1,a=q,t={medium},f=24{keys};{payload}\x1b\\").into_bytes()
}

/// The frame image ids of a session (05-kitty.md §5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageIds {
    /// Outside tmux: frames alternate between `a` (even frames) and `b`.
    Swap {
        a: u32,
        b: u32,
    },
    /// Under tmux: one id, `lo | msb << 24`.
    Placeholder {
        lo: NonZeroU8,
        msb: NonZeroU8,
    },
}

impl ImageIds {
    /// Random ids from `seed` (05-kitty.md §5.2): `Swap` ids in `0x0100_0000..=0x7FFF_FFFF`,
    /// different, with no zero byte; `Placeholder` with `msb` in 1..=127.
    #[must_use]
    pub fn random(seed: u64, placement: KittyPlacement) -> Self {
        let first = splitmix64(seed);
        match placement {
            KittyPlacement::Cells => {
                let a = random_id(first);
                let b = random_id(splitmix64(first));
                let b = if b == a {
                    (b & !0xff) | u32::from(next_byte(a.to_le_bytes()[0]))
                } else {
                    b
                };
                Self::Swap { a, b }
            }
            KittyPlacement::Placeholders => {
                let [lo, msb, ..] = first.to_le_bytes();
                Self::Placeholder {
                    lo: nonzero_byte(lo, 255),
                    msb: nonzero_byte(msb, 127),
                }
            }
        }
    }

    /// Fixed ids, for `record` (whose output must repeat). `None` when either id is outside
    /// `0x0100_0000..=0x7FFF_FFFF` or has a zero byte, or when they are equal: the same rules as
    /// `random`, so `swap(0x1111_1111, 0x2222_2222)` is valid and `swap(0x0100_0001, ..)` is not.
    #[must_use]
    pub fn swap(a: u32, b: u32) -> Option<Self> {
        let valid = |id: u32| id <= 0x7FFF_FFFF && id.to_le_bytes().iter().all(|&byte| byte != 0);
        (valid(a) && valid(b) && a != b).then_some(Self::Swap { a, b })
    }

    /// The id frame `frame` loads into.
    #[must_use]
    pub const fn for_frame(self, frame: FrameNo) -> u32 {
        match self {
            Self::Swap { a, b } => {
                if frame.0.is_multiple_of(2) {
                    a
                } else {
                    b
                }
            }
            Self::Placeholder { lo, msb } => lo.get() as u32 | (msb.get() as u32) << 24,
        }
    }

    /// The id on screen before `frame` (the one its delete removes); `None` for frame 0, which
    /// has nothing before it (no delete is sent), and for `Placeholder`.
    #[must_use]
    pub const fn previous(self, frame: FrameNo) -> Option<u32> {
        match self {
            Self::Swap { .. } if frame.0 == 0 => None,
            Self::Swap { .. } => Some(self.for_frame(FrameNo(frame.0 - 1))),
            Self::Placeholder { .. } => None,
        }
    }

    #[must_use]
    pub const fn contains(self, id: u32) -> bool {
        match self {
            Self::Swap { a, b } => id == a || id == b,
            Self::Placeholder { .. } => id == self.for_frame(FrameNo(0)),
        }
    }

    /// `ESC _Ga=d,d=I,i=<id>,q=2 ESC \` for each id, wrapped for tmux under `Placeholder`
    /// (05-kitty.md §5.8).
    #[must_use]
    pub fn delete_all(self) -> Segment {
        let delete = |id: u32| format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\").into_bytes();
        match self {
            Self::Swap { a, b } => Segment::string([delete(a), delete(b)].concat()),
            Self::Placeholder { .. } => {
                Segment::wrapped(tmux::wrap(&delete(self.for_frame(FrameNo(0)))))
            }
        }
    }
}

/// An id in `0x0100_0000..=0x7FFF_FFFF` with no zero byte.
fn random_id(bits: u64) -> u32 {
    let [b0, b1, b2, b3, ..] = bits.to_le_bytes();
    let top = nonzero_byte(b3, 127).get();
    u32::from_le_bytes([
        nonzero_byte(b0, 255).get(),
        nonzero_byte(b1, 255).get(),
        nonzero_byte(b2, 255).get(),
        top,
    ])
}

/// `byte` mapped into `1..=max`.
fn nonzero_byte(byte: u8, max: u8) -> NonZeroU8 {
    NonZeroU8::MIN.saturating_add(byte % max.max(1))
}

/// A different non-zero byte.
const fn next_byte(byte: u8) -> u8 {
    if byte == u8::MAX {
        1
    } else {
        byte + 1
    }
}

/// What the kitty encoder needs to know about the session.
#[derive(Debug, Clone)]
pub struct KittyConfig {
    pub ids: ImageIds,
    pub medium: KittyMedium,
    pub transient: Transient,
    pub acks: Acks,
    pub names: Names,
    /// Where temp-file frames go: `/tmp` in a session, a tempdir in tests.
    pub temp_base: PathBuf,
}

/// Why a frame could not be written to its medium; the caller steps down (05-kitty.md §5.7).
#[derive(Debug, thiserror::Error)]
pub enum MediumError {
    #[cfg(unix)]
    #[error(transparent)]
    SharedMemory(#[from] shm::ShmError),
    #[cfg(unix)]
    #[error(transparent)]
    TempFile(#[from] tempfile::TempFileError),
    #[cfg(not(unix))]
    #[error("{0:?} frames are not available on this platform")]
    Unavailable(KittyMedium),
}

/// What a kitty reply means for playback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplyAction {
    /// Not one of our frame ids, or an `OK` with `Acks::Errors`.
    Ignore,
    /// An `OK` with `Acks::All`.
    Ok,
    /// Move to `to` and resend the current frame (`MediumChange`).
    ChangeMedium {
        from: KittyMedium,
        to: KittyMedium,
    },
    /// A direct-frame error: one rung down (`StepReason::KittyError`).
    StepDown,
    /// The third error in a row with no medium left (`PlayError::Refused`).
    Refused {
        count: NonZeroU32,
        last: KittyReply,
    },
}

/// Errors in a row that end playback once no medium is left (05-kitty.md §5.7).
const REFUSED_AFTER: u32 = 3;

/// Retries of a taken name, as `<frame>r1` to `<frame>r3` (05-kitty.md §5.3).
#[cfg(unix)]
const NAME_RETRIES: u32 = 3;

/// Turns frames into kitty commands and steps down through media on errors.
#[derive(Debug)]
pub struct KittyEncoder {
    config: KittyConfig,
    fallbacks: VecDeque<KittyMedium>,
    /// Errors since the last frame answered without one.
    run: Option<NonZeroU32>,
    /// The id whose transmit failed in this run. Its place fails too, and that second error is
    /// the same failure (05-kitty.md §5.4).
    failed_transmit: Option<u32>,
}

impl KittyEncoder {
    /// `fallbacks`: the media to move to after `config.medium`, best first.
    #[must_use]
    pub fn new(config: KittyConfig, fallbacks: Vec<KittyMedium>) -> Self {
        Self {
            config,
            fallbacks: fallbacks.into(),
            run: None,
            failed_transmit: None,
        }
    }

    /// Frame `frame` placed over `frame_box` (05-kitty.md §5.4, §5.5).
    ///
    /// # Errors
    /// [`MediumError`] when its shared memory object or temp file can't be written.
    pub fn encode(
        &self,
        frame: FrameNo,
        pixels: Pixels<'_>,
        frame_box: FrameBox,
    ) -> Result<Outgoing, MediumError> {
        let load = load(&self.config, frame, pixels.rgba())?;
        let (segments, synced_from) =
            frame_segments(&self.config, frame, &load, pixels.size(), frame_box);
        Ok(Outgoing {
            frame,
            segments,
            synced_from,
            name: load.into_name(),
        })
    }

    /// The placeholder text under tmux (05-kitty.md §5.5); `None` outside tmux.
    #[must_use]
    pub fn layout_text(&self, frame_box: FrameBox) -> Option<Segment> {
        match self.config.ids {
            ImageIds::Placeholder { lo, msb } => Some(placeholder::layout(lo, msb, frame_box)),
            ImageIds::Swap { .. } => None,
        }
    }

    /// Our own failure on the current medium at `at` (since the session started): move on, if
    /// anything is left.
    pub fn on_medium_error(&mut self, at: Duration) -> Option<MediumChange> {
        let to = self.fallbacks.pop_front()?;
        let from = std::mem::replace(&mut self.config.medium, to);
        Some(MediumChange { at, from, to })
    }

    /// What `reply` means for playback (05-kitty.md §5.6, §5.7).
    pub fn on_reply(&mut self, reply: &KittyAnswer, at: Duration) -> ReplyAction {
        if !self.config.ids.contains(reply.id) {
            return ReplyAction::Ignore;
        }
        let error = match &reply.reply {
            Ok(()) => {
                return match self.config.acks {
                    Acks::All => ReplyAction::Ok,
                    Acks::Errors => ReplyAction::Ignore,
                };
            }
            Err(error) => error,
        };
        match reply.placement {
            Some(_) if self.failed_transmit == Some(reply.id) => return ReplyAction::Ignore,
            Some(_) => {}
            None => self.failed_transmit = Some(reply.id),
        }
        let run = self.run.map_or(NonZeroU32::MIN, |run| run.saturating_add(1));
        self.run = Some(run);
        let on_file = match self.config.medium {
            KittyMedium::SharedMemory | KittyMedium::TempFile => true,
            KittyMedium::Direct { .. } => false,
        };
        if on_file && let Some(MediumChange { from, to, .. }) = self.on_medium_error(at) {
            return ReplyAction::ChangeMedium { from, to };
        }
        if run.get() < REFUSED_AFTER || !self.fallbacks.is_empty() {
            return ReplyAction::StepDown;
        }
        ReplyAction::Refused {
            count: run,
            last: KittyReply {
                image: reply.id,
                code: error.code.clone(),
                message: error.message.clone(),
            },
        }
    }

    /// A frame was answered without an error: the error run starts over.
    pub const fn on_answered(&mut self) {
        self.run = None;
        self.failed_transmit = None;
    }
}

/// Where a frame's pixels are for its transmit.
#[derive(Debug)]
enum Load {
    /// A shared memory object or temp file holding `len` RGBA bytes.
    Named {
        name: MediaName,
        len: usize,
    },
    /// The pixels inline: RGB, zlib-compressed with `Zlib::On`.
    Inline {
        data: Vec<u8>,
        zlib: Zlib,
    },
}

impl Load {
    /// The format, the keys that go before `s=` and the keys that go after the size keys.
    fn keys(&self) -> (u8, &'static str, String) {
        match self {
            Self::Named {
                name: MediaName::SharedMemory(_),
                len,
            } => (32, ",t=s", format!(",S={len}")),
            Self::Named {
                name: MediaName::File(_),
                len,
            } => (32, ",t=t", format!(",S={len}")),
            Self::Inline { zlib: Zlib::On, .. } => (24, "", ",o=z".to_owned()),
            Self::Inline {
                zlib: Zlib::Off, ..
            } => (24, "", String::new()),
        }
    }

    fn into_name(self) -> Option<MediaName> {
        match self {
            Self::Named { name, .. } => Some(name),
            Self::Inline { .. } => None,
        }
    }
}

/// Writes frame `frame`'s pixels to the configured medium.
fn load(config: &KittyConfig, frame: FrameNo, rgba: &[u8]) -> Result<Load, MediumError> {
    let len = rgba.len();
    match config.medium {
        KittyMedium::Direct { zlib } => Ok(Load::Inline {
            data: direct::pack(rgba, zlib),
            zlib,
        }),
        #[cfg(unix)]
        KittyMedium::SharedMemory => {
            let create = |suffix: &str| shm::create(&config.names.shm(suffix), rgba);
            let name = with_retries(frame, create, shm::ShmError::name_taken)?;
            Ok(Load::Named { name, len })
        }
        #[cfg(unix)]
        KittyMedium::TempFile => {
            let create = |suffix: &str| {
                tempfile::create(&config.temp_base, &config.names.file(suffix), rgba)
            };
            let name = with_retries(frame, create, tempfile::TempFileError::name_taken)?;
            Ok(Load::Named { name, len })
        }
        #[cfg(not(unix))]
        medium @ (KittyMedium::SharedMemory | KittyMedium::TempFile) => {
            let _ = (frame, len);
            Err(MediumError::Unavailable(medium))
        }
    }
}

/// Creates frame `frame`'s object under its own suffix, then under `<frame>r1` to `<frame>r3`
/// while the name is taken. The nonce makes a taken name a stranger's object, so it is never
/// reused or unlinked (05-kitty.md §5.3).
#[cfg(unix)]
fn with_retries<E>(
    frame: FrameNo,
    mut create: impl FnMut(&str) -> Result<MediaName, E>,
    taken: impl Fn(&E) -> bool,
) -> Result<MediaName, E> {
    let suffix = Names::frame_suffix(frame);
    let mut created = create(&suffix);
    for retry in 1..=NAME_RETRIES {
        match &created {
            Err(err) if taken(err) => created = create(&format!("{suffix}r{retry}")),
            Ok(_) | Err(_) => return created,
        }
    }
    created
}

/// The segments of frame `frame` once its pixels are in `load`, and `synced_from`.
fn frame_segments(
    config: &KittyConfig,
    frame: FrameNo,
    load: &Load,
    size: PixelSize,
    frame_box: FrameBox,
) -> (Vec<Segment>, usize) {
    let id = config.ids.for_frame(frame);
    let (w, h) = (size.width(), size.height());
    let Grid { cols, rows } = frame_box.cells;
    let transient = match config.transient {
        Transient::Supported => ",N=1",
        Transient::Unsupported => "",
    };
    let (format, head, tail) = load.keys();
    match config.ids {
        ImageIds::Swap { .. } => {
            let q = match config.acks {
                Acks::Errors => 1,
                Acks::All => 0,
            };
            let keys = format!("a=t,i={id},f={format},s={w},v={h}{head}{tail}{transient},q={q}");
            let transmit = match load {
                Load::Named { name, .. } => command(&keys, &name.payload()),
                Load::Inline { data, .. } => direct::transmit(&keys, data),
            };
            let cursor = format!("\x1b[{};{}H", frame_box.row, frame_box.col);
            let mut place = format!("\x1b_Ga=p,i={id},p=1,c={cols},r={rows},C=1,z=0,q={q}\x1b\\");
            if let Some(previous) = config.ids.previous(frame) {
                let _ = write!(place, "\x1b_Ga=d,d=i,i={previous},p=1,q=2\x1b\\");
            }
            let segments = vec![
                Segment::string(transmit),
                Segment::plain(cursor.into_bytes()),
                Segment::string(place.into_bytes()),
            ];
            (segments, 1)
        }
        ImageIds::Placeholder { .. } => {
            let keys = format!(
                "a=T,U=1,i={id},f={format}{head},s={w},v={h},c={cols},r={rows}{tail}{transient},\
                 q=2"
            );
            let segments: Vec<Segment> = match load {
                Load::Named { name, .. } => {
                    vec![Segment::wrapped(tmux::wrap(&command(&keys, &name.payload())))]
                }
                Load::Inline { data, .. } => direct::pieces(data)
                    .map(|(chunk, piece)| {
                        let mut apc = String::new();
                        direct::push_chunk(&mut apc, &keys, chunk, piece);
                        Segment::wrapped(tmux::wrap(apc.as_bytes()))
                    })
                    .collect(),
            };
            let synced_from = segments.len();
            (segments, synced_from)
        }
    }
}

/// `APC G <keys> ; <payload> ST`.
fn command(keys: &str, payload: &str) -> Vec<u8> {
    format!("\x1b_G{keys};{payload}\x1b\\").into_bytes()
}
