//! The decision table (04-detection.md §4.7) and the names and hints people see (07 §7.3).
//!
//! [`decide`] is pure: the probe fills an [`Answers`] as replies arrive and hands it over with the
//! hints, the options and the window size read after the probe, so tests feed measured fixtures
//! without a terminal. Two choices go past the design's tables: a forced backend never gives the
//! other one under tmux (forced kitty skips T3, forced sixel skips T2), and a sixel pick is checked
//! against the sixel image area (one row shorter) as well as row 3's whole grid.
#![cfg_attr(not(unix), allow(dead_code, reason = "only the unix probe decides"))]

use std::fmt;
use std::num::NonZeroU16;
use std::time::Duration;

use super::geometry::{Fit, SixelLimits, cell_from, is_real_cell, pane_cell, too_small};
use super::parse::{Answer, mode_supported};
use super::tmux::{ClientSixel, PaneFacts};
use super::{
    Backend, BackendChoice, Caps, FenceKind, Hints, KittyMedium, KittyPlacement, ProbeOptions,
    ResizeReports, Rex, Route, SixelRegisters, Ssh, SyncOutput, TerminalName, Terminals, Transient,
    Unsupported, WindowSize, Zellij, Zlib,
};
use crate::kitty::{
    OUTER_DIRECT, OUTER_SHM, OUTER_TEMP_FILE, OUTER_TRANSIENT, PROBE_DIRECT, PROBE_SHM,
    PROBE_TEMP_FILE, PROBE_TRANSIENT, PROBE_ZLIB,
};
use crate::size::{CellSize, Grid, PixelScale, PixelSize};

/// The round trip above which the terminal counts as remote; kitty's local one reached 4.7 ms.
const REMOTE_ROUND_TRIP: Duration = Duration::from_millis(10);
/// The sixel registers asked for, and assumed when the count can't be read.
const SIXEL_REGISTERS: NonZeroU16 = NonZeroU16::MIN.saturating_add(255);
/// iTerm2 refuses sixel images taller than this many text rows (sixel.md §4).
const ITERM_MAX_ROWS: NonZeroU16 = NonZeroU16::MIN.saturating_add(254);
/// Konsole's XTVERSION prefix and its DA2 id, the second number of `CSI > 1;115;0 c`.
const KONSOLE: &str = "Konsole";
const KONSOLE_DA2: u16 = 115;
/// The oldest kitty that draws Unicode placeholders, as (major, minor).
const KITTY_PLACEHOLDERS: (u32, u32) = (0, 28);
/// The cell size when nothing reported one: kitty scales the frame to its cells, so it plays,
/// though not one image pixel to one screen pixel; 10x20 is Windows Terminal's virtual sixel cell.
const KITTY_CELL: CellSize = CellSize {
    width: NonZeroU16::MIN.saturating_add(7),
    height: NonZeroU16::MIN.saturating_add(15),
};
const SIXEL_CELL: CellSize = CellSize {
    width: NonZeroU16::MIN.saturating_add(9),
    height: NonZeroU16::MIN.saturating_add(19),
};

impl fmt::Display for TerminalName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Kitty { .. } => "kitty",
            Self::Ghostty => "Ghostty",
            Self::WezTerm => "WezTerm",
            Self::Konsole => "Konsole",
            Self::ITerm2 => "iTerm2",
            Self::Foot => "foot",
            Self::XTerm => "xterm",
            Self::Contour => "contour",
            Self::Mlterm => "mlterm",
            Self::VsCode => "VS Code's terminal",
            Self::TerminalApp => "Terminal.app",
            Self::Vte | Self::Unknown => "this terminal",
            Self::Neovim => "neovim's or vim's terminal",
            Self::Tmux => "tmux",
            Self::Zellij => "zellij",
            // The terminal wrote this text; its control characters must not reach the screen.
            Self::Other(text) => return f.write_str(&printable(text)),
        };
        f.write_str(name)
    }
}

impl TerminalName {
    /// The terminal an XTVERSION answer names, by prefix (04-detection.md §4.9).
    fn from_version(text: &str) -> Self {
        const PREFIXES: [(&str, TerminalName); 12] = [
            ("ghostty", TerminalName::Ghostty),
            ("WezTerm", TerminalName::WezTerm),
            (KONSOLE, TerminalName::Konsole),
            ("iTerm2", TerminalName::ITerm2),
            ("foot(", TerminalName::Foot),
            ("XTerm(", TerminalName::XTerm),
            ("contour", TerminalName::Contour),
            ("mlterm", TerminalName::Mlterm),
            ("xterm.js(", TerminalName::VsCode),
            ("VTE(", TerminalName::Vte),
            ("libvterm(", TerminalName::Neovim),
            ("tmux ", TerminalName::Tmux),
        ];
        if let Some(rest) = text.strip_prefix("kitty(") {
            return Self::Kitty {
                version: rest.strip_suffix(')').map(str::to_owned),
            };
        }
        PREFIXES
            .into_iter()
            .find(|(prefix, _)| text.starts_with(prefix))
            .map_or_else(|| Self::Other(text.to_owned()), |(_, name)| name)
    }

