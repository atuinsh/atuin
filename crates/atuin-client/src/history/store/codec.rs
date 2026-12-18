//! The history record formats, and decoding of synced and stored history records.

use atuin_common::encryption::paseto_v4;
use atuin_common::rmp::decode::Bytes;
#[cfg(test)]
use atuin_domain::record::RecordId;
use atuin_domain::record::{DecryptedData, Record, RecordTag, RecordVersion};
use eyre::{Result, eyre};

use crate::history::{History, HistoryId, Version};
use crate::record::classify::{
    DecryptionKey, SkipReason, SkippedRecord, check_supported, decrypt_or_skip,
};
use crate::record::sqlite_store::RecordMeta;
use crate::record::stored::{PendingRecordError, StoredRecord};

#[derive(Debug, Eq, PartialEq, Clone)]
#[allow(
    clippy::large_enum_variant,
    reason = "`Create` records are much more common than `Delete` records; wrapping in a `Box`
        would use more memory overall"
)]
pub enum HistoryRecord {
    Create(History),
    Delete(HistoryId),
}

impl HistoryRecord {
    /// Serializes this history record using the record version of [`Version::LATEST`].
    pub fn serialize(&self) -> Result<DecryptedData> {
        self.serialize_for_version(&Version::LATEST.record_version())
    }

    /// Serializes this history record using the wire layout of `version`.
    ///
    /// Returns an error when `version` is unsupported for history records.
    pub fn serialize_for_version(&self, version: &RecordVersion) -> Result<DecryptedData> {
        use atuin_common::rmp::encode;

        let history_version = Version::from_name(version.as_str())
            .ok_or_else(|| eyre!("unknown history record version {version:?}"))?;

        let output = match self {
            Self::Create(history) => {
                let bytes = history.encode_record_for_version(&history_version)?;
                let mut output = Vec::with_capacity(bytes.0.len() + 7);
                encode::write_u8(&mut output, 0)?;
                encode::write_bin(&mut output, &bytes.0)?;
                output
            }
            Self::Delete(id) => {
                let mut output = Vec::with_capacity(uuid::fmt::Simple::LENGTH + 4);
                let mut id_buf = [0u8; uuid::fmt::Simple::LENGTH];
                encode::write_u8(&mut output, 1)?;
                encode::write_str(&mut output, id.0.as_simple().encode_lower(&mut id_buf))?;
                output
            }
        };

        Ok(DecryptedData(output))
    }

    /// Deserializes a history record that was written with the wire layout of `version`.
    pub fn deserialize(
        bytes: &DecryptedData,
        version: &RecordVersion,
    ) -> Result<Self, HistoryRecordDecodeError> {
        use atuin_common::rmp::decode;

        fn malformed<E: std::fmt::Debug>(err: E) -> HistoryRecordDecodeError {
            HistoryRecordDecodeError::Malformed(format!("{err:?}"))
        }

        let mut bytes = Bytes::new(&bytes.0);

        let record_type = decode::read_u8(&mut bytes).map_err(malformed)?;

        match record_type {
            0 => {
                let _ = decode::read_bin_len(&mut bytes).map_err(malformed)?;

                match History::decode_record(bytes.remaining_slice(), version.as_str()) {
                    Ok(record) => Ok(Self::Create(record)),
                    Err(err) if err.is_from_newer_format() => {
                        Err(HistoryRecordDecodeError::NewerFormat(err.to_string()))
                    }
                    Err(err) => Err(malformed(err)),
                }
            }

            1 => {
                let bytes = bytes.remaining_slice();
                let (id, bytes) = decode::read_str_from_slice(bytes).map_err(malformed)?;

                if !bytes.is_empty() {
                    return Err(HistoryRecordDecodeError::Malformed(format!(
                        "trailing bytes decoding HistoryRecord::Delete: {bytes:?}"
                    )));
                }

                id.parse().map(Self::Delete).map_err(malformed)
            }

            n => {
                Err(HistoryRecordDecodeError::Malformed(format!("unknown HistoryRecord type {n}")))
            }
        }
    }
}

/// Why [`HistoryRecord::deserialize`] failed.
#[derive(Debug, thiserror::Error)]
pub enum HistoryRecordDecodeError {
    /// The record uses fields or values that a newer build of Atuin wrote.
    #[error("history record uses a newer format: {0}")]
    NewerFormat(String),
    #[error("malformed history record: {0}")]
    Malformed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SyncedHistoryEntryKind {
    Create {
        meta: RecordMeta,
        history: Box<History>,
    },
    Delete {
        meta: RecordMeta,
        history_id: HistoryId,
    },
    Skipped(SkippedRecord),
}

/// A classified history record ready for transactional storage or legacy migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedHistoryEntry(pub(super) SyncedHistoryEntryKind);

#[cfg(test)]
impl SyncedHistoryEntry {
    /// Returns the record id of this classified history entry.
    #[must_use]
    pub(crate) const fn id(&self) -> RecordId {
        match &self.0 {
            SyncedHistoryEntryKind::Create { meta, .. }
            | SyncedHistoryEntryKind::Delete { meta, .. } => meta.id,
            SyncedHistoryEntryKind::Skipped(skipped) => skipped.id,
        }
    }

