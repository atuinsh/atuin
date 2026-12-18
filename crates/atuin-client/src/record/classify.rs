use atuin_common::encryption::paseto_v4;
use atuin_domain::record::{
    DecryptedData, EncryptedData, HostId, Record, RecordId, RecordIdx, RecordTag, RecordVersion,
};

use crate::record::sqlite_store::RecordMeta;

/// The reason that a downloaded record was stored as a payloadless log row.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    strum_macros::Display,
    strum_macros::EnumString,
    strum_macros::AsRefStr,
    strum_macros::IntoStaticStr,
)]
pub enum SkipReason {
    /// The wrapping key id in the record's CEK envelope differs from the local key id.
    #[strum(serialize = "wrong_key")]
    WrongKey,
    /// The record envelope failed parsing, failed authentication, or carried a malformed payload.
    #[strum(serialize = "corrupt")]
    Corrupt,
    /// The record uses a tag, version, or payload kind that this build cannot decode.
    #[strum(serialize = "unknown_version")]
    UnknownVersion,
}

/// Metadata for a record that was skipped during download classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedRecord {
    pub id: RecordId,
    pub idx: RecordIdx,
    pub host: HostId,
    pub tag: RecordTag,
    pub timestamp: u64,
    pub version: RecordVersion,
    pub reason: SkipReason,
}

impl SkippedRecord {
    /// Builds a skipped-record log entry from the metadata of `record` and `reason`.
    #[cfg(test)]
    #[must_use]
    pub fn from_record<T>(record: &Record<T>, reason: SkipReason) -> Self {
        Self {
            id: record.id,
            idx: record.idx,
            host: record.host.id,
            tag: record.tag.clone(),
            timestamp: record.timestamp,
            version: record.version.clone(),
            reason,
        }
    }

    /// Builds a skipped-record log entry by moving the metadata out of `record` with `reason`.
    #[must_use]
    pub fn from_owned_record<T>(record: Record<T>, reason: SkipReason) -> Self {
        Self::from_meta(RecordMeta::from_owned_record(record), reason)
    }

    /// Builds a skipped-record log entry from `meta` and `reason`.
    #[must_use]
    pub fn from_meta(meta: RecordMeta, reason: SkipReason) -> Self {
        Self {
            id: meta.id,
            idx: meta.idx,
            host: meta.host,
            tag: meta.tag,
            timestamp: meta.timestamp,
            version: meta.version,
            reason,
        }
    }
}

/// The revision of the record decoders in this build.
///
/// Bump it whenever a decoder learns to read records that it skipped as `unknown_version` before.
/// For example, bump it for a new `HarnessKind`, `Content`, `ParentKind` or `TitleSource`
/// variant, or for a record version that [`is_supported_tag_version`] newly accepts. The revision
/// is part of [`decode_fingerprint`], so a store retries its `unknown_version` rows once after the
/// revision changes, even between builds that share a version number.
pub const DECODE_REVISION: u32 = 1;

/// Identifies what this build can decode: the build version, the decoder revision and the
/// enabled features that change which records decode.
#[must_use]
pub fn decode_fingerprint() -> String {
    let features = if cfg!(feature = "ai") {
        "+ai"
    } else {
        ""
    };
    format!("{}+decode.{DECODE_REVISION}{features}", env!("CARGO_PKG_VERSION"))
}

/// Returns whether this build supports records with `tag` and `version`.
#[must_use]
pub const fn is_supported_tag_version(tag: &RecordTag, version: &RecordVersion) -> bool {
    // Match `RecordTag` exhaustively so that adding a tag requires listing supported versions here.
    match tag {
        RecordTag::Packfile => matches!(version, RecordVersion::V1),
        RecordTag::History => {
            matches!(version, RecordVersion::V0 | RecordVersion::V1 | RecordVersion::V2)
        }
        RecordTag::AiSession => {
            cfg!(feature = "ai")
                && matches!(
                    version,
                    RecordVersion::V0
                        | RecordVersion::V1
                        | RecordVersion::V2
                        | RecordVersion::V3
                        | RecordVersion::V4
                        | RecordVersion::V5
                        | RecordVersion::V6
                )
        }
        RecordTag::Kv => matches!(version, RecordVersion::V0 | RecordVersion::V1),
        RecordTag::Script | RecordTag::ConfigShellAlias | RecordTag::DotfilesVar => {
            matches!(version, RecordVersion::V0)
        }
        RecordTag::Other(_) => false,
    }
}

/// The local encryption key with its id, for classifying many downloaded records.
#[derive(Debug, Clone)]
pub struct DecryptionKey {
    key: paseto_v4::Key,
    id: paseto_v4::PaserkV4KeyId,
}

