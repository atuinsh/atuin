//! Frames without a terminal: the shader film on a fake clock, driven by a viewer.
//!
//! `record` shows frame `k` at `k / fps` seconds of a clock that moves only from frame to frame,
//! so a recording is the same on a fast GPU and a slow one. Every frame goes through the
//! format's encoder into the sink; keys pressed after a frame show in the next. An option's
//! action is answered at once, as the parent would, with the `report` for its id from
//! `RecordTarget::reports`, or with the demo line when there is none.
//!
//! [`AutoViewer`] is the person watching: it reads the reel's view after each frame and presses
//! what that person would (design 12 §12.1 S0). `demo --viewer auto` drives a live film with it
//! too.

use std::io;
use std::num::NonZeroU16;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

#[cfg(unix)]
use atuin_wrapped_film::wire::ToSidecar;
use atuin_wrapped_film::wire::{ActionId, Piece, Prose, Report, Role};

use crate::gpu::RenderError;
#[cfg(unix)]
use crate::kitty::MediumError;
use crate::play::Fps;
use crate::reel::view::{GamePhase, Hold, ReelView, Stroke};
#[cfg(unix)]
use crate::shaded::ShaderFilm;
use crate::sixel::Dither;
use crate::size::{Grid, PixelSize};
use crate::term::Zlib;
use crate::term::parse::Key;

/// The demo's answer to an action the recording has no `report` for.
const DEMO_REPORT: &str = "This is a demo, so nothing was written.";
/// A film nobody finishes stops here when `until` is `None`: the longest of Taylor's films with
/// every hold waited out is a few minutes.
#[cfg(unix)]
const LONGEST_FILM: Duration = Duration::from_mins(20);

pub(crate) struct RecordTarget {
    pub format: RecordFormat,
    pub size: PixelSize,
    pub grid: Grid,
    pub fps: Fps,
    /// Stop after this much film time; `None`: when the film finishes.
    pub until: Option<Duration>,
    /// The parent's answers to actions: a fixture's `report` lines.
    pub reports: Vec<Report>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecordFormat {
    Png,
    Rgba,
    KittyDirect {
        zlib: Zlib,
    },
    Sixel {
        registers: NonZeroU16,
        dither: Dither,
    },
}

/// Who presses the keys.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Viewer {
    /// Space after prompts, Enter at choices, types the game (design 12 §12.1 S0).
    Auto,
    /// Keys at film times.
    Keys(Vec<(Duration, Key)>),
}