    /// XTVERSION's name, else `TERM_PROGRAM`'s, else `Unknown`.
    fn detect(version: Option<&str>, term_program: Option<&str>) -> Self {
        if let Some(text) = version {
            return Self::from_version(text);
        }
        match term_program {
            Some("Apple_Terminal") => Self::TerminalApp,
            Some("vscode") => Self::VsCode,
            Some("iTerm.app") => Self::ITerm2,
            Some("WezTerm") => Self::WezTerm,
            _ => Self::Unknown,
        }
    }
}

/// `text` without control characters.
fn printable(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

impl fmt::Display for Caps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "backend: {}", BackendText(&self.backend))?;
        writeln!(f, "terminal: {}", self.terminal)?;
        match &self.version_text {
            Some(text) => writeln!(f, "version: {}", printable(text))?,
            None => writeln!(f, "version: none")?,
        }
        writeln!(f, "grid: {}x{}", self.grid.cols, self.grid.rows)?;
        writeln!(f, "cell: {}x{} px", self.cell.width, self.cell.height)?;
        writeln!(f, "scale: {}", self.scale.get())?;
        let sync = match self.sync {
            SyncOutput::Supported => "yes",
            SyncOutput::Unsupported => "no",
        };
        writeln!(f, "sync: {sync}")?;
        let route = match self.route {
            Route::Local => "local",
            Route::Remote => "remote",
            Route::Tmux => "tmux",
        };
        writeln!(f, "route: {route}")?;
        let fence = match self.fence {
            FenceKind::Da1 => "DA1",
            FenceKind::FileRead => "file read",
            FenceKind::Clock => "clock",
        };
        writeln!(f, "fence: {fence}")?;
        writeln!(f, "round trip: {:?}", self.round_trip)?;
        if self.notes.is_empty() {
            return write!(f, "notes: none");
        }
        write!(f, "notes: {}", self.notes.join("; "))
    }
}

/// `kitty, shared memory, cells, N=1` or `sixel, 256 registers, largest unlimited`.
pub(super) struct BackendText<'a>(pub(super) &'a Backend);

impl fmt::Display for BackendText<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self.0 {
            Backend::Kitty {
                medium,
                placement,
                transient,
            } => {
                let medium = match medium {
                    KittyMedium::SharedMemory => "shared memory",
                    KittyMedium::TempFile => "temp file",
                    KittyMedium::Direct { zlib: Zlib::On } => "direct with zlib",
                    KittyMedium::Direct { zlib: Zlib::Off } => "direct",
                };
                let placement = match placement {
                    KittyPlacement::Cells => "cells",
                    KittyPlacement::Placeholders => "placeholders",
                };
                let transient = match transient {
                    Transient::Supported => "N=1",
                    Transient::Unsupported => "no N=1",
                };
                write!(f, "kitty, {medium}, {placement}, {transient}")
            }
            Backend::Sixel { registers, max } => {
                write!(f, "sixel, {registers} registers, largest ")?;
                match max {
                    Some(max) => write!(f, "{}x{}", max.width(), max.height()),
                    None => f.write_str("unlimited"),
                }
            }
        }
    }
}

impl Unsupported {
    /// One line telling the user what would give them the animated version, if anything would.
    #[must_use]
    pub fn hint(&self) -> Option<String> {
        let hint = match self {
            Self::Platform
            | Self::NotATerminal
            | Self::DumbTerminal
            | Self::LinuxConsole
            | Self::NoAnswer { .. } => return None,
            Self::Background => {
                "run atuin wrapped in the foreground for the animated version".to_owned()
            }
            Self::NoGraphics { terminal } => no_graphics_hint(terminal),
            Self::BrokenGraphics {
                terminal: TerminalName::Zellij,
            } => "run atuin wrapped outside zellij for the animated version".to_owned(),
            Self::BrokenGraphics { terminal } => format!(
                "{terminal} can't play the animated version; kitty, Ghostty, iTerm2 or Rex can"
            ),
            Self::Unproven { terminal } => {
                format!("atuin wrapped --mode gfx tries the animated version in {terminal}")
            }
            Self::TooSmall { .. } => {
                "make the window at least 80x24 cells for the animated version".to_owned()
            }
            Self::TmuxPassthroughOff => "run tmux set -p allow-passthrough on in this pane for \
                                         the animated version"
                .to_owned(),
            Self::TmuxNoGraphics { outer } => format!(
                "{outer} can't show images through tmux; run atuin wrapped outside tmux for the \
                 animated version"
            ),
            Self::TmuxSeveralClients { clients } => format!(
                "this pane is shown in {clients} tmux clients; detach the others for the animated \
                 version"
            ),
        };
        Some(hint)
    }
}

