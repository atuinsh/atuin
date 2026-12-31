#[cfg(any(target_os = "macos", target_os = "windows"))]
mod arboard;
#[cfg(any(test, feature = "test-utils"))]
mod generic;
mod osc52;
#[cfg(target_os = "linux")]
mod persistent;

use std::error::Error;

use async_trait::async_trait;

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub use self::arboard::Arboard;
#[cfg(any(test, feature = "test-utils"))]
pub use self::generic::Generic;
pub use self::osc52::Osc52;
#[cfg(target_os = "linux")]
pub use self::persistent::Persistent;

/// An implementation of a clipboard provider.
#[async_trait]
pub trait Provider: Send {
    /// The name of this provider.
    ///
    /// Useful for logs.
    fn name(&self) -> &'static str;

    /// Copy the given text to the system clipboard.
    async fn copy(&mut self, text: &str) -> Result<(), Box<dyn Error + Send + Sync>>;
}