impl DecryptionKey {
    /// Pairs `key` with its id.
    #[must_use]
    pub fn new(key: paseto_v4::Key) -> Self {
        let id = key.key_id();
        Self { key, id }
    }

    /// Returns the key.
    #[must_use]
    pub const fn key(&self) -> &paseto_v4::Key {
        &self.key
    }
}

/// Decrypts a downloaded `record` under `key`, or classifies the record as skipped.
///
/// The record skips as [`SkipReason::WrongKey`] if another key wraps its CEK, and as
/// [`SkipReason::Corrupt`] if its envelope is malformed or fails authentication under `key`. The
/// record skips as [`SkipReason::UnknownVersion`] if its tag is plaintext, or if this build doesn't
/// support its tag and version.
pub fn decrypt_or_skip(
    record: Record<EncryptedData>,
    key: &DecryptionKey,
) -> Result<Record<DecryptedData>, SkippedRecord> {
    // A plaintext record has no envelope, so every caller that decrypts lacks a decoder for it.
    if record.tag.is_plaintext() {
        debug!(
            id = %record.id.0,
            tag = record.tag.as_str(),
            "record of a plaintext tag needs no decryption; skipping as unknown_version"
        );
        return Err(SkippedRecord::from_owned_record(record, SkipReason::UnknownVersion));
    }

    let Some(kid) = record.data.key_id() else {
        warn!(
            id = %record.id.0,
            tag = record.tag.as_str(),
            "record has a malformed CEK; skipping as corrupt"
        );
        return Err(SkippedRecord::from_owned_record(record, SkipReason::Corrupt));
    };
    if kid != key.id {
        debug!(
            id = %record.id.0,
            tag = record.tag.as_str(),
            "record uses another key; skipping as wrong_key"
        );
        return Err(SkippedRecord::from_owned_record(record, SkipReason::WrongKey));
    }

    match record.decrypt_data(&key.key) {
        Ok(data) => check_supported(RecordMeta::from_owned_record(record).into_record(data)),
        Err(err) => {
            warn!(
                ?err,
                id = %record.id.0,
                tag = record.tag.as_str(),
                "failed to authenticate record; skipping as corrupt"
            );
            Err(SkippedRecord::from_owned_record(record, SkipReason::Corrupt))
        }
    }
}

/// Passes `record` through if this build supports its tag and version, and otherwise classifies
/// the record as [`SkipReason::UnknownVersion`].
pub fn check_supported<T>(record: Record<T>) -> Result<Record<T>, SkippedRecord> {
    if is_supported_tag_version(&record.tag, &record.version) {
        return Ok(record);
    }
    debug!(
        id = %record.id.0,
        tag = record.tag.as_str(),
        version = record.version.as_str(),
        "record uses an unsupported tag or version; skipping as unknown_version"
    );
    Err(SkippedRecord::from_owned_record(record, SkipReason::UnknownVersion))
}

/// Classifies a downloaded record of a tag that this build doesn't decode into a skipped log
/// entry.
///
/// The record skips as [`decrypt_or_skip`] classifies it, or as [`SkipReason::UnknownVersion`] if
/// it decrypts under `key`.
#[must_use]
pub fn classify_unsupported_record(
    record: Record<EncryptedData>,
    key: &DecryptionKey,
) -> SkippedRecord {
    match decrypt_or_skip(record, key) {
        Ok(record) => SkippedRecord::from_owned_record(record, SkipReason::UnknownVersion),
        Err(skipped) => skipped,
    }
}

#[cfg(test)]
mod tests {
    use atuin_common::encryption::paseto_v4;
    use atuin_common::utils::uuid_v7;
    use atuin_domain::record::{
        DecryptedData, EncryptedData, Host, HostId, Record, RecordTag, RecordVersion,
    };
    use pretty_assertions::assert_eq;
    use rstest::{fixture, rstest};

    use super::{
        DECODE_REVISION, DecryptionKey, SkipReason, SkippedRecord, classify_unsupported_record,
        decode_fingerprint, decrypt_or_skip, is_supported_tag_version,
    };

    #[fixture]
    fn key() -> paseto_v4::Key {
        paseto_v4::Key::from([0x11u8; 32])
    }

    #[fixture]
    fn other_key() -> paseto_v4::Key {
        paseto_v4::Key::from([0x22u8; 32])
    }

