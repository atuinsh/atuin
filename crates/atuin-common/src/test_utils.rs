//! Utilities for use in tests.
pub mod ansi;
pub mod capture;
pub mod corpus;
#[cfg(unix)]
pub mod fake_program;
#[cfg(unix)]
pub mod read_only;
pub use capture::capture_logs;
#[cfg(unix)]
pub use fake_program::FakeProgram;
#[cfg(unix)]
pub use read_only::ReadOnlyTree;
