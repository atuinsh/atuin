//! Checks that the local encryption key matches the key of the remote's records.

use atuin_common::encryption::paseto_v4;
use atuin_domain::record::{HostId, RecordIdx, RecordSeriesKey, RecordStatus, RecordTag};
use eyre::Result;

use super::error::SyncError;
use super::{Keyed, SyncSession};

/// An encrypted series on the remote and the index of its last record.
#[derive(Eq, PartialEq, Ord, PartialOrd)]
struct RemoteSeriesHead<'a> {
    host_id: HostId,
    tag: &'a RecordTag,
    head: RecordIdx,
}

/// What a probe of the remote's series heads found out about a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyProbe {
    /// The last record of a remote series is under the key.
    Match,
    /// The remote lists encrypted series, and the last record of each series is missing or under
    /// another key.
    Mismatch,
    /// The remote lists no encrypted series.
    NoEncryptedRecords,
}

impl SyncSession {
    /// Probes the last record of each encrypted series in `remote_index` for `key_id`.
    ///
    /// The probe compares the key id in each record's wrapped CEK, which needs no decryption. It
    /// visits the series in a fixed order and stops at the first match.
    async fn probe_key(
        &self,
        key_id: &paseto_v4::PaserkV4KeyId,
        remote_index: &RecordStatus,
    ) -> Result<KeyProbe, SyncError> {
        let mut heads: Vec<RemoteSeriesHead<'_>> = remote_index
            .hosts
            .iter()
            .flat_map(|(&host_id, tags)| {
                tags.iter()
                    // Plaintext series carry unencrypted payloads, so they say nothing about the
                    // key.
                    .filter(|(tag, _)| !tag.is_plaintext())
                    .map(move |(tag, &head)| RemoteSeriesHead { host_id, tag, head })
            })
            .collect();
        heads.sort_unstable();

        if heads.is_empty() {
            return Ok(KeyProbe::NoEncryptedRecords);
        }

        for head in heads {
            let series = RecordSeriesKey::new(head.host_id, head.tag.clone());
            let record = self
                .client
                .records(&series)
                .first_from(head.head)
                .await
                .map_err(SyncError::remote)?;
            if record.is_some_and(|record| record.data.key_id().as_ref() == Some(key_id)) {
                return Ok(KeyProbe::Match);
            }
        }

        Ok(KeyProbe::Mismatch)
    }
}

impl Keyed<'_> {
    /// Checks the key against the remote's current record index, as [`Self::key_valid_against`]
    /// describes.
    pub async fn key_valid(&self) -> Option<SyncError> {
        match self.session.record_status().await {
            Ok(remote_index) => self.key_valid_against(&remote_index).await,
            Err(e) => Some(e),
        }
    }

    /// Checks that records under the key belong on the remote that `remote_index` describes.
    ///
    /// Returns [`SyncError::WrongKey`] unless one of these holds:
    ///
    /// - The local store has verified the key before. A store that switches to another key is
    ///   unverified until the new key passes a probe.
    /// - The last record of some encrypted remote series is under the key. The last record counts
    ///   because, after an account-wide rekey, every series still starts with records under the
    ///   old key. A passing probe marks the key as verified.
    /// - The remote lists no encrypted series.
    ///
    /// Sync runs this check before it uploads, so a machine never uploads under a key that the
    /// remote's records don't confirm. A machine that synced under one key and then switched to
    /// another fails the check until a remote series ends with a record under the new key.
    pub async fn key_valid_against(&self, remote_index: &RecordStatus) -> Option<SyncError> {
        self.verify_key(remote_index).await.err()
    }

    pub(super) async fn verify_key(&self, remote_index: &RecordStatus) -> Result<(), SyncError> {
        let store = &self.session.store;
        let key_id = self.key.key_id();

        if store.is_key_verified(&key_id).await.map_err(SyncError::local)? {
            return Ok(());
        }

        match self.session.probe_key(&key_id, remote_index).await? {
            KeyProbe::Match => store.mark_key_verified(&key_id).await.map_err(SyncError::local),
            KeyProbe::NoEncryptedRecords => Ok(()),
            KeyProbe::Mismatch => Err(SyncError::WrongKey),
        }
    }
}