fn no_graphics_hint(terminal: &TerminalName) -> String {
    match terminal {
        TerminalName::Neovim => "neovim's or vim's terminal can't show images; open a plain kitty \
                                 or Ghostty window for the animated version"
            .to_owned(),
        TerminalName::VsCode => "turn on terminal.integrated.enableImages in VS Code for the \
                                 animated version"
            .to_owned(),
        TerminalName::TerminalApp => "Terminal.app can't show images; kitty, Ghostty or iTerm2 \
                                      can play the animated version"
            .to_owned(),
        TerminalName::Vte => "this terminal ships with sixel images off; kitty or Ghostty can \
                              play the animated version"
            .to_owned(),
        TerminalName::Kitty { .. }
        | TerminalName::Ghostty
        | TerminalName::WezTerm
        | TerminalName::Konsole
        | TerminalName::ITerm2
        | TerminalName::Foot
        | TerminalName::XTerm
        | TerminalName::Contour
        | TerminalName::Mlterm
        | TerminalName::Tmux
        | TerminalName::Zellij
        | TerminalName::Other(_)
        | TerminalName::Unknown => format!(
            "{terminal} can't show images; kitty, Ghostty, iTerm2 or Rex can play the animated \
             version"
        ),
    }
}

/// What batch A (and, under tmux, batch B) answered. The probe fills it with [`Answers::note`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answers {
    /// Batch A's DA1 attributes; `None` when none came before the deadline.
    pub da1: Option<Vec<u16>>,
    /// Probe ids answered `OK` before DA1 (answers come in order, so later ones are stale).
    pub kitty_ok: Vec<u32>,
    pub version: Option<String>,
    pub da2: Option<Vec<u16>>,
    /// The `16t` answer.
    pub cell: Option<CellSize>,
    /// The `14t` answer.
    pub text_area: Option<PixelSize>,
    /// A `CSI 48;..t` report.
    pub resized: Option<WindowSize>,
    /// DECRPM values for 2026 and 2048.
    pub sync: Option<u8>,
    pub resize_reports: Option<u8>,
    /// Answers about the register count as `(status, count)`, in order: the 256-register request's
    /// and then the read's, or only the read's when the request went unanswered.
    pub registers: Vec<(u16, Option<u16>)>,
    /// The `?2` read: the largest sixel image.
    pub largest: Option<PixelSize>,
    /// iTerm2's `ReportCellSize` scale.
    pub backing_scale: Option<PixelScale>,
    /// The outer terminal through tmux passthrough; `None` when batch B's DA1 never came.
    pub outer: Option<Outer>,
    pub pane: PaneFacts,
    /// The DA1 deadline used, for `NoAnswer`.
    pub waited: Duration,
    /// Median of the DA1 round trips.
    pub round_trip: Duration,
}

/// What the outer terminal answered to batch B.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outer {
    pub kitty_ok: Vec<u32>,
    pub version: Option<String>,
    pub cell: Option<CellSize>,
}

impl Answers {
    /// Whether batch A's 256-register request took, changing the terminal's count, whatever
    /// backend plays.
    #[must_use]
    pub fn register_request(&self) -> SixelRegisters {
        sixel_registers(&self.registers).1
    }

    /// Folds in one answer to batch A or a later read. A second DA1 is the caller's to time.
    pub fn note(&mut self, answer: Answer) {
        match answer {
            Answer::Kitty(reply) if self.da1.is_none() && reply.reply.is_ok() => {
                self.kitty_ok.push(reply.id);
            }
            Answer::Da1 { attrs } if self.da1.is_none() => self.da1 = Some(attrs),
            Answer::Da2 { params } => _ = self.da2.get_or_insert(params),
            Answer::Version(text) => _ = self.version.get_or_insert(text),
            Answer::CellSize { width, height } => self.cell = cell(width, height),
            Answer::TextArea { width, height } => {
                self.text_area = PixelSize::new(width, height).ok();
            }
            Answer::Resized(size) => self.resized = Some(size),
            Answer::Mode { mode: 2026, value } => self.sync = Some(value),
            Answer::Mode { mode: 2048, value } => self.resize_reports = Some(value),
            Answer::Graphics {
                item: 1,
                status,
                values,
            } => self.registers.push((status, values.first().copied())),
            Answer::Graphics {
                item: 2,
                status: 0,
                values,
            } => {
                if let [width, height, ..] = values[..] {
                    self.largest = PixelSize::new(width, height).ok();
                }
            }
            Answer::ITermCellSize { scale, .. } => {
                self.backing_scale = Some(PixelScale::from_reported(scale));
            }
            Answer::Kitty(_)
            | Answer::Da1 { .. }
            | Answer::Mode { .. }
            | Answer::Graphics { .. }
            | Answer::Status
            | Answer::Focus(_) => {}
        }
    }

