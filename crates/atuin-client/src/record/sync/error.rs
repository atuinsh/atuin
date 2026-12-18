//! The errors that sync returns.

use std::fmt::Display;

use thiserror::Error;

use crate::packfile::record::{ParsingError, UnpackError};
use crate::record::classify::SkipReason;

#[derive(Error, Debug, Clone)]
pub enum SyncError {
    #[error("the local store is ahead of the remote, but for another host. has remote lost data?")]
    LocalAheadOtherHost,

    #[error("an issue with the local database occurred: {msg}")]
    LocalStoreError {
        msg: String,
    },

    #[error("something has gone wrong with the sync logic: {msg}")]
    SyncLogicError {
        msg: String,
    },

    #[error("operational error: {msg}")]
    OperationalError {
        msg: String,
    },

    #[error("a request to the sync server failed: {msg}")]
    RemoteRequestError {
        msg: String,
    },

    #[error(
        "the encryption key on this machine does not match the data on the server. this usually \
         means a new machine was set up without copying the existing key. to fix: run `atuin key` \
         on a machine that already syncs correctly, then run `atuin store rekey <key>` on this \
         machine with the value from the other machine"
    )]
    WrongKey,

    #[error(
        "sync is disabled: set `mode` under `[sync]` to `full`, `upload`, or `download` to sync"
    )]
    Disabled,

    #[error("records of an earlier Atuin version aren't migrated yet, so sync won't upload")]
    LegacyDataPending,
}

impl SyncError {
    /// Reports that the local store failed with `err`.
    pub(crate) fn local(err: impl Display) -> Self {
        Self::LocalStoreError {
            msg: format!("{err:#}"),
        }
    }

    /// Reports that a request to the sync server failed with `err`.
    pub(crate) fn remote(err: impl Display) -> Self {
        Self::RemoteRequestError {
            msg: format!("{err:#}"),
        }
    }
}

#[derive(Debug, Error)]
pub(super) enum PackfileDownloadError {
    #[error("failed to load the packfile manifest: {0}")]
    PackManifest(#[from] ParsingError),

    #[error("packfile download failed: {0:#}")]
    Api(eyre::Report),

    #[error(transparent)]
    Unpack(#[from] UnpackError),

    #[error("failed to store the unpacked history: {0:#}")]
    Store(eyre::Report),
}

impl PackfileDownloadError {
    /// Returns the skip reason for a permanent packfile download error, or `None` for a transient
    /// error.
    pub(super) const fn skip_reason(&self) -> Option<SkipReason> {
        match self {
            Self::PackManifest(ParsingError::UnknownVersion) => Some(SkipReason::UnknownVersion),
            Self::PackManifest(_) => Some(SkipReason::Corrupt),
            Self::Unpack(UnpackError::Decrypt(err)) if err.is_mismatched_key() => {
                Some(SkipReason::WrongKey)
            }
            Self::Unpack(_) => Some(SkipReason::Corrupt),
            Self::Api(_) | Self::Store(_) => None,
        }
    }

    /// Whether repeating the same download operation would definitively fail.
    #[cfg(test)]
    pub(super) const fn is_permanent(&self) -> bool {
        self.skip_reason().is_some()
    }
}
