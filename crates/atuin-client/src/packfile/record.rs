//! The record schema for the packfile-tagged object.

use std::collections::HashMap;
use std::num::NonZeroU8;
use std::ops::RangeInclusive;
use std::pin::pin;

use atuin_common::db;
use atuin_common::db::sqlite::parse_uuid_column;
use atuin_common::encryption::paseto_v4;
use atuin_common::rmp::decode::{self, Bytes, DecodeError, RmpRead};
use atuin_common::rmp::encode::{self, ByteBuf, EncodeError, RmpWrite, TryEncodeError};
use atuin_domain::record::{
    DecryptedData, EncryptedData, Host, HostId, Record, RecordId, RecordIdx, RecordSeriesKey,
    RecordTag, RecordVersion,
};
use easy_cast::Conv;
use eyre::eyre;
use futures::TryStreamExt as _;
use serde::{Deserialize, Serialize};
use sqlx::Row as _;
use sqlx::sqlite::{SqlitePool, SqliteRow};
use thiserror::Error;
use tracing::instrument;
use uuid::Uuid;

use crate::history::store::{
    StoredHistoryPackError, SyncedHistoryEntry, decode_unpacked_history_record,
    page_history_records_for_upload,
};
use crate::record::classify::{SkipReason, SkippedRecord, is_supported_tag_version};
use crate::record::log::{LogRowInsert, LogTx};
use crate::record::sqlite_store::{
    RecordMeta, SqliteStore, encode_record_ids_json, record_ids_json_sql,
};
use crate::record::stored::{self, PendingRecordError, StoredRecord};

pub struct PackedPackfile {
    pub manifest_id: RecordId,
    pub records: Vec<RecordId>,
    pub blob: Vec<u8>,
}

fn read_uuid<'a, R>(reader: &mut R) -> Result<Uuid, DecodeError<'a, R::Error>>
where
    R: RmpRead,
{
    let uuid_bytes = decode::read_fixed_binary_array(reader)?;
    Ok(Uuid::from_bytes(uuid_bytes))
}

fn write_uuid<W>(writer: &mut W, uuid: Uuid) -> Result<(), EncodeError<W::Error>>
where
    W: RmpWrite,
{
    encode::write_binary_array(writer, uuid.into_bytes())
}

fn read_record<'a>(bytes: &mut Bytes<'a>) -> Result<Record<DecryptedData>, DecodeError<'a>> {
    // Do not reorder these field expressions; the evaluation order matters.
    Ok(Record {
        id: RecordId(read_uuid(bytes)?),
        idx: decode::read_u64(bytes)?,
        host: {
            let id = HostId(read_uuid(bytes)?);
            // TODO(ATU-589): Remove the vestigial `Host::_name` serialization.
            let _name = decode::read_string(bytes)?;
            Host::new(id)
        },
        timestamp: decode::read_u64(bytes)?,
        version: decode::with_str(bytes, RecordVersion::from)?,
        tag: decode::with_str(bytes, RecordTag::from)?,
        data: DecryptedData(decode::read_binary_array(bytes).collect::<Result<_, _>>()?),
    })
}

fn write_record<W>(
    writer: &mut W,
    record: &Record<DecryptedData>,
) -> Result<(), EncodeError<W::Error>>
where
    W: RmpWrite,
{
    write_uuid(writer, record.id.0)?;
    encode::write_u64(writer, record.idx)?;
    write_uuid(writer, record.host.id.0)?;
    // TODO(ATU-589): Remove the vestigial `Host::_name` serialization.
    encode::write_str(writer, "")?;
    encode::write_u64(writer, record.timestamp)?;
    encode::write_str(writer, record.version.as_str())?;
    encode::write_str(writer, record.tag.as_str())?;
    encode::write_binary_array(writer, record.data.0.iter().copied())?;
    Ok(())
}

fn read_encrypted_data<'a>(bytes: &mut Bytes<'a>) -> Result<EncryptedData, DecodeError<'a>> {
    // Do not reorder these field expressions; the evaluation order matters.
    Ok(EncryptedData {
        raw: decode::read_string(bytes)?,
        cek: decode::read_string(bytes)?,
    })
}

fn write_encrypted_data<W>(
    writer: &mut W,
    data: &EncryptedData,
) -> Result<(), EncodeError<W::Error>>
where
    W: RmpWrite,
{
    encode::write_str(writer, &data.raw)?;
    encode::write_str(writer, &data.cek)?;
    Ok(())
}