    pub fn is_tmux(&self) -> bool {
        self.version.as_deref().is_some_and(|text| text.starts_with("tmux "))
            || self.da2.as_deref().is_some_and(|params| params.first() == Some(&84))
    }

    pub fn da1_has(&self, attr: u16) -> bool {
        self.da1.as_deref().is_some_and(|attrs| attrs.contains(&attr))
    }
}

impl Outer {
    /// Folds in one answer to batch B that arrived before its DA1.
    pub fn note(&mut self, answer: Answer) {
        match answer {
            Answer::Kitty(reply) if reply.reply.is_ok() => self.kitty_ok.push(reply.id),
            Answer::Version(text) => _ = self.version.get_or_insert(text),
            Answer::CellSize { width, height } => self.cell = cell(width, height),
            Answer::Kitty(_)
            | Answer::Da1 { .. }
            | Answer::Da2 { .. }
            | Answer::TextArea { .. }
            | Answer::Resized(_)
            | Answer::Mode { .. }
            | Answer::Graphics { .. }
            | Answer::Status
            | Answer::ITermCellSize { .. }
            | Answer::Focus(_) => {}
        }
    }

    fn is_tmux(&self) -> bool {
        self.version.as_deref().is_some_and(|text| text.starts_with("tmux "))
    }
}

fn cell(width: u16, height: u16) -> Option<CellSize> {
    Some(CellSize {
        width: NonZeroU16::new(width)?,
        height: NonZeroU16::new(height)?,
    })
}

/// What the probe sets up from a decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// Everything but `notes`, which the probe adds.
    pub caps: Caps,
    pub fallbacks: Vec<KittyMedium>,
    pub fit: Fit,
    pub resize_reports: ResizeReports,
    pub registers: SixelRegisters,
}

/// The backend a table row picked, before the caps around it are filled in.
enum Pick {
    Kitty {
        media: Media,
        placement: KittyPlacement,
        fence: FenceKind,
    },
    Sixel {
        fence: FenceKind,
    },
}

/// A kitty medium, the probed ones to fall back to (best first), and whether `N=1` works.
struct Media {
    medium: KittyMedium,
    fallbacks: Vec<KittyMedium>,
    transient: Transient,
}

/// The decision table of 04-detection.md §4.7; the first matching row wins.
///
/// # Errors
/// The [`Unsupported`] reason of the row that matched.
pub fn decide(
    answers: &Answers,
    hints: &Hints,
    options: ProbeOptions,
    size: WindowSize,
) -> Result<Decision, Unsupported> {
    if answers.da1.is_none() {
        return silent(answers, hints, options.backend, size);
    }
    let tmux = answers.is_tmux();
    let grid = size.grid;
    let known_cell = known_cell(answers, size, tmux);
    let too_small_for = |fit| known_cell.is_some_and(|cell| too_small(fit, grid, cell));
    let (min_cols, min_rows) = super::geometry::MIN_GRID;
    if grid.cols.get() < min_cols || grid.rows.get() < min_rows || too_small_for(Fit::Kitty) {
        return Err(too_small_error(grid));
    }
    let route = if tmux {
        Route::Tmux
    } else if hints.ssh() == Ssh::Yes || answers.round_trip > REMOTE_ROUND_TRIP {
        Route::Remote
    } else {
        Route::Local
    };
    if options.backend == BackendChoice::Auto && options.terminals == Terminals::Proven {
        proven(answers, hints, tmux)?;
    }
    let pick = if tmux {
        tmux_pick(answers, options.backend)?
    } else {
        local_pick(answers, hints, options.backend, route)?
    };
    let caps = |backend, cell, scale, fence| Caps {
        backend,
        terminal: terminal_name(answers, hints, tmux),
        version_text: terminal_version(answers).map(str::to_owned),
        grid,
        cell,
        scale,
        sync: if answers.sync.is_some_and(mode_supported) {
            SyncOutput::Supported
        } else {
            SyncOutput::Unsupported
        },
        route,
        fence,
        round_trip: answers.round_trip,
        notes: Vec::new(),
    };
    let resize_reports = if answers.resize_reports.is_some_and(mode_supported) {
        ResizeReports::On
    } else {
        ResizeReports::Off
    };
    let iterm = is_iterm(answers.version.as_deref(), hints);
    // iTerm2 reports points; every other terminal is taken to report device pixels.
    let scale = answers.backing_scale.filter(|_| iterm).unwrap_or(PixelScale::ONE);
    match pick {
        Pick::Kitty {
            media,
            placement,
            fence,
        } => {
            let backend = Backend::Kitty {
                medium: media.medium,
                placement,
                transient: media.transient,
            };
            Ok(Decision {
                caps: caps(backend, known_cell.unwrap_or(KITTY_CELL), scale, fence),
                fallbacks: media.fallbacks,
                fit: Fit::Kitty,
                resize_reports,
                registers: answers.register_request(),
            })
        }
        Pick::Sixel { fence } => {
            let limits = SixelLimits {
                max: answers.largest.or_else(|| largest_by_brand(answers.version.as_deref())),
                max_text_rows: iterm.then_some(ITERM_MAX_ROWS),
            };
            let fit = Fit::Sixel(limits);
            if too_small_for(fit) {
                return Err(too_small_error(grid));
            }
            let (count, registers) = sixel_registers(&answers.registers);
            let backend = Backend::Sixel {
                registers: count,
                max: limits.max,
            };
            Ok(Decision {
                caps: caps(backend, known_cell.unwrap_or(SIXEL_CELL), scale, fence),
                fallbacks: Vec::new(),
                fit,
                resize_reports,
                registers,
            })
        }
    }
}

