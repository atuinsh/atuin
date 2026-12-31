#[cfg(any(target_os = "macos", target_os = "windows"))]
mod arboard;
#[cfg(any(test, feature = "test-utils"))]
mod generic;
mod osc52;
#[cfg(target_os = "linux")]
mod persistent;
mod tmux;

use std::error::Error;

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub use self::arboard::Arboard;
#[cfg(any(test, feature = "test-utils"))]
pub use self::generic::Generic;
pub use self::osc52::Osc52;
#[cfg(target_os = "linux")]
pub use self::persistent::Persistent;
pub use self::tmux::Tmux;

/// An implementation of a clipboard backend.
pub trait Backend: Send {
    /// The name of this backend.
    ///
    /// Useful for logs.
    fn name(&self) -> &'static str;

    /// Copy the given text to the system clipboard.
    fn copy(&mut self, text: &str) -> Result<(), Box<dyn Error + Send + Sync>>;
}