#[derive(Debug, Error)]
pub enum ParsingError {
    #[error("\"{_0}\" is not a packfile tag")]
    WrongTag(RecordTag),
    #[error("failed to find version bytes.")]
    UnknownVersion,
    #[error("invalid body: {_0}")]
    MalformedBody(Box<dyn std::error::Error + Send + Sync>),
    #[error("packfile manifest range is invalid: {_0}")]
    InvalidRange(#[from] InvalidRangeError),
}

/// Structure encoded within the `data` column of the packfile-encoded records.
#[derive(Debug, Clone)]
pub enum PackManifestData {
    /// Version 1 of the manifest.
    V1(PackManifestDataV1),
}

impl PackManifestData {
    #[instrument(level = "trace", skip_all, fields(id = ?record.id, tag = ?record.tag), err)]
    pub fn parse(record: &Record<EncryptedData>) -> Result<Self, ParsingError> {
        Self::parse_parts(&record.tag, &record.version, &record.data)
    }

    /// Parses the manifest that a record with `tag`, `version` and payload `data` holds.
    fn parse_parts(
        tag: &RecordTag,
        version: &RecordVersion,
        data: &EncryptedData,
    ) -> Result<Self, ParsingError> {
        if *tag != RecordTag::Packfile {
            return Err(ParsingError::WrongTag(tag.clone()));
        }
        if !is_supported_tag_version(tag, version) {
            return Err(ParsingError::UnknownVersion);
        }

        let data: &String = &data.raw;

        // When deserializing, the first three bytes are always reserved to identify the version of
        // the manifest.
        if data.starts_with("001") {
            let body = data.get(3..).ok_or(ParsingError::UnknownVersion)?;
            let body: PackManifestDataV1 =
                serde_json::from_str(body).map_err(|e| ParsingError::MalformedBody(Box::new(e)))?;
            // Untrusted data -- let's validate the count so it doesn't bubble down.
            let _ = body.record_count()?;

            Ok(Self::V1(body))
        } else {
            Err(ParsingError::UnknownVersion)
        }
    }