/// Rows 1 and 2: no DA1. A forced backend plays on the clock, kitty direct only so no file
/// can leak, sixel with default limits.
fn silent(
    answers: &Answers,
    hints: &Hints,
    backend: BackendChoice,
    size: WindowSize,
) -> Result<Decision, Unsupported> {
    let (backend, fit, cell) = match backend {
        BackendChoice::Auto => {
            return Err(Unsupported::NoAnswer {
                waited: answers.waited,
            });
        }
        BackendChoice::Kitty => (
            Backend::Kitty {
                medium: KittyMedium::Direct { zlib: Zlib::Off },
                placement: KittyPlacement::Cells,
                transient: Transient::Unsupported,
            },
            Fit::Kitty,
            KITTY_CELL,
        ),
        BackendChoice::Sixel => (
            Backend::Sixel {
                registers: SIXEL_REGISTERS,
                max: None,
            },
            Fit::Sixel(SixelLimits::default()),
            SIXEL_CELL,
        ),
    };
    let caps = Caps {
        backend,
        terminal: TerminalName::detect(None, hints.term_program()),
        version_text: None,
        grid: size.grid,
        cell: cell_from(size).unwrap_or(cell),
        scale: PixelScale::ONE,
        sync: SyncOutput::Unsupported,
        route: match hints.ssh() {
            Ssh::Yes => Route::Remote,
            Ssh::No => Route::Local,
        },
        fence: FenceKind::Clock,
        round_trip: Duration::ZERO,
        notes: Vec::new(),
    };
    Ok(Decision {
        caps,
        fallbacks: Vec::new(),
        fit,
        resize_reports: ResizeReports::Off,
        registers: SixelRegisters::Untouched,
    })
}

/// Rows 5 to 9, outside tmux.
fn local_pick(
    answers: &Answers,
    hints: &Hints,
    backend: BackendChoice,
    route: Route,
) -> Result<Pick, Unsupported> {
    let ok = |id| answers.kitty_ok.contains(&id);
    let kitty = || Pick::Kitty {
        media: local_media(&ok, route),
        placement: KittyPlacement::Cells,
        fence: FenceKind::Da1,
    };
    let sixel = Pick::Sixel {
        fence: FenceKind::Da1,
    };
    match backend {
        BackendChoice::Kitty => Ok(kitty()),
        BackendChoice::Sixel => Ok(sixel),
        BackendChoice::Auto if ok(PROBE_DIRECT) => Ok(kitty()),
        BackendChoice::Auto if answers.da1_has(4) => Ok(sixel),
        BackendChoice::Auto => Err(Unsupported::NoGraphics {
            terminal: TerminalName::detect(answers.version.as_deref(), hints.term_program()),
        }),
    }
}

/// Shared memory if it worked, else a temp file if it worked, else direct (with zlib only on a
/// remote route); the others that worked follow as fallbacks.
fn local_media(ok: &impl Fn(u32) -> bool, route: Route) -> Media {
    let zlib = if route == Route::Remote && ok(PROBE_ZLIB) {
        Zlib::On
    } else {
        Zlib::Off
    };
    let files = file_media(ok, PROBE_SHM, PROBE_TEMP_FILE);
    let direct = KittyMedium::Direct { zlib };
    let (medium, fallbacks) = match files.split_first() {
        Some((&first, rest)) => (first, rest.iter().copied().chain([direct]).collect()),
        None => (direct, Vec::new()),
    };
    Media {
        medium,
        fallbacks,
        transient: transient(ok(PROBE_TRANSIENT)),
    }
}

