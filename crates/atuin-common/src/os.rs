//! OS-specific utilities.

pub mod clipboard;
pub mod disk;
pub mod fs;
pub mod memory;
pub mod process;
pub mod umask;

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(unix)]
pub mod unix;

#[cfg(windows)]
pub mod windows;