    /// The half-open range of history indices this manifest covers.
    #[must_use]
    pub const fn range(&self) -> std::ops::Range<RecordIdx> {
        let Self::V1(v1) = self;
        v1.start_idx..v1.end_idx + 1
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackManifestDataV1 {
    pub host: HostId,
    pub tag: RecordTag,
    /// The first record which is encoded within the packfile, ie. **inclusive** lower bound.
    pub start_idx: RecordIdx,
    /// The last record which is encoded within the packfile, ie. **inclusive** upper bound.
    pub end_idx: RecordIdx,
}

#[derive(Debug, Copy, Clone, derive_more::Display, Error)]
#[display("invalid manifest range: {} < {}", start_idx, end_idx)]
pub struct InvalidRangeError {
    pub start_idx: RecordIdx,
    pub end_idx: RecordIdx,
}

impl PackManifestDataV1 {
    /// Number of records this manifest covers over its inclusive `start_idx..=end_idx` range, or
    /// `None` when the range is inverted (`end_idx < start_idx`).
    pub fn record_count(&self) -> Result<u64, InvalidRangeError> {
        self.end_idx
            .checked_sub(self.start_idx)
            .ok_or(InvalidRangeError {
                start_idx: self.start_idx,
                end_idx: self.end_idx,
            })
            .map(|c| c + 1)
    }

    #[instrument(level = "trace", skip_all, fields(host = ?self.host, tag = ?self.tag), err)]
    pub fn encode(&self) -> Result<EncryptedData, Box<dyn std::error::Error + Send + Sync>> {
        let mut buf: Vec<u8> = Vec::new();
        buf.extend_from_slice(b"001");
        serde_json::to_writer(&mut buf, self).map_err(Box::new)?;
        let data = String::from_utf8(buf).unwrap();

        Ok(EncryptedData {
            raw: data,
            cek: String::new(),
        })
    }
}

/// Why packing records into a body blob failed. Moved here from the former `codec` module when the
/// blocking pack/unpack codec was folded into [`PackManifestRecordView`].
#[derive(Debug, Error)]
pub enum PackError {
    #[error(transparent)]
    Pending(#[from] PendingRecordError),
    #[error("failed to encode a history record: {0}")]
    EncodeRecord(eyre::Report),
    #[error("failed to serialize the records: {0}")]
    Serialize(#[from] EncodeError),
    #[error("failed to compress the packfile: {0}")]
    Compress(#[from] std::io::Error),
    #[error("failed to encrypt the packfile: {0}")]
    Encrypt(#[from] paseto_v4::EncryptionError),
    #[error("the packing task panicked: {0}")]
    Join(#[from] tokio::task::JoinError),
}

/// Why unpacking a body blob back into records failed. Moved here from the former `codec` module.
#[derive(Debug, Error)]
pub enum UnpackError {
    #[error("failed to deserialize the packfile: {0}")]
    Deserialize(DecodeError<'static>),
    #[error("failed to authenticate and decrypt the packfile: {0}")]
    Decrypt(#[from] paseto_v4::DecryptionError),
    #[error("failed to decompress the packfile: {0}")]
    Decompress(#[from] std::io::Error),
    #[error("the unpacking task panicked: {0}")]
    Join(#[from] tokio::task::JoinError),
}

impl From<DecodeError<'_>> for UnpackError {
    fn from(e: DecodeError<'_>) -> Self {
        Self::Deserialize(e.into_static())
    }
}

#[derive(Debug, Error)]
pub enum RecordLoadingError {
    #[error("unexpected record store error: {0}")]
    StoreError(eyre::Report),
    #[error("{0}")]
    InvalidRange(#[from] InvalidRangeError),
}

#[derive(Debug, Error)]
pub enum PackingError {
    #[error("failed to load records from the store: {0}")]
    Loading(#[from] RecordLoadingError),
    #[error(transparent)]
    Pack(#[from] PackError),
}

/// A parsed, validated view of a `packfile` manifest record. The manifest body is decoded once at
/// construction and kept alongside the record, so callers read the range and load the covered
/// history without re-parsing.
pub struct PackManifestRecordView<'a> {
    pub record: &'a Record<EncryptedData>,
    pub manifest: PackManifestData,
}

/// An implicit assertion that matches this [`PackManifestRecordView`].
///
/// Do *not* modify this struct. Just like `atuin_domain::record::AdditionalData`, it gets
/// serialized to JSON during encryption, and we rely on the serialization staying the same across
/// versions. Field order, types, and even names all must stay the same!
#[derive(Debug, Serialize)]
struct PackIA<'a> {
    pub manifest_id: RecordId,
    pub manifest_idx: RecordIdx,
    pub manifest_version: &'a str,
    pub host: HostId,
    pub tag: &'a RecordTag,
}

impl<'a> PackIA<'a> {
    #[cfg_attr(not(feature = "sync"), allow(dead_code))]
    fn from_meta(meta: &'a RecordMeta) -> Self {
        Self {
            manifest_id: meta.id,
            manifest_idx: meta.idx,
            manifest_version: meta.version.as_str(),
            host: meta.host,
            tag: &meta.tag,
        }
    }

    /// The JSON an [`paseto_v4::ImplicitAssertion`] is built from.
    fn json(&self) -> String {
        serde_json::to_string(self).expect("fixed-layout structure cannot fail serialization")
    }
}

async fn pack_manifest_records(
    store: &SqliteStore,
    key: paseto_v4::Key,
    ia: PackIA<'_>,
    manifest: &PackManifestDataV1,
) -> Result<PackedPackfile, PackingError> {
    let count = manifest.record_count().map_err(RecordLoadingError::from)?;
    let series = RecordSeriesKey::new(ia.host, RecordTag::History);
    let mut stored_records = page_history_records_for_upload(
        store,
        &series,
        manifest.start_idx..=manifest.end_idx,
        count,
    )
    .await
    .map_err(RecordLoadingError::StoreError)?;
    let manifest_id = ia.manifest_id;
    let ia_json = ia.json();

    let (blob, records) = tokio::task::spawn_blocking(move || {
        stored_records.retain(|record| !record.is_skipped());
        let mut record_ids = Vec::with_capacity(stored_records.len());

        let mut buf = ByteBuf::new();
        encode::try_write_array(
            &mut buf,
            stored_records.into_iter().map(|record| {
                record
                    .into_decrypted_record()
                    .map(|maybe| maybe.expect("skipped rows were filtered out"))
            }),
            |writer, record| {
                record_ids.push(record.id);
                write_record(writer, &record)
            },
        )
        .map_err(|e| match e {
            TryEncodeError::Encode(e) => PackError::Serialize(e),
            TryEncodeError::Inner(StoredHistoryPackError::Pending(e)) => PackError::Pending(e),
            TryEncodeError::Inner(StoredHistoryPackError::Encode(e)) => PackError::EncodeRecord(e),
        })?;

        let packed_encrypted = seal_packfile_blob(&buf.into_vec(), &ia_json, &key)?;
        Ok((packed_encrypted, record_ids))
    })
    .await
    // The child task should never panic -- if it does, we may as well panic ourselves.
    .unwrap()
    .map_err(PackingError::Pack)?;

    Ok(PackedPackfile {
        manifest_id,
        records,
        blob,
    })
}

/// Compresses the packed records `packed_bytes` and encrypts them into a packfile blob under `ia`.
fn seal_packfile_blob(
    packed_bytes: &[u8],
    ia: &str,
    key: &paseto_v4::Key,
) -> Result<Vec<u8>, PackError> {
    let compressed = zstd::bulk::compress(
        packed_bytes,
        PackManifestRecordView::ZSTD_ENCODING_LEVEL.get().into(),
    )?;

    // TODO: One huge PASETO may not be the best choice. @ellie suggests switching to
    // xchacha20-poly1305.
    let encrypted_data =
        paseto_v4::encrypt_sync(&compressed, Some(paseto_v4::ImplicitAssertion::from(ia)), key)?;

    let mut buf = ByteBuf::new();
    write_encrypted_data(&mut buf, &encrypted_data)?;
    Ok(buf.into_vec())
}

fn decompress_packfile_blob(
    packed_bytes: &[u8],
    ia: &str,
    key: &paseto_v4::Key,
) -> Result<Vec<u8>, UnpackError> {
    let mut bytes = Bytes::new(packed_bytes);
    let encrypted: paseto_v4::EncryptedData = read_encrypted_data(&mut bytes)?;

    let decrypted =
        paseto_v4::decrypt_sync(&encrypted, Some(paseto_v4::ImplicitAssertion::from(ia)), key)?;

    Ok(zstd::stream::decode_all(decrypted.as_slice())?)
}

impl<'a> PackManifestRecordView<'a> {
    /// Decided on `12` because that's what Claude's experiments showed to be the good trade-off
    /// between compression size and compression speed and would be optimal for DSL/Fiber networks.
    const ZSTD_ENCODING_LEVEL: NonZeroU8 = NonZeroU8::new(12).unwrap();

    #[cfg(any(test, feature = "sync"))]
    pub fn new(record: &'a Record<EncryptedData>) -> Result<Self, ParsingError> {
        let manifest = PackManifestData::parse(record)?;
        Ok(Self { record, manifest })
    }

    /// The range of history this manifest covers. Validated when the view was built.
    #[cfg_attr(not(feature = "sync"), allow(dead_code))]
    #[must_use]
    pub const fn range(&self) -> std::ops::Range<RecordIdx> {
        self.manifest.range()
    }

    /// Packs the history records covered by this manifest into an encrypted packfile blob.
    #[cfg(test)]
    #[instrument(level = "trace", skip_all, fields(id = ?self.record.id), err)]
    pub async fn pack_records(
        &self,
        store: &SqliteStore,
        key: paseto_v4::Key,
    ) -> Result<(Vec<u8>, Vec<RecordId>), PackingError> {
        let PackManifestData::V1(manifest) = &self.manifest;
        let packed = pack_manifest_records(store, key, self.ia(), manifest).await?;
        Ok((packed.blob, packed.records))
    }

    /// Packs `records` into an encrypted packfile blob for this manifest.
    ///
    /// Tests use this to pack records that the store can't hold. For example, a newer client might
    /// pack records of a version that this build doesn't support.
    #[cfg(test)]
    pub fn pack_records_from(
        &self,
        records: &[Record<DecryptedData>],
        key: &paseto_v4::Key,
    ) -> Vec<u8> {
        let mut buf = ByteBuf::new();
        encode::try_write_array(
            &mut buf,
            records.iter().map(Ok::<_, std::convert::Infallible>),
            write_record,
        )
        .unwrap();
        seal_packfile_blob(&buf.into_vec(), &self.ia().json(), key).unwrap()
    }

    /// Decrypts, decompresses, and decodes the history records that are packed in `packed_bytes`.
    ///
    /// Supported records are returned decoded as [`SyncedHistoryEntry`] values. Unsupported or
    /// malformed records are returned as skipped entries.
    #[cfg_attr(not(feature = "sync"), allow(dead_code))]
    #[instrument(level = "trace", skip_all, fields(id = ?self.record.id), err)]
    pub async fn unpack_history_entries(
        &self,
        packed_bytes: impl AsRef<[u8]> + Send + 'static,
        key: paseto_v4::Key,
    ) -> Result<Vec<SyncedHistoryEntry>, UnpackError> {
        let ia = self.ia().json();

        tokio::task::spawn_blocking(move || {
            let decompressed = decompress_packfile_blob(packed_bytes.as_ref(), &ia, &key)?;
            let mut bytes = Bytes::new(decompressed.as_slice());
            let entries = decode::read_array(&mut bytes, read_record)
                .map(|result| result.map(decode_unpacked_history_record))
                .collect::<Result<_, _>>()?;
            Ok(entries)
        })
        .await
        // The child task should never panic -- if it does, we may as well panic ourselves.
        .unwrap()
    }

    /// Grab the implicit assertion corresponding to this manifest.
    fn ia(&self) -> PackIA<'a> {
        PackIA {
            manifest_id: self.record.id,
            manifest_idx: self.record.idx,
            manifest_version: self.record.version.as_str(),
            host: self.record.host.id,
            tag: &self.record.tag,
        }
    }
}

/// A classified packfile manifest record ready for transactional storage or legacy migration.
#[derive(Debug, Clone)]
pub enum SyncedPackfileManifest {
    Decoded {
        meta: RecordMeta,
        manifest: PackManifestDataV1,
    },
    Skipped(SkippedRecord),
}

/// Classifies and decodes a plaintext packfile manifest record.
#[must_use]
pub fn decode_synced_packfile_manifest(record: Record<EncryptedData>) -> SyncedPackfileManifest {
    match PackManifestData::parse(&record) {
        Ok(PackManifestData::V1(manifest)) => SyncedPackfileManifest::Decoded {
            meta: RecordMeta::from_owned_record(record),
            manifest,
        },
        Err(ParsingError::UnknownVersion) => SyncedPackfileManifest::Skipped(
            SkippedRecord::from_owned_record(record, SkipReason::UnknownVersion),
        ),
        Err(_) => SyncedPackfileManifest::Skipped(SkippedRecord::from_owned_record(
            record,
            SkipReason::Corrupt,
        )),
    }
}

struct ManifestRow {
    host: HostId,
    tag: RecordTag,
    start_idx: RecordIdx,
    end_idx: RecordIdx,
}

impl<'r> sqlx::FromRow<'r, SqliteRow> for ManifestRow {
    fn from_row(row: &'r SqliteRow) -> sqlx::Result<Self> {
        let start_idx: i64 = row.try_get("start_idx")?;
        let end_idx: i64 = row.try_get("end_idx")?;
        Ok(Self {
            host: HostId(parse_uuid_column(row, "host")?),
            tag: RecordTag::from(row.try_get::<&str, _>("tag")?),
            start_idx: u64::conv(start_idx),
            end_idx: u64::conv(end_idx),
        })
    }
}

impl From<ManifestRow> for PackManifestDataV1 {
    fn from(row: ManifestRow) -> Self {
        Self {
            host: row.host,
            tag: row.tag,
            start_idx: row.start_idx,
            end_idx: row.end_idx,
        }
    }
}

struct KeyedManifestRow {
    record_id: RecordId,
    manifest: PackManifestDataV1,
}

impl<'r> sqlx::FromRow<'r, SqliteRow> for KeyedManifestRow {
    fn from_row(row: &'r SqliteRow) -> sqlx::Result<Self> {
        Ok(Self {
            record_id: RecordId(row.try_get("record_id")?),
            manifest: ManifestRow::from_row(row)?.into(),
        })
    }
}

/// Inserts a decoded manifest payload into `packfile_manifests` inside `tx`.
pub async fn store_manifest_payload_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    record_id: RecordId,
    manifest: &PackManifestDataV1,
) -> eyre::Result<()> {
    let mut host_buf = [0u8; uuid::fmt::Hyphenated::LENGTH];

    db::query(
        "insert or ignore into packfile_manifests (record_id, host, tag, start_idx, end_idx)
         values (?1, ?2, ?3, ?4, ?5)",
    )
    .bind(record_id.0.as_bytes().as_slice())
    .bind(&*manifest.host.0.as_hyphenated().encode_lower(&mut host_buf))
    .bind(manifest.tag.as_str())
    .bind(i64::conv(manifest.start_idx))
    .bind(i64::conv(manifest.end_idx))
    .execute(&mut **tx)
    .await?;

    Ok(())
}

/// Logs the manifest record that `meta` describes inside `tx`, with its `packfile_manifests` row.
pub async fn store_manifest(
    tx: &mut LogTx,
    meta: &RecordMeta,
    manifest: &PackManifestDataV1,
) -> eyre::Result<LogRowInsert> {
    let inserted = tx.insert(meta).await?;
    if inserted == LogRowInsert::Inserted {
        store_manifest_payload_in_tx(tx.payloads(), meta.id, manifest).await?;
    }
    Ok(inserted)
}

/// Commits a page of classified packfile manifests in one `BEGIN IMMEDIATE` transaction.
///
/// Returns the record ids of newly stored decoded manifests.
#[cfg_attr(not(feature = "sync"), allow(dead_code))]
#[instrument(level = "trace", skip_all, err)]
pub async fn apply_synced_packfile_manifests(
    store: &SqliteStore,
    manifests: impl IntoIterator<Item = SyncedPackfileManifest>,
) -> eyre::Result<Vec<RecordId>> {
    let mut manifests = manifests.into_iter().peekable();
    if manifests.peek().is_none() {
        return Ok(Vec::new());
    }

    let mut tx = store.begin_log_tx().await?;
    let mut stored_ids = Vec::new();

    for entry in manifests {
        match entry {
            SyncedPackfileManifest::Decoded { meta, manifest } => {
                if store_manifest(&mut tx, &meta, &manifest).await? == LogRowInsert::Inserted {
                    stored_ids.push(meta.id);
                }
            }
            SyncedPackfileManifest::Skipped(skipped) => {
                tx.insert_skipped(&skipped).await?;
            }
        }
    }

    tx.commit().await?;
    Ok(stored_ids)
}

/// Loads a decoded packfile manifest payload from `packfile_manifests` by `record_id`.
pub(super) async fn load_manifest_by_record_id(
    pool: &SqlitePool,
    record_id: RecordId,
) -> eyre::Result<Option<PackManifestDataV1>> {
    let row: Option<ManifestRow> = db::query_as(
        "select host, tag, start_idx, end_idx from packfile_manifests where record_id = ?1",
    )
    .bind(record_id.0.as_bytes().as_slice())
    .fetch_optional(pool)
    .await?;

    Ok(row.map(Into::into))
}

#[cfg_attr(not(feature = "sync"), allow(dead_code))]
async fn load_manifests_by_ids(
    pool: &SqlitePool,
    ids: impl IntoIterator<Item = RecordId>,
) -> eyre::Result<HashMap<RecordId, PackManifestDataV1>> {
    let Some(encoded) = encode_record_ids_json(ids) else {
        return Ok(HashMap::new());
    };

    let mut rows = pin!(
        db::query_as::<_, KeyedManifestRow>(concat!(
            "select record_id, host, tag, start_idx, end_idx
             from packfile_manifests
             where record_id in ",
            record_ids_json_sql!("?1")
        ))
        .bind(encoded.json)
        .fetch(pool)
    );
    let mut manifests = HashMap::with_capacity(encoded.count);
    while let Some(row) = rows.try_next().await? {
        manifests.insert(row.record_id, row.manifest);
    }

    Ok(manifests)
}

#[cfg_attr(not(feature = "sync"), allow(dead_code))]
fn build_wire_manifest_record(
    meta: RecordMeta,
    manifest: &PackManifestDataV1,
) -> eyre::Result<Record<EncryptedData>> {
    let data =
        manifest.encode().map_err(|err| eyre!("failed to encode packfile manifest: {err}"))?;
    Ok(meta.into_record(data))
}

/// A stored packfile manifest paged from `store.db` for sync upload.
pub type StoredPackfileManifest = StoredRecord<PackManifestDataV1>;

#[cfg_attr(not(feature = "sync"), allow(dead_code))]
impl StoredPackfileManifest {
    /// Packs the history records that this manifest covers into an encrypted packfile blob.
    ///
    /// Returns `Ok(None)` for a skipped manifest. Returns an error for a manifest or a history
    /// record that isn't migrated yet.
    pub async fn pack(
        &self,
        store: &SqliteStore,
        key: paseto_v4::Key,
    ) -> eyre::Result<Option<PackedPackfile>> {
        let Some(manifest) = self.payload()? else {
            return Ok(None);
        };
        let packed =
            pack_manifest_records(store, key, PackIA::from_meta(&self.meta), manifest).await?;
        Ok(Some(packed))
    }

    /// Reconstructs the wire manifest record for upload.
    ///
    /// Returns `Ok(None)` for a skipped manifest, and an error for a manifest that isn't migrated
    /// yet.
    pub fn into_wire_record(self) -> eyre::Result<Option<Record<EncryptedData>>> {
        self.into_upload(|meta, manifest| build_wire_manifest_record(meta, &manifest).map(Some))
    }
}

/// Loads a single packfile manifest from `packfile_manifests` as a wire record for upload.
#[cfg(test)]
pub async fn load_manifest_for_upload(
    store: &SqliteStore,
    record_id: RecordId,
) -> eyre::Result<Option<Record<EncryptedData>>> {
    let Some(row) = store.get_raw_store_row(record_id).await? else {
        return Ok(None);
    };
    if !row.is_decoded() {
        return row.into_upload(|_, ()| Ok(None));
    }

    let manifest = load_manifest_by_record_id(store.sqlite().pool(), row.meta.id)
        .await?
        .ok_or_else(|| eyre!("missing decoded packfile manifest for record {}", row.meta.id.0))?;
    build_wire_manifest_record(row.meta, &manifest).map(Some)
}

/// Loads up to `limit` stored packfile manifests in `series` whose index falls within `range`,
/// ordered by ascending index.
#[cfg_attr(not(feature = "sync"), allow(dead_code))]
pub async fn page_manifests_for_upload(
    store: &SqliteStore,
    series: &RecordSeriesKey,
    range: RangeInclusive<RecordIdx>,
    limit: u64,
) -> eyre::Result<Vec<StoredPackfileManifest>> {
    let store_rows = store.page_raw_store_rows(series, range, limit).await?;
    if store_rows.is_empty() {
        return Ok(Vec::new());
    }

    let manifests =
        load_manifests_by_ids(store.sqlite().pool(), stored::decoded_ids(&store_rows)).await?;
    stored::hydrate_page(store_rows, manifests, |manifest| manifest)
}

#[cfg(test)]
mod tests {
    use atuin_common::utils::uuid_v7;
    use atuin_domain::record::Host;
    use rstest::{fixture, rstest};
    use uuid::Uuid;

    use super::*;
    use crate::record::SkipReason;

    #[fixture]
    fn key() -> paseto_v4::Key {
        paseto_v4::Key::from([7u8; 32])
    }

    /// Do *not* modify this test if it fails! It means the serialization of [`PackIA`] changed
    /// which **must not happen**.
    #[rstest]
    #[case(
        PackIA {
            manifest_id: RecordId(Uuid::from_bytes([
                1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
            ])),
            manifest_idx: 12_345_678_910_111_213_141_u64,
            manifest_version: "  this is the \0\0\0 manifest version\n",
            host: HostId(Uuid::from_bytes([
                10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120, 130, 140, 150, 160,
            ])),
            tag: &RecordTag::Other("@@ \0 TAG\0".to_owned()),
        },
        r#"{"manifest_id":"01020304-0506-0708-090a-0b0c0d0e0f10","manifest_idx":12345678910111213141,"manifest_version":"  this is the \u0000\u0000\u0000 manifest version\n","host":"0a141e28-323c-4650-5a64-6e78828c96a0","tag":"@@ \u0000 TAG\u0000"}"#
    )]
    fn pack_ia_serialization_is_stable(#[case] value: PackIA, #[case] expected: &str) {
        assert_eq!(serde_json::to_string(&value).unwrap(), expected);
    }

    #[rstest]
    #[tokio::test]
    async fn packfile_direct_pack_and_unpack_round_trip(key: paseto_v4::Key) {
        use atuin_domain::caps::PackfileCap;
        use atuin_domain::record::CmdOrigin;

        use crate::database::Sqlite;
        use crate::history::History;
        use crate::history::store::{HistoryStore, apply_synced_history_page};
        use crate::packfile::try_pack;

        let host = HostId(uuid_v7());
        let source_store = SqliteStore::in_memory(crate::settings::test_local_timeout())
            .await
            .expect("open source store");
        let source_history = HistoryStore::new(source_store.clone(), host);

        let make_history = |n: i64, cmd: &str| History {
            id: format!("{:032x}", n + 1).parse().unwrap(),
            timestamp: "2024-01-04T00:00:00.000000+00:00".parse::<jiff::Timestamp>().unwrap()
                + jiff::SignedDuration::from_secs(n),
            duration: 100 + n,
            exit: 0,
            command: cmd.to_owned(),
            cwd: "/work".to_owned(),
            session: "018cd4fead897597852527a31c998059".to_owned(),
            cmd_origin: CmdOrigin::try_from("host:user").unwrap(),
            author: "user".to_owned(),
            intent: Some("packfile test".to_owned()),
            deleted_at: None,
            shell: Some("zsh".to_owned()),
            author_kind: None,
        };

        let h0 = make_history(0, "echo zero");
        let h1 = make_history(1, "export SECRET=1");
        source_history.push(&h0).await.unwrap();
        let h1_pushed = source_history.push(&h1).await.unwrap();
        let _ = source_history.delete(h1.id).await.unwrap();

        try_pack(
            &source_store,
            &RecordSeriesKey::new(host, RecordTag::History),
            Some(PackfileCap {
                version: 1,
                record_count: 3,
            }),
        )
        .await
        .unwrap();

        let pack_series = RecordSeriesKey::new(host, RecordTag::Packfile);
        let manifest_meta = source_store.last_meta(&pack_series).await.unwrap().unwrap();

        let legacy_count: i64 =
            db::query_scalar("select count(*) from legacy_store_payloads where record_id = ?1")
                .bind(manifest_meta.id.0.as_bytes().as_slice())
                .fetch_one(source_store.sqlite().pool())
                .await
                .unwrap();
        assert_eq!(legacy_count, 0);

        let manifest_record = load_manifest_for_upload(&source_store, manifest_meta.id)
            .await
            .unwrap()
            .expect("manifest exists in packfile_manifests");
        let view = PackManifestRecordView::new(&manifest_record).unwrap();
        let (blob, packed_ids) = view.pack_records(&source_store, key.clone()).await.unwrap();
        assert_eq!(packed_ids.len(), 3);

        let target_store = SqliteStore::in_memory(crate::settings::test_local_timeout())
            .await
            .expect("open target store");
        let unpacked = view.unpack_history_entries(blob, key).await.unwrap();
        assert_eq!(unpacked.len(), 3);

        let outcome = apply_synced_history_page(&target_store, unpacked).await.unwrap();
        assert_eq!(outcome.stored_ids, packed_ids);

        let target_db = Sqlite::from_store(&target_store);
        assert_eq!(target_db.load(h0.id).await.unwrap(), Some(h0));
        assert!(target_db.load(h1.id).await.unwrap().is_none());

        let h1_entry_cmd: String =
            db::query_scalar("select command from history_entries where record_id = ?1")
                .bind(h1_pushed.record_id.0.as_bytes().as_slice())
                .fetch_one(target_store.sqlite().pool())
                .await
                .unwrap();
        assert!(h1_entry_cmd.is_empty());

        let delete_count: i64 =
            db::query_scalar("select count(*) from history_deletes where history_id = ?1")
                .bind(h1.id)
                .fetch_one(target_store.sqlite().pool())
                .await
                .unwrap();
        assert_eq!(delete_count, 1);
    }

    #[rstest]
    #[tokio::test]
    async fn unpack_history_entries_classifies_mixed_records(key: paseto_v4::Key) {
        use atuin_domain::record::CmdOrigin;

        use crate::history::History;
        use crate::history::store::HistoryRecord;

        let host = HostId(uuid_v7());
        let h0 = History {
            id: "018cd4fe81757cd2aee65cd7861f9c81".parse().unwrap(),
            timestamp: "2024-01-04T00:00:00.000000+00:00".parse::<jiff::Timestamp>().unwrap(),
            duration: 100,
            exit: 0,
            command: "echo decoded".to_owned(),
            cwd: "/work".to_owned(),
            session: "018cd4fead897597852527a31c998059".to_owned(),
            cmd_origin: CmdOrigin::try_from("host:user").unwrap(),
            author: "user".to_owned(),
            intent: None,
            deleted_at: None,
            shell: None,
            author_kind: None,
        };
        let history_record = |idx, version, data| {
            Record::builder()
                .host(Host::new(host))
                .version(version)
                .tag(RecordTag::History)
                .idx(idx)
                .data(data)
                .build()
        };
        let create = history_record(
            0,
            RecordVersion::V2,
            HistoryRecord::Create(h0.clone()).serialize().unwrap(),
        );
        let delete =
            history_record(1, RecordVersion::V2, HistoryRecord::Delete(h0.id).serialize().unwrap());
        let corrupt = history_record(2, RecordVersion::V2, DecryptedData(vec![0xff, 0x00]));
        let future =
            history_record(3, RecordVersion::V3, DecryptedData(b"future history".to_vec()));

        let manifest = Record::builder()
            .host(Host::new(host))
            .version(RecordVersion::V1)
            .tag(RecordTag::Packfile)
            .idx(0)
            .data(
                PackManifestDataV1 {
                    host,
                    tag: RecordTag::History,
                    start_idx: 0,
                    end_idx: 3,
                }
                .encode()
                .unwrap(),
            )
            .build();
        let view = PackManifestRecordView::new(&manifest).unwrap();
        let blob = view
            .pack_records_from(&[create, delete.clone(), corrupt.clone(), future.clone()], &key);

        let entries = view.unpack_history_entries(blob, key).await.unwrap();
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].skip_reason(), None);
        assert_eq!(entries[1].skip_reason(), None);
        assert_eq!(entries[1].id(), delete.id);
        assert_eq!(entries[2].skip_reason(), Some(SkipReason::Corrupt));
        assert_eq!(entries[2].id(), corrupt.id);
        assert_eq!(entries[3].skip_reason(), Some(SkipReason::UnknownVersion));
        assert_eq!(entries[3].id(), future.id);
    }
}