fn file_media(ok: &impl Fn(u32) -> bool, shm: u32, temp_file: u32) -> Vec<KittyMedium> {
    [(shm, KittyMedium::SharedMemory), (temp_file, KittyMedium::TempFile)]
        .into_iter()
        .filter(|&(id, _)| ok(id))
        .map(|(_, medium)| medium)
        .collect()
}

const fn transient(ok: bool) -> Transient {
    if ok {
        Transient::Supported
    } else {
        Transient::Unsupported
    }
}

/// The tmux table, T1 to T6.
fn tmux_pick(answers: &Answers, backend: BackendChoice) -> Result<Pick, Unsupported> {
    let outer = answers.outer.as_ref();
    let placeholders = outer
        .filter(|outer| backend != BackendChoice::Sixel && !outer.is_tmux())
        .and_then(outer_media);
    let several = match (placeholders, answers.pane.clients) {
        (Some(media), None | Some(0 | 1)) => {
            return Ok(Pick::Kitty {
                media,
                placement: KittyPlacement::Placeholders,
                fence: FenceKind::FileRead,
            });
        }
        // Each frame goes out as a shared-memory object or a temp file, and every client's
        // terminal gets the same name. The first terminal to load a frame deletes it, so the
        // others miss the frame.
        (Some(_), Some(clients)) => Some(clients),
        (None, _) => None,
    };
    let tmux_sixel = answers.da1_has(4) && answers.pane.sixel == Some(ClientSixel::Yes);
    match backend {
        BackendChoice::Sixel => {
            return Ok(Pick::Sixel {
                fence: FenceKind::Da1,
            });
        }
        BackendChoice::Auto if tmux_sixel => {
            return Ok(Pick::Sixel {
                fence: FenceKind::Da1,
            });
        }
        BackendChoice::Auto | BackendChoice::Kitty => {}
    }
    if let Some(clients) = several {
        return Err(Unsupported::TmuxSeveralClients { clients });
    }
    let Some(outer) = outer else {
        return Err(Unsupported::TmuxPassthroughOff);
    };
    Err(Unsupported::TmuxNoGraphics {
        outer: TerminalName::detect(outer.version.as_deref(), None),
    })
}

/// Whether the terminal, or the outer terminal under tmux, is Konsole, by its XTVERSION or, for
/// releases that don't answer one, its DA2 id. Konsole takes kitty and sixel images, but on Linux
/// the film doesn't play well in it.
fn is_konsole(answers: &Answers) -> bool {
    let outer = answers.outer.as_ref().and_then(|outer| outer.version.as_deref());
    [answers.version.as_deref(), outer].into_iter().flatten().any(|text| text.starts_with(KONSOLE))
        || answers.da2.as_deref().is_some_and(|params| params.get(1) == Some(&KONSOLE_DA2))
}

/// T2 without the client count: the outer terminal loaded direct and file probes and draws
/// placeholders. `WezTerm` and Konsole have no placeholders, and direct frames through tmux lag.
fn outer_media(outer: &Outer) -> Option<Media> {
    let ok = |id| outer.kitty_ok.contains(&id);
    if !ok(OUTER_DIRECT) || !draws_placeholders(outer.version.as_deref()?) {
        return None;
    }
    let files = file_media(&ok, OUTER_SHM, OUTER_TEMP_FILE);
    let (&medium, fallbacks) = files.split_first()?;
    Some(Media {
        medium,
        fallbacks: fallbacks.to_vec(),
        transient: transient(ok(OUTER_TRANSIENT)),
    })
}

/// Ghostty, or kitty 0.28 or newer.
fn draws_placeholders(version: &str) -> bool {
    let release = || -> Option<(u32, u32)> {
        let number = version.strip_prefix("kitty(")?.strip_suffix(')')?;
        let mut parts = number.split('.');
        Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
    };
    version.starts_with("ghostty") || release().is_some_and(|release| release >= KITTY_PLACEHOLDERS)
}

