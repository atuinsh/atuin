//! The terminal: opening it, asking what it can show, and giving it back (04, 07, 11).

pub mod decide;
pub mod geometry;
#[cfg(unix)]
pub mod input;
pub mod parse;
#[cfg(unix)]
pub mod probe;
#[cfg(unix)]
pub mod restore;
mod session;
#[cfg(unix)]
pub(crate) use session::refusal;
#[cfg(unix)]
pub mod signals;
pub mod tmux;
#[cfg(unix)]
pub mod tty;
#[cfg(unix)]
pub mod writer;

use std::ffi::OsString;
use std::io;
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::time::Duration;
#[cfg(unix)]
use std::{
    fmt,
    os::fd::{BorrowedFd, OwnedFd},
    sync::Arc,
    time::Instant,
};

pub use atuin_wrapped_film::Terminals;

use self::geometry::Fit;
#[cfg(unix)]
use self::{
    restore::RestoreGuard,
    signals::{ActiveGuard, SignalWatch},
    tmux::{PassthroughGuard, TmuxControl},
    tty::RawMode,
};
use crate::kitty::{ImageIds, Names};
use crate::size::{CellSize, Grid, PixelScale, PixelSize};

/// Facts from the environment that steer detection. None of them decides a backend on its own.
#[derive(Debug, Clone, Default)]
pub struct Hints {
    term: Option<String>,
    term_program: Option<String>,
    tmux_pane: Option<String>,
    ssh: Ssh,
    zellij: Zellij,
    rex: Rex,
}

/// Whether `REX_BLOCK` is non-empty, which Rex does in its terminals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Rex {
    #[default]
    No,
    Yes,
}

/// Whether `ZELLIJ` is set, which zellij does in its panes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Zellij {
    #[default]
    No,
    Yes,
}

/// Whether any of `SSH_CONNECTION`, `SSH_CLIENT` and `SSH_TTY` is non-empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Ssh {
    #[default]
    No,
    Yes,
}

impl Hints {
    /// Reads `TERM`, `TERM_PROGRAM`, `TMUX_PANE`, `SSH_CONNECTION`, `SSH_CLIENT`, `SSH_TTY`,
    /// `ZELLIJ` and `REX_BLOCK` through `get`; values that aren't UTF-8 count as unset. Pass a closure:
    /// `|name| atuin_common::env::var_os(name)`, since the generic function item itself doesn't
    /// satisfy the bound.
    pub fn from_lookup(get: impl Fn(&str) -> Option<OsString>) -> Self {
        let text = |name: &str| get(name).and_then(|value| value.into_string().ok());
        let set = |name: &str| text(name).is_some_and(|value| !value.is_empty());
        Self {
            term: text("TERM"),
            term_program: text("TERM_PROGRAM"),
            tmux_pane: text("TMUX_PANE"),
            ssh: if ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"].into_iter().any(set) {
                Ssh::Yes
            } else {
                Ssh::No
            },
            zellij: if text("ZELLIJ").is_some() {
                Zellij::Yes
            } else {
                Zellij::No
            },
            rex: if set("REX_BLOCK") {
                Rex::Yes
            } else {
                Rex::No
            },
        }
    }

    pub(crate) fn term(&self) -> Option<&str> {
        self.term.as_deref()
    }

    pub(crate) fn term_program(&self) -> Option<&str> {
        self.term_program.as_deref()
    }

    pub(crate) fn tmux_pane(&self) -> Option<&str> {
        self.tmux_pane.as_deref()
    }

    pub(crate) const fn ssh(&self) -> Ssh {
        self.ssh
    }

    pub(crate) const fn zellij(&self) -> Zellij {
        self.zellij
    }

    pub(crate) const fn rex(&self) -> Rex {
        self.rex
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackendChoice {
    #[default]
    Auto,
    Kitty,
    Sixel,
}

/// What to do when tmux's `allow-passthrough` is off for our pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TmuxPassthrough {
    /// Use passthrough only when it is already on; otherwise report
    /// [`Unsupported::TmuxPassthroughOff`], whose hint names the tmux command.
    #[default]
    OnlyIfOn,
    /// Turn it on for our pane while playing and put the old value back afterwards. Any program
    /// in the pane can reach the outer terminal meanwhile, and a SIGKILL leaves it on. Only for a
    /// visible opt-in such as a CLI flag.
    EnableForPane,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ProbeOptions {
    pub backend: BackendChoice,
    pub tmux: TmuxPassthrough,
    /// The terminals that an automatic backend choice plays in.
    pub terminals: Terminals,
}

#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "made once per process, and the caller moves the session straight into play"
)]
pub enum Probe {
    /// The terminal can play the story. The session owns it until dropped or played.
    Ready(Session),
    /// The story can't play here, and the terminal is back the way it was.
    Unsupported(Unsupported),
}