/// Where recorded frames go.
pub(crate) trait FrameSink {
    /// # Errors
    /// The frame could not be written.
    fn frame(&mut self, index: u32, at: Duration, bytes: &[u8]) -> io::Result<()>;
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct RecordStats {
    pub frames: u32,
    pub bytes: u64,
    /// Bytes per scene name, in the order the scenes first appear.
    pub scenes: Vec<(String, u64)>,
}

impl RecordStats {
    fn add(&mut self, scene: &str, bytes: usize) {
        let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
        self.frames = self.frames.saturating_add(1);
        self.bytes = self.bytes.saturating_add(bytes);
        match self.scenes.iter_mut().find(|(name, _)| name == scene) {
            Some((_, total)) => *total = total.saturating_add(bytes),
            None => self.scenes.push((scene.to_owned(), bytes)),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum RecordError {
    #[error("failed to write frame {index}: {source}")]
    Write {
        index: u32,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    Render(#[from] RenderError),
    #[cfg(unix)]
    #[error(transparent)]
    Kitty(#[from] MediumError),
}

/// The parent's answer to action `id`: its line in `reports`, else the demo line.
pub(crate) fn report_for(reports: &[Report], id: ActionId) -> Report {
    reports.iter().find(|report| report.id == id).cloned().unwrap_or_else(|| Report {
        id,
        prose: Prose(vec![Piece::Text {
            text: DEMO_REPORT.to_owned(),
            role: Role::Muted,
        }]),
    })
}

/// How frame `index` at `fps` is after the start.
fn film_time(index: u32, fps: Fps) -> Duration {
    Duration::from_micros(u64::from(index) * 1_000_000 / u64::from(fps.get().get()))
}

/// Plays `film` on a fake clock at `target.fps`, writing every frame to `sink`, until `until`
/// or until the film finishes or the viewer quits.
///
/// # Errors
/// A frame failed to render or to reach `sink`.
#[cfg(unix)]
pub(crate) fn record(
    film: &mut ShaderFilm,
    viewer: &Viewer,
    target: &RecordTarget,
    sink: &mut dyn FrameSink,
) -> Result<RecordStats, RecordError> {
    use crate::film::{Film as _, FilmAction, FrameGeometry};
    use crate::outgoing::FrameNo;

    let origin = Instant::now();
    let ambient = target.format.ambient();
    film.set_ambient(ambient);
    let geometry = FrameGeometry {
        grid: target.grid,
        render: target.size,
    };
    let mut encoder = encode::FrameEncoder::new(target);
    let mut keys = Keys::new(viewer);
    let mut stats = RecordStats::default();
    for index in 0_u32.. {
        let at = film_time(index, target.fps);
        if target.until.is_some_and(|until| at >= until) {
            break;
        }
        if at >= LONGEST_FILM {
            tracing::warn!(?at, "the film never finished; the recording stops");
            break;
        }
        let Some(now) = origin.checked_add(at) else {
            break;
        };
        // `spec` steps the reel at most `max_frame_step_ms`, less than a frame below 10 fps. The
        // first frame has no frame before it to catch up from.
        if index > 0 {
            film.catch_up(now);
        }
        let spec = film.spec(now, geometry);
        let scene = film.scene();
        let bytes = encoder.frame(film, spec, scene, FrameNo(index), target.size)?;
        sink.frame(index, at, &bytes).map_err(|source| RecordError::Write { index, source })?;
        stats.add(film.scene_name(scene).unwrap_or_default(), bytes.len());
        for key in keys.due(film, at, now, target.grid) {
            match film.on_key(key, now) {
                FilmAction::Act(id) => {
                    let report = report_for(&target.reports, id);
                    film.on_parent(ToSidecar::Report(report), now);
                }
                FilmAction::Quit | FilmAction::Interrupt | FilmAction::Stop => return Ok(stats),
                FilmAction::Moved | FilmAction::Suspend | FilmAction::Ignored => {}
            }
        }
        if film.finished() {
            break;
        }
    }
    Ok(stats)
}

/// The viewer's keys, as they come due.
enum Keys {
    Auto(AutoViewer),
    /// The keys still to press, latest first; keys at one time in the order given.
    At(Vec<(Duration, Key)>),
}

impl Keys {
    fn new(viewer: &Viewer) -> Self {
        match viewer {
            Viewer::Auto => Self::Auto(AutoViewer::default()),
            Viewer::Keys(keys) => {
                let mut keys = keys.clone();
                keys.sort_by_key(|&(at, _)| at);
                keys.reverse();
                Self::At(keys)
            }
        }
    }

    /// The keys due at film time `at`, given what `film` shows at `now`.
    #[cfg(unix)]
    fn due(&mut self, film: &ShaderFilm, at: Duration, now: Instant, grid: Grid) -> Vec<Key> {
        use crate::film::Film as _;

        match self {
            Self::Auto(viewer) => {
                let view = film.reel().view(now, grid);
                let last_scene = view.scene.index.saturating_add(1) >= film.scene_count();
                viewer.key(&view, last_scene).into_iter().collect()
            }
            Self::At(keys) => due_at(keys, at),
        }
    }
}

/// Takes the keys due at `at` off `keys`, latest first, and gives them in order.
fn due_at(keys: &mut Vec<(Duration, Key)>, at: Duration) -> Vec<Key> {
    let due = keys.iter().rev().take_while(|&&(when, _)| when <= at).count();
    let first = keys.len().saturating_sub(due);
    keys.split_off(first).into_iter().rev().map(|(_, key)| key).collect()
}

#[cfg(unix)]
mod encode {
    use std::num::NonZeroU16;
    use std::path::PathBuf;

    use super::{RecordError, RecordFormat, RecordTarget};
    use crate::film::Film as _;
    use crate::kitty::{ImageIds, KittyConfig, KittyEncoder, Names};
    use crate::look::AmbientRate;
    use crate::outgoing::{FrameNo, Outgoing};
    use crate::play::palettes::Palettes;
    use crate::play::{Acks, ambient_for};
    use crate::png::encode_png;
    use crate::shaded::ShaderFilm;
    use crate::sixel::{Dither, SixelEncoder};
    use crate::size::{FrameBox, PixelSize};
    use crate::spec::FrameSpec;
    use crate::term::{Backend, KittyMedium, KittyPlacement, Route, Transient};

    /// Recording ids: valid swap ids (no zero byte), the same in every run.
    const KITTY_IDS: (u32, u32) = (0x1111_1111, 0x2222_2222);

    impl RecordFormat {
        /// How often a format's ambient motion moves. PNG and RGBA frames are the review's, so they
        /// move as kitty shared memory on a local route does.
        pub(crate) fn ambient(self) -> AmbientRate {
            let kitty = |medium| Backend::Kitty {
                medium,
                placement: KittyPlacement::Cells,
                transient: Transient::Unsupported,
            };
            let backend = match self {
                Self::Png | Self::Rgba => kitty(KittyMedium::SharedMemory),
                Self::KittyDirect { zlib } => kitty(KittyMedium::Direct { zlib }),
                Self::Sixel { registers, .. } => Backend::Sixel {
                    registers,
                    max: None,
                },
            };
            ambient_for(&backend, Route::Local)
        }
    }

    /// One format's encoder, and the last frame for an equal spec to send again.
    pub(super) struct FrameEncoder {
        kind: Kind,
        /// Scene, spec and bytes of the last frame: a hold costs no render. Kitty frames are
        /// never sent again, since their image id alternates with the frame number.
        last: Option<(usize, FrameSpec, Vec<u8>)>,
    }

    enum Kind {
        Png,
        Rgba,
        Kitty {
            encoder: KittyEncoder,
            frame_box: FrameBox,
        },
        Sixel {
            encoder: SixelEncoder,
            dither: Dither,
            frame_box: FrameBox,
            palettes: Palettes,
        },
    }

    impl FrameEncoder {
        pub(super) fn new(target: &RecordTarget) -> Self {
            let frame_box = FrameBox {
                row: NonZeroU16::MIN,
                col: NonZeroU16::MIN,
                cells: target.grid,
            };
            let kind = match target.format {
                RecordFormat::Png => Kind::Png,
                RecordFormat::Rgba => Kind::Rgba,
                RecordFormat::KittyDirect { zlib } => {
                    let (a, b) = KITTY_IDS;
                    let Some(ids) = ImageIds::swap(a, b) else {
                        unreachable!("KITTY_IDS are two different ids with no zero byte");
                    };
                    let config = KittyConfig {
                        ids,
                        medium: KittyMedium::Direct { zlib },
                        transient: Transient::Unsupported,
                        acks: Acks::Errors,
                        // Direct frames name no object or file.
                        names: Names::new(0, 0),
                        temp_base: PathBuf::new(),
                    };
                    Kind::Kitty {
                        encoder: KittyEncoder::new(config, Vec::new()),
                        frame_box,
                    }
                }
                RecordFormat::Sixel { registers, dither } => Kind::Sixel {
                    encoder: SixelEncoder::new(),
                    dither,
                    frame_box,
                    palettes: Palettes::new(registers),
                },
            };
            Self { kind, last: None }
        }

        /// Frame `frame` of scene `scene`, encoded.
        pub(super) fn frame(
            &mut self,
            film: &mut ShaderFilm,
            spec: FrameSpec,
            scene: usize,
            frame: FrameNo,
            size: PixelSize,
        ) -> Result<Vec<u8>, RecordError> {
            if let Some((last_scene, last_spec, bytes)) = &self.last
                && *last_scene == scene
                && *last_spec == spec
            {
                return Ok(bytes.clone());
            }
            let bytes = self.kind.encode(film, &spec, scene, frame, size)?;
            if !matches!(self.kind, Kind::Kitty { .. }) {
                self.last = Some((scene, spec, bytes.clone()));
            }
            Ok(bytes)
        }
    }

    impl Kind {
        fn encode(
            &mut self,
            film: &mut ShaderFilm,
            spec: &FrameSpec,
            scene: usize,
            frame: FrameNo,
            size: PixelSize,
        ) -> Result<Vec<u8>, RecordError> {
            match self {
                Self::Png => Ok(encode_png(film.render(spec, size)?)),
                Self::Rgba => Ok(film.render(spec, size)?.rgba().to_vec()),
                Self::Kitty { encoder, frame_box } => {
                    let pixels = film.render(spec, size)?;
                    Ok(bytes(&encoder.encode(frame, pixels, *frame_box)?))
                }
                Self::Sixel {
                    encoder,
                    dither,
                    frame_box,
                    palettes,
                } => {
                    let palette = palettes.get(film, scene);
                    let pixels = film.render(spec, size)?;
                    Ok(bytes(&encoder.encode(frame, pixels, palette, *dither, *frame_box)))
                }
            }
        }
    }

    fn bytes(outgoing: &Outgoing) -> Vec<u8> {
        outgoing
            .segments
            .iter()
            .map(|segment| segment.bytes.as_slice())
            .collect::<Vec<_>>()
            .concat()
    }
}

/// How long after a prompt shows Space goes in.
const PROMPT_WAIT: Duration = Duration::from_millis(1200);
/// How long after a choice shows Enter goes in.
const CHOICE_WAIT: Duration = Duration::from_millis(1500);
/// The time between two strokes in the game: 9 graphemes a second.
const STROKE: Duration = Duration::from_nanos(1_000_000_000 / 9);
/// Right strokes before the one wrong stroke, or fewer in a shorter target.
const WRONG_AFTER: usize = 2;

/// The person watching (design 12 §12.1 S0): Space 1.2 s after a prompt shows, Enter 1.5 s after
/// a choice shows and at the end of the last scene, the game's target typed at 9 graphemes a
/// second with one wrong stroke and its Backspace, and at the card that ends the film `c` 1.2 s
/// after its prompt shows, then `q` 1.2 s after the notice.
///
/// It reads only the reel's view, on the media clock, so it waits out an action's report and a
/// suspend like a person would.
#[derive(Debug, Default)]
pub(crate) struct AutoViewer {
    /// Media time of the last key pressed.
    last_press: Option<Duration>,
    /// The hold on screen, by scene, screen and kind, and when it was first seen.
    hold: Option<((usize, u16, Hold), Duration)>,
    game: Option<Typing>,
    /// Whether it copied the card.
    copied: bool,
}

/// The game being typed.
#[derive(Debug, Clone, Copy)]
struct Typing {
    /// Scene and screen.
    at: (usize, u16),
    /// When the next stroke is due: strokes keep to 9 a second however frames fall.
    due: Duration,
    blundered: bool,
}

impl AutoViewer {
    /// The key to press after a frame that showed `view`; `last_scene`: no scene follows
    /// `view`'s.
    pub(crate) fn key(&mut self, view: &ReelView<'_>, last_scene: bool) -> Option<Key> {
        let now = view.media;
        let hold = view.scene.hold;
        let held_since = self.held_since(view, now);
        if view.leaving.is_some() {
            return None;
        }
        let shown = view
            .prompt
            .as_ref()
            .map_or(held_since, |prompt| now.saturating_sub(prompt.since_shown));
        match hold {
            Hold::End if view.card.is_some() => {
                let key = if self.copied {
                    'q'
                } else {
                    'c'
                };
                let pressed = self.after(shown, PROMPT_WAIT, now, Key::Char(key));
                self.copied |= pressed.is_some();
                pressed
            }
            Hold::Game => self.stroke(view, now),
            Hold::Choice => self.after(shown, CHOICE_WAIT, now, Key::Enter),
            Hold::End if last_scene => self.after(shown, PROMPT_WAIT, now, Key::Enter),
            Hold::Key | Hold::End => self.after(shown, PROMPT_WAIT, now, Key::Char(' ')),
            Hold::Typing | Hold::Action => None,
        }
    }

    fn held_since(&mut self, view: &ReelView<'_>, now: Duration) -> Duration {
        let hold = (view.scene.index, view.scene.screen, view.scene.hold);
        match self.hold {
            Some((seen, since)) if seen == hold => since,
            _ => {
                self.hold = Some((hold, now));
                now
            }
        }
    }

    /// `key` once `wait` has passed since `shown`, and again each `wait` that it changes nothing.
    fn after(&mut self, shown: Duration, wait: Duration, now: Duration, key: Key) -> Option<Key> {
        let from = self.last_press.map_or(shown, |last| last.max(shown));
        if now < from.saturating_add(wait) {
            return None;
        }
        Some(self.press(now, key))
    }

    /// The next stroke of the game: the target's graphemes in order, one wrong stroke after
    /// [`WRONG_AFTER`] right ones, and Backspace for it.
    fn stroke(&mut self, view: &ReelView<'_>, now: Duration) -> Option<Key> {
        let game = view.screen.game.as_ref()?;
        if !matches!(game.phase, GamePhase::Go | GamePhase::Typing) {
            return None;
        }
        let at = (view.scene.index, view.scene.screen);
        let typing = match self.game {
            Some(typing) if typing.at == at => typing,
            _ => Typing {
                at,
                due: now,
                blundered: false,
            },
        };
        if now < typing.due {
            self.game = Some(typing);
            return None;
        }
        let right = game.graphemes.iter().take_while(|g| g.stroke == Stroke::Right).count();
        let wrong = game.graphemes.iter().any(|g| g.stroke == Stroke::Wrong);
        let next = game.graphemes.get(right);
        let blunder =
            !typing.blundered && right == WRONG_AFTER.min(game.graphemes.len().saturating_sub(1));
        let key = match next {
            _ if wrong => Key::Backspace,
            Some(next) if blunder => Key::Char(wrong_for(&next.text)),
            Some(next) => Key::Char(next.text.chars().next()?),
            None => return None,
        };
        self.game = Some(Typing {
            at,
            due: typing.due.saturating_add(STROKE),
            blundered: typing.blundered || (blunder && !wrong),
        });
        Some(self.press(now, key))
    }

    const fn press(&mut self, now: Duration, key: Key) -> Key {
        self.last_press = Some(now);
        key
    }
}

/// A key that types something other than `grapheme`.
fn wrong_for(grapheme: &str) -> char {
    if grapheme == "#" {
        '%'
    } else {
        '#'
    }
}
