//! Utilities for panics: what a caught one said, and what to undo when one aborts the process.

use std::any::Any;

mod abort;
mod closed_stdout;
mod handler;

pub use abort::{OnPanicAbort, OnThreadPanicAbort};
pub use closed_stdout::ExitOnClosedStdout;

/// Extension trait for a caught panic.
pub trait PanicExt {
    /// What the panic said, if it said it as text.
    fn message(&self) -> Option<&str>;
}

impl PanicExt for dyn Any + Send {
    fn message(&self) -> Option<&str> {
        self.downcast_ref::<&str>()
            .copied()
            .or_else(|| self.downcast_ref::<String>().map(String::as_str))
    }
}

#[cfg(test)]
mod tests {
    use std::panic::catch_unwind;

    use rstest::rstest;

    use super::*;

    #[rstest]
    fn reads_the_text_of_a_panic() {
        let literal = catch_unwind(|| panic!("literal")).expect_err("a panic");
        let formatted = catch_unwind(|| panic!("formatted {}", 1)).expect_err("a panic");
        let other = catch_unwind(|| std::panic::panic_any(7_u8)).expect_err("a panic");

        assert_eq!(literal.message(), Some("literal"));
        assert_eq!(formatted.message(), Some("formatted 1"));
        assert_eq!(other.message(), None);
    }
}