/// Why the story can't play here. Not an error: the side-car declines, and the parent plays its
/// cell film with [`Unsupported::hint`] when there is one.
#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Unsupported {
    #[display("this platform has no terminal graphics support yet")]
    #[cfg_attr(unix, expect(dead_code, reason = "the probe answers this off unix only"))]
    Platform,
    #[display("stdout is not a terminal")]
    NotATerminal,
    #[display("the command runs as a background job")]
    Background,
    #[display("TERM is unset or dumb")]
    DumbTerminal,
    #[display("the Linux console can't show images")]
    LinuxConsole,
    #[display("the terminal didn't answer within {waited:?}")]
    NoAnswer {
        waited: Duration,
    },
    #[display("{terminal} can't show kitty graphics or sixel images")]
    NoGraphics {
        terminal: TerminalName,
    },
    #[display("{terminal} shows images, but not well enough to play the film")]
    BrokenGraphics {
        terminal: TerminalName,
    },
    #[display(
        "{terminal} isn't one of the terminals that the film is known to play well in: kitty, \
         Ghostty, iTerm2 and Rex"
    )]
    Unproven {
        terminal: TerminalName,
    },
    #[display("the window is {cols}x{rows} cells; the film needs at least 80x24 and 480x270 px")]
    TooSmall {
        cols: u16,
        rows: u16,
    },
    #[display("tmux passthrough is off for this pane")]
    TmuxPassthroughOff,
    #[display("{outer} can't show the story through tmux")]
    TmuxNoGraphics {
        outer: TerminalName,
    },
    #[display("{clients} tmux clients show this pane")]
    TmuxSeveralClients {
        clients: u16,
    },
}

/// A terminal, named the way people know it. `Display` gives the friendly name.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive] // new brands get variants; an unknown one is `Other` with its XTVERSION text
pub enum TerminalName {
    Kitty {
        version: Option<String>,
    },
    Ghostty,
    WezTerm,
    Konsole,
    ITerm2,
    Foot,
    XTerm,
    Contour,
    Mlterm,
    VsCode,
    TerminalApp,
    Vte,
    Neovim,
    Tmux,
    Zellij,
    Other(String),
    Unknown,
}