/// The cell size in pixels, first that applies (04-detection.md §4.8); `None` when nothing
/// reported one. Under tmux, the outer `16t` first, and never tmux's made-up 16x32.
fn known_cell(answers: &Answers, size: WindowSize, tmux: bool) -> Option<CellSize> {
    let real = |cell: &CellSize| is_real_cell(*cell, tmux);
    let text_area = || {
        let px = answers.text_area?;
        cell_from(WindowSize {
            grid: size.grid,
            px: Some(px),
        })
    };
    answers
        .resized
        .and_then(cell_from)
        .or_else(|| answers.outer.as_ref().and_then(|outer| outer.cell))
        .or_else(|| answers.cell.filter(real))
        .or_else(|| pane_cell(size, tmux))
        .or_else(|| text_area().filter(real))
}

const fn too_small_error(grid: Grid) -> Unsupported {
    Unsupported::TooSmall {
        cols: grid.cols.get(),
        rows: grid.rows.get(),
    }
}

/// The outer terminal under tmux when passthrough reached it, tmux when it didn't.
fn terminal_name(answers: &Answers, hints: &Hints, tmux: bool) -> TerminalName {
    match &answers.outer {
        Some(outer) => TerminalName::detect(outer.version.as_deref(), None),
        None if tmux => TerminalName::Tmux,
        None => TerminalName::detect(answers.version.as_deref(), hints.term_program()),
    }
}

/// Refuses a terminal outside the ones in which the film is known to play well.
///
/// Rex is known by `REX_BLOCK`, which a terminal started from a Rex shell inherits. That terminal's
/// XTVERSION names it, so a variable from Rex counts only when XTVERSION names no other terminal.
fn proven(answers: &Answers, hints: &Hints, tmux: bool) -> Result<(), Unsupported> {
    // zellij draws the images itself and answers DA1 before it has, so the fences can't tell
    // how slowly the frames reach the screen.
    if hints.zellij() == Zellij::Yes {
        return Err(Unsupported::BrokenGraphics {
            terminal: TerminalName::Zellij,
        });
    }
    if is_konsole(answers) {
        return Err(Unsupported::BrokenGraphics {
            terminal: TerminalName::Konsole,
        });
    }
    match terminal_name(answers, hints, tmux) {
        TerminalName::Kitty { .. } | TerminalName::Ghostty | TerminalName::ITerm2 => Ok(()),
        TerminalName::Other(_) | TerminalName::Unknown if hints.rex() == Rex::Yes => Ok(()),
        terminal => Err(Unsupported::Unproven { terminal }),
    }
}

fn terminal_version(answers: &Answers) -> Option<&str> {
    answers.outer.as_ref().map_or(answers.version.as_deref(), |outer| outer.version.as_deref())
}

fn is_iterm(version: Option<&str>, hints: &Hints) -> bool {
    version.map_or_else(
        || hints.term_program() == Some("iTerm.app"),
        |text| text.starts_with("iTerm2"),
    )
}

/// xterm's and contour's largest sixel image when `?2` didn't answer (sixel.md §4).
fn largest_by_brand(version: Option<&str>) -> Option<PixelSize> {
    let version = version?;
    if version.starts_with("XTerm(") {
        return PixelSize::new(1000, 1000).ok();
    }
    if version.starts_with("contour") {
        return PixelSize::new(800, 600).ok();
    }
    None
}

