//! Wire types generated from `desktop_capture.proto`.

mod codegen {
    #![allow(clippy::must_use_candidate, reason = "prost-generated code")]
    #![allow(clippy::derive_partial_eq_without_eq, reason = "prost-generated code")]
    tonic::include_proto!("desktop_capture");
}

pub use codegen::*;

impl SegmentKind {
    /// The kind's name in machine-readable output, such as JSON and the text of the MCP tools,
    /// which stays the same in every language.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Unspecified => "unknown",
            Self::Active => "active",
            Self::Dialog => "dialog",
            Self::Background => "background",
            Self::Notification => "notification",
        }
    }
}