    fn decrypted_record(
        tag: RecordTag,
        version: RecordVersion,
        payload: Vec<u8>,
    ) -> Record<DecryptedData> {
        Record::builder()
            .host(Host::new(HostId(uuid_v7())))
            .idx(7)
            .tag(tag)
            .version(version)
            .data(DecryptedData(payload))
            .build()
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Support {
        Supported,
        Unsupported,
    }

    #[derive(Debug, Clone, Copy)]
    enum UnsupportedCase {
        Plaintext,
        ValidUnknownTag,
        ValidUnknownVersion,
        WrongKey,
        MalformedCek,
        TamperedCiphertext,
        TamperedMetadata,
        TamperedWrappedKey,
    }

    const AI_SUPPORT: Support = if cfg!(feature = "ai") {
        Support::Supported
    } else {
        Support::Unsupported
    };

    #[rstest]
    #[case(SkipReason::WrongKey, "wrong_key")]
    #[case(SkipReason::Corrupt, "corrupt")]
    #[case(SkipReason::UnknownVersion, "unknown_version")]
    fn skip_reason_string_round_trips(#[case] reason: SkipReason, #[case] expected: &str) {
        assert_eq!(reason.as_ref(), expected);
        assert_eq!(<&'static str>::from(reason), expected);
        assert_eq!(reason.to_string(), expected);
        assert_eq!(expected.parse::<SkipReason>().expect("valid skip reason parses"), reason);
    }

    #[rstest]
    fn decode_fingerprint_names_the_version_revision_and_features() {
        let features = if cfg!(feature = "ai") {
            "+ai"
        } else {
            ""
        };
        assert_eq!(
            decode_fingerprint(),
            format!("{}+decode.{DECODE_REVISION}{features}", env!("CARGO_PKG_VERSION"))
        );
    }

    #[rstest]
    #[case::empty("")]
    #[case::unknown("other")]
    #[case::wrong_case("WrongKey")]
    fn skip_reason_rejects_invalid_strings(#[case] input: &str) {
        assert!(input.parse::<SkipReason>().is_err());
    }

    #[rstest]
    #[case(RecordTag::Packfile, RecordVersion::V1, Support::Supported)]
    #[case(RecordTag::Packfile, RecordVersion::V0, Support::Unsupported)]
    #[case(RecordTag::Packfile, RecordVersion::V2, Support::Unsupported)]
    #[case(RecordTag::Packfile, RecordVersion::Other("v99".to_owned()), Support::Unsupported)]
    #[case(RecordTag::History, RecordVersion::V0, Support::Supported)]
    #[case(RecordTag::History, RecordVersion::V1, Support::Supported)]
    #[case(RecordTag::History, RecordVersion::V2, Support::Supported)]
    #[case(RecordTag::History, RecordVersion::V3, Support::Unsupported)]
    #[case(RecordTag::History, RecordVersion::Other("v99".to_owned()), Support::Unsupported)]
    #[case(RecordTag::AiSession, RecordVersion::V0, AI_SUPPORT)]
    #[case(RecordTag::AiSession, RecordVersion::V1, AI_SUPPORT)]
    #[case(RecordTag::AiSession, RecordVersion::V2, AI_SUPPORT)]
    #[case(RecordTag::AiSession, RecordVersion::V3, AI_SUPPORT)]
    #[case(RecordTag::AiSession, RecordVersion::V4, AI_SUPPORT)]
    #[case(RecordTag::AiSession, RecordVersion::V5, AI_SUPPORT)]
    #[case(RecordTag::AiSession, RecordVersion::V6, AI_SUPPORT)]
    #[case(RecordTag::AiSession, RecordVersion::Other("v7".to_owned()), Support::Unsupported)]
    #[case(RecordTag::Kv, RecordVersion::V0, Support::Supported)]
    #[case(RecordTag::Kv, RecordVersion::V1, Support::Supported)]
    #[case(RecordTag::Kv, RecordVersion::V2, Support::Unsupported)]
    #[case(RecordTag::Script, RecordVersion::V0, Support::Supported)]
    #[case(RecordTag::Script, RecordVersion::V1, Support::Unsupported)]
    #[case(RecordTag::ConfigShellAlias, RecordVersion::V0, Support::Supported)]
    #[case(RecordTag::ConfigShellAlias, RecordVersion::V1, Support::Unsupported)]
    #[case(RecordTag::DotfilesVar, RecordVersion::V0, Support::Supported)]
    #[case(RecordTag::DotfilesVar, RecordVersion::V1, Support::Unsupported)]
    #[case(RecordTag::Other("future".into()), RecordVersion::V0, Support::Unsupported)]
    fn supported_tag_versions_match_build_capabilities(
        #[case] tag: RecordTag,
        #[case] version: RecordVersion,
        #[case] expected: Support,
    ) {
        let actual = if is_supported_tag_version(&tag, &version) {
            Support::Supported
        } else {
            Support::Unsupported
        };
        assert_eq!(actual, expected);
    }

    #[rstest]
    #[case::plaintext(UnsupportedCase::Plaintext, SkipReason::UnknownVersion)]
    #[case::valid_unknown_tag(UnsupportedCase::ValidUnknownTag, SkipReason::UnknownVersion)]
    #[case::valid_unknown_version(UnsupportedCase::ValidUnknownVersion, SkipReason::UnknownVersion)]
    #[case::wrong_key(UnsupportedCase::WrongKey, SkipReason::WrongKey)]
    #[case::malformed_cek(UnsupportedCase::MalformedCek, SkipReason::Corrupt)]
    #[case::tampered_ciphertext(UnsupportedCase::TamperedCiphertext, SkipReason::Corrupt)]
    #[case::tampered_metadata(UnsupportedCase::TamperedMetadata, SkipReason::Corrupt)]
    #[case::tampered_wrapped_key(UnsupportedCase::TamperedWrappedKey, SkipReason::Corrupt)]
    fn classify_unsupported_record_routes_each_case(
        key: paseto_v4::Key,
        other_key: paseto_v4::Key,
        #[case] case: UnsupportedCase,
        #[case] expected_reason: SkipReason,
    ) {
        let record = match case {
            UnsupportedCase::Plaintext => Record::builder()
                .host(Host::new(HostId(uuid_v7())))
                .idx(7)
                .tag(RecordTag::Packfile)
                .version(RecordVersion::V2)
                .data(EncryptedData {
                    raw: "002{}".to_owned(),
                    cek: String::new(),
                })
                .build(),
            UnsupportedCase::ValidUnknownTag => decrypted_record(
                RecordTag::Other("future".into()),
                RecordVersion::V0,
                b"future".to_vec(),
            )
            .encrypt(&key),
            UnsupportedCase::ValidUnknownVersion => {
                decrypted_record(RecordTag::AiSession, RecordVersion::V2, vec![0, 1, 2])
                    .encrypt(&key)
            }
            UnsupportedCase::WrongKey => decrypted_record(
                RecordTag::Other("future".into()),
                RecordVersion::V0,
                b"future".to_vec(),
            )
            .encrypt(&other_key),
            UnsupportedCase::MalformedCek => {
                let mut encrypted = decrypted_record(
                    RecordTag::Other("future".into()),
                    RecordVersion::V0,
                    b"future".to_vec(),
                )
                .encrypt(&key);
                encrypted.data.cek = "not json".to_owned();
                encrypted
            }
            UnsupportedCase::TamperedCiphertext => {
                let mut encrypted = decrypted_record(
                    RecordTag::Other("future".into()),
                    RecordVersion::V0,
                    b"future".to_vec(),
                )
                .encrypt(&key);
                let mut raw_bytes = encrypted.data.raw.into_bytes();
                let target = raw_bytes.len() - 4;
                raw_bytes[target] = if raw_bytes[target] == b'A' {
                    b'B'
                } else {
                    b'A'
                };
                encrypted.data.raw = String::from_utf8(raw_bytes).expect("token remains ASCII");
                encrypted
            }
            UnsupportedCase::TamperedMetadata => {
                let mut encrypted = decrypted_record(
                    RecordTag::Other("future".into()),
                    RecordVersion::V0,
                    b"future".to_vec(),
                )
                .encrypt(&key);
                encrypted.idx += 1;
                encrypted
            }
            UnsupportedCase::TamperedWrappedKey => {
                let mut encrypted = decrypted_record(
                    RecordTag::Other("future".into()),
                    RecordVersion::V0,
                    b"future".to_vec(),
                )
                .encrypt(&key);
                let prefix = "k4.local-wrap.pie.";
                let offset =
                    encrypted.data.cek.find(prefix).expect("CEK JSON contains wrapped key prefix")
                        + prefix.len();
                let mut cek_bytes = encrypted.data.cek.into_bytes();
                cek_bytes[offset] = if cek_bytes[offset] == b'A' {
                    b'B'
                } else {
                    b'A'
                };
                encrypted.data.cek = String::from_utf8(cek_bytes).expect("CEK JSON remains ASCII");
                encrypted
            }
        };

        let expected = SkippedRecord::from_record(&record, expected_reason);
        let actual = classify_unsupported_record(record, &DecryptionKey::new(key));
        assert_eq!(actual, expected);
    }

    #[rstest]
    #[case::history(RecordTag::History, RecordVersion::V2)]
    #[case::kv(RecordTag::Kv, RecordVersion::V1)]
    #[case::script(RecordTag::Script, RecordVersion::V0)]
    fn decrypt_or_skip_returns_supported_records_decrypted(
        key: paseto_v4::Key,
        #[case] tag: RecordTag,
        #[case] version: RecordVersion,
    ) {
        let expected = decrypted_record(tag, version, b"payload".to_vec());
        let encrypted = expected.encrypt(&key);

        let actual = decrypt_or_skip(encrypted, &DecryptionKey::new(key));

        assert_eq!(actual, Ok(expected));
    }
}
