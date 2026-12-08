//! Which atuin runs the side-car: atuin itself, with [`crate::COMMAND`].

use std::ffi::OsString;
use std::path::PathBuf;

/// What the lookup reads, captured once by the caller.
#[derive(Debug, Clone, Default)]
pub struct Locate {
    /// `ATUIN_WRAPPED_GFX`, if set.
    pub env_override: Option<OsString>,
    /// The running atuin.
    pub current_exe: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Located {
    Found(PathBuf),
    /// `ATUIN_WRAPPED_GFX` is `off`, `0` or `cells`.
    Off,
    /// Not on unix, or the running atuin's path is unknown.
    Missing,
}

/// The atuin to run as the side-car; any `ATUIN_WRAPPED_GFX` but `off`, `0` or `cells` changes
/// nothing.
#[must_use]
pub fn locate(from: &Locate) -> Located {
    if from
        .env_override
        .as_ref()
        .is_some_and(|value| ["off", "0", "cells"].iter().any(|off| value == off))
    {
        return Located::Off;
    }
    if !cfg!(unix) {
        return Located::Missing;
    }
    from.current_exe.clone().map_or(Located::Missing, Located::Found)
}
