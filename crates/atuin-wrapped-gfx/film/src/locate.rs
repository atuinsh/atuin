//! Which atuin runs the side-car: atuin itself, with [`crate::COMMAND`].

use std::path::PathBuf;

/// What the lookup reads, captured once by the caller.
#[derive(Debug, Clone, Default)]
pub struct Locate {
    /// The running atuin.
    pub current_exe: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Located {
    Found(PathBuf),
    /// Not on unix, or the running atuin's path is unknown.
    Missing,
}

/// The atuin to run as the side-car.
#[must_use]
pub fn locate(from: &Locate) -> Located {
    if !cfg!(unix) {
        return Located::Missing;
    }
    from.current_exe.clone().map_or(Located::Missing, Located::Found)
}