/// What the terminal answered and what was picked. `Display` gives one line per field.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Caps {
    pub backend: Backend,
    /// The outer terminal under tmux.
    pub terminal: TerminalName,
    /// Raw XTVERSION, e.g. `kitty(0.50.0)`.
    pub version_text: Option<String>,
    pub grid: Grid,
    pub cell: CellSize,
    pub scale: PixelScale,
    pub sync: SyncOutput,
    pub route: Route,
    pub fence: FenceKind,
    /// Median of three DA1 round trips.
    pub round_trip: Duration,
    /// Facts that could not be learned, e.g. a tmux timeout.
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Backend {
    Kitty {
        medium: KittyMedium,
        placement: KittyPlacement,
        transient: Transient,
    },
    Sixel {
        registers: NonZeroU16,
        max: Option<PixelSize>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KittyMedium {
    SharedMemory,
    TempFile,
    Direct {
        zlib: Zlib,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KittyPlacement {
    Cells,
    Placeholders,
}

/// Whether `N=1` (skip kitty's disk cache) may be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transient {
    Supported,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zlib {
    On,
    Off,
}

/// Mode 2026.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncOutput {
    Supported,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Local,
    Remote,
    Tmux,
}

/// How the player learns that the terminal has read a frame (08-pacing.md §8.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FenceKind {
    Da1,
    FileRead,
    Clock,
}

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("failed to find the path of the terminal on stdout: {0}")]
    TtyName(#[source] io::Error),
    #[error("failed to open {path}: {source}")]
    Open {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("failed to read the terminal settings: {0}")]
    GetAttr(#[source] io::Error),
    #[error("failed to switch the terminal to raw mode: {0}")]
    SetAttr(#[source] io::Error),
    #[error("failed to write to the terminal: {0}")]
    Write(#[source] io::Error),
    #[error("failed to read from the terminal: {0}")]
    Read(#[source] io::Error),
    #[error("failed to watch for signals: {0}")]
    Signals(#[source] io::Error),
    #[error("another terminal session is already active in this process")]
    AlreadyActive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum ThreadRole {
    #[display("writer")]
    Writer,
    #[display("input")]
    Input,
    #[display("palettes")]
    Palettes,
    #[display("gpu")]
    Gpu,
    #[display("stdin")]
    Stdin,
}

/// A window size from `TIOCGWINSZ` or the in-band report (`CSI 48;rows;cols;h;w t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowSize {
    pub grid: Grid,
    pub px: Option<PixelSize>,
}

/// What the probe learned that playback needs and `Caps` doesn't show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaySetup {
    /// Kitty only.
    pub kitty: Option<KittySetup>,
    /// How frames fit the window: `Fit::Kitty`, or the sixel limits (largest image from `?2` or
    /// the brand, iTerm2's 255 text rows) that `geometry::place` applies on every resize and rung.
    pub fit: Fit,
    pub resize_reports: ResizeReports,
    pub registers: SixelRegisters,
    pub names: Names,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KittySetup {
    pub ids: ImageIds,
    /// Media the probe found working, after `Caps::backend`'s, best first (05-kitty.md §5.7).
    pub fallbacks: Vec<KittyMedium>,
}

/// Whether `CSI ?2048h` was written, so resizes report pixel sizes in-band.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeReports {
    On,
    Off,
}

/// Whether the 256-register request succeeded, so teardown writes `CSI ?1;2;0S`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SixelRegisters {
    Set,
    Untouched,
}

/// What a session reads from or does to the world besides the terminal. Tests replace it.
#[cfg(unix)]
#[derive(Debug, Clone)]
pub struct SessionEnv {
    /// Where temp-file frames and the probe's temp file go: `/tmp` (05-kitty.md §5.3).
    pub temp_base: PathBuf,
    /// Where leftover shared memory objects can be listed: `/dev/shm` on Linux, else `None`.
    pub shm_dir: Option<PathBuf>,
    /// The probe's DA1 deadline. `None`: 1000 ms, or 2500 ms with the SSH hint (04 §4.4).
    pub deadline: Option<Duration>,
    pub tmux: Arc<dyn TmuxControl>,
    pub job: Arc<dyn JobControl>,
}

/// Job control, which tests can't do for real: stopping the test runner would hang it.
#[cfg(unix)]
pub trait JobControl: fmt::Debug + Send + Sync {
    /// Whether our process group owns the terminal (`tcgetpgrp(tty) == getpgrp()`).
    ///
    /// # Errors
    /// What `tcgetpgrp` returns.
    fn is_foreground(&self, tty: BorrowedFd<'_>) -> io::Result<bool>;
    /// Stops the whole job, as Ctrl-Z would: `kill_current_process_group(SIGTSTP)`.
    ///
    /// # Errors
    /// What `kill` returns.
    fn suspend(&self) -> io::Result<()>;
}

/// The terminal, owned while a story can play on it.
#[derive(Debug)]
#[must_use = "dropping the session gives the terminal back without playing"]
pub struct Session {
    pub(crate) live: Live,
}

#[cfg(not(unix))]
pub type Live = std::convert::Infallible;

/// A session's parts, declared in teardown order: Rust drops fields top to bottom
/// (02-architecture.md §2.4; the threads live in `Session::play`).
#[cfg(unix)]
#[derive(Debug)]
pub struct Live {
    pub caps: Caps,
    pub setup: PlaySetup,
    pub env: SessionEnv,
    pub started: Instant,
    pub _tmux: Option<PassthroughGuard>,
    pub restore: RestoreGuard,
    pub raw: RawMode,
    pub _active: ActiveGuard,
    pub signals: &'static SignalWatch,
    pub tty_out: Arc<OwnedFd>,
    pub tty_in: Arc<OwnedFd>,
}