/// The register count (the read clamped to 256, else 256) and whether the 256 request succeeded.
fn sixel_registers(answers: &[(u16, Option<u16>)]) -> (NonZeroU16, SixelRegisters) {
    let (request, read) = match answers {
        [request, read, ..] => (Some(request), Some(read)),
        [read] => (None, Some(read)),
        [] => (None, None),
    };
    let count = read
        .filter(|(status, _)| *status == 0)
        .and_then(|&(_, count)| count)
        .and_then(|count| NonZeroU16::new(count.min(SIXEL_REGISTERS.get())))
        .unwrap_or(SIXEL_REGISTERS);
    let registers = if request.is_some_and(|(status, _)| *status == 0) {
        SixelRegisters::Set
    } else {
        SixelRegisters::Untouched
    };
    (count, registers)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use rstest::{fixture, rstest};

    use super::*;

    /// A 120x40 window of 10x20 px cells.
    #[fixture]
    fn size() -> WindowSize {
        WindowSize {
            grid: Grid {
                cols: NonZeroU16::MIN.saturating_add(119),
                rows: NonZeroU16::MIN.saturating_add(39),
            },
            px: PixelSize::new(1200, 800).ok(),
        }
    }

    /// A terminal that answers XTVERSION with `version` and takes sixel images.
    fn sixel_terminal(version: Option<&str>) -> Answers {
        Answers {
            da1: Some(vec![62, 4]),
            version: version.map(str::to_owned),
            ..Answers::default()
        }
    }

    fn hints(vars: &[(&str, &str)]) -> Hints {
        Hints::from_lookup(|name| {
            vars.iter().find(|(key, _)| *key == name).map(|(_, value)| OsString::from(value))
        })
    }

    const REX: &[(&str, &str)] = &[("REX_BLOCK", "block-1")];

    #[rstest]
    #[case::kitty(Some("kitty(0.40.1)"), &[], None)]
    #[case::ghostty(Some("ghostty 1.2.0"), &[], None)]
    #[case::iterm(Some("iTerm2 3.5.0"), &[], None)]
    #[case::iterm_by_term_program(None, &[("TERM_PROGRAM", "iTerm.app")], None)]
    #[case::rex(None, REX, None)]
    #[case::rex_with_its_own_version(Some("rex 0.1.0"), REX, None)]
    #[case::foot(Some("foot(1.20.0)"), &[], Some(TerminalName::Foot))]
    #[case::foot_started_from_rex(Some("foot(1.20.0)"), REX, Some(TerminalName::Foot))]
    #[case::wezterm(Some("WezTerm 20240203"), &[], Some(TerminalName::WezTerm))]
    #[case::unknown(None, &[], Some(TerminalName::Unknown))]
    fn plays_by_default_only_in_proven_terminals(
        size: WindowSize,
        #[case] version: Option<&str>,
        #[case] vars: &[(&str, &str)],
        #[case] refused: Option<TerminalName>,
    ) {
        let decision =
            decide(&sixel_terminal(version), &hints(vars), ProbeOptions::default(), size);
        assert_eq!(decision.err(), refused.map(|terminal| Unsupported::Unproven { terminal }));
    }

    /// Konsole and zellij show images, but the film plays badly in them.
    #[rstest]
    #[case::konsole(Some("Konsole 23.08.5"), &[], TerminalName::Konsole)]
    #[case::zellij_in_kitty(Some("kitty(0.40.1)"), &[("ZELLIJ", "0")], TerminalName::Zellij)]
    fn plays_by_default_where_it_plays_well(
        size: WindowSize,
        #[case] version: Option<&str>,
        #[case] vars: &[(&str, &str)],
        #[case] terminal: TerminalName,
    ) {
        let decision =
            decide(&sixel_terminal(version), &hints(vars), ProbeOptions::default(), size);
        assert_eq!(decision.err(), Some(Unsupported::BrokenGraphics { terminal }));
    }

    #[rstest]
    #[case::foot(sixel_terminal(Some("foot(1.20.0)")), &[], None)]
    #[case::konsole(sixel_terminal(Some("Konsole 23.08.5")), &[], None)]
    #[case::zellij(sixel_terminal(Some("kitty(0.40.1)")), &[("ZELLIJ", "0")], None)]
    #[case::xterm_without_images(
        Answers {
            da1: Some(vec![62]),
            version: Some("XTerm(390)".to_owned()),
            ..Answers::default()
        },
        &[],
        Some(Unsupported::NoGraphics { terminal: TerminalName::XTerm })
    )]
    #[case::no_answer(
        Answers::default(),
        &[],
        Some(Unsupported::NoAnswer { waited: Duration::ZERO })
    )]
    fn any_terminal_plays_where_images_show(
        size: WindowSize,
        #[case] answers: Answers,
        #[case] vars: &[(&str, &str)],
        #[case] refused: Option<Unsupported>,
    ) {
        let options = ProbeOptions {
            terminals: Terminals::Any,
            ..ProbeOptions::default()
        };
        assert_eq!(decide(&answers, &hints(vars), options, size).err(), refused);
    }

    /// tmux placeholders through a kitty that loads shared memory, in a pane that `clients`
    /// clients show.
    fn tmux_in_kitty(clients: u16) -> Answers {
        Answers {
            da1: Some(vec![62]),
            version: Some("tmux 3.4".to_owned()),
            outer: Some(Outer {
                kitty_ok: vec![OUTER_DIRECT, OUTER_SHM],
                version: Some("kitty(0.40.1)".to_owned()),
                cell: None,
            }),
            pane: PaneFacts {
                clients: Some(clients),
                sixel: None,
            },
            ..Answers::default()
        }
    }

    /// Every client's terminal loads the same frame files, so a pane that several clients show
    /// can't play even when the viewer insists.
    #[rstest]
    #[case::one_client(1, None)]
    #[case::two_clients(2, Some(Unsupported::TmuxSeveralClients { clients: 2 }))]
    fn any_terminal_plays_in_tmux_with_one_client(
        size: WindowSize,
        #[case] clients: u16,
        #[case] refused: Option<Unsupported>,
    ) {
        let options = ProbeOptions {
            terminals: Terminals::Any,
            ..ProbeOptions::default()
        };
        assert_eq!(decide(&tmux_in_kitty(clients), &hints(&[]), options, size).err(), refused);
    }
}
