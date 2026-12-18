pub mod classify;
pub mod decode;
pub(crate) mod log;
#[cfg(test)]
pub(crate) mod newest_record_cases;
pub mod sqlite_store;
pub(crate) mod stored;

#[cfg(feature = "sync")]
pub mod sync;

pub use classify::{SkipReason, SkippedRecord};

/// Converts an `rmp` decoding error into an [`eyre::Report`].
///
/// Some `rmp` errors borrow the input bytes, so the report keeps only their debug formatting.
pub(crate) fn decode_error(err: impl std::fmt::Debug) -> eyre::Report {
    eyre::eyre!("{err:?}")
}
