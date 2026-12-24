//! macOS-specific utilities.

pub mod console;
pub mod launchd;
pub mod login_items;
#[cfg(feature = "responsibility")]
pub mod process;
#[cfg(feature = "responsibility")]
pub mod responsibility;
