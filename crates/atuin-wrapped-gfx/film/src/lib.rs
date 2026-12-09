//! The wire between atuin and its shader side-car, which is atuin itself run with [`COMMAND`]:
//! messages, exit codes, and which atuin runs it.

#[cfg(all(unix, feature = "driver"))]
pub mod driver;
mod locate;
pub mod wire;

use std::ops::RangeInclusive;

pub use locate::{Locate, Located, locate};

/// The hidden atuin subcommand that plays the film, before `--protocol`.
pub const COMMAND: [&str; 2] = ["wrapped-gfx", "play"];
/// The side-car's flag for [`Terminals::Any`].
pub const ANY_TERMINAL: &str = "--any-terminal";
/// The protocol a parent of this version speaks.
pub const PROTOCOL: u16 = 1;
/// The protocols a side-car of this version accepts.
pub const PROTOCOLS: RangeInclusive<u16> = 1..=1;
/// The exit status of a panic in the side-car.
pub const PANIC_EXIT: u8 = 101;

/// The terminals that the side-car plays the film in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Terminals {
    /// The terminals in which the film is known to play well: kitty, Ghostty, iTerm2 and Rex.
    #[default]
    Proven,
    /// Any terminal that can show the film's images.
    Any,
}

/// How the side-car ended, as its exit status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Exit {
    /// A key at the end of the last screen.
    Finished = 0,
    /// An error after `started`; `ended.error` says what.
    Failed = 1,
    Usage = 2,
    /// Can't play here; the terminal is as it was, so the parent plays the cell film.
    Declined = 3,
    /// q, Esc, Ctrl-C or Ctrl-\.
    Quit = 4,
    /// `stop` arrived, or the parent went away.
    Stopped = 5,
}

impl Exit {
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// `None` for a status this enum doesn't name: a panic or a signal.
    #[must_use]
    pub const fn from_code(code: i32) -> Option<Self> {
        Some(match code {
            0 => Self::Finished,
            1 => Self::Failed,
            2 => Self::Usage,
            3 => Self::Declined,
            4 => Self::Quit,
            5 => Self::Stopped,
            _ => return None,
        })
    }
}
