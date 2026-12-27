//! Atuin's GRPC daemon transport layer.
//!
//! The client talks to the daemon over GRPC. This module does all of that.

/// Mark a [`thiserror::Error`] type as an invalid argument error.
///
/// Invalid argument errors receive an [`Into`] implementation into [`tonic::Status`] which returns
/// the error as [`tonic::Status::invalid_argument`].
macro_rules! invalid_argument_errors {
    ($($err:ty),* $(,)?) => {
        $(
            impl From<$err> for tonic::Status {
                fn from(value: $err) -> Self {
                    Self::invalid_argument(value.to_string())
                }
            }
        )*
    };
}

/// Mark a [`thiserror::Error`] type as an internal error.
///
/// Invalid argument errors receive an [`Into`] implementation into [`tonic::Status`] which returns
/// the error as [`tonic::Status::internal`].
macro_rules! internal_errors {
    ($($err:ty),* $(,)?) => {
        $(
            impl From<$err> for tonic::Status {
                fn from(value: $err) -> Self {
                    Self::internal(value.to_string())
                }
            }
        )*
    };
}

#[cfg(feature = "ai")]
pub mod ai;
pub mod common;
#[cfg(feature = "desktop-capture")]
pub mod desktop_capture;
pub mod history;
#[cfg(feature = "ai")]
pub mod octavo;
pub mod request;
pub mod userio;
pub mod versioning;

#[cfg(feature = "ai")]
pub use ai::interrupt::Service as InterruptService;
#[cfg(feature = "ai")]
pub use ai::session::Service as AiSessionService;
#[cfg(feature = "desktop-capture")]
pub use desktop_capture::Service as DesktopCaptureService;
pub use history::Service as HistoryService;
#[cfg(feature = "octavo")]
pub use octavo::Service as OctavoService;
pub use userio::Service as UserIoService;