    /// Returns the skip reason when this entry represents a skipped record.
    #[must_use]
    pub(crate) const fn skip_reason(&self) -> Option<SkipReason> {
        match &self.0 {
            SyncedHistoryEntryKind::Create { .. } | SyncedHistoryEntryKind::Delete { .. } => None,
            SyncedHistoryEntryKind::Skipped(skipped) => Some(skipped.reason),
        }
    }
}

/// Why turning a [`StoredHistoryRecord`] into a packfile record failed.
#[derive(Debug, thiserror::Error)]
pub enum StoredHistoryPackError {
    #[error(transparent)]
    Pending(#[from] PendingRecordError),
    #[error("failed to encode a history record: {0}")]
    Encode(eyre::Report),
}

/// A stored history record paged from `store.db` for sync upload or packfile bundling.
pub type StoredHistoryRecord = StoredRecord<HistoryRecord>;

impl StoredHistoryRecord {
    /// Encrypts this stored record for upload.
    ///
    /// Returns `Ok(None)` for a skipped record, which has nothing to upload, and an error for a
    /// record that isn't migrated yet.
    #[cfg_attr(not(feature = "sync"), allow(dead_code))]
    pub(crate) fn into_encrypted_record(
        self,
        key: &paseto_v4::Key,
    ) -> Result<Option<Record<paseto_v4::EncryptedData>>> {
        self.into_upload(|meta, record| {
            let data = record.serialize_for_version(&meta.version)?;
            Ok(Some(meta.into_record(data).encrypt(key)))
        })
    }

    /// Encodes this stored record into the [`Record<DecryptedData>`] that a packfile holds.
    ///
    /// Returns `Ok(None)` for a skipped record, and an error for a record that isn't migrated yet.
    pub(crate) fn into_decrypted_record(
        self,
    ) -> std::result::Result<Option<Record<DecryptedData>>, StoredHistoryPackError> {
        self.into_upload(|meta, record| {
            let data = record
                .serialize_for_version(&meta.version)
                .map_err(StoredHistoryPackError::Encode)?;
            Ok(Some(meta.into_record(data)))
        })
    }
}

/// Decrypts, classifies, and decodes an encrypted history record.
///
/// The record skips as [`decrypt_or_skip`] classifies it, or as [`decode_history_payload`]
/// classifies its payload.
#[must_use]
pub fn decode_synced_history_record(
    record: Record<paseto_v4::EncryptedData>,
    key: &DecryptionKey,
) -> SyncedHistoryEntry {
    match decrypt_or_skip(record, key) {
        Ok(record) => decode_history_payload(record),
        Err(skipped) => SyncedHistoryEntry(SyncedHistoryEntryKind::Skipped(skipped)),
    }
}

/// Classifies and decodes an already-decrypted history record unpacked from a packfile.
#[must_use]
pub fn decode_unpacked_history_record(record: Record<DecryptedData>) -> SyncedHistoryEntry {
    match check_supported(record) {
        Ok(record) => decode_history_payload(record),
        Err(skipped) => SyncedHistoryEntry(SyncedHistoryEntryKind::Skipped(skipped)),
    }
}

/// Decodes the payload of a decrypted history record of a supported version.
///
/// A record of another tag, or a record that a newer build wrote, skips as
/// [`SkipReason::UnknownVersion`]. A payload that doesn't deserialize skips as
/// [`SkipReason::Corrupt`].
fn decode_history_payload(record: Record<DecryptedData>) -> SyncedHistoryEntry {
    if record.tag != RecordTag::History {
        debug!(
            id = %record.id.0,
            tag = record.tag.as_str(),
            "history series holds a record of another tag; skipping as unknown_version"
        );
        return SyncedHistoryEntry(SyncedHistoryEntryKind::Skipped(
            SkippedRecord::from_owned_record(record, SkipReason::UnknownVersion),
        ));
    }

    match HistoryRecord::deserialize(&record.data, &record.version) {
        Ok(HistoryRecord::Create(history)) => SyncedHistoryEntry(SyncedHistoryEntryKind::Create {
            meta: RecordMeta::from_owned_record(record),
            history: Box::new(history),
        }),
        Ok(HistoryRecord::Delete(history_id)) => {
            SyncedHistoryEntry(SyncedHistoryEntryKind::Delete {
                meta: RecordMeta::from_owned_record(record),
                history_id,
            })
        }
        Err(HistoryRecordDecodeError::NewerFormat(err)) => {
            warn!(
                %err,
                id = %record.id.0,
                "history record uses a newer format; skipping as unknown_version"
            );
            SyncedHistoryEntry(SyncedHistoryEntryKind::Skipped(SkippedRecord::from_owned_record(
                record,
                SkipReason::UnknownVersion,
            )))
        }
        Err(HistoryRecordDecodeError::Malformed(err)) => {
            warn!(
                %err,
                id = %record.id.0,
                "failed to deserialize history record; skipping as corrupt"
            );
            SyncedHistoryEntry(SyncedHistoryEntryKind::Skipped(SkippedRecord::from_owned_record(
                record,
                SkipReason::Corrupt,
            )))
        }
    }
}
